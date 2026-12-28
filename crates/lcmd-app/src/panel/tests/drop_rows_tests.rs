//! GUI tests of files dropped on the rows of a panel: a folder row takes them,
//! and is highlighted while the pointer is over it.
//!
//! Each test is ignored and runs in its own process on an isolated X11 display.

use std::path::{Path, PathBuf};

use gtk::gdk::ModifierType;
use gtk::prelude::*;
use lcmd_core::{Location, Side};
use libadwaita as adw;

use super::results_rows_tests::{Harness, pump};

/// The middle of the row of `panel` called `name`, in the panel.
fn point_of(h: &Harness, side: Side, name: &str) -> (f64, f64) {
    fn label(root: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
        if root.is_mapped()
            && root
                .downcast_ref::<gtk::Label>()
                .is_some_and(|label| label.text() == name)
        {
            return Some(root.clone());
        }
        let mut child = root.first_child();
        while let Some(current) = child {
            if let Some(found) = label(&current, name) {
                return Some(found);
            }
            child = current.next_sibling();
        }
        None
    }
    let panel = h.window.panel(side);
    let list = panel.view();
    h.wait(name, &|| {
        label(list.upcast_ref(), name)
            .and_then(|label| label.compute_bounds(panel))
            .is_some_and(|bounds| bounds.height() > 0.0)
    });
    pump(1, &|| false);
    let bounds = label(list.upcast_ref(), name)
        .unwrap()
        .compute_bounds(panel)
        .unwrap();
    (
        f64::from(bounds.x()) + 2.0,
        f64::from(bounds.y() + bounds.height() / 2.0),
    )
}

/// A point of the list below the last row.
fn empty_space(h: &Harness, side: Side) -> (f64, f64) {
    let panel = h.window.panel(side);
    let bounds = panel.view().compute_bounds(panel).unwrap();
    (
        f64::from(bounds.x()) + 20.0,
        f64::from(bounds.y() + bounds.height()) - 5.0,
    )
}

/// Drags `paths` over `point`: where a drop goes, checking the highlight.
fn hover(h: &Harness, side: Side, point: (f64, f64), paths: &[PathBuf]) -> Option<Location> {
    let (target, row) = h.window.interactions().test_hover(side, point, paths);
    let panel = h.window.panel(side);
    if let Some(row) = &row {
        assert!(row.has_css_class("drop-row"));
        #[allow(clippy::cast_possible_truncation)]
        let inside = gtk::graphene::Point::new(point.0 as f32, point.1 as f32);
        assert!(row.compute_bounds(panel).unwrap().contains_point(&inside));
    }
    let into_row = target
        .as_ref()
        .is_some_and(|folder| *folder != h.window.location(side));
    assert_eq!(row.is_some(), into_row, "{target:?}");
    assert_eq!(
        panel.has_css_class("drop-target"),
        target.is_some() && !into_row
    );
    target
}

fn drop_on(h: &Harness, side: Side, point: (f64, f64), paths: &[PathBuf], keys: ModifierType) {
    h.window.interactions().test_drop(side, point, paths, keys);
}

fn arrived(h: &Harness, path: &Path) {
    h.wait(&path.display().to_string(), &|| {
        path.exists() && h.window.operations().test_jobs_idle()
    });
}

fn settle(h: &Harness) {
    pump(1, &|| false);
    h.wait("no job", &|| h.window.operations().test_jobs_idle());
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_folder_row_takes_the_dropped_files() {
    let h = Harness::new("droprows");
    let folder = |name: &str| Location::local(h.left.join(name));
    let source = h.right.join("new.txt");
    std::fs::write(&source, "new").unwrap();
    let paths = [source.clone()];

    let one = point_of(&h, Side::Left, "one");
    assert_eq!(hover(&h, Side::Left, one, &paths), Some(folder("one")));
    // Only one row is highlighted at a time.
    let two = point_of(&h, Side::Left, "two");
    assert_eq!(hover(&h, Side::Left, two, &paths), Some(folder("two")));
    let file = point_of(&h, Side::Left, "top.txt");
    assert_eq!(
        hover(&h, Side::Left, file, &paths),
        Some(Location::local(&h.left))
    );
    assert_eq!(
        hover(&h, Side::Left, empty_space(&h, Side::Left), &paths),
        Some(Location::local(&h.left))
    );
    let parent = point_of(&h, Side::Left, "..");
    assert_eq!(
        hover(&h, Side::Left, parent, &paths),
        Some(Location::local(h.left.parent().unwrap()))
    );

    drop_on(&h, Side::Left, one, &paths, ModifierType::CONTROL_MASK);
    arrived(&h, &h.left.join("one/new.txt"));
    assert!(source.exists(), "Ctrl copies");
    drop_on(&h, Side::Left, two, &paths, ModifierType::empty());
    arrived(&h, &h.left.join("two/new.txt"));
    assert!(
        !source.exists(),
        "a plain drag within one file system moves"
    );
    h.activate("undo");
    arrived(&h, &source);

    let top = [h.left.join("top.txt")];
    drop_on(&h, Side::Left, parent, &top, ModifierType::empty());
    arrived(&h, &h.left.parent().unwrap().join("top.txt"));
    assert!(!top[0].exists());
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn drops_that_would_do_harm_do_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let h = Harness::new("droprowsharm");
    std::fs::create_dir(h.left.join("one/inner")).unwrap();
    std::fs::create_dir(h.left.join("locked")).unwrap();
    std::fs::set_permissions(
        h.left.join("locked"),
        std::fs::Permissions::from_mode(0o555),
    )
    .unwrap();
    h.activate("refresh");
    let one = point_of(&h, Side::Left, "one");

    // A folder onto itself, alone or with others.
    let folder = [h.left.join("top.txt"), h.left.join("one")];
    assert_eq!(hover(&h, Side::Left, one, &folder), None);
    drop_on(&h, Side::Left, one, &folder, ModifierType::empty());
    drop_on(&h, Side::Left, one, &folder, ModifierType::CONTROL_MASK);
    settle(&h);
    assert!(h.left.join("top.txt").exists() && !h.left.join("one/top.txt").exists());

    // Into its own contents (the right panel shows the folder's inside).
    h.window
        .dispatch(lcmd_core::Msg::SwitchActiveTo(Side::Right));
    h.window.dispatch(lcmd_core::Msg::Navigate(Location::local(
        h.left.join("one"),
    )));
    let inner = point_of(&h, Side::Right, "inner");
    let left = [h.left.clone()];
    assert_eq!(hover(&h, Side::Right, inner, &left), None);

    // Onto the folder they are already in.
    let same = [h.left.join("one/same.txt")];
    drop_on(&h, Side::Left, one, &same, ModifierType::empty());
    settle(&h);
    assert!(same[0].exists());
    assert_eq!(std::fs::read_dir(h.left.join("one")).unwrap().count(), 2);

    // A folder without write permission is not highlighted and takes nothing.
    let locked = point_of(&h, Side::Left, "locked");
    let top = [h.left.join("top.txt")];
    assert_eq!(hover(&h, Side::Left, locked, &top), None);
    drop_on(&h, Side::Left, locked, &top, ModifierType::empty());
    settle(&h);
    assert!(top[0].exists());
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn folder_rows_of_results_and_archives_take_files() {
    let h = Harness::new("droprowsviews");
    let source = h.right.join("new.txt");
    std::fs::write(&source, "new").unwrap();
    let paths = [source.clone()];

    // A branch view is a results list: its folder rows are real folders.
    crate::tools::branch_view::open(&h.window);
    let one = point_of(&h, Side::Left, "one");
    assert_eq!(
        hover(&h, Side::Left, one, &paths),
        Some(Location::local(h.left.join("one")))
    );
    drop_on(&h, Side::Left, one, &paths, ModifierType::CONTROL_MASK);
    arrived(&h, &h.left.join("one/new.txt"));

    // A folder in a ZIP archive takes a copy.
    let zip = h.right.join("a.zip");
    crate::tests::test_input::write_zip(&zip, &[("folder/x.txt", b"x")]);
    h.window
        .dispatch(lcmd_core::Msg::SwitchActiveTo(Side::Right));
    h.window
        .dispatch(lcmd_core::Msg::Navigate(Location::Archive {
            container: Box::new(Location::local(&zip)),
            inner: lcmd_core::location::ArchivePath(PathBuf::new()),
        }));
    let folder = point_of(&h, Side::Right, "folder");
    let target = hover(&h, Side::Right, folder, &paths).expect("a target");
    assert!(target.to_string().ends_with("a.zip!folder"), "{target}");
    drop_on(&h, Side::Right, folder, &paths, ModifierType::CONTROL_MASK);
    h.wait("the archive", &|| {
        h.window.operations().test_jobs_idle()
            && crate::tests::test_input::zip_names(&zip).contains(&"folder/new.txt".to_owned())
    });
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_real_drag_highlights_the_folder_row_and_drops_into_it() {
    let h = Harness::new("droprowsdrag");
    let from = point_of(&h, Side::Left, "top.txt");
    let to = point_of(&h, Side::Left, "one");
    let panel = h.window.panel(Side::Left);
    let origin = panel.compute_bounds(&h.window).unwrap();
    let offset = crate::tests::test_input::surface_offset(&h.window);
    let pointer = |point: (f64, f64), what: &str| {
        let status = crate::tests::test_input::command("send_click")
            .arg(format!("{}", offset.0 + f64::from(origin.x()) + point.0))
            .arg(format!("{}", offset.1 + f64::from(origin.y()) + point.1))
            .arg(what)
            .status()
            .expect("python3");
        assert!(status.success(), "pointer injection failed");
        pump(1, &|| false);
    };
    let highlighted = || {
        fn walk(widget: &gtk::Widget) -> Vec<gtk::Widget> {
            let mut found = Vec::new();
            if widget.has_css_class("drop-row") {
                found.push(widget.clone());
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                found.extend(walk(&current));
                child = current.next_sibling();
            }
            found
        }
        walk(h.window.upcast_ref())
    };
    pointer(from, "press");
    pointer((from.0 + 40.0, from.1), "move");
    pointer(to, "move");
    pointer((to.0 + 3.0, to.1), "move");
    let rows = highlighted();
    assert_eq!(rows.len(), 1, "one row is highlighted");
    #[allow(clippy::cast_possible_truncation)]
    let inside = gtk::graphene::Point::new(to.0 as f32, to.1 as f32);
    assert!(
        rows[0]
            .compute_bounds(panel)
            .unwrap()
            .contains_point(&inside)
    );
    pointer((to.0 + 3.0, to.1), "release");
    arrived(&h, &h.left.join("one/top.txt"));
    assert!(!h.left.join("top.txt").exists());
    assert_eq!(highlighted(), Vec::<gtk::Widget>::new());
}

/// Writes pictures of the highlighted row and of search results to
/// `LCMD_SHOT_DIR` in both colour schemes (review).
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn drop_rows_screenshots() {
    let Some(directory) = std::env::var_os("LCMD_SHOT_DIR").map(PathBuf::from) else {
        return;
    };
    let h = Harness::new("droprowsshots");
    h.window
        .dispatch(lcmd_core::Msg::SwitchActiveTo(Side::Right));
    h.window
        .dispatch(lcmd_core::Msg::Navigate(Location::local(&h.left)));
    crate::search::search_form::register_results(
        "search-shot",
        crate::search::search_form::ResultsInfo {
            form: crate::search::search_form::Form {
                root: h.left.display().to_string(),
                ..Default::default()
            },
            origin: Location::local(&h.left),
        },
    );
    let results = Location::Virtual {
        id: "search-shot".to_owned(),
    };
    let entries: Vec<_> = ["one/same.txt", "two/same.txt", "top.txt"]
        .iter()
        .map(|path| {
            let location = Location::local(h.left.join(path));
            h.window
                .registry()
                .resolve(&location)
                .stat(&location)
                .unwrap()
        })
        .collect();
    h.window.registry().register(
        results.clone(),
        std::sync::Arc::new(lcmd_core::MemoryVfs::new(entries)),
    );
    h.window.dispatch(lcmd_core::Msg::Navigate(results));
    for (scheme, name) in [
        (adw::ColorScheme::ForceLight, "light"),
        (adw::ColorScheme::ForceDark, "dark"),
    ] {
        adw::StyleManager::default().set_color_scheme(scheme);
        let one = point_of(&h, Side::Left, "one");
        hover(&h, Side::Left, one, &[h.right.join("new.txt")]);
        pump(1, &|| false);
        let status = std::process::Command::new("import")
            .args(["-window", "root"])
            .arg(directory.join(format!("drop-row-{name}.png")))
            .status()
            .expect("ImageMagick import");
        assert!(status.success());
    }
}

/// A folder with write bits, but not for this user: the row is not highlighted
/// once the system has been asked, without the pointer moving.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_folder_the_user_cannot_add_to_is_no_target() {
    use std::os::unix::fs::PermissionsExt;
    let h = Harness::new("droprowsaccess");
    let locked = h.left.join("locked");
    std::fs::create_dir(&locked).unwrap();
    let mode = |mode| {
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    // The group may write, the owner may not.
    mode(0o575);
    let source = h.right.join("new.txt");
    std::fs::write(&source, "new").unwrap();
    let paths = [source.clone()];
    h.activate("refresh");
    let point = point_of(&h, Side::Left, "locked");
    let (_, row) = h
        .window
        .interactions()
        .test_hover(Side::Left, point, &paths);
    // Not known yet: highlighted.
    let row = row.expect("a highlighted row");
    h.wait("the answer", &|| !row.has_css_class("drop-row"));
    assert_eq!(hover(&h, Side::Left, point, &paths), None);
    drop_on(&h, Side::Left, point, &paths, ModifierType::empty());
    settle(&h);
    assert!(source.exists());
    assert!(h.window.operations().test_alert().is_none());
    // A folder the user can add to stays a target.
    let one = point_of(&h, Side::Left, "one");
    assert!(hover(&h, Side::Left, one, &paths).is_some());
    pump(1, &|| false);
    assert!(hover(&h, Side::Left, one, &paths).is_some());
    mode(0o755);
}

/// A drag over an archive reads whether it can be changed off the main thread;
/// until the answer the drag is not refused.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_drag_over_a_slow_archive_does_not_wait_for_it() {
    use std::sync::atomic::Ordering;

    use crate::operations::destination::HOLD;

    let h = Harness::new("dropslowarchive");
    // A self-extracting ZIP: it can be browsed, not changed.
    let plain = h.left.join("plain.zip");
    crate::tests::test_input::write_zip(&plain, &[("sub/in.txt", "x")]);
    let mut bytes = b"MZ\0\0".to_vec();
    bytes.extend(std::fs::read(&plain).unwrap());
    let archive = h.right.join("sfx.zip");
    std::fs::write(&archive, bytes).unwrap();
    let inside = Location::Archive {
        container: Box::new(Location::local(&archive)),
        inner: lcmd_core::location::ArchivePath(PathBuf::new()),
    };
    h.window
        .dispatch(lcmd_core::Msg::SwitchActiveTo(Side::Right));
    h.window.dispatch(lcmd_core::Msg::Navigate(inside.clone()));
    h.wait("the archive", &|| {
        h.window.location(Side::Right) == inside && h.window.panel_fs_info(Side::Right).is_some()
    });
    pump(1, &|| false);
    // Over the folder row inside the archive.
    let point = point_of(&h, Side::Right, "sub");
    let sub = Location::Archive {
        container: Box::new(Location::local(&archive)),
        inner: lcmd_core::location::ArchivePath(PathBuf::from("sub")),
    };

    HOLD.store(true, Ordering::Relaxed);
    let early = hover(&h, Side::Right, point, std::slice::from_ref(&plain));
    HOLD.store(false, Ordering::Relaxed);
    assert_eq!(early, Some(sub));
    pump(1, &|| false);
    assert_eq!(hover(&h, Side::Right, point, &[plain]), Some(inside));
}

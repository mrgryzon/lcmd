use super::*;
use crate::tests::patience::PATIENCE;
use lcmd_core::AppState;
use std::time::Instant;

struct Cleanup(std::path::PathBuf);
impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The rows on screen, top to bottom (the list needs a moment to lay them
/// out after the model changed).
fn list_rows(rows: &gtk::ColumnView) -> Vec<gtk::Widget> {
    pump(Duration::from_millis(150));
    let mut found: Vec<(f32, gtk::Widget)> = descendants(rows.upcast_ref())
        .into_iter()
        .filter(|widget| widget.widget_name() == "sync-row")
        .filter_map(|name| {
            // The row widget holds the cells of every column.
            let mut row = name;
            while row.type_().name() != "GtkColumnViewRowWidget" {
                row = row.parent()?;
            }
            Some((row.compute_bounds(rows).map_or(0.0, |b| b.y()), row))
        })
        .collect();
    found.sort_by(|a, b| a.0.total_cmp(&b.0));
    found.into_iter().map(|(_, row)| row).collect()
}

/// The text of the cell with this widget name (its labels, joined).
fn cell_text(row: &gtk::Widget, name: &str) -> String {
    descendants(row)
        .into_iter()
        .filter(|widget| widget.widget_name() == name)
        .flat_map(|cell| descendants(&cell))
        .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
        .map(|label| label.label().to_string())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The relative path shown in a row.
fn row_path(row: &gtk::Widget) -> String {
    cell_text(row, "sync-row")
}

/// The row of `path`.
fn row_of(rows: &gtk::ColumnView, path: &str) -> gtk::Widget {
    list_rows(rows)
        .into_iter()
        .find(|row| row_path(row).replace('\\', "/") == path)
        .unwrap_or_else(|| panic!("no row {path}"))
}

/// The button of the action cell of `path`.
fn action_button(rows: &gtk::ColumnView, path: &str) -> gtk::Button {
    descendants(&row_of(rows, path))
        .into_iter()
        .find(|widget| widget.widget_name() == "cell-action")
        .and_downcast::<gtk::Button>()
        .expect("action cell")
}

/// Selects only the row of `path` and runs the list action `name`.
fn run_on(window: &gtk::Window, rows: &gtk::ColumnView, path: &str, name: &str) {
    let row = row_of(rows, path);
    let position = list_rows(rows)
        .iter()
        .position(|other| *other == row)
        .unwrap();
    rows.model()
        .unwrap()
        .select_item(u32::try_from(position).unwrap(), true);
    assert!(gtk::prelude::WidgetExt::activate_action(window, name, None).is_ok());
}

/// Indexes (in the comparison order) of the selected rows.
fn selected_items(rows: &gtk::ColumnView) -> Vec<usize> {
    let Some(model) = rows.model() else {
        return Vec::new();
    };
    let selected = model.selection();
    (0..selected.size())
        .filter_map(|n| model.item(selected.nth(u32::try_from(n).ok()?)))
        .filter_map(|object| results::key_index(&object))
        .collect()
}

fn descendants(widget: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut result = vec![widget.clone()];
    let mut child = widget.first_child();
    while let Some(current) = child {
        result.extend(descendants(&current));
        child = current.next_sibling();
    }
    result
}

fn confirmation() -> Option<crate::dialogs::question_dialog::QuestionDialog> {
    gtk::Window::list_toplevels()
        .into_iter()
        .flat_map(|window| descendants(&window))
        .find_map(|widget| {
            widget
                .downcast::<crate::dialogs::question_dialog::QuestionDialog>()
                .ok()
        })
}

#[track_caller]
fn wait(mut ready: impl FnMut() -> bool) {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + PATIENCE;
    while !ready() {
        while context.pending() {
            context.iteration(false);
        }
        assert!(Instant::now() < deadline, "timed out waiting for sync UI");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn filters_and_root_parsing() {
    assert!(visible(DiffStatus::OnlyLeft, 2));
    assert!(!visible(DiffStatus::OnlyRight, 2));
    assert!(!visible(DiffStatus::Same, 1));
    assert!(visible(DiffStatus::TypeMismatch, 4));
    let original = Location::Remote {
        uri: "sftp://host/a".into(),
    };
    assert_eq!(
        root("sftp://host/a", std::slice::from_ref(&original)).unwrap(),
        original
    );
    assert!(root("relative", std::slice::from_ref(&original)).is_err());
    assert!(
        validate_roots(
            &original,
            &Location::Remote {
                uri: "sftp://host/a/b".into()
            }
        )
        .is_err()
    );
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn compare_cancel_filter_and_synchronize() {
    gtk::init().expect("run with a graphical display");
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.synctest")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let fixture = std::env::current_dir()
        .unwrap()
        .join(format!(".sync-ui-test-{}", std::process::id()));
    std::fs::create_dir(&fixture).unwrap();
    let _cleanup = Cleanup(fixture.clone());
    let left = fixture.join("left");
    let right = fixture.join("right");
    std::fs::create_dir(&left).unwrap();
    std::fs::create_dir(&right).unwrap();
    std::fs::write(left.join("copy.txt"), b"content").unwrap();
    std::fs::write(right.join("delete.txt"), b"delete me").unwrap();
    std::fs::create_dir(left.join("folder")).unwrap();
    std::fs::write(left.join("folder/keep.txt"), b"keep").unwrap();
    std::fs::write(left.join("folder/skip.txt"), b"skip").unwrap();
    let parent = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&left), Location::local(&right)),
        crate::window::WindowOptions {
            show_parent: false,
            parallelism: 1,
            config: lcmd_core::Config::default(),
            config_store: Rc::new(RefCell::new(None)),
        },
    );
    parent.present();
    assert!(parent.lookup_action("synchronize").is_some());
    let builder = create(&parent, false);
    let compare: gtk::Button = widget(&builder, "compare");
    let stop: gtk::Button = widget(&builder, "stop");
    let sync: gtk::Button = widget(&builder, "synchronize");
    let status: gtk::Label = widget(&builder, "status");
    let filter: gtk::DropDown = widget(&builder, "filter");
    let rows: gtk::ColumnView = widget(&builder, "rows");
    compare.emit_clicked();
    stop.emit_clicked();
    wait(|| compare.is_sensitive());
    assert!(status.label().contains("cancelled"));
    assert!(!sync.is_sensitive());
    compare.emit_clicked();
    widget::<adw::EntryRow>(&builder, "mask").set_text("*.txt");
    wait(|| compare.is_sensitive());
    assert!(status.label().contains("Options changed"));
    assert!(!sync.is_sensitive());
    compare.emit_clicked();
    wait(|| compare.is_sensitive());
    assert_eq!(status.label(), "5 items compared");
    assert!(sync.is_sensitive());
    let first = row_path(&list_rows(&rows)[0]);
    filter.set_selected(3);
    assert!(
        list_rows(&rows).iter().all(|row| row_path(row) != first),
        "{first} is hidden under Only right"
    );
    filter.set_selected(2);
    assert!(
        list_rows(&rows).iter().any(|row| row_path(row) == first),
        "{first} is shown under Only left"
    );
    widget::<adw::EntryRow>(&builder, "mask").set_text("*");
    assert!(!sync.is_sensitive());
    compare.emit_clicked();
    wait(|| compare.is_sensitive());
    assert!(sync.is_sensitive());
    filter.set_selected(0);
    let window: gtk::Window = widget(&builder, "sync_window");
    run_on(&window, &rows, "folder/skip.txt", "sync.skip");
    run_on(&window, &rows, "delete.txt", "sync.delete-right");
    sync.emit_clicked();
    wait(|| confirmation().is_some());
    assert!(right.join("delete.txt").exists());
    confirmation()
        .unwrap()
        .emit_by_name::<()>("response", &[&"cancel"]);
    assert!(right.join("delete.txt").exists());
    sync.emit_clicked();
    wait(|| confirmation().is_some());
    confirmation()
        .unwrap()
        .emit_by_name::<()>("response", &[&"delete"]);
    wait(|| parent.operations().test_jobs_idle());
    assert_eq!(std::fs::read(right.join("copy.txt")).unwrap(), b"content");
    assert_eq!(
        std::fs::read(right.join("folder/keep.txt")).unwrap(),
        b"keep"
    );
    assert!(!right.join("folder/skip.txt").exists());
    assert!(!right.join("delete.txt").exists());
    parent.close();
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn synchronize_three_differences_and_recompare_cleanly() {
    gtk::init().expect("run with a graphical display");
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.synctest.smoke")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();

    let fixture = std::env::temp_dir().join(format!(
        "lcmd-sync-ui-smoke-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&fixture).unwrap();
    let _cleanup = Cleanup(fixture.clone());
    let left = fixture.join("left");
    let right = fixture.join("right");
    std::fs::create_dir(&left).unwrap();
    std::fs::create_dir(&right).unwrap();
    std::fs::write(left.join("left-only.txt"), b"from left").unwrap();
    std::fs::write(right.join("right-only.txt"), b"from right").unwrap();
    for (path, contents, modified) in [
        (left.join("newer-left.txt"), &b"left version"[..], 2_000),
        (right.join("newer-left.txt"), &b"right version"[..], 1_000),
    ] {
        std::fs::write(&path, contents).unwrap();
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(
                std::fs::FileTimes::new()
                    .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(modified)),
            )
            .unwrap();
    }

    let parent = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&left), Location::local(&right)),
        crate::window::WindowOptions {
            show_parent: false,
            parallelism: 1,
            config: lcmd_core::Config::default(),
            config_store: Rc::new(RefCell::new(None)),
        },
    );
    parent.present();
    let builder = create(&parent, false);
    widget::<adw::ComboRow>(&builder, "compare_by").set_selected(3);
    let compare: gtk::Button = widget(&builder, "compare");
    let synchronize: gtk::Button = widget(&builder, "synchronize");
    let status: gtk::Label = widget(&builder, "status");
    let rows: gtk::ColumnView = widget(&builder, "rows");
    compare.emit_clicked();
    wait(|| status.label() == "Comparing…");
    wait(|| compare.is_sensitive());
    assert_eq!(status.label(), "3 items compared");
    assert_eq!(
        list_rows(&rows).len(),
        3,
        "the fixture should produce exactly three file differences"
    );

    for (path, expected_action) in [
        ("left-only.txt", "Copy →"),
        ("right-only.txt", "← Copy"),
        ("newer-left.txt", "Copy →"),
    ] {
        assert_eq!(
            cell_text(&row_of(&rows, path), "cell-action"),
            expected_action,
            "{path} should default to {expected_action}"
        );
    }

    assert!(synchronize.is_sensitive());
    synchronize.emit_clicked();
    // The policy check runs on a worker before the jobs are submitted.
    wait(|| right.join("left-only.txt").exists() || !parent.operations().test_jobs_idle());
    wait(|| parent.operations().test_jobs_idle());
    assert_eq!(
        std::fs::read(right.join("left-only.txt")).unwrap(),
        b"from left"
    );
    assert_eq!(
        std::fs::read(left.join("right-only.txt")).unwrap(),
        b"from right"
    );
    assert_eq!(
        std::fs::read(right.join("newer-left.txt")).unwrap(),
        b"left version"
    );

    let reopened = create(&parent, false);
    widget::<adw::ComboRow>(&reopened, "compare_by").set_selected(3);
    let compare: gtk::Button = widget(&reopened, "compare");
    let synchronize: gtk::Button = widget(&reopened, "synchronize");
    let status: gtk::Label = widget(&reopened, "status");
    let rows: gtk::ColumnView = widget(&reopened, "rows");
    widget::<gtk::DropDown>(&reopened, "filter").set_selected(0);
    compare.emit_clicked();
    wait(|| status.label() == "Comparing…");
    wait(|| compare.is_sensitive());
    assert_eq!(status.label(), "3 items compared");
    let rows = list_rows(&rows);
    assert_eq!(rows.len(), 3);
    for row in rows {
        assert_eq!(cell_text(&row, "cell-status"), "Same");
        assert_eq!(cell_text(&row, "cell-action"), "Skip");
    }
    assert!(!synchronize.is_sensitive());
    parent.close();
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn type_mismatches_are_replaced_in_both_directions() {
    gtk::init().expect("run with a graphical display");
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.synctest.replace")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let fixture = std::env::temp_dir().join(format!(
        "lcmd-sync-ui-replace-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&fixture).unwrap();
    let _cleanup = Cleanup(fixture.clone());
    let left = fixture.join("left");
    let right = fixture.join("right");
    std::fs::create_dir(&left).unwrap();
    std::fs::create_dir(&right).unwrap();
    // "a": a file on the left, a folder on the right; "b": the other way round.
    std::fs::write(left.join("a"), b"file a").unwrap();
    std::fs::create_dir(right.join("a")).unwrap();
    std::fs::write(right.join("a/old.txt"), b"old").unwrap();
    std::fs::create_dir(left.join("b")).unwrap();
    std::fs::write(left.join("b/old.txt"), b"old").unwrap();
    std::fs::write(right.join("b"), b"file b").unwrap();
    // A mismatch left alone is never touched.
    std::fs::write(left.join("c"), b"file c").unwrap();
    std::fs::create_dir(right.join("c")).unwrap();
    std::fs::write(right.join("c/keep.txt"), b"keep").unwrap();

    let parent = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&left), Location::local(&right)),
        crate::window::WindowOptions {
            show_parent: false,
            parallelism: 1,
            config: lcmd_core::Config::default(),
            config_store: Rc::new(RefCell::new(None)),
        },
    );
    parent.present();
    let builder = create(&parent, false);
    let compare: gtk::Button = widget(&builder, "compare");
    let synchronize: gtk::Button = widget(&builder, "synchronize");
    let summary: gtk::Label = widget(&builder, "summary");
    let rows: gtk::ColumnView = widget(&builder, "rows");
    compare.emit_clicked();
    wait(|| compare.is_sensitive());
    assert!(!synchronize.is_sensitive(), "mismatches default to skip");
    // Clicking the action of a mismatch opens the menu: both copies would
    // replace (delete), so a click never picks one.
    let window: gtk::Window = widget(&builder, "sync_window");
    action_button(&rows, "a").emit_clicked();
    pump(Duration::from_millis(200));
    assert_eq!(cell_text(&row_of(&rows, "a"), "cell-action"), "Skip");
    assert!(!synchronize.is_sensitive());
    // The copy commands work on mismatch rows and say they replace.
    run_on(&window, &rows, "a", "sync.copy-right");
    assert!(
        action_button(&rows, "a")
            .tooltip_text()
            .is_some_and(|text| text.starts_with("Deletes the right item"))
    );
    run_on(&window, &rows, "b", "sync.copy-left");
    rows.model().unwrap().unselect_all();
    let (shown, _) = result_rows(&rows);
    let labels = |name: &str| {
        shown
            .iter()
            .find(|(path, _)| path == name)
            .unwrap_or_else(|| panic!("no row {name}"))
            .1
            .clone()
    };
    assert!(labels("a").contains(&"Replace with left".to_owned()));
    assert!(labels("b").contains(&"Replace with right".to_owned()));
    assert!(labels("c").contains(&"Skip".to_owned()));
    assert!(
        summary.label().contains("2 replacements planned"),
        "{}",
        summary.label()
    );
    assert!(synchronize.is_sensitive());
    synchronize.emit_clicked();
    wait(|| confirmation().is_some());
    let dialog = confirmation().unwrap();
    assert!(
        dialog.body().contains("2 items will be replaced")
            && dialog
                .body()
                .contains("Folders are deleted with their contents"),
        "{}",
        dialog.body()
    );
    assert_eq!(
        dialog.response_appearance("delete"),
        adw::ResponseAppearance::Destructive
    );
    assert!(
        std::fs::symlink_metadata(right.join("a")).unwrap().is_dir(),
        "nothing happens before the confirmation"
    );
    dialog.emit_by_name::<()>("response", &[&"delete"]);
    wait(|| parent.operations().test_jobs_idle());
    assert_eq!(std::fs::read(right.join("a")).unwrap(), b"file a");
    assert_eq!(std::fs::read(left.join("b")).unwrap(), b"file b");
    assert!(!left.join("b/old.txt").exists());
    assert_eq!(std::fs::read(left.join("c")).unwrap(), b"file c");
    assert_eq!(std::fs::read(right.join("c/keep.txt")).unwrap(), b"keep");
    parent.close();
}

#[cfg(unix)]
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_refusal_goes_away_when_an_action_changes() {
    gtk::init().expect("run with a graphical display");
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.synctest.refused")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let fixture = std::env::temp_dir().join(format!("lcmd-sync-ui-refused-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&fixture);
    std::fs::create_dir(&fixture).unwrap();
    let _cleanup = Cleanup(fixture.clone());
    let left = fixture.join("left");
    let right = fixture.join("right");
    std::fs::create_dir(&left).unwrap();
    std::fs::create_dir(&right).unwrap();
    std::fs::write(left.join("x.txt"), b"x").unwrap();

    let parent = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&left), Location::local(&right)),
        crate::window::WindowOptions {
            show_parent: false,
            parallelism: 1,
            config: lcmd_core::Config::default(),
            config_store: Rc::new(RefCell::new(None)),
        },
    );
    parent.present();
    let builder = create(&parent, false);
    let compare: gtk::Button = widget(&builder, "compare");
    let synchronize: gtk::Button = widget(&builder, "synchronize");
    let status: gtk::Label = widget(&builder, "status");
    let rows: gtk::ColumnView = widget(&builder, "rows");
    let window: gtk::Window = widget(&builder, "sync_window");
    compare.emit_clicked();
    wait(|| compare.is_sensitive() && synchronize.is_sensitive());
    let compared = status.label();
    // A folder is never synchronized with itself: after the comparison the
    // right folder turns into a link to the left one.
    std::fs::remove_dir(&right).unwrap();
    std::os::unix::fs::symlink(&left, &right).unwrap();
    synchronize.emit_clicked();
    wait(|| status.has_css_class("error"));
    run_on(&window, &rows, "x.txt", "sync.skip");
    wait(|| !status.has_css_class("error"));
    assert_eq!(status.label(), compared);
    parent.close();
}

/// Per row: the path and [path, "left | right" sizes, status, action]; and the
/// number of link markers.
fn result_rows(rows: &gtk::ColumnView) -> (Vec<(String, Vec<String>)>, usize) {
    let mut markers = 0;
    let mut result = Vec::new();
    for row in list_rows(rows) {
        markers += descendants(&row)
            .iter()
            .filter(|widget| widget.widget_name() == "link-marker" && widget.is_visible())
            .count();
        let sizes = format!(
            "{} | {}",
            cell_text(&row, "cell-left-size"),
            cell_text(&row, "cell-right-size")
        );
        result.push((
            row_path(&row),
            vec![
                row_path(&row),
                sizes,
                cell_text(&row, "cell-status"),
                cell_text(&row, "cell-action"),
            ],
        ));
    }
    (result, markers)
}

fn save_screenshot(window: &gtk::Window, name: &str) {
    let Some(dir) = std::env::var_os("LCMD_SHOT_DIR") else {
        return;
    };
    // Let the window map and draw before taking the snapshot.
    let context = glib::MainContext::default();
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let texture = crate::devtools::window_texture(window).expect("window texture");
    texture
        .save_to_png(std::path::Path::new(&dir).join(name))
        .unwrap();
}

#[test]
#[cfg(unix)]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn follow_links_option_changes_the_results() {
    use std::os::unix::fs::symlink;

    gtk::init().expect("run with a graphical display");
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.synctest.links")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let fixture = std::env::current_dir()
        .unwrap()
        .join(format!(".sync-links-test-{}", std::process::id()));
    std::fs::create_dir(&fixture).unwrap();
    let _cleanup = Cleanup(fixture.clone());
    let left = fixture.join("left");
    let right = fixture.join("right");
    std::fs::create_dir_all(left.join("real")).unwrap();
    std::fs::create_dir(&right).unwrap();
    std::fs::write(left.join("real/inner.txt"), b"inner").unwrap();
    std::fs::write(left.join("data.txt"), b"data").unwrap();
    std::fs::write(right.join("data2.txt"), b"data").unwrap();
    symlink("real", left.join("dirlink")).unwrap();
    symlink("data.txt", left.join("filelink")).unwrap();
    symlink("data2.txt", right.join("filelink")).unwrap();
    symlink("nowhere", left.join("dangling")).unwrap();
    symlink("nowhere", right.join("dangling")).unwrap();
    std::fs::write(right.join("typemix"), b"data").unwrap();
    symlink("data.txt", left.join("typemix")).unwrap();
    let parent = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&left), Location::local(&right)),
        crate::window::WindowOptions {
            show_parent: false,
            parallelism: 1,
            config: lcmd_core::Config::default(),
            config_store: Rc::new(RefCell::new(None)),
        },
    );
    parent.present();
    let builder = create(&parent, false);
    let window: gtk::Window = widget(&builder, "sync_window");
    let compare: gtk::Button = widget(&builder, "compare");
    let status: gtk::Label = widget(&builder, "status");
    let rows: gtk::ColumnView = widget(&builder, "rows");
    let follow: adw::SwitchRow = widget(&builder, "follow_links");
    assert!(!follow.is_active(), "following must default to off");
    widget::<adw::ComboRow>(&builder, "compare_by").set_selected(3);
    widget::<gtk::DropDown>(&builder, "filter").set_selected(0);

    let compare_now = || {
        compare.emit_clicked();
        wait(|| status.label() == "Comparing…");
        wait(|| compare.is_sensitive());
    };
    let status_of = |rows: &[(String, Vec<String>)], path: &str| {
        rows.iter()
            .find(|(name, _)| name == path)
            .unwrap_or_else(|| panic!("no row {path}: {rows:?}"))
            .1
            .clone()
    };

    compare_now();
    let (links_as_links, markers) = result_rows(&rows);
    assert!(status_of(&links_as_links, "filelink").contains(&"Different".to_owned()));
    assert!(status_of(&links_as_links, "dangling").contains(&"Same".to_owned()));
    assert!(status_of(&links_as_links, "typemix").contains(&"Type mismatch".to_owned()));
    assert!(status_of(&links_as_links, "dirlink").contains(&"Only left".to_owned()));
    assert!(
        status_of(&links_as_links, "filelink")
            .iter()
            .any(|text| text.contains("→ data.txt") && text.contains("→ data2.txt"))
    );
    assert!(
        links_as_links
            .iter()
            .all(|(name, _)| name != "dirlink/inner.txt")
    );
    assert_eq!(markers, 4);
    save_screenshot(&window, "sync-links-not-following.png");

    follow.set_active(true);
    assert!(status.label().contains("Options changed"));
    compare_now();
    let (followed, markers) = result_rows(&rows);
    assert!(status_of(&followed, "filelink").contains(&"Same".to_owned()));
    assert!(status_of(&followed, "typemix").contains(&"Same".to_owned()));
    assert!(status_of(&followed, "dirlink").contains(&"Only left".to_owned()));
    assert!(status_of(&followed, "dirlink/inner.txt").contains(&"Only left".to_owned()));
    // Dangling links cannot be followed and stay links.
    assert!(status_of(&followed, "dangling").contains(&"Same".to_owned()));
    assert_eq!(markers, 4);
    save_screenshot(&window, "sync-links-following.png");

    follow.set_active(false);
    compare_now();
    assert!(
        result_rows(&rows)
            .0
            .iter()
            .all(|(name, _)| name != "dirlink/inner.txt")
    );
    parent.close();
}
fn pump(duration: Duration) {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Screenshot of the whole X display (popovers are separate surfaces).
fn display_screenshot(name: &str) {
    let (Some(dir), Some(display)) = (
        std::env::var_os("LCMD_SHOT_DIR"),
        std::env::var_os("DISPLAY"),
    ) else {
        return;
    };
    pump(Duration::from_millis(500));
    let status = std::process::Command::new("import")
        .arg("-display")
        .arg(display)
        .args(["-window", "root"])
        .arg(std::path::Path::new(&dir).join(name))
        .status()
        .expect("import");
    assert!(status.success(), "screenshot failed");
}

/// Six rows of different statuses; the sync window is opened but not compared.
#[allow(clippy::type_complexity)]
fn selection_fixture(
    id: &str,
) -> (
    adw::Application,
    Cleanup,
    std::path::PathBuf,
    std::path::PathBuf,
    LcmdWindow,
    gtk::Builder,
) {
    gtk::init().expect("run with a graphical display");
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id(id)
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let fixture = std::env::current_dir()
        .unwrap()
        .join(format!(".sync-selection-test-{}", std::process::id()));
    std::fs::create_dir(&fixture).unwrap();
    let cleanup = Cleanup(fixture.clone());
    let left = fixture.join("left");
    let right = fixture.join("right");
    std::fs::create_dir(&left).unwrap();
    std::fs::create_dir(&right).unwrap();
    let stamp = |path: std::path::PathBuf, modified: u64| {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(
                std::fs::FileTimes::new()
                    .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(modified)),
            )
            .unwrap();
    };
    std::fs::write(left.join("a-only-left.txt"), b"l").unwrap();
    std::fs::write(right.join("b-only-right.txt"), b"r").unwrap();
    for (name, left_time, right_time) in [
        ("c-left-newer.txt", 2_000, 1_000),
        ("d-right-newer.txt", 1_000, 2_000),
        ("e-same.txt", 1_000, 1_000),
    ] {
        std::fs::write(left.join(name), b"x").unwrap();
        std::fs::write(right.join(name), b"x").unwrap();
        stamp(left.join(name), left_time);
        stamp(right.join(name), right_time);
    }
    std::fs::write(left.join("f-mismatch"), b"file").unwrap();
    std::fs::create_dir(right.join("f-mismatch")).unwrap();
    let parent = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&left), Location::local(&right)),
        crate::window::WindowOptions {
            show_parent: false,
            parallelism: 1,
            config: lcmd_core::Config::default(),
            config_store: Rc::new(RefCell::new(None)),
        },
    );
    parent.present();
    let builder = create(&parent, false);
    (app, cleanup, left, right, parent, builder)
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn selection_and_context_menu_actions() {
    let (_app, _cleanup, left, right, parent, builder) =
        selection_fixture("io.github.mrgryzon.lcmd.synctest.selection");
    let window: gtk::Window = widget(&builder, "sync_window");
    let compare: gtk::Button = widget(&builder, "compare");
    let sync: gtk::Button = widget(&builder, "synchronize");
    let status: gtk::Label = widget(&builder, "status");
    let summary: gtk::Label = widget(&builder, "summary");
    let rows: gtk::ColumnView = widget(&builder, "rows");
    let filter: gtk::DropDown = widget(&builder, "filter");
    filter.set_selected(0);
    compare.emit_clicked();
    wait(|| status.label() == "Comparing…");
    wait(|| compare.is_sensitive());
    assert_eq!(status.label(), "6 items compared");
    assert!(
        rows.model()
            .is_some_and(|model| model.is::<gtk::MultiSelection>())
    );

    let run = |name: &str, target: Option<&str>| {
        let parameter = target.map(ToVariant::to_variant);
        assert!(
            gtk::prelude::WidgetExt::activate_action(&window, name, parameter.as_ref()).is_ok(),
            "action {name}"
        );
        pump(Duration::from_millis(50));
    };
    // Planned action text of every row, in order.
    let actions = || {
        result_rows(&rows)
            .0
            .into_iter()
            .map(|(_, labels)| labels[3].clone())
            .collect::<Vec<_>>()
    };
    let selected_rows = || selected_items(&rows);
    let defaults = ["Copy →", "← Copy", "Copy →", "← Copy", "Skip", "Skip"];
    assert_eq!(actions(), defaults);
    assert_eq!(selected_rows().len(), 0);
    assert!(!summary.label().contains("selected"));

    // Selecting does not change any planned action.
    run("sync.select-all", None);
    assert_eq!(selected_rows().len(), 6);
    assert!(
        summary.label().contains("6 selected"),
        "{}",
        summary.label()
    );
    assert_eq!(actions(), defaults);

    // Copy → is invalid for a right-only row: nothing changes.
    run("sync.select-status", Some("only-right"));
    assert_eq!(selected_rows(), [1]);
    assert!(summary.label().contains("1 selected"));
    run("sync.copy-right", None);
    assert_eq!(actions(), defaults);

    // Copy → on everything applies to the 5 valid rows only; on the type
    // mismatch it means replace.
    run("sync.select-all", None);
    run("sync.copy-right", None);
    assert_eq!(
        actions(),
        [
            "Copy →",
            "← Copy",
            "Copy →",
            "Copy →",
            "Copy →",
            "Replace with left"
        ]
    );
    assert!(
        summary.label().contains("applied to 5 of 6"),
        "{}",
        summary.label()
    );
    assert!(summary.label().contains("1 replacement planned"));
    assert!(sync.is_sensitive());

    // Default action restores the suggestions.
    run("sync.default", None);
    assert_eq!(actions(), defaults);
    assert!(summary.label().contains("applied to 6 of 6"));

    // Deletions: left-side delete is invalid for the right-only row.
    run("sync.delete-left", None);
    assert_eq!(
        actions(),
        [
            "Delete left",
            "← Copy",
            "Delete left",
            "Delete left",
            "Delete left",
            "Delete left"
        ]
    );
    assert!(summary.label().contains("applied to 5 of 6"));
    assert!(summary.label().contains("5 deletions planned"));
    run("sync.select-action", Some("delete"));
    assert_eq!(selected_rows().len(), 5);
    run("sync.skip", None);
    assert!(
        actions()
            .iter()
            .all(|text| text == "Skip" || text == "← Copy")
    );
    run("sync.select-all", None);
    run("sync.default", None);
    assert_eq!(actions(), defaults);

    // Select by status, invert and none.
    run("sync.select-status", Some("same"));
    assert_eq!(selected_rows(), [4]);
    run("sync.invert", None);
    assert_eq!(selected_rows(), [0, 1, 2, 3, 5]);
    assert!(summary.label().contains("5 selected"));
    run("sync.select-none", None);
    assert_eq!(selected_rows().len(), 0);
    assert!(!summary.label().contains("selected"), "{}", summary.label());
    run("sync.select-action", Some("copy-right"));
    assert_eq!(selected_rows(), [0, 2]);
    run("sync.select-status", Some("mismatch"));
    assert_eq!(selected_rows(), [5]);

    // The filter: selection survives for visible rows; commands act on
    // visible rows only.
    run("sync.select-all", None);
    filter.set_selected(2); // only left
    assert_eq!(selected_rows(), [0]);
    assert!(summary.label().contains("1 selected"));
    run("sync.invert", None);
    assert_eq!(selected_rows().len(), 0);
    run("sync.select-all", None);
    assert_eq!(selected_rows(), [0]);
    run("sync.invert", None);
    run("sync.select-status", Some("same"));
    assert_eq!(selected_rows().len(), 0, "hidden rows are never selected");
    filter.set_selected(0);
    run("sync.select-action", Some("copy-left"));
    assert_eq!(selected_rows(), [1, 3]);
    filter.set_selected(4); // changed
    assert_eq!(selected_rows(), [3]);
    filter.set_selected(0);
    assert_eq!(selected_rows(), [3]);

    // Screenshots: a multi-row selection and the context menu.
    run("sync.select-action", Some("copy-right"));
    display_screenshot("sync-selection.png");
    let popover = descendants(window.upcast_ref())
        .into_iter()
        .find_map(|widget| {
            widget
                .downcast::<gtk::PopoverMenu>()
                .ok()
                .filter(|popover| popover.widget_name() == "sync-context-menu")
        })
        .expect("context menu");
    popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(300, 60, 1, 1)));
    popover.popup();
    pump(Duration::from_millis(300));
    assert!(popover.is_visible());
    display_screenshot("sync-context-menu.png");
    popover.popdown();

    // The planned actions still drive Synchronize (selection is irrelevant).
    run("sync.select-none", None);
    sync.emit_clicked();
    // The policy check runs on a worker before the jobs are submitted.
    wait(|| right.join("a-only-left.txt").exists() || !parent.operations().test_jobs_idle());
    wait(|| parent.operations().test_jobs_idle());
    assert_eq!(std::fs::read(right.join("a-only-left.txt")).unwrap(), b"l");
    assert_eq!(std::fs::read(left.join("b-only-right.txt")).unwrap(), b"r");
    parent.close();
}
/// Answers the open "Save changes?" question the way a click would: the
/// response is delivered and the dialog closes.
fn answer_prompt(response: &str) {
    let dialog = confirmation().expect("a question is open");
    dialog.emit_by_name::<()>("response", &[&response]);
    dialog.force_close();
    pump(Duration::from_millis(300));
}

fn press(keys: &[&str]) {
    let status = crate::tests::test_input::command("send_keys")
        .args(keys)
        .env("LCMD_KEYS_TITLE_PREFIX", "Synchronize")
        .status()
        .expect("python3");
    assert!(status.success(), "key injection failed");
    pump(Duration::from_millis(300));
}

fn named(window: &gtk::Window, name: &str) -> gtk::Widget {
    descendants(window.upcast_ref())
        .into_iter()
        .find(|widget| widget.widget_name() == name)
        .unwrap_or_else(|| panic!("no widget named {name}"))
}

fn pane_lines(window: &gtk::Window, name: &str) -> Vec<String> {
    let view = named(window, name).downcast::<gtk::TextView>().unwrap();
    let buffer = view.buffer();
    let (start, end) = buffer.bounds();
    let mut lines: Vec<String> = buffer
        .text(&start, &end, false)
        .split('\n')
        .map(str::to_owned)
        .collect();
    // Every pane ends in a newline, which leaves one empty line behind.
    lines.pop();
    lines
}

fn status_text(window: &gtk::Window) -> String {
    named(window, "compare-status")
        .downcast::<gtk::Label>()
        .unwrap()
        .label()
        .to_string()
}

fn page(window: &gtk::Window) -> String {
    window
        .child()
        .and_downcast::<gtk::Stack>()
        .unwrap()
        .visible_child_name()
        .unwrap()
        .to_string()
}

/// Real keys drive the compare view: open, navigate, copy, undo, save,
/// prompts, next file, a binary row and the way back to the list.
#[test]
#[cfg(unix)]
#[ignore = "requires a graphical display, XTEST and python3"]
#[allow(clippy::too_many_lines)]
fn compare_view_text_binary_and_navigation_with_real_keys() {
    use std::os::unix::fs::PermissionsExt;
    gtk::init().expect("run with a graphical display");
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.synctest.compare")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let fixture = std::env::current_dir()
        .unwrap()
        .join(format!(".sync-compare-test-{}", std::process::id()));
    std::fs::create_dir(&fixture).unwrap();
    let _cleanup = Cleanup(fixture.clone());
    let left = fixture.join("left");
    let right = fixture.join("right");
    std::fs::create_dir(&left).unwrap();
    std::fs::create_dir(&right).unwrap();
    let both = |name: &str, l: &[u8], r: &[u8]| {
        std::fs::write(left.join(name), l).unwrap();
        std::fs::write(right.join(name), r).unwrap();
    };
    both(
        "a-text.txt",
        b"one\ntwo\nthree\nfour\nfive\n",
        b"one\n2\nthree\nfour\nfive\nsix\n",
    );
    std::fs::set_permissions(
        right.join("a-text.txt"),
        std::fs::Permissions::from_mode(0o640),
    )
    .unwrap();
    both(
        "b-text.txt",
        b"alpha\nlet value = 10;\nomega\n",
        b"alpha\nlet value = 25;\nomega\n",
    );
    both("c-same.txt", b"same\n", b"same\n");
    let blob: Vec<u8> = (0u8..64).collect();
    let mut other = blob.clone();
    other[3] = 0xee;
    other[40] = 0xff;
    other[41] = 0xff;
    both("d-binary.bin", &blob, &other);
    std::fs::write(left.join("e-only-left.txt"), b"lonely\n").unwrap();

    let parent = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&left), Location::local(&right)),
        crate::window::WindowOptions {
            show_parent: false,
            parallelism: 1,
            config: lcmd_core::Config::default(),
            config_store: Rc::new(RefCell::new(None)),
        },
    );
    parent.present();
    let builder = create(&parent, false);
    let window: gtk::Window = widget(&builder, "sync_window");
    widget::<gtk::DropDown>(&builder, "filter").set_selected(0);
    widget::<adw::ComboRow>(&builder, "compare_by").set_selected(3);
    let compare: gtk::Button = widget(&builder, "compare");
    let status: gtk::Label = widget(&builder, "status");
    let rows: gtk::ColumnView = widget(&builder, "rows");
    compare.emit_clicked();
    wait(|| status.label() == "Comparing\u{2026}");
    wait(|| compare.is_sensitive());
    assert_eq!(status.label(), "5 items compared");
    pump(Duration::from_millis(600));
    let focused_index = || {
        let focus = gtk::prelude::GtkWindowExt::focus(&window)?;
        list_rows(&rows)
            .iter()
            .position(|row| *row == focus || focus.is_ancestor(row))
            .and_then(|position| i32::try_from(position).ok())
    };
    let focus_row = |index: i32| {
        rows.grab_focus();
        rows.scroll_to(
            u32::try_from(index).unwrap(),
            None,
            gtk::ListScrollFlags::FOCUS,
            None,
        );
        wait(|| focused_index() == Some(index));
    };
    let row_status = |name: &str| {
        result_rows(&rows)
            .0
            .into_iter()
            .find(|(path, _)| path == name)
            .unwrap()
            .1[2]
            .clone()
    };
    assert_eq!(row_status("a-text.txt"), "Different");

    // A one-sided row does not open; the list says why.
    focus_row(4);
    press(&["Return"]);
    assert_eq!(page(&window), "list");
    assert!(
        status.label().contains("needs a file on both sides"),
        "{}",
        status.label()
    );

    // A: Enter opens the text compare; the panes are aligned.
    focus_row(0);
    press(&["Return"]);
    wait(|| page(&window) == "compare" && status_text(&window).contains("Change 1 of 2"));
    assert_eq!(
        pane_lines(&window, "compare-left"),
        ["one", "two", "three", "four", "five", " "]
    );
    assert_eq!(
        pane_lines(&window, "compare-right"),
        ["one", "2", "three", "four", "five", "six"]
    );
    assert_eq!(
        pane_lines(&window, "compare-left-gutter"),
        ["1", "2", "3", "4", "5", " "]
    );
    save_screenshot(&window, "sync-compare-text.png");
    press(&["F7"]);
    assert!(status_text(&window).contains("Change 2 of 2"));
    press(&["Alt_L+Up"]);
    assert!(status_text(&window).contains("Change 1 of 2"));
    press(&["Alt_L+Down"]);
    assert!(status_text(&window).contains("Change 2 of 2"));
    press(&["Shift_L+F7"]);
    assert!(status_text(&window).contains("Change 1 of 2"));

    // Copy left to right, then Esc: the prompt keeps the edit on Cancel and
    // drops it on Discard.
    press(&["Alt_L+Right"]);
    assert_eq!(pane_lines(&window, "compare-right")[1], "two");
    assert!(status_text(&window).contains("right modified"));
    assert!(status_text(&window).contains("Change 1 of 1"));
    press(&["Escape"]);
    wait(|| confirmation().is_some());
    answer_prompt("cancel");
    assert_eq!(page(&window), "compare");
    assert!(status_text(&window).contains("right modified"));
    press(&["Escape"]);
    wait(|| confirmation().is_some());
    answer_prompt("discard");
    wait(|| page(&window) == "list");
    pump(Duration::from_millis(800));
    assert_eq!(
        std::fs::read(right.join("a-text.txt")).unwrap(),
        b"one\n2\nthree\nfour\nfive\nsix\n"
    );
    assert_eq!(focused_index(), Some(0), "focus returns to the same row");

    // B: reopen, copy, undo, copy both changes and save.
    press(&["Return"]);
    wait(|| page(&window) == "compare" && status_text(&window).contains("Change 1 of 2"));
    press(&["Alt_L+Right"]);
    press(&["Control_L+z"]);
    assert_eq!(pane_lines(&window, "compare-right")[1], "2");
    assert!(status_text(&window).contains("Change 1 of 2"));
    assert!(!status_text(&window).contains("modified"));
    press(&["Alt_L+Right"]);
    press(&["Alt_L+Right"]);
    assert!(status_text(&window).contains("The files are identical"));
    press(&["Control_L+s"]);
    wait(|| status_text(&window).contains("Saved"));
    assert_eq!(
        std::fs::read(right.join("a-text.txt")).unwrap(),
        b"one\ntwo\nthree\nfour\nfive\n"
    );
    assert_eq!(
        std::fs::metadata(right.join("a-text.txt"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o640,
        "permissions survive saving"
    );
    assert_eq!(row_status("a-text.txt"), "Same");

    // Next file with differences (c-same is skipped), edit right to left and
    // leave through the prompt with Save.
    press(&["Control_L+Alt_L+Down"]);
    wait(|| {
        named(&window, "compare-title")
            .downcast::<gtk::Label>()
            .unwrap()
            .label()
            == "b-text.txt"
            && status_text(&window).contains("Change 1 of 1")
    });
    save_screenshot(&window, "sync-compare-intraline.png");
    press(&["Alt_L+Left"]);
    assert_eq!(pane_lines(&window, "compare-left")[1], "let value = 25;");
    press(&["Control_L+Alt_L+Down"]);
    wait(|| confirmation().is_some());
    answer_prompt("save");
    wait(|| {
        named(&window, "compare-title")
            .downcast::<gtk::Label>()
            .unwrap()
            .label()
            == "d-binary.bin"
            && status_text(&window).contains("Binary files")
    });
    assert_eq!(
        std::fs::read(left.join("b-text.txt")).unwrap(),
        b"alpha\nlet value = 25;\nomega\n"
    );
    assert_eq!(row_status("b-text.txt"), "Same");

    // D: the binary row is a read-only hex diff.
    assert!(status_text(&window).contains("difference 1 of 2"));
    for name in [
        "compare-copy-right",
        "compare-copy-left",
        "compare-save",
        "compare-undo",
    ] {
        assert!(!named(&window, name).is_visible(), "{name} must be absent");
    }
    assert!(named(&window, "compare-ascii").is_visible());
    let hex = pane_lines(&window, "compare-left");
    assert_eq!(hex.len(), 2, "only rows with differences: {hex:?}");
    assert!(hex[0].starts_with("00 01 02 03 04"), "{}", hex[0]);
    assert!(pane_lines(&window, "compare-right")[0].starts_with("00 01 02 ee 04"));
    assert_eq!(
        pane_lines(&window, "compare-left-gutter"),
        ["00000000", "00000028"]
    );
    press(&["Alt_L+Right"]);
    assert!(!status_text(&window).contains("modified"));
    press(&["F7"]);
    assert!(status_text(&window).contains("difference 2 of 2"));
    save_screenshot(&window, "sync-compare-binary-hex.png");
    press(&["Control_L+h"]);
    assert_eq!(pane_lines(&window, "compare-left")[0].len(), 8);
    save_screenshot(&window, "sync-compare-binary-ascii.png");
    press(&["Control_L+Alt_L+Down"]);
    assert!(status_text(&window).contains("no further file with differences"));
    press(&["Control_L+Alt_L+Up"]);
    assert!(status_text(&window).contains("no earlier file with differences"));
    assert_eq!(
        std::fs::read(right.join("d-binary.bin")).unwrap(),
        other,
        "binary files are never written"
    );

    // E: Esc returns to the list with the focus on the same row.
    press(&["Escape"]);
    wait(|| page(&window) == "list");
    assert_eq!(focused_index(), Some(3));

    // The context menu action and a double click (row-activated) open it too.
    rows.model()
        .and_downcast::<gtk::MultiSelection>()
        .unwrap()
        .select_item(3, true);
    assert!(gtk::prelude::WidgetExt::activate_action(&window, "sync.compare", None).is_ok());
    wait(|| page(&window) == "compare" && status_text(&window).contains("Binary files"));
    press(&["Escape"]);
    wait(|| page(&window) == "list");
    rows.emit_by_name::<()>("activate", &[&0_u32]);
    wait(|| page(&window) == "compare" && status_text(&window).contains("The files are identical"));
    press(&["Escape"]);
    wait(|| page(&window) == "list");
    parent.close();
}

/// Real pointer and key events through XTEST. Each step waits for its effect
/// before the next one is sent.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn selection_with_real_pointer_and_keys() {
    let (_app, _cleanup, _left, _right, parent, builder) =
        selection_fixture("io.github.mrgryzon.lcmd.synctest.selection.input");
    let compare: gtk::Button = widget(&builder, "compare");
    let status: gtk::Label = widget(&builder, "status");
    let summary: gtk::Label = widget(&builder, "summary");
    let rows: gtk::ColumnView = widget(&builder, "rows");
    let window: gtk::Window = widget(&builder, "sync_window");
    widget::<gtk::DropDown>(&builder, "filter").set_selected(0);
    compare.emit_clicked();
    wait(|| status.label() == "Comparing…");
    wait(|| compare.is_sensitive());
    pump(Duration::from_millis(500));
    let selected = || selected_items(&rows);
    let menu_open = || {
        descendants(window.upcast_ref())
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::PopoverMenu>().ok())
            .any(|popover| popover.widget_name() == "sync-context-menu" && popover.is_visible())
    };
    // A click in the middle of the name column of a result row.
    let click = |index: i32, button: u32, modifiers: &[&str]| {
        let row = list_rows(&rows)
            .into_iter()
            .nth(usize::try_from(index).unwrap())
            .expect("result row");
        let bounds = row.compute_bounds(&window).expect("row bounds");
        let offset = crate::tests::test_input::surface_offset(&window);
        let status = crate::tests::test_input::command("sync_selection")
            .arg((f64::from(bounds.x() + 80.0) + offset.0).to_string())
            .arg((f64::from(bounds.y() + bounds.height() / 2.0) + offset.1).to_string())
            .arg(button.to_string())
            .args(modifiers)
            .status()
            .expect("python3");
        assert!(status.success(), "click injection failed");
        pump(Duration::from_millis(300));
    };
    click(0, 1, &[]);
    wait(|| selected() == [0]);
    click(2, 1, &["Control_L"]);
    wait(|| selected() == [0, 2]);
    click(4, 1, &["Shift_L"]);
    wait(|| selected().contains(&3) && selected().contains(&4) && !selected().contains(&5));
    click(5, 3, &[]);
    wait(|| selected() == [5] && menu_open());
    display_screenshot("sync-real-context-menu.png");
    press(&["Escape"]);
    wait(|| !menu_open() && window.is_visible());
    press(&["Control_L+a"]);
    wait(|| selected().len() == 6);
    assert!(summary.label().contains("6 selected"));
    press(&["Control_L+Shift_L+a"]);
    wait(|| selected().is_empty());
    press(&["Control_L+i"]);
    wait(|| selected().len() == 6);
    press(&["KP_Multiply"]);
    wait(|| selected().is_empty());
    press(&["KP_Add"]);
    wait(|| selected().len() == 6);
    press(&["KP_Subtract"]);
    wait(|| selected().is_empty());
    click(1, 1, &[]);
    wait(|| selected() == [1]);
    press(&["Shift_L+Down"]);
    wait(|| selected() == [1, 2]);
    press(&["Shift_L+Down"]);
    wait(|| selected() == [1, 2, 3]);
    click(3, 1, &[]);
    wait(|| selected() == [3]);
    click(4, 1, &["Control_L"]);
    wait(|| selected() == [3, 4]);
    let rows_text = || {
        result_rows(&rows)
            .0
            .into_iter()
            .map(|(_, labels)| labels[3].clone())
            .collect::<Vec<_>>()
    };
    press(&["Control_L+Right"]);
    wait(|| rows_text()[3] == "Copy →" && rows_text()[4] == "Copy →");
    press(&["Alt_L+Left"]);
    wait(|| rows_text()[3] == "Delete left");
    press(&["Control_L+d"]);
    wait(|| rows_text()[3] == "← Copy" && rows_text()[4] == "Skip");
    // Menu key opens the menu at the selection; Escape closes it.
    press(&["Menu"]);
    wait(&menu_open);
    press(&["Escape"]);
    wait(|| !menu_open());
    parent.close();
}

/// Whether the keyboard focus of `window` is in the widget `target`.
fn focus_in(window: &impl IsA<gtk::Window>, target: &impl IsA<gtk::Widget>) -> bool {
    gtk::prelude::GtkWindowExt::focus(window)
        .is_some_and(|focus| focus == *target.upcast_ref() || focus.is_ancestor(target))
}

/// Sets up, reviews, changes actions and synchronizes with real keys only, in
/// a window of its own and then inside the main window.
#[test]
#[cfg(unix)]
#[ignore = "requires a graphical display, XTEST and python3"]
#[allow(clippy::too_many_lines)]
fn keyboard_only_flow_in_both_modes() {
    let (_app, _cleanup, left, right, parent, builder) =
        selection_fixture("io.github.mrgryzon.lcmd.synctest.keys");
    let window: gtk::Window = widget(&builder, "sync_window");
    let left_entry: gtk::Entry = widget(&builder, "left");
    let right_entry: gtk::Entry = widget(&builder, "right");
    let name_filter: gtk::SearchEntry = widget(&builder, "name_filter");
    let rows: gtk::ColumnView = widget(&builder, "rows");
    let compare: gtk::Button = widget(&builder, "compare");
    let options: gtk::MenuButton = widget(&builder, "options_button");
    let action = |path: &str| cell_text(&row_of(&rows, path), "cell-action");
    pump(Duration::from_millis(500));

    wait(|| focus_in(&window, &left_entry));
    press(&["Alt_L+r"]);
    wait(|| focus_in(&window, &right_entry));
    press(&["Control_L+u"]);
    wait(|| left_entry.text().ends_with("right") && right_entry.text().ends_with("left"));
    press(&["Control_L+u"]);
    wait(|| left_entry.text().ends_with("left"));
    press(&["Alt_L+o"]);
    wait(|| options.popover().unwrap().is_visible());
    // Space toggles a switch row of the popover, like Enter.
    let recursive: adw::SwitchRow = widget(&builder, "recursive");
    recursive.grab_focus();
    wait(|| focus_in(&window, &recursive));
    press(&["space"]);
    wait(|| !recursive.is_active());
    press(&["space"]);
    wait(|| recursive.is_active());
    press(&["Escape"]);
    wait(|| !options.popover().unwrap().is_visible());
    assert!(window.is_visible(), "Esc closed only the popover");
    press(&["Alt_L+l"]);
    wait(|| focus_in(&window, &left_entry));
    press(&["Return"]);
    wait(|| compare.is_sensitive() && list_rows(&rows).len() == 5);
    press(&["Down"]);
    wait(|| focus_in(&window, &rows));

    // Tab reaches the action of the focused row (Enter or Space presses it)
    // and then leaves the list: no stop per row.
    let action_focused = || {
        gtk::prelude::GtkWindowExt::focus(&window)
            .is_some_and(|focus| focus.widget_name() == "cell-action")
    };
    press(&["Tab"]);
    wait(action_focused);
    press(&["space"]);
    wait(|| action("a-only-left.txt") == "Skip");
    press(&["space"]);
    wait(|| action("a-only-left.txt") == "Copy →");
    press(&["Tab"]);
    wait(|| !focus_in(&window, &rows));
    press(&["Shift_L+Tab"]);
    wait(|| focus_in(&window, &rows));
    if action_focused() {
        press(&["Shift_L+Tab"]);
        wait(|| !action_focused());
    }

    // Cycling never reaches a deletion.
    press(&["Control_L+t"]);
    wait(|| action("a-only-left.txt") == "Skip");
    press(&["Control_L+t"]);
    wait(|| action("a-only-left.txt") == "Copy →");
    press(&["Down"]);
    wait(|| selected_items(&rows) == [1]);
    press(&["Alt_L+Right"]);
    wait(|| action("b-only-right.txt") == "Delete right");

    press(&["Alt_L+f"]);
    wait(|| focus_in(&window, &name_filter));
    press(&["n", "e", "w", "e", "r"]);
    wait(|| list_rows(&rows).len() == 2);
    press(&["Escape"]);
    wait(|| name_filter.text().is_empty() && list_rows(&rows).len() == 5);
    assert!(window.is_visible(), "Esc cleared the filter only");

    press(&["Alt_L+y"]);
    wait(|| confirmation().is_some());
    assert!(right.join("b-only-right.txt").exists());
    answer_prompt("delete");
    wait(|| parent.operations().test_jobs_idle() && !right.join("b-only-right.txt").exists());
    wait(|| right.join("a-only-left.txt").exists() && parent.operations().test_jobs_idle());
    wait(|| !window.is_visible());

    // Inside the main window the same keys belong to the page, not to the
    // panels behind it.
    let press_main = |keys: &[&str]| {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        pump(Duration::from_millis(300));
    };
    // One difference is left: a file only on the left.
    std::fs::remove_file(left.join("f-mismatch")).unwrap();
    std::fs::remove_dir(right.join("f-mismatch")).unwrap();
    std::fs::write(left.join("g-new.txt"), b"g").unwrap();
    let tabs = || {
        let state = parent.state_snapshot();
        (
            state.active_panel().tabs.len(),
            parent.location(Side::Left),
            parent.location(Side::Right),
        )
    };
    let before = tabs();
    let inline = create(&parent, true);
    let left_entry: gtk::Entry = widget(&inline, "left");
    let right_entry: gtk::Entry = widget(&inline, "right");
    let rows: gtk::ColumnView = widget(&inline, "rows");
    let compare: gtk::Button = widget(&inline, "compare");
    let action = |path: &str| cell_text(&row_of(&rows, path), "cell-action");
    pump(Duration::from_millis(500));
    wait(|| focus_in(&parent, &left_entry));
    press_main(&["Return"]);
    wait(|| compare.is_sensitive() && !list_rows(&rows).is_empty());
    press_main(&["Down"]);
    wait(|| focus_in(&parent, &rows));
    let first = row_path(&list_rows(&rows)[0]);
    let planned = action(&first);
    press_main(&["Control_L+t"]);
    wait(|| action(&first) != planned);
    press_main(&["Control_L+u"]);
    wait(|| left_entry.text().ends_with("right") && right_entry.text().ends_with("left"));
    assert_eq!(tabs(), before, "the panels behind did not change");
    press_main(&["Escape"]);
    wait(|| !crate::window::inline_host::any_active(&parent));
    parent.close();
}

/// Hiding columns tears their cells down (narrow windows do this on every
/// resize): no cell may be kept after its teardown.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn hidden_columns_do_not_leave_cells_behind() {
    gtk::init().expect("run with a graphical display");
    let view = gtk::ColumnView::new(None::<gtk::MultiSelection>);
    let scrolled = gtk::ScrolledWindow::new();
    scrolled.set_child(Some(&view));
    let window = gtk::Window::new();
    window.set_default_size(1100, 600);
    window.set_child(Some(&scrolled));
    let state = Rc::new(RefCell::new(State::default()));
    let results = results::Results::new(&view, &state);
    window.present();
    let items = (0..40)
        .map(|index| lcmd_core::DiffItem {
            rel_path: format!("file-{index:02}").into(),
            right_path: None,
            clash: None,
            left: None,
            right: None,
            status: lcmd_core::DiffStatus::Different,
            action: lcmd_core::SyncAction::Skip,
            left_via_link: false,
            right_via_link: false,
        })
        .collect();
    results.append(&state, items);
    pump(Duration::from_millis(500));
    let all = results.cell_count();
    assert!(all > 0);
    for _ in 0..4 {
        results.set_columns_shown(false, false);
        pump(Duration::from_millis(300));
        assert!(
            results.cell_count() < all,
            "hidden columns keep their cells: {} of {all}",
            results.cell_count()
        );
        results.set_columns_shown(true, true);
        pump(Duration::from_millis(300));
        assert_eq!(results.cell_count(), all);
    }
    window.close();
}

/// An open Synchronize window follows the sort settings.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn rows_sort_again_when_the_order_of_names_changes() {
    gtk::init().expect("run with a graphical display");
    let order = |ignore_case| {
        crate::appearance::name_order::apply(&lcmd_core::PanelsConfig {
            sort_ignore_case: ignore_case,
            sort_by_language: false,
            ..lcmd_core::PanelsConfig::default()
        });
    };
    order(true);
    let view = gtk::ColumnView::new(None::<gtk::MultiSelection>);
    let state = Rc::new(RefCell::new(State::default()));
    let results = results::Results::new(&view, &state);
    let items = ["B", "a"]
        .map(|name| lcmd_core::DiffItem {
            rel_path: name.into(),
            right_path: None,
            clash: None,
            left: None,
            right: None,
            status: lcmd_core::DiffStatus::Different,
            action: lcmd_core::SyncAction::Skip,
            left_via_link: false,
            right_via_link: false,
        })
        .to_vec();
    results.append(&state, items);
    let column = view
        .columns()
        .item(0)
        .and_downcast::<gtk::ColumnViewColumn>();
    view.sort_by_column(column.as_ref(), gtk::SortType::Ascending);
    let shown = || {
        pump(Duration::from_millis(200));
        (0..results.shown_count())
            .filter_map(|position| results.index_at(position))
            .map(|index| state.borrow().items[index].rel_path.display().to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(shown(), ["a", "B"]);
    order(false);
    assert_eq!(shown(), ["B", "a"]);
    order(true);
    assert_eq!(shown(), ["a", "B"]);
}

/// Saving in the compare view compares the row again: the counts of "Show" and
/// the page for an empty list follow. The line numbers follow the style.
#[test]
#[cfg(unix)]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn saving_updates_the_counts_and_the_theme_recolours_line_numbers() {
    gtk::init().expect("run with a graphical display");
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.synctest.saved")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let fixture = std::env::current_dir()
        .unwrap()
        .join(format!(".sync-saved-test-{}", std::process::id()));
    std::fs::create_dir(&fixture).unwrap();
    let _cleanup = Cleanup(fixture.clone());
    let left = fixture.join("left");
    let right = fixture.join("right");
    std::fs::create_dir(&left).unwrap();
    std::fs::create_dir(&right).unwrap();
    std::fs::write(left.join("a.txt"), b"one\ntwo\n").unwrap();
    std::fs::write(right.join("a.txt"), b"one\n2\n").unwrap();
    let parent = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&left), Location::local(&right)),
        crate::window::WindowOptions {
            show_parent: false,
            parallelism: 1,
            config: lcmd_core::Config::default(),
            config_store: Rc::new(RefCell::new(None)),
        },
    );
    parent.present();
    let builder = create(&parent, false);
    let window: gtk::Window = widget(&builder, "sync_window");
    widget::<adw::ComboRow>(&builder, "compare_by").set_selected(3);
    let compare: gtk::Button = widget(&builder, "compare");
    let rows: gtk::ColumnView = widget(&builder, "rows");
    let filter: gtk::DropDown = widget(&builder, "filter");
    let shown_filter = || {
        filter
            .selected_item()
            .and_downcast::<gtk::StringObject>()
            .map(|entry| entry.string().to_string())
            .unwrap_or_default()
    };
    compare.emit_clicked();
    wait(|| compare.is_sensitive() && list_rows(&rows).len() == 1);
    assert_eq!(shown_filter(), "Only different (1)");

    rows.emit_by_name::<()>("activate", &[&0_u32]);
    wait(|| page(&window) == "compare" && status_text(&window).contains("Change 1 of 1"));
    // The line numbers have the colour of the current style, after every switch.
    let gutter: gtk::TextView = named(&window, "compare-left-gutter").downcast().unwrap();
    let styles = adw::StyleManager::default();
    for scheme in [
        adw::ColorScheme::ForceDark,
        adw::ColorScheme::ForceLight,
        adw::ColorScheme::ForceDark,
    ] {
        styles.set_color_scheme(scheme);
        pump(Duration::from_millis(500));
        let tag = gutter.buffer().tag_table().lookup("dim").unwrap();
        let expected = compare_view::named_color(&window, "window_fg_color", 0.75);
        assert_eq!(tag.foreground_rgba(), Some(expected), "{scheme:?}");
        // Light text on dark, dark text on light.
        let light_text = expected.red() > 0.5;
        assert_eq!(
            light_text,
            scheme == adw::ColorScheme::ForceDark,
            "{scheme:?}: {expected:?}"
        );
        display_screenshot(&format!("compare-gutter-{scheme:?}.png"));
    }
    styles.set_color_scheme(adw::ColorScheme::Default);

    named(&window, "compare-copy-right")
        .downcast::<gtk::Button>()
        .unwrap()
        .emit_clicked();
    named(&window, "compare-save")
        .downcast::<gtk::Button>()
        .unwrap()
        .emit_clicked();
    wait(|| status_text(&window).contains("The row is now: Same"));
    assert_eq!(shown_filter(), "Only different (0)");
    let empty: adw::StatusPage = widget(&builder, "empty");
    assert_eq!(empty.title(), "The folders are the same");
    assert_eq!(
        widget::<gtk::Stack>(&builder, "results_stack").visible_child_name(),
        Some("empty".into())
    );
    named(&window, "compare-back")
        .downcast::<gtk::Button>()
        .unwrap()
        .emit_clicked();
    wait(|| page(&window) == "list");
    wait(|| gtk::prelude::GtkWindowExt::focus(&window).is_some());
    parent.close();
}

/// A window over `left` and `right` of a fresh fixture folder, and its
/// Synchronize folders.
fn sync_window(id: &str) -> (Cleanup, LcmdWindow, gtk::Builder) {
    gtk::init().expect("run with a graphical display");
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id(id)
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let fixture = std::env::temp_dir().join(format!("{id}-{}", std::process::id()));
    std::fs::create_dir(&fixture).unwrap();
    let cleanup = Cleanup(fixture.clone());
    let (left, right) = (fixture.join("left"), fixture.join("right"));
    std::fs::create_dir(&left).unwrap();
    std::fs::create_dir(&right).unwrap();
    let parent = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&left), Location::local(&right)),
        crate::window::WindowOptions {
            show_parent: false,
            parallelism: 1,
            config: lcmd_core::Config::default(),
            config_store: Rc::new(RefCell::new(None)),
        },
    );
    parent.present();
    let builder = create(&parent, false);
    (cleanup, parent, builder)
}

#[cfg(unix)]
fn set_mode(path: &std::path::Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(unix)]
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn synchronize_goes_on_past_an_unreadable_file_and_holds_back_deletions() {
    let (fixture, parent, builder) = sync_window("io.github.mrgryzon.lcmd.synctest.skip");
    let (left, right) = (fixture.0.join("left"), fixture.0.join("right"));
    for index in 0..6 {
        std::fs::write(left.join(format!("f{index}")), b"data").unwrap();
    }
    std::fs::write(right.join("old"), b"old").unwrap();
    set_mode(&left.join("f1"), 0);
    let compare: gtk::Button = widget(&builder, "compare");
    let sync: gtk::Button = widget(&builder, "synchronize");
    let rows: gtk::ColumnView = widget(&builder, "rows");
    let window: gtk::Window = widget(&builder, "sync_window");
    compare.emit_clicked();
    wait(|| sync.is_sensitive());
    run_on(&window, &rows, "old", "sync.delete-right");
    sync.emit_clicked();
    wait(|| confirmation().is_some());
    confirmation()
        .unwrap()
        .emit_by_name::<()>("response", &[&"delete"]);
    wait(|| parent.operations().test_question().is_some());
    parent.operations().test_question().unwrap().respond("skip");
    wait(|| parent.operations().test_jobs_idle());
    for index in [0, 2, 3, 4, 5] {
        assert!(right.join(format!("f{index}")).exists(), "f{index}");
    }
    assert!(!right.join("f1").exists());
    assert!(
        right.join("old").exists(),
        "nothing deleted after f1 failed"
    );
    parent.close();
}

#[cfg(unix)]
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn an_unreadable_folder_is_shown_and_left_alone() {
    let (fixture, parent, builder) = sync_window("io.github.mrgryzon.lcmd.synctest.locked");
    let (left, right) = (fixture.0.join("left"), fixture.0.join("right"));
    for root in [&left, &right] {
        std::fs::create_dir(root.join("locked")).unwrap();
    }
    std::fs::write(right.join("locked/kept"), b"kept").unwrap();
    std::fs::write(left.join("new"), b"new").unwrap();
    set_mode(&left.join("locked"), 0);
    let compare: gtk::Button = widget(&builder, "compare");
    let sync: gtk::Button = widget(&builder, "synchronize");
    let rows: gtk::ColumnView = widget(&builder, "rows");
    compare.emit_clicked();
    wait(|| sync.is_sensitive());
    assert_eq!(list_rows(&rows).len(), 2, "nothing below `locked`");
    assert_eq!(
        cell_text(&row_of(&rows, "locked"), "cell-status"),
        "Not readable"
    );
    sync.emit_clicked();
    // The policy is checked on a worker before the job is submitted.
    wait(|| right.join("new").exists() && parent.operations().test_jobs_idle());
    set_mode(&left.join("locked"), 0o755);
    assert!(right.join("new").exists());
    assert!(right.join("locked/kept").exists());
    parent.close();
}

/// A FAT image ignores the case of names: two spellings are one row, shown
/// with both, and a name the pair already has is left out with its reason.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn names_of_other_case_are_one_row_and_clashes_are_left_out() {
    use crate::archives::gui_tests::vdisk_tests::fat_builder;
    gtk::init().expect("run with a graphical display");
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.synctest.case")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let fixture = std::env::temp_dir().join(format!("lcmd-sync-ui-case-{}", std::process::id()));
    std::fs::create_dir(&fixture).unwrap();
    let _cleanup = Cleanup(fixture.clone());
    let left = fixture.join("left");
    std::fs::create_dir_all(left.join("Dir")).unwrap();
    std::fs::write(left.join("File.txt"), b"left file").unwrap();
    std::fs::write(left.join("Dir/a.txt"), b"left a").unwrap();
    std::fs::write(left.join("b.txt"), b"left b").unwrap();
    // Two names that differ only in case cannot be in one folder on Windows: the
    // clash is made on the other platforms.
    let clash = cfg!(unix);
    if clash {
        std::fs::write(left.join("B.txt"), b"another b").unwrap();
    }
    let card = fixture.join("card.img");
    let image = fat_builder::FatBuilder::floppy()
        .file("file.txt", b"card file")
        .dir("dir")
        .file("dir/a.txt", b"card a")
        .file("b.txt", b"card b")
        .build();
    std::fs::write(&card, image.bytes).unwrap();
    let right = |inner: &str| Location::Archive {
        container: Box::new(Location::local(&card)),
        inner: lcmd_core::location::ArchivePath(inner.into()),
    };
    let parent = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&left), right("")),
        crate::window::WindowOptions {
            show_parent: false,
            parallelism: 1,
            config: lcmd_core::Config::default(),
            config_store: Rc::new(RefCell::new(None)),
        },
    );
    parent.present();
    let builder = create(&parent, false);
    let compare: gtk::Button = widget(&builder, "compare");
    let sync: gtk::Button = widget(&builder, "synchronize");
    let summary: gtk::Label = widget(&builder, "summary");
    let filter: gtk::DropDown = widget(&builder, "filter");
    let rows: gtk::ColumnView = widget(&builder, "rows");
    let window: gtk::Window = widget(&builder, "sync_window");
    compare.emit_clicked();
    wait(|| compare.is_sensitive() && sync.is_sensitive());
    filter.set_selected(0);
    wait(|| list_rows(&rows).len() == 4 + usize::from(clash));
    // The separator of the platform is in the paths.
    let paths: Vec<_> = list_rows(&rows)
        .iter()
        .map(|row| row_path(row).replace('\\', "/"))
        .collect();
    let mut expected = vec![
        "B.txt",
        "b.txt",
        "Dir \u{2194} dir",
        "Dir/a.txt \u{2194} dir/a.txt",
        "File.txt \u{2194} file.txt",
    ];
    if !clash {
        expected.remove(0);
    }
    assert_eq!(paths, expected);
    if clash {
        assert_eq!(
            cell_text(&row_of(&rows, "B.txt"), "cell-status"),
            "Name clash"
        );
        assert_eq!(cell_text(&row_of(&rows, "B.txt"), "cell-action"), "Skip");
        let why = action_button(&rows, "B.txt").tooltip_text().unwrap();
        assert!(
            why.starts_with("B.txt is not copied: it differs only in case from b.txt on the right"),
            "{why}"
        );
        assert!(
            summary.label().contains("1 name clash left out"),
            "{}",
            summary.label()
        );
    }
    assert_eq!(
        action_button(&rows, "File.txt \u{2194} file.txt")
            .tooltip_text()
            .unwrap(),
        "Copy left to right and rename the right one to File.txt"
    );
    // The folder is the same: chosen, it is only renamed.
    run_on(&window, &rows, "Dir \u{2194} dir", "sync.copy-right");
    wait(|| summary.label().contains("1 rename planned"));
    assert_eq!(
        cell_text(&row_of(&rows, "Dir \u{2194} dir"), "cell-action"),
        "Rename \u{2192}"
    );
    if let Some(folder) = std::env::var_os("LCMD_SHOT_DIR") {
        let folder = std::path::Path::new(&folder);
        shots(&window, folder, "sync-case-wide");
        window.set_default_size(360, 640);
        pump(Duration::from_millis(600));
        shots(&window, folder, "sync-case-narrow");
        window.set_default_size(1000, 640);
        pump(Duration::from_millis(600));
    }
    let read = |inner: &str| {
        let mut text = String::new();
        std::io::Read::read_to_string(
            &mut parent
                .registry()
                .resolve(&right(inner))
                .open_read(&right(inner))
                .unwrap(),
            &mut text,
        )
        .unwrap();
        text
    };
    // Nothing is deleted or replaced: no question.
    sync.emit_clicked();
    wait(|| parent.operations().test_jobs_idle() && read("file.txt") == "left file");
    assert!(confirmation().is_none());
    assert_eq!(read("dir/a.txt"), "left a");
    assert_eq!(read("b.txt"), "left b");
    // Comparing again shows no difference of spelling in what was copied. The
    // window closed when the job started: a new one.
    let builder = create(&parent, false);
    let compare: gtk::Button = widget(&builder, "compare");
    let summary: gtk::Label = widget(&builder, "summary");
    let rows: gtk::ColumnView = widget(&builder, "rows");
    widget::<gtk::DropDown>(&builder, "filter").set_selected(0);
    compare.emit_clicked();
    wait(|| {
        compare.is_sensitive() && (!clash || summary.label().contains("1 name clash left out"))
    });
    wait(|| {
        let paths: Vec<_> = list_rows(&rows)
            .iter()
            .map(|row| row_path(row).replace('\\', "/"))
            .collect();
        let mut expected = vec!["B.txt", "b.txt", "Dir", "Dir/a.txt", "File.txt"];
        if !clash {
            expected.remove(0);
        }
        paths == expected
    });
    parent.close();
}

/// Light and dark pictures of the window, into `folder`.
fn shots(window: &gtk::Window, folder: &std::path::Path, name: &str) {
    // The application's style sheet, which the tests do not load.
    let provider = gtk::CssProvider::new();
    provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
    gtk::style_context_add_provider_for_display(
        &gtk::prelude::WidgetExt::display(window),
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
    let both = |name: &str| {
        for (scheme_name, scheme) in [
            ("light", adw::ColorScheme::ForceLight),
            ("dark", adw::ColorScheme::ForceDark),
        ] {
            adw::StyleManager::default().set_color_scheme(scheme);
            pump(Duration::from_millis(600));
            crate::devtools::window_texture(window)
                .expect("window texture")
                .save_to_png(folder.join(format!("{name}-{scheme_name}.png")))
                .expect("PNG");
        }
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::Default);
    };
    both(name);
}

/// The labels of the toasts `window` shows.
fn toast_texts(window: &LcmdWindow) -> Vec<String> {
    descendants(window.upcast_ref())
        .into_iter()
        .filter(|widget| widget.css_name() == "toast")
        .flat_map(|toast| descendants(&toast))
        .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
        .map(|label| label.label().to_string())
        .collect()
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn synchronize_leaves_what_changed_after_the_comparison() {
    let (fixture, parent, builder) = sync_window("io.github.mrgryzon.lcmd.synctest.changed");
    let (left, right) = (fixture.0.join("left"), fixture.0.join("right"));
    std::fs::write(left.join("a.txt"), b"mine").unwrap();
    std::fs::write(left.join("b.txt"), b"mine").unwrap();
    let compare: gtk::Button = widget(&builder, "compare");
    let sync: gtk::Button = widget(&builder, "synchronize");
    compare.emit_clicked();
    wait(|| sync.is_sensitive());
    std::fs::write(right.join("a.txt"), b"theirs").unwrap();
    std::fs::write(right.join("b.txt"), b"theirs").unwrap();
    sync.emit_clicked();
    // The first item left alone is named, the rest counted.
    wait(|| {
        toast_texts(&parent).iter().any(|text| {
            text.starts_with("Synchronize folders incomplete")
                && text.contains(
                    "the target changed since the comparison; compare again (a.txt); 1 more error",
                )
        })
    });
    assert_eq!(std::fs::read(right.join("a.txt")).unwrap(), b"theirs");
    assert_eq!(std::fs::read(right.join("b.txt")).unwrap(), b"theirs");
    parent.close();
}

/// Two files of one date and other sizes are different by default, wait for a
/// choice, and take one direction for all marked rows at once.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn files_of_one_date_and_other_sizes_are_different() {
    let (fixture, parent, builder) = sync_window("io.github.mrgryzon.lcmd.synctest.sizes");
    let (left, right) = (fixture.0.join("left"), fixture.0.join("right"));
    for (name, mine, theirs, my_time) in [
        ("a.txt", "short", "much longer", 1_000),
        ("b.txt", "much longer", "short", 1_000),
        ("newer.txt", "short", "much longer", 2_000),
        ("same.txt", "one", "one", 1_000),
    ] {
        for (path, contents, seconds) in [
            (left.join(name), mine, my_time),
            (right.join(name), theirs, 1_000),
        ] {
            std::fs::write(&path, contents).unwrap();
            let time = std::time::UNIX_EPOCH + Duration::from_secs(seconds);
            std::fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_times(std::fs::FileTimes::new().set_modified(time))
                .unwrap();
        }
    }
    let compare: gtk::Button = widget(&builder, "compare");
    let sync: gtk::Button = widget(&builder, "synchronize");
    let rows: gtk::ColumnView = widget(&builder, "rows");
    let summary: gtk::Label = widget(&builder, "summary");
    let window: gtk::Window = widget(&builder, "sync_window");
    let by: adw::ComboRow = widget(&builder, "compare_by");
    let label = by
        .selected_item()
        .and_downcast::<gtk::StringObject>()
        .unwrap();
    assert_eq!(label.string(), "Date and size");
    widget::<gtk::DropDown>(&builder, "filter").set_selected(0); // all
    compare.emit_clicked();
    wait(|| sync.is_sensitive());
    let cells = |path: &str| {
        let row = row_of(&rows, path);
        (
            cell_text(&row, "cell-status"),
            cell_text(&row, "cell-action"),
        )
    };
    let pair = |status: &str, action: &str| (status.to_owned(), action.to_owned());
    assert_eq!(cells("a.txt"), pair("Different", "Skip"));
    assert_eq!(cells("b.txt"), pair("Different", "Skip"));
    assert_eq!(cells("newer.txt").1, "Copy \u{2192}");
    assert_eq!(cells("same.txt"), pair("Same", "Skip"));

    if let Some(folder) = std::env::var_os("LCMD_SHOT_DIR") {
        let folder = std::path::Path::new(&folder);
        let options: gtk::MenuButton = widget(&builder, "options_button");
        for (name, width) in [("wide", 1000), ("narrow", 360)] {
            window.set_default_size(width, 640);
            pump(Duration::from_millis(600));
            shots(&window, folder, &format!("sync-sizes-{name}"));
            options.popup();
            pump(Duration::from_millis(600));
            for (scheme_name, scheme) in [
                ("light", adw::ColorScheme::ForceLight),
                ("dark", adw::ColorScheme::ForceDark),
            ] {
                adw::StyleManager::default().set_color_scheme(scheme);
                pump(Duration::from_millis(600));
                display_screenshot(&format!("sync-sizes-options-{name}-{scheme_name}.png"));
            }
            options.popdown();
        }
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::Default);
    }

    let run = |name: &str, target: Option<&glib::Variant>| {
        gtk::prelude::WidgetExt::activate_action(&window, name, target).unwrap();
    };
    run("sync.select-status", Some(&"different".to_variant()));
    assert_eq!(selected_items(&rows).len(), 2, "{}", summary.label());
    run("sync.copy-left", None);
    wait(|| cells("a.txt").1 == "\u{2190} Copy" && cells("b.txt").1 == "\u{2190} Copy");
    sync.emit_clicked();
    wait(|| std::fs::read(left.join("b.txt")).is_ok_and(|text| text == b"short"));
    wait(|| parent.operations().test_jobs_idle());
    assert_eq!(std::fs::read(left.join("a.txt")).unwrap(), b"much longer");
    assert_eq!(std::fs::read(right.join("newer.txt")).unwrap(), b"short");
    parent.close();
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_typed_server_address_is_connected_before_it_is_compared() {
    gtk::init().expect("run with a graphical display");
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.syncconnect")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let fixture = std::env::temp_dir().join(format!("lcmd-sync-connect-{}", std::process::id()));
    std::fs::create_dir_all(&fixture).unwrap();
    let _cleanup = Cleanup(fixture.clone());
    let parent = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&fixture), Location::local(&fixture)),
        crate::window::WindowOptions {
            show_parent: false,
            parallelism: 1,
            config: lcmd_core::Config::default(),
            config_store: Rc::new(RefCell::new(None)),
        },
    );
    parent.present();
    crate::network::credentials::disable_keyring();
    crate::network::hold_mounts_for_test();
    let builder = create(&parent, false);
    let compare: gtk::Button = widget(&builder, "compare");
    let status: gtk::Label = widget(&builder, "status");
    // An address of a network mount, not of SFTP: on Windows the built-in client
    // connects that one, and no mount is held back.
    widget::<gtk::Entry>(&builder, "right").set_text("smb://nowhere.invalid/dir");
    let finish = |result: fn() -> Result<(), glib::Error>| {
        wait(|| crate::network::finish_held_mount_for_test(result()));
    };

    compare.emit_clicked();
    wait(|| status.label() == "Connecting…");
    assert!(!compare.is_sensitive());
    finish(|| {
        Err(glib::Error::new(
            gio::IOErrorEnum::HostUnreachable,
            "no route to the server",
        ))
    });
    wait(|| status.label().contains("no route to the server"));
    assert!(compare.is_sensitive());

    // Connected: the comparison starts, without asking to connect again.
    compare.emit_clicked();
    finish(|| Ok(()));
    wait(|| status.label() != "Connecting…" && compare.is_sensitive());
    pump(Duration::from_millis(500));
    assert!(!crate::network::finish_held_mount_for_test(Ok(())));
}

/// A folder has no size of its own to show: that of its directory entry
/// ("4.00 KiB") says nothing about what is in it.
#[test]
fn a_folder_row_shows_no_size_of_its_directory_entry() {
    let mut entry = lcmd_core::Entry {
        name: "sub".into(),
        location: lcmd_core::Location::local("/tmp"),
        kind: lcmd_core::EntryKind::Dir,
        size: Some(4096),
        modified: None,
        created: None,
        attrs: lcmd_core::Attrs::default(),
        content_type: None,
        extra: lcmd_core::Properties::default(),
    };
    assert_eq!(side_text(Some(&entry), false), "dir");
    entry.kind = lcmd_core::EntryKind::File;
    assert_eq!(
        side_text(Some(&entry), false),
        crate::appearance::size_format::format(4096)
    );
}

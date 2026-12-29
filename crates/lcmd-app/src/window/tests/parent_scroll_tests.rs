use super::*;
use crate::tests::patience::PATIENCE;
use std::time::Instant;

fn pump_until(what: &str, predicate: &dyn Fn() -> bool) {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + PATIENCE;
    while !predicate() && Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(predicate(), "timed out waiting for {what}");
}

/// Vertical bounds of the realized row showing `name`, relative to the
/// panel's visible scrolled viewport, if any.
fn row_visible(panel: &PanelView, name: &str) -> bool {
    let list: gtk::Widget = if panel.is_brief() {
        panel.grid().upcast()
    } else {
        panel.view().upcast()
    };
    let Some(scroll) = list.ancestor(gtk::ScrolledWindow::static_type()) else {
        return false;
    };
    let height = f64::from(scroll.height());
    let mut widgets = vec![list];
    while let Some(widget) = widgets.pop() {
        if widget
            .downcast_ref::<gtk::Label>()
            .is_some_and(|label| label.text() == name && label.is_mapped())
            && let Some(bounds) = widget.compute_bounds(&scroll)
        {
            let top = f64::from(bounds.y());
            let bottom = top + f64::from(bounds.height());
            return top >= 0.0 && bottom <= height + 0.5;
        }
        let mut child = widget.first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            widgets.push(widget);
        }
    }
    false
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn returning_to_parent_scrolls_to_the_directory_left() {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let directory = std::env::temp_dir().join(format!("lcmd-parent-scroll-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir(&directory).unwrap();
    for index in 0..400 {
        std::fs::create_dir(directory.join(format!("d{index:03}"))).unwrap();
    }
    let application = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.parentscrolltest")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(None::<&gio::Cancellable>).unwrap();
    let window = LcmdWindow::new(
        &application,
        AppState::new(Location::local(&directory), Location::local(&directory)),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config: lcmd_core::Config::default(),
            config_store: Rc::new(RefCell::new(None)),
        },
    );
    window.set_default_size(1100, 700);
    window.present();
    pump_until("window", &|| window.is_mapped());
    let loaded = |side: Side, location: &Location| {
        let state = window.state_snapshot();
        let tab = state.panel(side).active_tab();
        tab.location == *location && matches!(tab.load, lcmd_core::LoadState::Loaded { .. })
    };
    let parent = Location::local(&directory);
    let ways = ["parent", "dotdot", "history", "left-key"];
    let mut index = 250;
    for side in [Side::Left, Side::Right] {
        for mode in ["full", "brief", "thumbnails"] {
            for way in ways {
                index += 3;
                let name = format!("d{index:03}");
                let child = Location::local(directory.join(&name));
                window.dispatch(Msg::SwitchActiveTo(side));
                window.dispatch(Msg::SetViewMode(mode.into()));
                pump_until("parent listing", &|| loaded(side, &parent));
                let panel = window.panel(side);
                let list: gtk::Widget = if panel.is_brief() {
                    panel.grid().upcast()
                } else {
                    panel.view().upcast()
                };
                list.grab_focus();
                // Parent row comes first.
                window.move_selection(i64::from(index) + 1, true);
                pump_until("cursor row visible", &|| row_visible(panel, &name));
                window.activate_selected();
                pump_until("child listing", &|| loaded(side, &child));
                pump_until("child starts at top", &|| {
                    panel.selection().selected() == 0 && row_visible(panel, "..")
                });
                match way {
                    "parent" => window.dispatch(Msg::GoParent),
                    "dotdot" => {
                        panel.selection().set_selected(0);
                        window.activate_selected();
                    }
                    "history" => window.dispatch(Msg::HistoryBack),
                    _ => {
                        let list: gtk::Widget = if panel.is_brief() {
                            panel.grid().upcast()
                        } else {
                            panel.view().upcast()
                        };
                        list.grab_focus();
                        window.dispatch(Msg::GoParent);
                        list.grab_focus();
                    }
                }
                pump_until("parent listing", &|| loaded(side, &parent));
                let context = format!("{side:?} {mode} {way}");
                pump_until(&format!("{context}: focused row in view"), &|| {
                    panel
                        .selected_entry()
                        .is_some_and(|entry| entry.name.to_string_lossy() == name)
                        && row_visible(panel, &name)
                });
                assert_eq!(
                    window
                        .state_snapshot()
                        .panel(side)
                        .active_tab()
                        .cursor
                        .as_ref()
                        .map(|key| key.name.to_string_lossy().into_owned()),
                    Some(name.clone()),
                    "{context}: cursor"
                );
            }
        }
    }
    // Entering a directory still starts at its top.
    window.dispatch(Msg::SwitchActiveTo(Side::Left));
    window.dispatch(Msg::SetViewMode("full".into()));
    let panel = window.panel(Side::Left);
    window.move_selection(391, true);
    pump_until("deep row visible", &|| row_visible(panel, "d390"));
    window.dispatch(Msg::Navigate(parent.clone()));
    pump_until("refreshed parent", &|| loaded(Side::Left, &parent));
    pump_until("navigate starts at top", &|| row_visible(panel, ".."));
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}

/// The list is held at the position it was restored to for a few frames; a
/// jump of the cursor made in those frames must still take the list with it.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_jump_right_after_returning_to_the_parent_keeps_the_row_in_view() {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let directory = std::env::temp_dir().join(format!("lcmd-jump-back-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    for index in 0..400 {
        std::fs::create_dir_all(directory.join(format!("d{index:03}"))).unwrap();
    }
    let application = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.jumpbacktest")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(None::<&gio::Cancellable>).unwrap();
    let parent = Location::local(&directory);
    let window = LcmdWindow::new(
        &application,
        AppState::new(parent.clone(), parent.clone()),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config: lcmd_core::Config::default(),
            config_store: Rc::new(RefCell::new(None)),
        },
    );
    window.set_default_size(1100, 700);
    window.present();
    let loaded = |location: &Location| {
        let state = window.state_snapshot();
        let tab = state.panel(Side::Left).active_tab();
        tab.location == *location && matches!(tab.load, lcmd_core::LoadState::Loaded { .. })
    };
    window.dispatch(Msg::SwitchActiveTo(Side::Left));
    pump_until("parent listing", &|| loaded(&parent));
    let panel = window.panel(Side::Left);
    panel.view().grab_focus();
    let adjustment = gtk::prelude::ScrollableExt::vadjustment(&panel.view()).unwrap();
    window.move_selection(201, true);
    pump_until("cursor row visible", &|| row_visible(panel, "d200"));
    window.activate_selected();
    let child = Location::local(directory.join("d200"));
    pump_until("child listing", &|| loaded(&child));
    pump_until("child at top", &|| row_visible(panel, ".."));
    window.dispatch(Msg::GoParent);
    // No waiting once the list is back in place: the jump comes before the
    // next frame.
    let context = glib::MainContext::default();
    let deadline = Instant::now() + PATIENCE;
    while !(loaded(&parent) && adjustment.value() > 1.0) && Instant::now() < deadline {
        context.iteration(false);
    }
    window.move_selection(301, true);
    pump_until("row jumped to is visible", &|| row_visible(panel, "d300"));
    // And it stays there.
    let settled = Instant::now() + Duration::from_millis(300);
    while Instant::now() < settled {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(row_visible(panel, "d300"), "the list was moved back");
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}

/// GTK keeps the widgets of some rows outside the view without laying them
/// out, so they can look as if they were still in it. A jump to such a row has
/// to scroll like any other.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn far_jumps_to_and_fro_keep_the_row_in_view() {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let directory = std::env::temp_dir().join(format!("lcmd-far-jumps-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    for index in 0..400 {
        std::fs::create_dir_all(directory.join(format!("d{index:03}"))).unwrap();
    }
    let application = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.farjumpstest")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(None::<&gio::Cancellable>).unwrap();
    let parent = Location::local(&directory);
    let window = LcmdWindow::new(
        &application,
        AppState::new(parent.clone(), parent.clone()),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config: lcmd_core::Config::default(),
            config_store: Rc::new(RefCell::new(None)),
        },
    );
    window.set_default_size(1100, 700);
    window.present();
    window.dispatch(Msg::SwitchActiveTo(Side::Left));
    let panel = window.panel(Side::Left);
    pump_until("parent listing", &|| panel.selection().n_items() == 401);
    let context = glib::MainContext::default();
    for mode in ["full", "brief", "thumbnails"] {
        window.dispatch(Msg::SetViewMode(mode.into()));
        if panel.is_brief() {
            panel.grid().grab_focus();
        } else {
            panel.view().grab_focus();
        }
        // The same pseudo-random rows on every run.
        let mut seed: u64 = 12345;
        for jump in 0..48 {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let index = (seed >> 33) % 400;
            window.move_selection(i64::try_from(index).unwrap() + 1, true);
            let name = format!("d{index:03}");
            pump_until(&format!("{mode}: jump {jump} to {name}"), &|| {
                row_visible(panel, &name)
            });
            let settled = Instant::now() + Duration::from_millis(100);
            while Instant::now() < settled {
                while context.pending() {
                    context.iteration(false);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(row_visible(panel, &name), "{mode}: jump {jump}: moved away");
        }
    }
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn symlinks_to_directories_look_sort_and_navigate_like_directories() {
    use std::os::unix::fs::symlink;
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let directory = std::env::temp_dir().join(format!("lcmd-dl-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(directory.join("realdir")).unwrap();
    std::fs::write(directory.join("realdir/inner.txt"), "inner").unwrap();
    std::fs::write(directory.join("a.txt"), "target file contents").unwrap();
    symlink("realdir", directory.join("dirlink")).unwrap();
    symlink("a.txt", directory.join("filelink")).unwrap();
    symlink("missing-target", directory.join("zbroken")).unwrap();
    let application = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.dirlinktest")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(None::<&gio::Cancellable>).unwrap();
    let window = LcmdWindow::new(
        &application,
        AppState::new(Location::local(&directory), Location::local(&directory)),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config: lcmd_core::Config::default(),
            config_store: Rc::new(RefCell::new(None)),
        },
    );
    window.set_default_size(1100, 700);
    window.present();
    pump_until("window", &|| window.is_mapped());
    let loaded = |location: &Location| {
        let state = window.state_snapshot();
        let tab = state.panel(Side::Left).active_tab();
        tab.location == *location && matches!(tab.load, lcmd_core::LoadState::Loaded { .. })
    };
    let parent = Location::local(&directory);
    window.dispatch(Msg::SwitchActiveTo(Side::Left));
    pump_until("listing", &|| loaded(&parent));
    let panel = window.panel(Side::Left);
    pump_until("rows", &|| panel.selection().n_items() == 6);
    let rows: Vec<crate::panel::EntryObject> = (0..panel.selection().n_items())
        .filter_map(|index| panel.selection().item(index).and_downcast())
        .collect();
    let names: Vec<_> = rows.iter().map(crate::panel::EntryObject::name).collect();
    // Link to a directory sorts among directories; links to files and broken links
    // sort with files.
    assert_eq!(
        names,
        ["..", "dirlink", "realdir", "a.txt", "filelink", "zbroken"]
    );
    let by_name = |name: &str| rows.iter().find(|row| row.name() == name).unwrap();
    let (dirlink, realdir, filelink) =
        (by_name("dirlink"), by_name("realdir"), by_name("filelink"));
    assert_eq!(dirlink.size(), "", "dir link has no size");
    assert_eq!(dirlink.ext(), "");
    assert_eq!(dirlink.attrs().len(), 4, "octal mode like folders");
    assert!(dirlink.entry().unwrap().is_dir_like());
    assert!(!dirlink.entry().unwrap().is_dir());
    let icon_text = |row: &crate::panel::EntryObject| {
        row.icon().map(|icon| icon.to_string().unwrap().to_string())
    };
    assert!(icon_text(dirlink).unwrap().contains("folder"));
    assert_eq!(icon_text(dirlink), icon_text(realdir), "same folder icon");
    assert!(dirlink.entry().unwrap().is_link() && !realdir.entry().unwrap().is_link());
    assert!(filelink.entry().unwrap().is_link() && !filelink.entry().unwrap().is_dir_like());
    assert_ne!(filelink.size(), "", "file link keeps a size");
    assert!(by_name("zbroken").entry().unwrap().is_broken_link());

    for mode in ["full", "brief", "thumbnails"] {
        window.dispatch(Msg::SetViewMode(mode.into()));
        pump_until("parent listing", &|| loaded(&parent));
        let list: gtk::Widget = if panel.is_brief() {
            panel.grid().upcast()
        } else {
            panel.view().upcast()
        };
        list.grab_focus();
        window.move_selection(1, true);
        assert_eq!(
            panel.selected_entry().unwrap().name.to_string_lossy(),
            "dirlink"
        );
        window.activate_selected();
        // The logical (link) path is shown, not the resolved one.
        let link = Location::local(directory.join("dirlink"));
        pump_until(&format!("{mode}: entered link"), &|| loaded(&link));
        pump_until(&format!("{mode}: inner listing"), &|| {
            panel.selection().n_items() == 2
        });
        window.dispatch(Msg::GoParent);
        pump_until(&format!("{mode}: back"), &|| loaded(&parent));
        pump_until(&format!("{mode}: cursor restored"), &|| {
            panel
                .selected_entry()
                .is_some_and(|entry| entry.name == "dirlink")
        });
    }
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
#[ignore = "requires a graphical display, a dedicated GTK thread and a RAR tool (7z or unrar)"]
fn rar_archives_browse_nested_folders_with_a_parent_row() {
    use lcmd_core::location::ArchivePath;
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    assert!(
        !lcmd_core::vfs::rar::detect_tools(None).is_empty(),
        "{}",
        lcmd_core::vfs::rar::NO_TOOL_MESSAGE
    );
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let directory = std::env::temp_dir().join(format!("lcmd-rar-window-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../lcmd-formats/tests/fixtures/rar/rar4.rar"),
        directory.join("fixture.rar"),
    )
    .unwrap();
    let application = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.rartest")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(None::<&gio::Cancellable>).unwrap();
    let window = LcmdWindow::new(
        &application,
        AppState::new(Location::local(&directory), Location::local(&directory)),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config: lcmd_core::Config::default(),
            config_store: Rc::new(RefCell::new(None)),
        },
    );
    window.set_default_size(1100, 700);
    window.present();
    pump_until("window", &|| window.is_mapped());
    let side = Side::Left;
    window.dispatch(Msg::SwitchActiveTo(side));
    let at = |inner: &str| Location::Archive {
        container: Box::new(Location::local(directory.join("fixture.rar"))),
        inner: ArchivePath(inner.into()),
    };
    let loaded = |location: &Location| {
        let state = window.state_snapshot();
        let tab = state.panel(side).active_tab();
        tab.location == *location && matches!(tab.load, lcmd_core::LoadState::Loaded { .. })
    };
    let names = || {
        window
            .state_snapshot()
            .panel(side)
            .active_tab()
            .visible_entries()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
    };
    let panel = window.panel(side);
    window.dispatch(Msg::Navigate(at("")));
    pump_until("rar root", &|| loaded(&at("")));
    pump_until("parent row", &|| row_visible(panel, ".."));
    let mut root = names();
    root.sort();
    assert_eq!(root, ["docs", "empty", "inner.zip", "readme.txt"]);
    window.dispatch(Msg::Navigate(at("docs/deep")));
    pump_until("nested", &|| loaded(&at("docs/deep")));
    assert_eq!(names(), ["nested.txt"]);
    panel.selection().set_selected(0);
    window.activate_selected();
    pump_until("up to docs", &|| loaded(&at("docs")));
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
#[ignore = "requires a graphical display, a dedicated GTK thread and 7-Zip"]
fn seven_zip_archives_open_with_enter_and_browse_nested_folders() {
    use lcmd_core::location::ArchivePath;
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    let tool = lcmd_core::vfs::archive::SevenZipFormat::default()
        .tools()
        .into_iter()
        .next()
        .expect("7-Zip (7zz, 7z or 7za) is installed");
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let directory = std::env::temp_dir().join(format!("lcmd-7z-window-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    let source = directory.join("source");
    std::fs::create_dir_all(source.join("docs/deep")).unwrap();
    std::fs::write(source.join("docs/deep/nested.txt"), "nested").unwrap();
    std::fs::write(source.join("readme.txt"), "readme").unwrap();
    let archive = directory.join("fixture.7z");
    let status = std::process::Command::new(&tool.path)
        .current_dir(&source)
        .args(["a", "-bd", "-y", "-t7z", "--"])
        .arg(&archive)
        .args(["docs", "readme.txt"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    std::fs::remove_dir_all(&source).unwrap();
    let application = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.sevenziptest")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(None::<&gio::Cancellable>).unwrap();
    let window = LcmdWindow::new(
        &application,
        AppState::new(Location::local(&directory), Location::local(&directory)),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config: lcmd_core::Config::default(),
            config_store: Rc::new(RefCell::new(None)),
        },
    );
    window.set_default_size(1100, 700);
    window.present();
    pump_until("window", &|| window.is_mapped());
    let side = Side::Left;
    window.dispatch(Msg::SwitchActiveTo(side));
    let at = |inner: &str| Location::Archive {
        container: Box::new(Location::local(&archive)),
        inner: ArchivePath(inner.into()),
    };
    let loaded = |location: &Location| {
        let state = window.state_snapshot();
        let tab = state.panel(side).active_tab();
        tab.location == *location && matches!(tab.load, lcmd_core::LoadState::Loaded { .. })
    };
    let names = || {
        window
            .state_snapshot()
            .panel(side)
            .active_tab()
            .visible_entries()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
    };
    let panel = window.panel(side);
    pump_until("directory", &|| loaded(&Location::local(&directory)));
    pump_until("archive row", &|| row_visible(panel, "fixture.7z"));
    let row = (0..panel.selection().n_items())
        .find(|&index| {
            panel
                .selection()
                .item(index)
                .and_downcast::<crate::panel::EntryObject>()
                .is_some_and(|row| row.name() == "fixture.7z")
        })
        .unwrap();
    panel.selection().set_selected(row);
    // Enter on a .7z opens it like a folder.
    window.activate_selected();
    pump_until("7z root", &|| loaded(&at("")));
    pump_until("parent row", &|| row_visible(panel, ".."));
    let mut root = names();
    root.sort();
    assert_eq!(root, ["docs", "readme.txt"]);
    window.dispatch(Msg::Navigate(at("docs/deep")));
    pump_until("nested", &|| loaded(&at("docs/deep")));
    assert_eq!(names(), ["nested.txt"]);
    panel.selection().set_selected(0);
    window.activate_selected();
    pump_until("up to docs", &|| loaded(&at("docs")));
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn archive_listings_show_and_activate_the_parent_row() {
    use lcmd_core::location::ArchivePath;
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let directory =
        std::env::temp_dir().join(format!("lcmd-archive-parent-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    let source_tree = directory.join("source_tree");
    std::fs::create_dir_all(source_tree.join("top/nested")).unwrap();
    std::fs::write(source_tree.join("top/nested/deep.txt"), "deep").unwrap();
    std::fs::write(source_tree.join("top/mid.txt"), "mid").unwrap();
    std::fs::write(source_tree.join("root.txt"), "root").unwrap();
    let run = |program: &str, args: &[&str]| {
        let status = std::process::Command::new(program)
            .args(args)
            .current_dir(&source_tree)
            .status()
            .unwrap();
        assert!(status.success(), "{program} failed");
    };
    run(
        "zip",
        &[
            "-qr",
            directory.join("fixture.zip").to_str().unwrap(),
            "top",
            "root.txt",
        ],
    );
    run(
        "tar",
        &[
            "-czf",
            directory.join("fixture.tar.gz").to_str().unwrap(),
            "top",
            "root.txt",
        ],
    );
    std::fs::write(directory.join("zzz.txt"), "z").unwrap();
    let application = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.archiveparenttest")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(None::<&gio::Cancellable>).unwrap();
    let window = LcmdWindow::new(
        &application,
        AppState::new(Location::local(&directory), Location::local(&directory)),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config: lcmd_core::Config::default(),
            config_store: Rc::new(RefCell::new(None)),
        },
    );
    window.set_default_size(1100, 700);
    window.present();
    pump_until("window", &|| window.is_mapped());
    let side = Side::Left;
    window.dispatch(Msg::SwitchActiveTo(side));
    let loaded = |location: &Location| {
        let state = window.state_snapshot();
        let tab = state.panel(side).active_tab();
        tab.location == *location && matches!(tab.load, lcmd_core::LoadState::Loaded { .. })
    };
    let cursor_name = || {
        window
            .state_snapshot()
            .panel(side)
            .active_tab()
            .cursor
            .as_ref()
            .map(|key| key.name.to_string_lossy().into_owned())
    };
    let panel = window.panel(side);
    let local = Location::local(&directory);
    let root_of = |archive: &str| Location::Archive {
        container: Box::new(Location::local(directory.join(archive))),
        inner: ArchivePath(std::path::PathBuf::new()),
    };
    let inner_of = |archive: &str, inner: &str| Location::Archive {
        container: Box::new(Location::local(directory.join(archive))),
        inner: ArchivePath(inner.into()),
    };
    let on_parent_row = || {
        panel.selection().selected() == 0
            && panel.selected_entry().is_none()
            && panel.selection().selected_item().is_some()
    };
    for mode in ["full", "brief"] {
        window.dispatch(Msg::SetViewMode(mode.into()));
        for archive in ["fixture.zip", "fixture.tar.gz"] {
            let context = format!("{archive} {mode}");
            window.dispatch(Msg::Navigate(root_of(archive)));
            pump_until("archive root", &|| loaded(&root_of(archive)));
            if let Some(path) = std::env::var_os("LCMD_ARCHIVE_PARENT_SCREENSHOT")
                .filter(|_| archive == "fixture.zip" && mode == "full")
            {
                // Optional evidence capture, rendered offscreen from the widget tree.
                let deadline = Instant::now() + Duration::from_millis(700);
                while Instant::now() < deadline {
                    while glib::MainContext::default().pending() {
                        glib::MainContext::default().iteration(false);
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                let paintable = gtk::WidgetPaintable::new(Some(&window));
                let snapshot = gtk::Snapshot::new();
                paintable.snapshot(
                    &snapshot,
                    f64::from(window.width()),
                    f64::from(window.height()),
                );
                if let (Some(node), Some(native)) = (snapshot.to_node(), window.native()) {
                    let texture = native.renderer().unwrap().render_texture(&node, None);
                    texture.save_to_png(path).unwrap();
                }
            }
            pump_until(&format!("{context}: .. is row 0 at root"), &|| {
                row_visible(panel, "..")
            });
            let rows = panel.selection().n_items();
            let entries = window
                .state_snapshot()
                .panel(side)
                .active_tab()
                .visible_entries()
                .count();
            assert_eq!(rows as usize, entries + 1, "{context}: parent row counted");
            panel.selection().set_selected(0);
            assert!(on_parent_row(), "{context}: row 0 is the parent row");
            // Marking everything skips `..`.
            window.dispatch(Msg::MarkMask {
                mask: lcmd_core::Mask::default(),
                marked: true,
            });
            assert_eq!(
                window.state_snapshot().panel(side).active_tab().marks.len(),
                entries,
                "{context}: marks exclude the parent row"
            );
            window.dispatch(Msg::ClearMarks);
            // Nested folder.
            window.dispatch(Msg::Navigate(inner_of(archive, "top/nested")));
            pump_until("nested", &|| loaded(&inner_of(archive, "top/nested")));
            pump_until(&format!("{context}: .. visible in nested"), &|| {
                row_visible(panel, "..")
            });
            panel.selection().set_selected(0);
            assert!(on_parent_row(), "{context}: nested row 0 is the parent row");
            window.activate_selected();
            pump_until("up to top", &|| loaded(&inner_of(archive, "top")));
            pump_until("cursor on nested", &|| {
                cursor_name().as_deref() == Some("nested")
                    && panel
                        .selected_entry()
                        .is_some_and(|entry| entry.name.to_string_lossy() == "nested")
            });
            panel.selection().set_selected(0);
            assert!(on_parent_row(), "{context}: top row 0 is the parent row");
            window.activate_selected();
            pump_until("up to root", &|| loaded(&root_of(archive)));
            pump_until("cursor on top", &|| cursor_name().as_deref() == Some("top"));
            // Leaving the archive root lands on the archive file.
            panel.selection().set_selected(0);
            assert!(on_parent_row(), "{context}: root row 0 is the parent row");
            window.activate_selected();
            pump_until("leave archive", &|| loaded(&local));
            pump_until(&format!("{context}: cursor on archive file"), &|| {
                cursor_name().as_deref() == Some(archive)
                    && panel
                        .selected_entry()
                        .is_some_and(|entry| entry.name.to_string_lossy() == archive)
            });
        }
    }
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}

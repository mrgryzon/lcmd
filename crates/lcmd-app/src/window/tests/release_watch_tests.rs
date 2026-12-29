//! GUI test of renaming, moving and trashing a folder while the other panel
//! and a background tab show folders inside it, which on Windows the watchers
//! of those folders must let go of.
//! Ignored: each must run in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::Path,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Msg, Side};

use crate::window::{LcmdWindow, WindowOptions};

fn pump_until(limit: Duration, condition: &dyn Fn() -> bool) -> bool {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + limit;
    while !condition() {
        if Instant::now() >= deadline {
            return false;
        }
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    true
}

fn listed(window: &LcmdWindow, side: Side, name: &str) -> bool {
    window
        .panel(side)
        .entries()
        .iter()
        .any(|entry| entry.name == name)
}

fn entry(window: &LcmdWindow, name: &str) -> std::sync::Arc<lcmd_core::Entry> {
    assert!(pump_until(PATIENCE, &|| listed(window, Side::Left, name)));
    window
        .panel(Side::Left)
        .entries()
        .into_iter()
        .find(|entry| entry.name == name)
        .unwrap()
}

/// Shows `folder` in the right panel and `tab` in a background tab of the left
/// one, and waits until both are watched.
fn show_inside(window: &LcmdWindow, root: &Path, folder: &Path, tab: &Path) {
    window.dispatch(Msg::OpenTabAt(Location::local(tab)));
    assert!(pump_until(PATIENCE, &|| listed(
        window,
        Side::Left,
        "tab.txt"
    )));
    window.dispatch(Msg::SelectTab {
        side: Side::Left,
        index: 0,
    });
    let tab_id = window
        .controller()
        .store
        .borrow()
        .state()
        .panel(Side::Right)
        .active_tab()
        .id;
    window.dispatch(Msg::NavigateTab {
        side: Side::Right,
        tab_id,
        location: Location::local(folder),
    });
    assert!(pump_until(PATIENCE, &|| listed(
        window,
        Side::Right,
        "deep.txt"
    )));
    assert_eq!(window.location(Side::Left), Location::local(root));
    pump_until(Duration::from_millis(800), &|| false);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
#[allow(clippy::too_many_lines)] // One window, one step after the other.
fn a_folder_above_shown_folders_is_renamed_moved_and_trashed() {
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = libadwaita::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.releasewatch")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let directory = std::env::temp_dir().join(format!("lcmd-releasewatch-{}", std::process::id()));
    let root = directory.join("root");
    let target = root.join("target");
    let config = directory.join("config");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::create_dir_all(&config).unwrap();
    let outer = root.join("outer");
    let deep = outer.join("mid").join("deep");
    let tab = outer.join("tab");
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::create_dir_all(&tab).unwrap();
    std::fs::write(deep.join("deep.txt"), "x").unwrap();
    std::fs::write(tab.join("tab.txt"), "x").unwrap();
    let store = ConfigStore::open(Some(&config)).unwrap();
    let window = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&root), Location::local(&root)),
        WindowOptions {
            show_parent: false,
            parallelism: 1,
            config: store.config().clone(),
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.present();
    let at = |side: Side, folder: &Path| {
        pump_until(PATIENCE, &|| {
            window.location(side) == Location::local(folder)
        })
    };

    // Rename, and the right panel leaves the old path.
    show_inside(&window, &root, &deep, &tab);
    window
        .operations()
        .rename_entry(Side::Left, &entry(&window, "outer"), "renamed", false);
    let renamed = root.join("renamed");
    assert!(
        pump_until(PATIENCE, &|| renamed.is_dir() && !outer.exists()),
        "rename"
    );
    assert!(at(Side::Right, &root), "{:?}", window.location(Side::Right));

    // Moved into another folder.
    std::fs::rename(&renamed, &outer).unwrap();
    show_inside(&window, &root, &deep, &tab);
    window.operations().transfer_locations(
        vec![Location::local(&outer)],
        Location::local(&target),
        true,
        Side::Left,
    );
    let moved = target.join("outer");
    assert!(
        pump_until(PATIENCE, &|| moved.is_dir() && !outer.exists()),
        "move"
    );
    assert!(at(Side::Right, &root), "{:?}", window.location(Side::Right));

    // A rename that fails leaves the folder watched.
    std::fs::rename(&moved, &outer).unwrap();
    show_inside(&window, &root, &deep, &tab);
    std::fs::create_dir(root.join("taken")).unwrap();
    std::fs::write(root.join("taken").join("kept.txt"), "x").unwrap();
    #[cfg(windows)]
    let held = std::fs::File::open(tab.join("tab.txt")).unwrap();
    #[cfg(windows)]
    {
        window
            .operations()
            .rename_entry(Side::Left, &entry(&window, "outer"), "renamed", false);
        pump_until(Duration::from_secs(2), &|| false);
        assert!(outer.is_dir() && !renamed.exists(), "held open");
        drop(held);
        // The watchers stay closed until the job has ended.
        if let Some(question) = window.operations().test_question() {
            question.emit_by_name::<()>("response", &[&"skip"]);
        }
        pump_until(Duration::from_secs(1), &|| false);
        std::fs::write(deep.join("after.txt"), "x").unwrap();
        assert!(pump_until(PATIENCE, &|| listed(
            &window,
            Side::Right,
            "after.txt"
        )));
    }

    // The right panel is inside the folder by way of a junction.
    #[cfg(windows)]
    {
        let junction = root.join("junction");
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&junction, &outer])
            .status()
            .unwrap();
        assert!(made.success());
        let through = junction.join("mid").join("deep");
        show_inside(&window, &root, &through, &tab);
        window
            .operations()
            .rename_entry(Side::Left, &entry(&window, "outer"), "renamed", false);
        assert!(
            pump_until(PATIENCE, &|| renamed.is_dir() && !outer.exists()),
            "rename below a junction"
        );
        std::fs::rename(&renamed, &outer).unwrap();
        show_inside(&window, &root, &deep, &tab);
    }

    // To the trash.
    window
        .operations()
        .delete_entries(Side::Left, vec![entry(&window, "outer")], false);
    pump_until(Duration::from_millis(500), &|| false);
    window.operations().test_confirm_delete();
    assert!(pump_until(PATIENCE, &|| !outer.exists()), "trash");
    assert!(at(Side::Right, &root), "{:?}", window.location(Side::Right));

    window.close();
    std::fs::remove_dir_all(&directory).unwrap();
}

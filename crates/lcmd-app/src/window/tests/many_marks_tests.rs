//! GUI test: unmarking or marking thousands of entries at once is one change,
//! not one render of the whole listing per entry.
//!
//! The test is ignored and must run in its own process on an isolated display.

use crate::tests::patience::PATIENCE;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use lcmd_core::{AppState, Location, Msg, Side};
use libadwaita as adw;

use crate::window::{LcmdWindow, WindowOptions};

const FILES: usize = 3000;

/// Far more than one render needs, far less than one render per file does.
const LIMIT: Duration = Duration::from_secs(5);

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn thousands_of_marks_change_at_once() {
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let application = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.manymarks")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(None::<&gio::Cancellable>).unwrap();
    let root: PathBuf = std::env::temp_dir().join(format!("lcmd-manymarks-{}", std::process::id()));
    let folder = root.join("left");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::create_dir_all(root.join("right")).unwrap();
    for index in 0..FILES {
        std::fs::write(folder.join(format!("file-{index}")), "x").unwrap();
    }
    let store = lcmd_core::ConfigStore::open(Some(&root.join("config"))).unwrap();
    let config = store.config().clone();
    let window = LcmdWindow::new(
        &application,
        AppState::new(
            Location::local(&folder),
            Location::local(root.join("right")),
        ),
        WindowOptions {
            show_parent: false,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.present();
    let context = glib::MainContext::default();
    let deadline = Instant::now() + PATIENCE;
    let listed = || {
        let state = window.state_snapshot();
        let tab = state.panel(Side::Left).active_tab();
        matches!(tab.load, lcmd_core::LoadState::Loaded { .. })
            && tab.listing.entries.len() == FILES
    };
    while !listed() && Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(listed(), "folder not listed");
    window.dispatch(Msg::SwitchActiveTo(Side::Left));

    let marks = || {
        window
            .state_snapshot()
            .panel(Side::Left)
            .active_tab()
            .marks
            .len()
    };

    // A long range marked from the keyboard (grid views).
    let started = Instant::now();
    window.toggle_marks_to(0, FILES - 1);
    assert!(
        started.elapsed() < LIMIT,
        "marking took {:?}",
        started.elapsed()
    );
    assert_eq!(marks(), FILES - 1);

    // The end of a copy or move of the marked entries.
    let keys: Vec<_> = window
        .state_snapshot()
        .panel(Side::Left)
        .active_tab()
        .marks
        .iter()
        .cloned()
        .collect();
    let started = Instant::now();
    window.operation_succeeded(Side::Left, &Location::local(&folder), &keys);
    assert!(
        started.elapsed() < LIMIT,
        "unmarking took {:?}",
        started.elapsed()
    );
    assert_eq!(marks(), 0);

    window.close();
    let _ = std::fs::remove_dir_all(root);
}

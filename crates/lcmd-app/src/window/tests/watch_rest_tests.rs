//! GUI test of the rest the folder watcher takes after a slow delta: changes
//! reported meanwhile are shown when it is over, none is lost.
//! Ignored: each must run in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Side};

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

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn changes_during_the_rest_of_the_watcher_are_shown_after_it() {
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = libadwaita::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.watchrest")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let directory = std::env::temp_dir().join(format!("lcmd-watchrest-{}", std::process::id()));
    let folder = directory.join("shown");
    let config = directory.join("config");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(folder.join("old.txt"), "x").unwrap();
    let store = ConfigStore::open(Some(&config)).unwrap();
    let window = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&folder), Location::local(&folder)),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config: store.config().clone(),
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.present();
    let listed = |name: &str| {
        window
            .panel(Side::Left)
            .entries()
            .iter()
            .any(|entry| entry.name == name)
    };
    assert!(pump_until(PATIENCE, &|| listed("old.txt")));
    // What the watcher finds between the listing and here is done with.
    pump_until(Duration::from_millis(600), &|| false);
    let (tab_id, generation) = {
        let store = window.controller().store.borrow();
        let tab = store.state().panel(Side::Left).active_tab();
        (tab.id, tab.listing.generation)
    };
    window.schedule_delta_after(Duration::from_millis(1500), Side::Left, tab_id, generation);
    std::fs::write(folder.join("new.txt"), "x").unwrap();
    assert!(
        !pump_until(Duration::from_millis(700), &|| listed("new.txt")),
        "shown before the rest was over"
    );
    assert!(pump_until(PATIENCE, &|| listed("new.txt")));
    std::fs::remove_dir_all(&directory).unwrap();
}

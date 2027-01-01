//! GUI test of a folder watch that ends with an error, as when a network share
//! goes away: the panel reads the folder again and watches it again.
//! Ignored: each must run in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::Path,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Side};

use super::slow_loads::watch_failed;
use super::start_watcher;
use crate::window::{LcmdWindow, WindowOptions};

/// A watcher that reports an error as soon as it is asked to watch.
struct FailingWatcher(Box<dyn notify::EventHandler>);

impl notify::Watcher for FailingWatcher {
    fn new<F: notify::EventHandler>(handler: F, _: notify::Config) -> notify::Result<Self> {
        Ok(Self(Box::new(handler)))
    }

    fn watch(&mut self, _: &Path, _: notify::RecursiveMode) -> notify::Result<()> {
        self.0
            .handle_event(Err(notify::Error::generic("injected watch error")));
        Ok(())
    }

    fn unwatch(&mut self, _: &Path) -> notify::Result<()> {
        Ok(())
    }

    fn kind() -> notify::WatcherKind {
        notify::WatcherKind::NullWatcher
    }
}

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
fn a_watch_that_ends_with_an_error_is_started_again() {
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = libadwaita::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.watchended")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let directory = std::env::temp_dir().join(format!("lcmd-watchended-{}", std::process::id()));
    let folder = directory.join("shown");
    let config = directory.join("config");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(folder.join("old.txt"), "x").unwrap();
    let store = ConfigStore::open(Some(&config)).unwrap();
    let window = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&folder), Location::local(&directory)),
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
    // The watcher of the listing is installed and has nothing left to say.
    pump_until(Duration::from_millis(600), &|| false);
    let (tab_id, generation) = {
        let store = window.controller().store.borrow();
        let tab = store.state().panel(Side::Left).active_tab();
        (tab.id, tab.listing.generation)
    };

    // The watch is dead: nothing says that a file was made.
    window
        .controller()
        .watchers
        .borrow_mut()
        .remove(&(Side::Left, tab_id));
    std::fs::write(folder.join("unseen.txt"), "x").unwrap();
    assert!(!pump_until(Duration::from_millis(700), &|| listed(
        "unseen.txt"
    )));

    // An error from the watcher has the folder read and watched again.
    let (sender, _messages) = crate::window::msg_channel::channel();
    let failed = watch_failed(
        window.downgrade().into(),
        &folder,
        Side::Left,
        tab_id,
        generation,
    );
    let _watcher =
        start_watcher::<FailingWatcher>(&folder, sender, Side::Left, tab_id, generation, failed)
            .unwrap();
    assert!(pump_until(PATIENCE, &|| listed("unseen.txt")));
    std::fs::write(folder.join("later.txt"), "x").unwrap();
    assert!(pump_until(PATIENCE, &|| listed("later.txt")));
    std::fs::remove_dir_all(&directory).unwrap();
}

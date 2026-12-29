//! GUI test: a `Remote` location with a scheme no backend handles shows a clear error
//! (and never lists a local directory).
//! Ignored: it must run in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, LoadState, Location, Msg, Side};

use crate::window::{LcmdWindow, WindowOptions};

fn wait(what: &str, condition: &dyn Fn() -> bool) {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + PATIENCE;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn unknown_remote_scheme_shows_a_clear_error() {
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = libadwaita::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.remotescheme")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let directory = std::env::temp_dir().join(format!("lcmd-remote-scheme-{}", std::process::id()));
    let listed = directory.join("listed");
    std::fs::create_dir_all(listed.join("visible-only-locally")).unwrap();
    std::fs::create_dir_all(directory.join("config")).unwrap();
    let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
    let config = store.config().clone();
    let window = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&directory), Location::local(&directory)),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.set_default_size(1100, 800);
    window.present();
    wait("window mapped", &|| window.is_mapped());

    let registry = window.registry();
    assert!(!registry.handles_scheme("lcmd-test-unknown"));
    let location = Location::Remote {
        uri: format!("lcmd-test-unknown://{}", listed.display()),
    };
    window.dispatch(Msg::SwitchActiveTo(Side::Left));
    window.dispatch(Msg::Navigate(location.clone()));
    let failed = || {
        window.with_active_tab(Side::Left, |tab| {
            matches!(tab.load, LoadState::Failed { .. })
        })
    };
    wait("listing failure", &failed);
    assert_eq!(window.location(Side::Left), location);
    assert_eq!(
        window.listing_error().as_deref(),
        Some("“lcmd-test-unknown:” locations are not supported")
    );
    assert_eq!(window.panel(Side::Left).entries().len(), 0);

    window.close();
    std::fs::remove_dir_all(directory).unwrap();
}

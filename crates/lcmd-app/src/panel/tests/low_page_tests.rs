//! GUI test of the error page in a low and narrow panel. Ignored: it must run
//! in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    os::unix::fs::PermissionsExt,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Side};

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

/// The error page of `window`'s left panel.
fn page(window: &LcmdWindow) -> libadwaita::StatusPage {
    window
        .panel(Side::Left)
        .retry_button()
        .ancestor(libadwaita::StatusPage::static_type())
        .and_downcast()
        .expect("the error page")
}

/// Whether `button` is wholly within the page, without scrolling.
fn in_view(button: &gtk::Button, page: &libadwaita::StatusPage) -> bool {
    button.compute_bounds(page).is_some_and(|bounds| {
        bounds.height() > 0.0
            && bounds.y() >= 0.0
            && f64::from(bounds.y() + bounds.height()) <= f64::from(page.height())
    })
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_error_page_of_a_low_panel_shows_its_reason_and_retry() {
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    for sheet in ["style.css", "state.css"] {
        let provider = gtk::CssProvider::new();
        provider.load_from_resource(&format!("/io/github/mrgryzon/lcmd/{sheet}"));
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(),
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
    let app = libadwaita::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.lowpage")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let directory = std::env::temp_dir().join(format!("lcmd-lowpage-{}", std::process::id()));
    let locked = directory.join("locked");
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::create_dir_all(directory.join("config")).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
    let config = store.config().clone();
    let window = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&locked), Location::local(&directory)),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.set_default_size(360, 640);
    window.present();
    wait("the error page", &|| {
        window.panel(Side::Left).error_page_state().is_some() && page(&window).height() > 0
    });
    let retry = window.panel(Side::Left).retry_button();
    wait("Retry in view", &|| {
        page(&window).icon_name().is_none() && in_view(&retry, &page(&window))
    });

    // A normal size keeps the look: the icon and the normal style.
    crate::tests::test_input::resize_shown_window(&window, 1200, 800);
    wait("the normal page", &|| {
        page(&window).icon_name().is_some() && !page(&window).has_css_class("compact")
    });
    assert!(in_view(&retry, &page(&window)));
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::remove_dir_all(directory).unwrap();
}

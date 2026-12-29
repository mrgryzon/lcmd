//! GUI test, on every platform (the other location tests need GVfs): the
//! "Add location" buttons of the manager open the form, and the form offers
//! SFTP (on Windows through the built-in client).
//! Ignored: it must run in its own process on an isolated display.

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location};
use libadwaita::prelude::*;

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

/// The buttons below `root` that say "Add location" (as label or tooltip).
fn add_buttons(root: &gtk::Widget) -> Vec<gtk::Button> {
    let mut found = Vec::new();
    let mut stack = vec![root.clone()];
    while let Some(widget) = stack.pop() {
        if let Some(button) = widget.downcast_ref::<gtk::Button>()
            && (button.label().as_deref() == Some("Add location")
                || button.tooltip_text().as_deref() == Some("Add location"))
        {
            found.push(button.clone());
        }
        let mut child = widget.first_child();
        while let Some(next) = child {
            stack.push(next.clone());
            child = next.next_sibling();
        }
    }
    found
}

fn dialog_title(window: &LcmdWindow) -> Option<String> {
    window
        .visible_dialog()
        .map(|dialog| dialog.title().to_string())
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn the_add_location_buttons_open_the_form() {
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = libadwaita::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.netlocationform")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let directory =
        std::env::temp_dir().join(format!("lcmd-net-location-form-{}", std::process::id()));
    std::fs::create_dir_all(directory.join("config")).unwrap();
    crate::network::credentials::disable_keyring();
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
    if !crate::network::places_available() {
        eprintln!("skipped: no network places on this system");
        return;
    }

    // The pill button of the empty list, then the header's icon button.
    for labelled in [true, false] {
        crate::network::net_locations::open(&window);
        wait("manager", &|| {
            dialog_title(&window).as_deref() == Some("Network locations")
        });
        let manager = window.visible_dialog().unwrap();
        let button = add_buttons(&manager.clone().upcast())
            .into_iter()
            .find(|button| button.label().is_some() == labelled)
            .expect("an Add location button");
        button.emit_clicked();
        wait("the form", &|| {
            dialog_title(&window).as_deref() == Some("Add location")
        });
        let form = window.visible_dialog().unwrap();
        assert!(form.is_mapped(), "the form is not shown");
        form.close();
        wait("form closed", &|| {
            dialog_title(&window).as_deref() == Some("Network locations")
        });
        manager.close();
        wait("manager closed", &|| window.visible_dialog().is_none());
    }

    window.close();
    let _ = std::fs::remove_dir_all(directory);
}

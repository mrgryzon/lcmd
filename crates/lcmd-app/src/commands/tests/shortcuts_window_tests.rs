//! GUI test of the Keyboard shortcuts window: it fits the screen and scrolls.
//!
//! Ignored: it must run in its own process on an isolated X11 display. With
//! `LCMD_SHOT_DIR` set it saves light and dark screenshots.

use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location};
use libadwaita as adw;

use crate::window::{LcmdWindow, WindowOptions};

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

fn find<T: IsA<gtk::Widget>>(root: &gtk::Widget) -> Option<T> {
    if let Some(found) = root.downcast_ref::<T>() {
        return Some(found.clone());
    }
    let mut child = root.first_child();
    while let Some(current) = child {
        if let Some(found) = find::<T>(&current) {
            return Some(found);
        }
        child = current.next_sibling();
    }
    None
}

#[allow(deprecated)]
fn shortcuts_window() -> gtk::ShortcutsWindow {
    gtk::Window::list_toplevels()
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::ShortcutsWindow>().ok())
        .find(gtk::prelude::WidgetExt::is_mapped)
        .expect("the Keyboard shortcuts window")
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
#[allow(deprecated)]
fn the_shortcuts_window_fits_the_screen_and_scrolls() {
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.shortcutswindow")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let root = std::env::temp_dir().join(format!("lcmd-shortcutswindow-{}", std::process::id()));
    std::fs::create_dir_all(root.join("files")).unwrap();
    let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
    let config = store.config().clone();
    let store = Rc::new(RefCell::new(Some(store)));
    let shots = std::env::var_os("LCMD_SHOT_DIR").map(std::path::PathBuf::from);
    for (width, height) in [(1280, 800), (1024, 600), (360, 640)] {
        let files = Location::local(root.join("files"));
        let window = LcmdWindow::new(
            &app,
            AppState::new(files.clone(), files),
            WindowOptions {
                show_parent: true,
                parallelism: 1,
                config: config.clone(),
                config_store: store.clone(),
            },
        );
        window.set_default_size(width, height);
        window.present();
        pump(Duration::from_millis(900));
        gio::prelude::ActionGroupExt::activate_action(&window, "shortcuts", None);
        pump(Duration::from_millis(900));
        let dialog = shortcuts_window();
        assert!(
            dialog.height() <= height && dialog.width() <= width.max(500),
            "{}x{} over {width}x{height}",
            dialog.width(),
            dialog.height()
        );
        let scrolled: gtk::ScrolledWindow = find(dialog.upcast_ref()).expect("scrolled contents");
        let adjustment = scrolled.vadjustment();
        assert!(
            adjustment.upper() > adjustment.page_size(),
            "nothing to scroll"
        );
        if let Some(shots) = &shots {
            let manager = adw::StyleManager::default();
            for (name, scheme) in [
                ("light", adw::ColorScheme::ForceLight),
                ("dark", adw::ColorScheme::ForceDark),
            ] {
                manager.set_color_scheme(scheme);
                pump(Duration::from_millis(600));
                crate::devtools::window_texture(&dialog)
                    .expect("window texture")
                    .save_to_png(shots.join(format!("shortcuts-{width}x{height}-{name}.png")))
                    .unwrap();
            }
            manager.set_color_scheme(adw::ColorScheme::Default);
        }
        // Reaching the end by keyboard.
        scrolled.grab_focus();
        for _ in 0..30 {
            // The window with the keys, not the larger main window behind it.
            let status = crate::tests::test_input::command("send_keys")
                .env("LCMD_KEYS_TITLE_PREFIX", "Keyboard shortcuts")
                .args(["Page_Down"])
                .status()
                .expect("python3");
            assert!(status.success());
        }
        pump(Duration::from_millis(600));
        assert!(
            adjustment.value() + adjustment.page_size() >= adjustment.upper() - 1.0,
            "{} + {} of {}",
            adjustment.value(),
            adjustment.page_size(),
            adjustment.upper()
        );
        dialog.destroy();
        window.destroy();
        pump(Duration::from_millis(400));
    }
    let _ = std::fs::remove_dir_all(root);
}

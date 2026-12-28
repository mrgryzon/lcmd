//! GUI test of the automatic panel layout in low and narrow windows.
//!
//! Ignored: it must run in its own process on an isolated X11 display. With
//! `LCMD_SHOT_DIR` set it saves light and dark screenshots.

use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Side};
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

fn paned(window: &LcmdWindow) -> gtk::Paned {
    window
        .panel(Side::Left)
        .ancestor(gtk::Paned::static_type())
        .and_downcast()
        .expect("the panels are in a paned")
}

/// The file names of `widget` that are inside it and on screen.
fn visible_names(widget: &gtk::Widget, panel: &gtk::Widget, found: &mut usize) {
    if let Some(label) = widget.downcast_ref::<gtk::Label>()
        && label.is_mapped()
        && label.text().starts_with("file-")
        && let Some(bounds) = label.compute_bounds(panel)
        && bounds.y() >= 0.0
        && f64::from(bounds.y() + bounds.height()) <= f64::from(panel.height())
    {
        *found += 1;
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        visible_names(&current, panel, found);
        child = current.next_sibling();
    }
}

fn rows(window: &LcmdWindow, side: Side) -> usize {
    let panel: gtk::Widget = window.panel(side).clone().upcast();
    let mut found = 0;
    visible_names(&panel, &panel, &mut found);
    found
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_low_narrow_window_keeps_the_panels_side_by_side_with_rows_in_view() {
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let provider = gtk::CssProvider::new();
    provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
    gtk::style_context_add_provider_for_display(
        &gtk::gdk::Display::default().unwrap(),
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.lowwindow")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let root = std::env::temp_dir().join(format!("lcmd-lowwindow-{}", std::process::id()));
    std::fs::create_dir_all(root.join("files")).unwrap();
    for index in 0..40 {
        std::fs::write(root.join(format!("files/file-{index:02}.txt")), "x").unwrap();
    }
    let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
    let config = store.config().clone();
    let store = Rc::new(RefCell::new(Some(store)));
    let shots = std::env::var_os("LCMD_SHOT_DIR").map(std::path::PathBuf::from);
    let open = |width: i32, height: i32| {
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
        window
    };
    // 853x533 is a 1280x800 screen at 150 %; 773x437 is what a first start
    // gets there, within the monitor.
    for (width, height, side_by_side) in [
        (773, 437, true),
        (853, 533, true),
        (620, 500, true),
        (360, 640, false),
        (700, 800, false),
        (1024, 600, true),
        (1280, 800, true),
    ] {
        let window = open(width, height);
        let expected = if side_by_side {
            gtk::Orientation::Horizontal
        } else {
            gtk::Orientation::Vertical
        };
        assert_eq!(paned(&window).orientation(), expected, "{width}x{height}");
        for side in [Side::Left, Side::Right] {
            assert!(
                rows(&window, side) >= if width < 600 { 2 } else { 3 },
                "{width}x{height}: {} rows",
                rows(&window, side)
            );
        }
        if let Some(shots) = &shots {
            let manager = adw::StyleManager::default();
            for (name, scheme) in [
                ("light", adw::ColorScheme::ForceLight),
                ("dark", adw::ColorScheme::ForceDark),
            ] {
                manager.set_color_scheme(scheme);
                pump(Duration::from_millis(600));
                crate::devtools::window_texture(&window)
                    .expect("window texture")
                    .save_to_png(shots.join(format!("{width}x{height}-{name}.png")))
                    .expect("PNG");
            }
            manager.set_color_scheme(adw::ColorScheme::Default);
        }
        // An explicit choice wins, in any window.
        window.layout().set_orientation("vertical");
        assert_eq!(paned(&window).orientation(), gtk::Orientation::Vertical);
        window.layout().set_orientation("auto");
        assert_eq!(paned(&window).orientation(), expected);
        window.destroy();
        pump(Duration::from_millis(100));
    }
    let _ = std::fs::remove_dir_all(&root);
}

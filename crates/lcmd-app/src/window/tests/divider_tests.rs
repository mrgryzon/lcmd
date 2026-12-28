//! GUI test of what counts as the user moving the divider between the panels.
//! Ignored: it must run in its own process on an isolated X11 display.

use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location};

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

/// The paned holding the two panels.
fn panels_paned(window: &LcmdWindow) -> gtk::Paned {
    window
        .panel(lcmd_core::Side::Left)
        .ancestor(gtk::Paned::static_type())
        .and_downcast()
        .expect("the panels are in a paned")
}

/// Presses (holding) or releases the button at `point` of the window.
fn button(what: &str, point: gtk::graphene::Point, window: &LcmdWindow) {
    // The surface has a shadow around the window's widgets.
    let (x, y) = window.surface_transform();
    let status = crate::tests::test_input::command("send_click")
        .arg((f64::from(point.x()) + x).to_string())
        .arg((f64::from(point.y()) + y).to_string())
        .arg(what)
        .status()
        .expect("python3");
    assert!(status.success(), "pointer injection failed");
    pump(Duration::from_millis(300));
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn only_a_press_on_the_divider_lets_its_position_be_remembered() {
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = libadwaita::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.divider")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let directory = std::env::temp_dir().join(format!("lcmd-divider-{}", std::process::id()));
    std::fs::create_dir_all(directory.join("files")).unwrap();
    std::fs::create_dir_all(directory.join("config")).unwrap();
    std::fs::write(directory.join("files/a.txt"), "x").unwrap();
    let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
    let config = store.config().clone();
    let files = Location::local(directory.join("files"));
    let window = LcmdWindow::new(
        &app,
        AppState::new(files.clone(), files),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.set_default_size(1100, 800);
    window.present();
    pump(Duration::from_secs(1));
    let paned = panels_paned(&window);
    let ratio = || window.layout().config().panel_ratio;
    let before = ratio();

    // A press on a file, whose release a drag and drop keeps to itself, and
    // then a new position given by GTK (the window is tiled or maximized).
    let in_list = paned
        .compute_point(&window, &gtk::graphene::Point::new(60.0, 120.0))
        .unwrap();
    button("press", in_list, &window);
    paned.set_position(paned.width() * 4 / 5);
    pump(Duration::from_millis(300));
    assert!(
        (ratio() - before).abs() < 1e-9,
        "remembered {} after a press on a list",
        ratio()
    );

    button("release", in_list, &window);
    paned.set_position(paned.width() / 2);
    pump(Duration::from_millis(300));

    // A press on the divider is the start of the user's own move.
    #[allow(clippy::cast_precision_loss)]
    let on_divider = paned
        .compute_point(
            &window,
            &gtk::graphene::Point::new(paned.position() as f32 + 2.0, 120.0),
        )
        .unwrap();
    button("press", on_divider, &window);
    paned.set_position(paned.width() / 4);
    pump(Duration::from_millis(300));
    assert!(
        ratio() < 0.3,
        "the user's divider position is kept: {}",
        ratio()
    );
    button("release", on_divider, &window);
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn the_divider_keeps_its_share_when_preferences_turn_the_panels() {
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = libadwaita::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.turned")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let directory = std::env::temp_dir().join(format!("lcmd-turned-{}", std::process::id()));
    std::fs::create_dir_all(directory.join("files")).unwrap();
    std::fs::create_dir_all(directory.join("config")).unwrap();
    let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
    let config = store.config().clone();
    let files = Location::local(directory.join("files"));
    let window = LcmdWindow::new(
        &app,
        AppState::new(files.clone(), files),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.set_default_size(1200, 700);
    window.present();
    pump(Duration::from_secs(1));
    for orientation in ["vertical", "horizontal", "vertical"] {
        let (close, _page) = crate::settings::test_open_panels(&window);
        pump(Duration::from_millis(600));
        window.layout().set_orientation(orientation);
        pump(Duration::from_millis(600));
        close();
        pump(Duration::from_millis(800));
        let shown = window.layout().displayed_ratio().unwrap();
        assert!(
            (shown - 0.5).abs() < 0.05,
            "{orientation}: the first panel has {shown} of the room"
        );
    }
    std::fs::remove_dir_all(&directory).unwrap();
}

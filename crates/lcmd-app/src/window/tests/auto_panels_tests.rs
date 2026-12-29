//! GUI test of `layout.auto_single_panel`: the inactive panel is hidden when
//! the window gets narrower than the configured width, and shown again when it
//! grows, while manual show/hide wins in between.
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

const LIMIT: u32 = 1000;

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

fn start(id: &str, enabled: bool, width: i32) -> (LcmdWindow, libadwaita::Application) {
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = libadwaita::Application::builder()
        .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let directory = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
    let left = directory.join("left");
    let right = directory.join("right");
    for root in [&left, &right] {
        std::fs::create_dir_all(root).unwrap();
        std::fs::write(root.join("a.txt"), "x").unwrap();
    }
    std::fs::create_dir_all(directory.join("config")).unwrap();
    let mut store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
    store.set("layout.auto_single_panel", enabled).unwrap();
    store.set("layout.auto_single_panel_width", LIMIT).unwrap();
    store.save().unwrap();
    let config = store.config().clone();
    let window = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&left), Location::local(&right)),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.set_default_size(width, 700);
    window.present();
    wait("window mapped", &|| window.is_mapped());
    wait("a size", &|| window.width() > 0);
    (window, app)
}

fn shown(window: &LcmdWindow) -> Option<Side> {
    window.layout().shown_side()
}

fn saved_mode(window: &LcmdWindow) -> String {
    window.config_snapshot().layout.visible_panels
}

fn resize(window: &LcmdWindow, width: i32) {
    crate::tests::test_input::resize_shown_window(window, width, 700);
    wait(&format!("width {width}, now {}", window.width()), &|| {
        (window.width() - width).abs() <= 12
    });
    pump(Duration::from_millis(200));
}

#[test]
#[ignore = "GUI test: run with tools/test-in-container.sh --ignored --filter auto_single_panel"]
fn auto_single_panel_follows_the_window_width() {
    let (window, _app) = start("autopanels", true, 1300);
    assert_eq!(shown(&window), None, "wide start shows both panels");

    // Narrow: only the active panel stays; the saved mode is untouched.
    window.dispatch(lcmd_core::Msg::SwitchActiveTo(Side::Right));
    resize(&window, 800);
    assert_eq!(shown(&window), Some(Side::Right));
    assert_eq!(saved_mode(&window), "both");

    // Wide again: both panels return.
    resize(&window, 1250);
    assert_eq!(shown(&window), None);

    // A manual choice in a narrow window wins until the next crossing.
    resize(&window, 780);
    assert_eq!(shown(&window), Some(Side::Right));
    window.toggle_only_panel(Side::Right);
    assert_eq!(
        shown(&window),
        None,
        "manual show-both in the narrow window"
    );
    resize(&window, 760);
    assert_eq!(shown(&window), None, "no crossing, no change");
    resize(&window, 1250);
    assert_eq!(shown(&window), None);

    // A manual single panel in a wide window survives growing from narrow.
    window.toggle_only_panel(Side::Left);
    assert_eq!(shown(&window), Some(Side::Left));
    resize(&window, 780);
    resize(&window, 1250);
    assert_eq!(shown(&window), Some(Side::Left), "manual hide is kept");
    window.toggle_only_panel(Side::Left);
    assert_eq!(shown(&window), None);

    // Switching the setting off restores both panels at once; on evaluates.
    resize(&window, 780);
    assert!(shown(&window).is_some());
    window
        .save_config_setting("layout.auto_single_panel", &false)
        .unwrap();
    assert_eq!(shown(&window), None);
    window
        .save_config_setting("layout.auto_single_panel", &true)
        .unwrap();
    assert!(shown(&window).is_some());
    // Lowering the width limit below the window width shows both at once.
    window
        .save_config_setting("layout.auto_single_panel_width", &750)
        .unwrap();
    assert_eq!(shown(&window), None);
    assert_eq!(saved_mode(&window), "both");
}

#[test]
#[ignore = "GUI test: run with tools/test-in-container.sh --ignored --filter auto_single_panel"]
fn auto_single_panel_starts_narrow_and_does_nothing_when_off() {
    let (window, _app) = start("autopanelsnarrow", true, 800);
    wait("the panel to be hidden at startup", &|| {
        shown(&window).is_some()
    });
    assert_eq!(saved_mode(&window), "both", "a narrow start is not saved");
    // A manual change after the startup hide is respected.
    window.toggle_only_panel(window.layout().configured_side().unwrap());
    assert_eq!(shown(&window), None);
    pump(Duration::from_millis(300));
    assert_eq!(shown(&window), None);
    window
        .save_config_setting("layout.auto_single_panel", &false)
        .unwrap();
    resize(&window, 760);
    assert_eq!(shown(&window), None, "off: no automatic change");
    resize(&window, 1250);
    assert_eq!(shown(&window), None);
}

/// With `LCMD_SHOT_DIR` set, saves the Panels page of Preferences in both
/// colour schemes (switch on, from a config with it on).
#[test]
#[ignore = "GUI test: run with tools/test-in-container.sh --ignored --filter auto_single_panel"]
fn auto_single_panel_preferences_screenshots() {
    let (window, _app) = start("autopanelsshots", true, 1300);
    gio::prelude::ActionGroupExt::activate_action(
        &window,
        "preferences-page",
        Some(&"panels".to_variant()),
    );
    pump(Duration::from_millis(800));
    let (Some(dir), Some(display)) = (
        std::env::var_os("LCMD_SHOT_DIR"),
        std::env::var_os("DISPLAY"),
    ) else {
        return;
    };
    for enabled in [true] {
        for (scheme, name) in [
            (libadwaita::ColorScheme::ForceLight, "light"),
            (libadwaita::ColorScheme::ForceDark, "dark"),
        ] {
            libadwaita::StyleManager::default().set_color_scheme(scheme);
            pump(Duration::from_millis(500));
            let state = if enabled { "on" } else { "off" };
            let status = std::process::Command::new("import")
                .arg("-display")
                .arg(&display)
                .args(["-window", "root"])
                .arg(std::path::Path::new(&dir).join(format!("auto-panels-{state}-{name}.png")))
                .status()
                .expect("import");
            assert!(status.success(), "screenshot failed");
        }
    }
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn the_focus_stays_on_the_panel_when_the_layout_turns_narrow() {
    let (window, _app) = start("narrowfocus", false, 1200);
    wait("listings", &|| !window.is_loading());
    window.focus_active_panel();
    pump(Duration::from_millis(300));
    let focused = || gtk::prelude::GtkWindowExt::focus(&window);
    let in_panel = |focus: &gtk::Widget| {
        focus.ancestor(gtk::ColumnView::static_type()).is_some() || focus.is::<gtk::ColumnView>()
    };
    let before = focused().expect("a focus");
    assert!(in_panel(&before), "{before:?}");
    resize(&window, 640);
    wait("the narrow layout", &|| window.layout().is_narrow());
    pump(Duration::from_millis(500));
    let after = focused().expect("a focus");
    assert!(in_panel(&after), "narrow: {after:?}");
    resize(&window, 1200);
    wait("the wide layout", &|| !window.layout().is_narrow());
    pump(Duration::from_millis(500));
    let after = focused().expect("a focus");
    assert!(in_panel(&after), "wide again: {after:?}");
}

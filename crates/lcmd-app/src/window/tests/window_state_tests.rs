//! GUI tests of remembering the window size and maximized state.
//! Ignored: each must run in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, SessionWindow};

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

fn open_window(id: &str, saved: &SessionWindow) -> (LcmdWindow, libadwaita::Application) {
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = libadwaita::Application::builder()
        .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let directory = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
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
    crate::window::window_state::apply(&window, saved);
    window.present();
    let deadline = Instant::now() + PATIENCE;
    while !window.is_mapped() && Instant::now() < deadline {
        pump(Duration::from_millis(20));
    }
    pump(Duration::from_millis(300));
    (window, app)
}

#[test]
#[ignore = "needs its own process and an X11 display"]
fn a_saved_size_is_applied_and_captured() {
    let saved = SessionWindow {
        width: 1000,
        height: 640,
        ..SessionWindow::default()
    };
    let (window, _app) = open_window("windowstatesize", &saved);
    assert_eq!(window.default_size(), (1000, 640));
    let mut session = lcmd_core::WindowSession::default();
    crate::application::capture_session(&window, &mut session);
    assert_eq!((session.window.width, session.window.height), (1000, 640));
    assert!(!session.window.maximized);
    // A resize is captured too.
    window.set_default_size(900, 600);
    pump(Duration::from_millis(300));
    crate::application::capture_session(&window, &mut session);
    assert_eq!((session.window.width, session.window.height), (900, 600));
}

#[test]
#[ignore = "needs its own process and an X11 display"]
fn silly_saved_sizes_are_clamped() {
    let saved = SessionWindow {
        width: 3,
        height: 4_000_000,
        ..SessionWindow::default()
    };
    let (window, _app) = open_window("windowstateclamp", &saved);
    assert_eq!(
        window.default_size().0,
        i32::try_from(SessionWindow::MIN_SIZE.0).unwrap()
    );
    assert!(window.default_size().1 > 640);
}

#[test]
#[ignore = "needs its own process and an X11 display"]
fn a_saved_size_that_fills_the_screen_is_kept() {
    use gtk::prelude::*;
    libadwaita::init().unwrap();
    let monitor = gtk::gdk::Display::default()
        .unwrap()
        .monitors()
        .item(0)
        .and_downcast::<gtk::gdk::Monitor>()
        .unwrap();
    let allowance = SessionWindow::FRAME_ALLOWANCE;
    let fill = (
        u32::try_from(monitor.geometry().width()).unwrap() - allowance.0,
        u32::try_from(monitor.geometry().height()).unwrap() - allowance.1,
    );
    let saved = SessionWindow {
        width: fill.0,
        height: fill.1,
        ..SessionWindow::default()
    };
    let (window, _app) = open_window("windowstatefill", &saved);
    assert_eq!(
        window.default_size(),
        (
            i32::try_from(fill.0).unwrap(),
            i32::try_from(fill.1).unwrap()
        )
    );
}

#[test]
#[ignore = "needs its own process and an X11 display"]
fn the_maximized_state_is_applied_and_captured() {
    let saved = SessionWindow {
        width: 1000,
        height: 640,
        maximized: true,
        ..SessionWindow::default()
    };
    let (window, _app) = open_window("windowstatemax", &saved);
    // Without a window manager nothing maximizes the window; with one, the
    // request must have been made before the first present.
    let mut session = lcmd_core::WindowSession::default();
    crate::application::capture_session(&window, &mut session);
    assert_eq!(session.window.maximized, window.is_maximized());
    // The normal size survives while maximized.
    assert_eq!((session.window.width, session.window.height), (1000, 640));
}

/// The surface's size and the size of the work area of its monitor (the
/// monitor without the taskbar): what a maximized window covers.
#[cfg(windows)]
fn surface_and_monitor(window: &LcmdWindow) -> ((i32, i32), (i32, i32)) {
    let surface = window.surface().unwrap();
    let hwnd = crate::window::window_state::hwnd(window).unwrap();
    let (_, _, width, height) = lcmd_core::platform::window_placement::work_area(hwnd).unwrap();
    ((surface.width(), surface.height()), (width, height))
}

#[cfg(windows)]
fn small_session() -> SessionWindow {
    SessionWindow {
        width: 650,
        height: 450,
        x: Some(60),
        y: Some(40),
        ..SessionWindow::default()
    }
}

/// Windows maximizes and restores the window itself (system menu, Win+Up and
/// Win+Down, snapping): the window must fill the monitor until it is restored
/// and then come back to its normal size, also after GTK's next layout.
#[cfg(windows)]
#[test]
#[ignore = "needs its own process and an interactive desktop"]
fn the_window_follows_a_maximize_and_restore_by_windows() {
    use lcmd_core::platform::window_placement::system_maximize;
    let (window, _app) = open_window("windowstatesystem", &small_session());
    let hwnd = crate::window::window_state::hwnd(&window).unwrap();
    let (normal, monitor) = surface_and_monitor(&window);
    assert!(
        normal.0 < monitor.0 && normal.1 < monitor.1,
        "{normal:?} {monitor:?}"
    );

    system_maximize(hwnd, true);
    pump(Duration::from_millis(500));
    assert!(window.is_maximized());
    // Any relayout (here a forced one; opening a menu is enough) used to shrink
    // the still maximized window back to its normal size.
    window.queue_resize();
    pump(Duration::from_millis(500));
    assert_eq!(surface_and_monitor(&window).0, monitor);

    system_maximize(hwnd, false);
    pump(Duration::from_millis(500));
    assert!(!window.is_maximized());
    assert_eq!(surface_and_monitor(&window).0, normal);
    assert_eq!(window.default_size(), (650, 450));

    // Maximized by GTK (the title bar button), restored by Windows: the window
    // used to keep the monitor's size (and could not be made smaller).
    window.maximize();
    pump(Duration::from_millis(500));
    assert_eq!(surface_and_monitor(&window).0, monitor);
    system_maximize(hwnd, false);
    pump(Duration::from_millis(500));
    assert!(!window.is_maximized());
    assert_eq!(surface_and_monitor(&window).0, normal);
}

/// A window started maximized comes back at its saved size and position when
/// it is restored, through GTK (the title bar button) and through Windows.
#[cfg(windows)]
#[test]
#[ignore = "needs its own process and an interactive desktop"]
fn a_maximized_start_restores_the_saved_size_and_position() {
    use lcmd_core::platform::window_placement::{get, system_maximize};
    let saved = SessionWindow {
        maximized: true,
        ..small_session()
    };
    let (window, _app) = open_window("windowstatemaxstart", &saved);
    let hwnd = crate::window::window_state::hwnd(&window).unwrap();
    assert!(window.is_maximized());
    let (_, monitor) = surface_and_monitor(&window);
    assert_eq!(surface_and_monitor(&window).0, monitor);
    let placement = get(hwnd).unwrap();
    assert!(placement.maximized);
    assert_eq!((placement.x, placement.y), (60, 40));

    window.unmaximize();
    pump(Duration::from_millis(500));
    assert!(!window.is_maximized());
    let normal = surface_and_monitor(&window).0;
    assert_eq!(normal, (placement.width, placement.height));
    // The normal rectangle includes the client-side shadow around the saved size.
    assert!(normal.0 > 650 && normal.1 > 450, "{normal:?}");
    assert_eq!(window.default_size(), (650, 450));
    let restored = get(hwnd).unwrap();
    assert_eq!((restored.x, restored.y), (60, 40));

    window.maximize();
    pump(Duration::from_millis(500));
    system_maximize(hwnd, false);
    pump(Duration::from_millis(500));
    assert!(!window.is_maximized());
    assert_eq!(surface_and_monitor(&window).0, normal);
    assert_eq!(window.default_size(), (650, 450));
}

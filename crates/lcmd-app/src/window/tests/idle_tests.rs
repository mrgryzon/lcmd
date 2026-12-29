//! GUI tests that an idle main window keeps the GDK frame clock idle (no permanent
//! tick callbacks).
//! Ignored: each must run in its own process on an isolated X11 display.
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Side};

use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    _app: libadwaita::Application,
}

impl Harness {
    /// A freshly started window.
    fn new(id: &str) -> Self {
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
        for (root, tag) in [(&left, "l"), (&right, "r")] {
            std::fs::create_dir_all(root.join("aaa")).unwrap();
            std::fs::write(root.join("aaa").join(format!("inner-{tag}.txt")), "x").unwrap();
            std::fs::write(root.join("zzz.txt"), "x").unwrap();
        }
        std::fs::create_dir_all(directory.join("config")).unwrap();
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        let state = AppState::new(Location::local(&left), Location::local(&right));
        let window = LcmdWindow::new(
            &app,
            state,
            WindowOptions {
                show_parent: true,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1100, 800);
        window.present();
        let harness = Self { window, _app: app };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.wait("both listings", &|| {
            [Side::Left, Side::Right]
                .iter()
                .all(|side| harness.window.panel(*side).entries().len() >= 2)
        });
        harness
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

    /// Runs the main loop for `duration` the way the application does: it
    /// sleeps in the poll until a source is ready (no polling sleep), so the
    /// context switches of the thread count the wake-ups of the loop.
    #[cfg(target_os = "linux")]
    fn pump_blocking(duration: Duration) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + duration;
        glib::timeout_add_local_once(duration, || {});
        while Instant::now() < deadline {
            context.iteration(true);
        }
    }

    fn wait(&self, what: &str, condition: &dyn Fn() -> bool) {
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
}

/// Frame-clock updates during one idle second. A permanent tick callback costs
/// about 55 of them; a blinking cursor a few.
fn idle_frames(window: &LcmdWindow) -> u32 {
    Harness::pump(Duration::from_millis(1500));
    let clock = window.frame_clock().expect("a frame clock");
    let frames = Rc::new(std::cell::Cell::new(0_u32));
    let counter = Rc::clone(&frames);
    let id = clock.connect_update(move |_| counter.set(counter.get() + 1));
    Harness::pump(Duration::from_millis(1000));
    clock.disconnect(id);
    frames.get()
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn an_idle_main_window_keeps_the_frame_clock_idle() {
    let h = Harness::new("idleframes");
    let frames = idle_frames(&h.window);
    assert!(frames <= 5, "{frames} frames in an idle second");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn an_idle_main_window_with_preferences_keeps_the_frame_clock_idle() {
    let h = Harness::new("idleprefs");
    // GTK animates the blinking cursor of the focused search field with the
    // frame clock for `gtk-cursor-blink-timeout` (10 s); that is not ours.
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_cursor_blink(false);
    }
    gtk::prelude::WidgetExt::activate_action(&h.window, "win.preferences", None).unwrap();
    Harness::pump(Duration::from_millis(1000));
    let frames = idle_frames(&h.window);
    assert!(frames <= 5, "{frames} frames in an idle second");
}

#[cfg(embedded_terminal)]
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn an_idle_main_window_with_the_terminal_keeps_the_frame_clock_idle() {
    let h = Harness::new("idleterm");
    gtk::prelude::WidgetExt::activate_action(&h.window, "win.toggle-terminal", None).unwrap();
    Harness::pump(Duration::from_millis(1000));
    let frames = idle_frames(&h.window);
    assert!(frames <= 5, "{frames} frames in an idle second");
}

/// Voluntary context switches of the calling (main) thread so far: one each
/// time it went to sleep in the main loop poll and was woken again.
#[cfg(target_os = "linux")]
fn main_thread_wakeups() -> u64 {
    std::fs::read_to_string("/proc/thread-self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find_map(|line| line.strip_prefix("voluntary_ctxt_switches:"))
                .and_then(|value| value.trim().parse().ok())
        })
        .expect("voluntary_ctxt_switches of the main thread")
}

/// Wake-ups of the main loop during `seconds` of idling, after a settling time.
/// The loop sleeps in `iteration(true)` (no polling sleep as in `pump`), so a
/// repeating timer or a busy source shows up as context switches: the polling
/// timers this guards against (a 15 ms message poll and a 40 ms job-event poll)
/// cost about 91 a second; an idle window needs none besides the end-of-test
/// timer. The bound leaves room for GTK's own housekeeping, theme and portal
/// signals and a loaded CI host.
#[cfg(target_os = "linux")]
fn idle_wakeups(seconds: u64) -> u64 {
    Harness::pump_blocking(Duration::from_millis(1500));
    let before = main_thread_wakeups();
    Harness::pump_blocking(Duration::from_secs(seconds));
    main_thread_wakeups() - before
}

/// Allowed wake-ups in two idle seconds (a fixed window: 0 to 2; polling
/// timers: more than 150).
#[cfg(target_os = "linux")]
const IDLE_WAKEUPS_PER_2_S: u64 = 20;

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn an_idle_main_window_does_not_wake_the_main_loop() {
    let h = Harness::new("idlewake");
    let wakeups = idle_wakeups(2);
    assert!(
        wakeups <= IDLE_WAKEUPS_PER_2_S,
        "{wakeups} main loop wake-ups in two idle seconds"
    );
    drop(h);
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn an_idle_main_window_after_a_folder_size_does_not_wake_the_main_loop() {
    let h = Harness::new("idlewakesize");
    h.window.panel(Side::Left).focus_cursor_row();
    gtk::prelude::WidgetExt::activate_action(&h.window, "win.calc-folder-sizes", None).unwrap();
    Harness::pump(Duration::from_millis(1500));
    let wakeups = idle_wakeups(2);
    assert!(
        wakeups <= IDLE_WAKEUPS_PER_2_S,
        "{wakeups} main loop wake-ups in two idle seconds after a folder size"
    );
}

#[cfg(all(embedded_terminal, target_os = "linux"))]
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn an_idle_main_window_with_the_terminal_does_not_wake_the_main_loop() {
    let h = Harness::new("idlewaketerm");
    gtk::prelude::WidgetExt::activate_action(&h.window, "win.toggle-terminal", None).unwrap();
    Harness::pump(Duration::from_millis(1500));
    let wakeups = idle_wakeups(2);
    assert!(
        wakeups <= IDLE_WAKEUPS_PER_2_S,
        "{wakeups} main loop wake-ups in two idle seconds with the terminal"
    );
}

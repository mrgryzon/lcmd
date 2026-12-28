//! Remembering the main window between runs: its normal (unmaximized) size,
//! whether it was maximized and, on Windows, where it was.
//!
//! Wayland and X11 offer no way to place a window (GTK 4 has no API for it), so
//! there only the size and the maximized state come back; a window manager
//! that tiles windows (niri, sway) decides the size itself, so a tiled window
//! does not update the saved size and a start never forces a tiled layout.
//! A fullscreen window is saved and restored as maximized, except while the
//! viewer shows an image in full screen: then the state from before counts.

use std::cell::Cell;

use gtk::prelude::*;
use lcmd_core::session::SessionWindow;

use crate::window::LcmdWindow;

/// What the window needs to remember between its close request and the
/// shutdown of the application.
#[derive(Default)]
pub(crate) struct State {
    closing: Cell<Option<Snapshot>>,
    /// While the inline viewer is in full screen: whether the window was
    /// large before.
    large_before_viewer: Cell<Option<bool>>,
    /// Windows: set while GTK lays the window out for a request of its own
    /// (`gdk_toplevel_present` emits `compute-size` before it changes the
    /// window's state), cleared before the next main loop iteration.
    #[cfg(windows)]
    gtk_request: Cell<bool>,
    /// Windows: whether the layout GDK last got from GTK was maximized.
    #[cfg(windows)]
    layout_maximized: Cell<bool>,
}

fn tiled(window: &LcmdWindow) -> bool {
    use gtk::gdk::ToplevelState as S;
    window
        .surface()
        .and_then(|surface| surface.downcast::<gtk::gdk::Toplevel>().ok())
        .is_some_and(|toplevel| {
            toplevel.state().intersects(
                S::TILED | S::TOP_TILED | S::RIGHT_TILED | S::BOTTOM_TILED | S::LEFT_TILED,
            )
        })
}

fn is_large(window: &LcmdWindow) -> bool {
    window
        .imp_state()
        .large_before_viewer
        .get()
        .unwrap_or_else(|| window.is_maximized() || window.is_fullscreen())
}

/// The inline viewer went full screen (`Some` with whether the window was
/// maximized or full screen before) or left it (`None`).
pub(crate) fn set_viewer_full_screen(window: &LcmdWindow, large_before: Option<bool>) {
    window.imp_state().large_before_viewer.set(large_before);
}

/// Applies the saved size and maximized state; call before the first `present`.
pub(crate) fn apply(window: &LcmdWindow, saved: &SessionWindow) {
    let (width, height) = saved.clamped_size();
    window.set_default_size(
        i32::try_from(width).unwrap_or(i32::MAX),
        i32::try_from(height).unwrap_or(i32::MAX),
    );
    fit_saved_to_monitors(window, saved.position());
    if saved.maximized {
        maximize_at_start(window);
    }
    #[cfg(windows)]
    if let Some((x, y)) = saved.position() {
        window.connect_realize(move |window| restore_position(window, x, y));
    }
}

fn gdk_monitors() -> Vec<gtk::gdk::Monitor> {
    let Some(display) = gtk::gdk::Display::default() else {
        return Vec::new();
    };
    let list = display.monitors();
    (0..list.n_items())
        .filter_map(|i| list.item(i)?.downcast::<gtk::gdk::Monitor>().ok())
        .collect()
}

fn logical_size(monitor: &gtk::gdk::Monitor) -> (u32, u32) {
    let geometry = monitor.geometry();
    (
        u32::try_from(geometry.width()).unwrap_or(0),
        u32::try_from(geometry.height()).unwrap_or(0),
    )
}

fn set_size(window: &LcmdWindow, size: (u32, u32)) {
    window.set_default_size(
        i32::try_from(size.0).unwrap_or(i32::MAX),
        i32::try_from(size.1).unwrap_or(i32::MAX),
    );
}

/// The window's default size as a pair, the template's when it is not set.
fn current_size(window: &LcmdWindow) -> (u32, u32) {
    let (width, height) = window.default_size();
    match (u32::try_from(width), u32::try_from(height)) {
        (Ok(width @ 1..), Ok(height @ 1..)) => (width, height),
        _ => (1280, 800),
    }
}

/// Shrinks the default size of a fresh window to the first monitor the display
/// lists (the primary one on Windows), keeping a generous margin free, so that
/// a window never reaches past the screen, whatever the scaling. Call before
/// the first `present`. The maximized state is not touched.
pub(crate) fn fit_to_monitor(window: &LcmdWindow) {
    let Some(monitor) = gdk_monitors().into_iter().next() else {
        return;
    };
    let size = current_size(window);
    let fitted = lcmd_core::session::fit_to_monitor(
        size,
        logical_size(&monitor),
        SessionWindow::MONITOR_MARGIN,
    );
    if fitted != size {
        set_size(window, fitted);
    }
}

/// Shrinks a restored size only when it does not fit the monitor the window
/// opens on: the one holding the saved `position` (Windows, where the position
/// comes back), else the largest one, so that a size that fits some monitor
/// stays as the user left it.
fn fit_saved_to_monitors(window: &LcmdWindow, position: Option<(i32, i32)>) {
    let monitors = gdk_monitors();
    // The saved position is in device pixels, the geometry in logical ones.
    let holding = position.filter(|_| cfg!(windows)).and_then(|(x, y)| {
        monitors.iter().find(|monitor| {
            let g = monitor.geometry();
            let scale = monitor.scale_factor();
            (g.x() * scale..(g.x() + g.width()) * scale).contains(&x)
                && (g.y() * scale..(g.y() + g.height()) * scale).contains(&y)
        })
    });
    let sizes: Vec<(u32, u32)> = match holding {
        Some(monitor) => vec![logical_size(monitor)],
        None => monitors.iter().map(logical_size).collect(),
    };
    let size = current_size(window);
    let fitted =
        lcmd_core::session::fit_saved_to_monitors(size, &sizes, SessionWindow::FRAME_ALLOWANCE);
    if fitted != size {
        set_size(window, fitted);
    }
}

/// What was read from the window: kept at close, because by the time the
/// application shuts down the window is gone.
#[derive(Clone, Copy)]
struct Snapshot {
    maximized: bool,
    /// `None` while the window is tiled (the window manager chose the size).
    size: Option<(u32, u32)>,
    position: Option<(i32, i32)>,
}

fn read(window: &LcmdWindow) -> Snapshot {
    let large = is_large(window);
    let size = (!tiled(window)).then(|| {
        let size = window.default_size();
        (
            u32::try_from(size.0).unwrap_or(0),
            u32::try_from(size.1).unwrap_or(0),
        )
    });
    #[cfg(windows)]
    let position = placement(window).map(|placement| (placement.x, placement.y));
    #[cfg(not(windows))]
    let position = None;
    Snapshot {
        maximized: large,
        size,
        position,
    }
}

/// Remembers the window's state; call from the close request, while the
/// window still has its surface.
pub(crate) fn note_closing(window: &LcmdWindow) {
    window.imp_state().closing.set(Some(read(window)));
}

/// Maximizes the window as it is shown.
///
/// On Windows GDK (GTK 4.24) sizes a window that is maximized before it is
/// shown without its client-side shadow (`GtkWindow` drops the shadow as soon
/// as it is asked to maximize) and then shows it with `SW_MAXIMIZE`, so Windows
/// keeps that smaller rectangle as the one to restore to: unmaximized, the
/// window shrank by the shadow (50 px). Maximizing it from the first `map`,
/// which runs after GDK has shown the window at its normal size but before the
/// first frame is drawn, keeps the right rectangle and shows no normal-sized
/// frame.
fn maximize_at_start(window: &LcmdWindow) {
    #[cfg(not(windows))]
    window.maximize();
    #[cfg(windows)]
    {
        let pending = std::rc::Rc::new(Cell::new(true));
        window.connect_map(move |window| {
            if pending.replace(false) {
                window.maximize();
            }
        });
    }
}

/// Keeps GDK in step when Windows itself maximizes or restores the window (the
/// system menu, Win+Up/Down, snapping, the taskbar, `SC_MAXIMIZE`): a no-op
/// elsewhere.
///
/// GDK's Win32 backend (GTK 4.24) sizes the window by the layout of the last
/// `gdk_toplevel_present`, which only GTK's own maximize and unmaximize update.
/// A window GTK maximized and Windows restored is therefore held at the size
/// of the monitor and cannot be made smaller; a window Windows maximized and
/// GTK did not is shrunk back to its normal size, still maximized, at its next
/// relayout (opening a menu is enough). Repeating the change through GTK
/// updates that layout.
pub(crate) fn follow_system_changes(window: &LcmdWindow) {
    #[cfg(not(windows))]
    let _ = window;
    #[cfg(windows)]
    {
        window.connect_realize(|window| {
            let Some(toplevel) = window
                .surface()
                .and_then(|surface| surface.downcast::<gtk::gdk::Toplevel>().ok())
            else {
                return;
            };
            let weak = window.downgrade();
            toplevel.connect_compute_size(move |_, _| {
                let Some(window) = weak.upgrade() else { return };
                if !window.imp_state().gtk_request.replace(true) {
                    let weak = window.downgrade();
                    glib::idle_add_local_full(glib::Priority::HIGH, move || {
                        if let Some(window) = weak.upgrade() {
                            window.imp_state().gtk_request.set(false);
                        }
                        glib::ControlFlow::Break
                    });
                }
            });
        });
        window.connect_maximized_notify(|window| {
            let state = window.imp_state();
            if state.gtk_request.get() {
                state.layout_maximized.set(window.is_maximized());
                return;
            }
            // A minimized window is not zoomed: GDK reports it unmaximized.
            if minimized(window) {
                return;
            }
            // Restored: before GDK's next layout, which would hold the window
            // at the monitor size. Maximized: after it, once the window has
            // its maximized size.
            let priority = if window.is_maximized() {
                glib::Priority::DEFAULT_IDLE
            } else {
                glib::Priority::HIGH
            };
            // Where Windows put the window (snapped to half the screen, say),
            // before GDK's next layout changes it.
            let placed = hwnd(window).and_then(lcmd_core::platform::window_placement::rect);
            let window = window.clone();
            glib::idle_add_local_full(priority, move || {
                resync(&window, placed);
                glib::ControlFlow::Break
            });
        });
    }
}

/// Repeats the window's maximized state through GTK when GDK's layout differs;
/// a restored window is put back where Windows `placed` it.
#[cfg(windows)]
fn resync(window: &LcmdWindow, placed: Option<(i32, i32, i32, i32)>) {
    use lcmd_core::platform::window_placement as win32;
    let maximized = window.is_maximized();
    let state = window.imp_state();
    if !window.is_mapped() || minimized(window) || state.layout_maximized.get() == maximized {
        return;
    }
    state.layout_maximized.set(maximized);
    if maximized {
        // GDK first sizes the window to its default size: make that the
        // maximized size for the call, or the window flashes smaller.
        let normal = window.default_size();
        window.set_default_size(window.width(), window.height());
        window.maximize();
        window.set_default_size(normal.0, normal.1);
    } else {
        // GTK sizes the window to its default (normal) size.
        window.unmaximize();
        if let (Some(hwnd), Some(placed)) = (hwnd(window), placed)
            && win32::rect(hwnd) != Some(placed)
        {
            win32::set_rect(hwnd, placed);
        }
    }
}

#[cfg(windows)]
fn minimized(window: &LcmdWindow) -> bool {
    window
        .surface()
        .and_then(|surface| surface.downcast::<gtk::gdk::Toplevel>().ok())
        .is_some_and(|toplevel| {
            toplevel
                .state()
                .contains(gtk::gdk::ToplevelState::MINIMIZED)
        })
}

/// Copies the window's size, maximized state and position into `saved`.
pub(crate) fn capture(window: &LcmdWindow, saved: &mut SessionWindow) {
    let snapshot = if window.surface().is_some() {
        read(window)
    } else {
        window
            .imp_state()
            .closing
            .get()
            .unwrap_or_else(|| read(window))
    };
    saved.maximized = snapshot.maximized;
    if let Some(size) = snapshot.size {
        (saved.width, saved.height) = size;
        (saved.width, saved.height) = saved.clamped_size();
    }
    if let Some((x, y)) = snapshot.position {
        saved.x = Some(x);
        saved.y = Some(y);
    }
}

/// Windows: brings a window that a second `lcmd.exe` asked for to the front,
/// which GTK's `present` does not do there.
#[cfg(windows)]
pub(crate) fn raise(window: &LcmdWindow) {
    if let Some(hwnd) = hwnd(window) {
        lcmd_core::platform::window_placement::bring_to_front(hwnd);
    }
}

#[cfg(windows)]
pub(crate) fn hwnd(window: &LcmdWindow) -> Option<isize> {
    let surface = window.surface()?;
    let surface = surface.downcast::<gdk4_win32::Win32Surface>().ok()?;
    Some(surface.handle().0 as isize)
}

#[cfg(windows)]
fn placement(window: &LcmdWindow) -> Option<lcmd_core::platform::window_placement::Placement> {
    lcmd_core::platform::window_placement::get(hwnd(window)?)
}

/// Moves the not yet shown window to the saved position, unless that is off
/// every monitor (a monitor that is gone): then the system picks the place.
#[cfg(windows)]
fn restore_position(window: &LcmdWindow, x: i32, y: i32) {
    use lcmd_core::platform::window_placement as placement;
    let Some(hwnd) = hwnd(window) else { return };
    let width = placement::get(hwnd).map_or(0, |current| current.width);
    if placement::is_on_a_monitor(x, y, width) {
        placement::move_normal_to(hwnd, x, y);
    }
}

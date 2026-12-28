//! The placement of a top-level window on Windows (`GetWindowPlacement` /
//! `SetWindowPlacement`): GTK 4 has no API for a window's position, and the
//! placement carries the position of the *normal* (unmaximized) window, which
//! is what a session must remember, together with the maximized state.
//!
//! The window is given as the integer value of its `HWND`, so callers need no
//! Win32 types.

use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromRect,
    MonitorFromWindow,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetWindowPlacement, GetWindowRect, SW_MAXIMIZE, SW_RESTORE, SW_SHOWMAXIMIZED, SWP_NOACTIVATE,
    SWP_NOZORDER, SetForegroundWindow, SetWindowPlacement, SetWindowPos, ShowWindow,
    WINDOWPLACEMENT,
};

/// The height of the strip at the top of a window (its title bar) that must be
/// on a monitor for a saved position to count as reachable.
const TITLE_STRIP: i32 = 40;

/// A window's normal rectangle (in workspace coordinates, like Win32) and
/// whether it is maximized.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placement {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub maximized: bool,
}

fn empty() -> WINDOWPLACEMENT {
    // SAFETY: `WINDOWPLACEMENT` is plain data; all-zero is a valid value.
    let mut placement: WINDOWPLACEMENT = unsafe { std::mem::zeroed() };
    placement.length = u32::try_from(size_of::<WINDOWPLACEMENT>()).unwrap_or(0);
    placement
}

fn query(hwnd: isize) -> Option<WINDOWPLACEMENT> {
    let mut placement = empty();
    // SAFETY: `placement` is a valid, initialized `WINDOWPLACEMENT` with its
    // `length` set; an invalid window handle makes the call fail, not crash.
    let ok = unsafe { GetWindowPlacement(hwnd as HWND, &raw mut placement) };
    (ok != 0).then_some(placement)
}

/// The placement of the window, or `None` for an invalid handle.
#[must_use]
pub fn get(hwnd: isize) -> Option<Placement> {
    let placement = query(hwnd)?;
    let rect = placement.rcNormalPosition;
    Some(Placement {
        x: rect.left,
        y: rect.top,
        width: rect.right - rect.left,
        height: rect.bottom - rect.top,
        maximized: placement.showCmd == SW_SHOWMAXIMIZED as u32,
    })
}

/// Brings the window to the front and gives it the keyboard. Windows allows
/// this only to the foreground process or one it passed that right to
/// (`AllowSetForegroundWindow`); otherwise the taskbar button flashes.
pub fn bring_to_front(hwnd: isize) {
    // SAFETY: the function takes a handle by value; an invalid one fails.
    unsafe { SetForegroundWindow(hwnd as HWND) };
}

/// Whether the top strip of a window at `x`, `y` (`width` wide) lies on a
/// monitor that is connected now.
#[must_use]
pub fn is_on_a_monitor(x: i32, y: i32, width: i32) -> bool {
    let rect = RECT {
        left: x,
        top: y,
        right: x.saturating_add(width.max(1)),
        bottom: y.saturating_add(TITLE_STRIP),
    };
    // SAFETY: `rect` is a valid `RECT`; the function only reads it.
    let monitor = unsafe { MonitorFromRect(&raw const rect, MONITOR_DEFAULTTONULL) };
    !monitor.is_null()
}

/// Moves the window's normal rectangle to `x`, `y`, keeping its current size
/// and show state (so a window that is not yet shown stays hidden and one
/// that is maximized stays maximized). Returns whether it was applied.
pub fn move_normal_to(hwnd: isize, x: i32, y: i32) -> bool {
    let Some(mut placement) = query(hwnd) else {
        return false;
    };
    let rect = placement.rcNormalPosition;
    placement.rcNormalPosition = RECT {
        left: x,
        top: y,
        right: x.saturating_add(rect.right - rect.left),
        bottom: y.saturating_add(rect.bottom - rect.top),
    };
    // SAFETY: `placement` is a valid `WINDOWPLACEMENT` obtained from
    // `GetWindowPlacement` with only the rectangle changed.
    unsafe { SetWindowPlacement(hwnd as HWND, &raw const placement) != 0 }
}

/// Maximizes (`true`) or restores the window the way Windows does for the
/// system menu, Win+Up/Down or snapping (`ShowWindow`), bypassing the toolkit;
/// tests use it to check that the window follows such changes.
pub fn system_maximize(hwnd: isize, maximize: bool) {
    let command = if maximize { SW_MAXIMIZE } else { SW_RESTORE };
    // SAFETY: `ShowWindow` takes any handle; an invalid one makes it fail.
    unsafe { ShowWindow(hwnd as HWND, command) };
}

/// The window's current rectangle (screen coordinates): `(x, y, width, height)`.
#[must_use]
pub fn rect(hwnd: isize) -> Option<(i32, i32, i32, i32)> {
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: `rect` is a valid `RECT` to write to; an invalid window handle
    // makes the call fail.
    let ok = unsafe { GetWindowRect(hwnd as HWND, &raw mut rect) };
    (ok != 0).then_some((
        rect.left,
        rect.top,
        rect.right - rect.left,
        rect.bottom - rect.top,
    ))
}

/// Moves and sizes the window to `(x, y, width, height)` (screen coordinates)
/// without activating it. Returns whether it was applied.
pub fn set_rect(hwnd: isize, (x, y, width, height): (i32, i32, i32, i32)) -> bool {
    // SAFETY: plain values; an invalid window handle makes the call fail.
    unsafe {
        SetWindowPos(
            hwnd as HWND,
            std::ptr::null_mut(),
            x,
            y,
            width,
            height,
            SWP_NOACTIVATE | SWP_NOZORDER,
        ) != 0
    }
}

/// The work area of the monitor the window is on (the monitor without the
/// taskbar and other docked bars): `(x, y, width, height)` in screen
/// coordinates. A maximized window covers exactly this.
#[must_use]
pub fn work_area(hwnd: isize) -> Option<(i32, i32, i32, i32)> {
    // SAFETY: plain value; an invalid handle yields the nearest monitor.
    let monitor = unsafe { MonitorFromWindow(hwnd as HWND, MONITOR_DEFAULTTONEAREST) };
    if monitor.is_null() {
        return None;
    }
    // SAFETY: `MONITORINFO` is plain data; all-zero is a valid value.
    let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
    info.cbSize = u32::try_from(size_of::<MONITORINFO>()).unwrap_or(0);
    // SAFETY: `info` is a valid `MONITORINFO` with `cbSize` set; `monitor` is
    // a handle returned just above.
    let ok = unsafe { GetMonitorInfoW(monitor, &raw mut info) };
    let work = info.rcWork;
    (ok != 0).then_some((
        work.left,
        work.top,
        work.right - work.left,
        work.bottom - work.top,
    ))
}

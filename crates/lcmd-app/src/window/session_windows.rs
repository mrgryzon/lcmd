//! Which main windows are open, which one was used last and what the window
//! closed last looked like: what saving the session of several windows needs
//! ([`lcmd_core::Session::record_quit`] decides what is written).
//!
//! Closing a window while others remain only remembers its state here; the
//! session file is written when the application quits, and now and then while
//! it runs ([`session_autosave`]). The window closed last is the
//! one a start restores by default.

use std::cell::RefCell;

use gtk::prelude::*;
use lcmd_core::{Session, WindowSession};

use crate::window::{LcmdWindow, session_autosave};

thread_local! {
    /// The main windows that are open, oldest first.
    static OPEN: RefCell<Vec<glib::WeakRef<LcmdWindow>>> = const { RefCell::new(Vec::new()) };
    /// The main window that was active most recently.
    static LAST_ACTIVE: RefCell<Option<glib::WeakRef<LcmdWindow>>> = const { RefCell::new(None) };
    /// The state of the window closed most recently, whether or not others remain.
    static CLOSED_LAST: RefCell<Option<WindowSession>> = const { RefCell::new(None) };
}

/// Starts tracking `window`: it counts as open until it is closed.
pub(crate) fn track(window: &LcmdWindow) {
    OPEN.with_borrow_mut(|open| {
        open.retain(|weak| weak.upgrade().is_some());
        open.push(window.downgrade());
    });
    LAST_ACTIVE.with_borrow_mut(|last| *last = Some(window.downgrade()));
    window.connect_is_active_notify(|window| {
        if window.is_active() {
            LAST_ACTIVE.with_borrow_mut(|last| *last = Some(window.downgrade()));
            // The window used last is the one a start restores.
            session_autosave::changed();
            // Another program may have removed files of a results list.
            crate::panel::results_check::activated(window);
        }
    });
    window.connect_close_request(|window| {
        closed(window);
        glib::Propagation::Proceed
    });
    window.connect_destroy(closed);
    session_autosave::changed();
}

/// The window is closed (or destroyed): it no longer counts as open and its
/// state is kept as the one of the window closed last.
fn closed(window: &LcmdWindow) {
    let was_open = OPEN.with_borrow_mut(|open| {
        let before = open.len();
        open.retain(|weak| weak.upgrade().is_some_and(|other| other != *window));
        open.len() != before
    });
    if was_open {
        let state = crate::application::capture_window(window, &window.session_base());
        CLOSED_LAST.with_borrow_mut(|closed| *closed = Some(state));
        session_autosave::changed();
    }
}

/// The open main windows, oldest first.
pub(crate) fn open_windows() -> Vec<LcmdWindow> {
    OPEN.with_borrow(|open| open.iter().filter_map(glib::WeakRef::upgrade).collect())
}

/// The main window that was used last and is still open.
pub(crate) fn last_active() -> Option<LcmdWindow> {
    let last = LAST_ACTIVE
        .with_borrow(|last| last.as_ref().and_then(glib::WeakRef::upgrade))
        .filter(|window| open_windows().contains(window));
    last.or_else(|| open_windows().pop())
}

/// The main window that was active most recently, open or not: what the
/// application-wide state (layout, view modes, histories) is saved from.
pub(crate) fn last_used() -> Option<LcmdWindow> {
    LAST_ACTIVE.with_borrow(|last| last.as_ref().and_then(glib::WeakRef::upgrade))
}

/// Writes the windows into `session` at the end of a run: the windows still
/// open, the one used last as the one to restore by default, or when none is
/// open any more the window closed last.
pub(crate) fn record_quit(session: &mut Session) {
    let open = open_windows();
    let active = last_active()
        .and_then(|active| open.iter().position(|window| *window == active))
        .unwrap_or_default();
    let states = open
        .iter()
        .map(|window| crate::application::capture_window(window, &window.session_base()))
        .collect();
    let closed = CLOSED_LAST.with_borrow(Clone::clone);
    session.record_quit(states, active, closed);
}

//! The logout inhibitor: while closing lcmd would lose something (what the
//! question of [`quit`](crate::window::quit) says, in a few words), the desktop's session
//! manager is told, so that a logout says so before it goes on. GNOME does not
//! close the windows first, and would else end a copy without a word.
//!
//! GTK talks to the session manager (`org.gnome.SessionManager`, the Inhibit
//! portal in a sandbox); without one [`gtk_application_inhibit`] does nothing.
//! On Windows nothing is taken.
//!
//! For a desktop that asks nobody, a lock of systemd-logind goes with it while
//! jobs run ([`shutdown`](crate::window::shutdown)).
//!
//! [`gtk_application_inhibit`]: gtk::prelude::GtkApplicationExt::inhibit

use std::cell::{Cell, RefCell};
use std::time::Duration;

use gtk::prelude::*;

use crate::window::{quit, session_windows};

/// How long something has to be there before it is worth telling: most jobs
/// and programs in the terminal end sooner.
const DELAY: Duration = Duration::from_secs(1);
/// How soon a held inhibitor follows a change. Not at once: a program that
/// prints without a pause reports a change with every piece of output.
const FOLLOW: Duration = Duration::from_millis(200);

thread_local! {
    /// The inhibitor held: GTK's cookie (0 when nobody took it) and what it
    /// says.
    static HELD: RefCell<Option<(u32, String)>> = const { RefCell::new(None) };
    /// Set while a look at what would be lost waits to run.
    static DUE: Cell<bool> = const { Cell::new(false) };
}

/// Follows the windows of `application` and the end of its session.
pub(crate) fn install(application: &libadwaita::Application) {
    // A window closed for good takes its terminal and unsaved work with it.
    application.connect_window_removed(|_, _| changed());
    // The session is about to end: no time left to wait.
    application.connect_query_end(|_| update());
}

/// What would be lost may have changed: jobs, the output of a terminal (which
/// is how a program is seen to start and end), unsaved or unapplied edits.
pub(crate) fn changed() {
    if cfg!(windows) || DUE.replace(true) {
        return;
    }
    // Given back and reworded soon; taken only for what lasts.
    let held = HELD.with_borrow(Option::is_some);
    glib::timeout_add_local_once(if held { FOLLOW } else { DELAY }, || {
        DUE.set(false);
        update();
    });
}

/// Takes, rewords or gives back the inhibitor to match what is there now.
fn update() {
    if cfg!(windows) {
        return;
    }
    let windows = session_windows::open_windows();
    #[cfg(target_os = "linux")]
    crate::window::shutdown::follow(
        windows
            .first()
            .is_some_and(|window| window.operations().job_count() > 0),
    );
    let reason = windows.first().and_then(quit::summary);
    let held = HELD.with_borrow(|held| held.as_ref().map(|(_, reason)| reason.clone()));
    if reason == held {
        return;
    }
    let Some(application) = gio::Application::default().and_downcast::<gtk::Application>() else {
        return;
    };
    // The new one first, so that a logout that waits never sees none.
    let new = reason.map(|reason| {
        let cookie = application.inhibit(
            None::<&gtk::Window>,
            gtk::ApplicationInhibitFlags::LOGOUT,
            Some(&reason),
        );
        (cookie, reason)
    });
    if let Some((cookie, _)) = HELD.replace(new)
        && cookie != 0
    {
        application.uninhibit(cookie);
    }
}

/// What the inhibitor says, while one is held (also when there is no session
/// manager to take it).
#[cfg(all(test, not(windows)))]
pub(crate) fn held_reason() -> Option<String> {
    HELD.with_borrow(|held| held.as_ref().map(|(_, reason)| reason.clone()))
}

//! Saving the session while lcmd runs, not only when it quits: a kill, a crash
//! or a signal would otherwise lose every tab, mark and history change since
//! the start.
//!
//! A change arms one timer of [`SAVE_AFTER`]; when it fires, the session is
//! written if it differs from what was written last. Without a change there is
//! no timer and nothing wakes up. The text is made and written on a thread of
//! its own (100,000 marks take a while), and the save of a quit waits for it
//! and cannot be written over ([`lcmd_core::PendingSave`]).

use std::cell::{Cell, RefCell};
use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::SessionStore;

use crate::window::{LcmdWindow, session_windows};

/// The longest a change waits to be written, and the shortest time between two
/// of these writes.
const SAVE_AFTER: Duration = Duration::from_mins(5);

thread_local! {
    static STORE: RefCell<Option<SessionStore>> = const { RefCell::new(None) };
    static TIMER: RefCell<Option<glib::SourceId>> = const { RefCell::new(None) };
    static DELAY: Cell<Duration> = const { Cell::new(SAVE_AFTER) };
    static WATCHING: Cell<bool> = const { Cell::new(false) };
}

/// Keeps `store` for the saves of this run.
pub(crate) fn install(store: SessionStore) {
    STORE.with_borrow_mut(|held| *held = Some(store));
    watch_input();
}

/// Sets the time a change waits.
#[cfg(test)]
pub(crate) fn set_delay(delay: Duration) {
    DELAY.set(delay);
}

/// Whether a save is waiting for its time.
#[cfg(test)]
pub(crate) fn is_armed() -> bool {
    TIMER.with_borrow(Option::is_some)
}

/// Something the session keeps may have changed.
pub(crate) fn changed() {
    if STORE.with(|store| store.try_borrow().is_ok_and(|store| store.is_none())) {
        return;
    }
    TIMER.with_borrow_mut(|timer| {
        if timer.is_none() {
            *timer = Some(glib::timeout_add_local_once(DELAY.get(), || {
                TIMER.with_borrow_mut(Option::take);
                save_due();
            }));
        }
    });
}

/// The timer fired: takes the session here and writes it on another thread.
fn save_due() {
    // Not while the application is on its way out, or has no window to read.
    if crate::window::quit::quitting() {
        return;
    }
    let Some(source) = session_windows::last_used()
        .filter(|window| session_windows::open_windows().contains(window))
        .or_else(session_windows::last_active)
    else {
        return;
    };
    let pending = STORE.with_borrow_mut(|store| {
        store.as_mut().map(|store| {
            collect(store, &source);
            store.prepare_save()
        })
    });
    if let Some(pending) = pending {
        std::thread::spawn(move || {
            if let Err(error) = pending.write_if_changed() {
                eprintln!("Could not save session: {error}");
            }
        });
    }
}

/// Writes the session now, on this thread, from the windows that are open or,
/// with none left, the window closed last. `fallback` is the window the
/// application-wide histories come from when none was ever active.
pub(crate) fn save_now(fallback: &LcmdWindow) {
    let source = session_windows::last_used().unwrap_or_else(|| fallback.clone());
    STORE.with_borrow_mut(|store| {
        if let Some(store) = store.as_mut() {
            collect(store, &source);
            if let Err(error) = store.save() {
                eprintln!("Could not save session: {error}");
            }
        }
    });
}

/// The save of the quit: [`save_now`], and nothing is saved after it.
pub(crate) fn finish(fallback: &LcmdWindow) {
    save_now(fallback);
    if let Some(timer) = TIMER.with_borrow_mut(Option::take) {
        timer.remove();
    }
    STORE.with_borrow_mut(Option::take);
}

/// Puts what the windows and the application remember into the store: the
/// windows, and from `source` the histories they share.
fn collect(store: &mut SessionStore, source: &LcmdWindow) {
    let session = store.session_mut();
    session_windows::record_quit(session);
    crate::tools::multi_rename_split::dump(&mut session.multi_rename);
    let histories = &mut session.dialog_histories;
    histories.patterns = source.pattern_history();
    if let Some(search) = crate::search::search_form::dump_prefs() {
        histories.extra.insert("search".to_owned(), search);
    }
    histories.copy_targets = source.operations().history();
    histories.unpack_targets = source.operations().unpack_history();
    histories.pack_targets = source.operations().pack_history();
    session.cloud_connections =
        crate::network::cloud::remembered(session, &source.config_snapshot().network.locations);
}

/// Histories and layout change without a message of the store: a released key
/// or button in any window counts as a change too. Nothing is written when it
/// turns out that none was made.
fn watch_input() {
    if WATCHING.replace(true) {
        return;
    }
    let toplevels = gtk::Window::toplevels();
    let watched = RefCell::new(Vec::<glib::WeakRef<gtk::Window>>::new());
    let watch = move |toplevels: &gio::ListModel| {
        let mut watched = watched.borrow_mut();
        watched.retain(|weak| weak.upgrade().is_some());
        for window in (0..toplevels.n_items())
            .filter_map(|index| toplevels.item(index).and_downcast::<gtk::Window>())
        {
            if watched
                .iter()
                .any(|weak| weak.upgrade().as_ref() == Some(&window))
            {
                continue;
            }
            watched.push(window.downgrade());
            let input = gtk::EventControllerLegacy::new();
            input.set_propagation_phase(gtk::PropagationPhase::Capture);
            input.connect_event(|_, event| {
                if matches!(
                    event.event_type(),
                    gtk::gdk::EventType::KeyRelease
                        | gtk::gdk::EventType::ButtonRelease
                        | gtk::gdk::EventType::TouchEnd
                ) {
                    changed();
                }
                glib::Propagation::Proceed
            });
            window.add_controller(input);
            window.connect_default_width_notify(|_| changed());
            window.connect_default_height_notify(|_| changed());
            window.connect_maximized_notify(|_| changed());
        }
    };
    watch(&toplevels);
    toplevels.connect_items_changed(move |model, _, _, added| {
        if added > 0 {
            watch(model);
        }
    });
}

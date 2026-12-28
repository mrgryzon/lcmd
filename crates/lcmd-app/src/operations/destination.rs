//! Looking at the destination typed in a dialog off the main thread: it may
//! name a share of a computer that is off, or a mount that does not answer,
//! and the window goes on answering meanwhile.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use adw::prelude::*;
use gtk::prelude::*;
use libadwaita as adw;

use crate::places::navigation::{LOCAL_ANSWER, answer_within, start_pulsing};

/// While set, the lookups of the dialogs do not answer (a share of a computer
/// that is off, for tests).
#[cfg(test)]
pub(crate) static HOLD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn held() {
    #[cfg(test)]
    while HOLD.load(std::sync::atomic::Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The confirmation of one dialog. A disk answers before the button handler
/// returns; anything slower is waited for with the buttons off and the path
/// field pulsing. Closing the dialog or editing the path gives the wait up.
#[derive(Clone)]
pub(super) struct Confirmation(Rc<State>);

struct State {
    entry: glib::WeakRef<gtk::Entry>,
    buttons: Vec<glib::WeakRef<gtk::Button>>,
    waiting: Cell<bool>,
    request: Cell<u64>,
    closed: Cell<bool>,
}

impl State {
    fn stop_waiting(&self) {
        if !self.waiting.replace(false) {
            return;
        }
        for button in self.buttons.iter().filter_map(glib::WeakRef::upgrade) {
            button.set_sensitive(true);
        }
        if let Some(entry) = self.entry.upgrade() {
            // A change of the fraction ends the pulsing and hides the bar;
            // setting the zero it already has would do neither.
            entry.set_progress_fraction(1.0);
            entry.set_progress_fraction(0.0);
        }
    }

    fn give_up(&self) {
        self.request.set(self.request.get() + 1);
        self.stop_waiting();
    }
}

impl Confirmation {
    /// `entry` is the path field, `buttons` those that confirm. Connect the
    /// other handlers of `entry` afterwards: they decide the buttons' state.
    pub(super) fn new(dialog: &adw::Dialog, entry: &gtk::Entry, buttons: &[&gtk::Button]) -> Self {
        let state = Rc::new(State {
            entry: entry.downgrade(),
            buttons: buttons.iter().map(|button| button.downgrade()).collect(),
            waiting: Cell::new(false),
            request: Cell::new(0),
            closed: Cell::new(false),
        });
        let closed = Rc::clone(&state);
        dialog.connect_closed(move |_| {
            closed.closed.set(true);
            closed.give_up();
        });
        let edited = Rc::clone(&state);
        entry.connect_changed(move |_| edited.give_up());
        Self(state)
    }

    /// Gives up a wait: what was confirmed has changed.
    pub(super) fn give_up(&self) {
        self.0.give_up();
    }

    /// Runs `work` off the main thread and then `done` with its result, unless
    /// the dialog is gone or the path was edited meanwhile. Ignored while an
    /// earlier confirmation is still waited for.
    pub(super) fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
        done: impl FnOnce(T) + 'static,
    ) {
        let state = Rc::clone(&self.0);
        if state.waiting.get() || state.closed.get() {
            return;
        }
        let request = state.request.get();
        let deferred = Rc::new(Cell::new(false));
        let late = Rc::clone(&deferred);
        let finished = Rc::clone(&state);
        let answered = answer_within(
            LOCAL_ANSWER,
            move || {
                held();
                work()
            },
            move |result| {
                let gone = late.get()
                    && !finished
                        .entry
                        .upgrade()
                        .is_some_and(|entry| entry.is_mapped());
                if finished.closed.get() || finished.request.get() != request {
                    return;
                }
                finished.stop_waiting();
                if !gone {
                    done(result);
                }
            },
        );
        if answered {
            return;
        }
        deferred.set(true);
        state.waiting.set(true);
        let Some(entry) = state.entry.upgrade() else {
            return;
        };
        // Escape goes on working: the focus must not stay on a button that is
        // switched off.
        entry.grab_focus_without_selecting();
        for button in state.buttons.iter().filter_map(glib::WeakRef::upgrade) {
            button.set_sensitive(false);
        }
        start_pulsing(&entry);
        glib::timeout_add_local(Duration::from_millis(100), move || {
            if !state.waiting.get() || state.request.get() != request {
                return glib::ControlFlow::Break;
            }
            entry.progress_pulse();
            glib::ControlFlow::Continue
        });
    }
}

/// Shows what `look` finds about the path `current` names now, one lookup at a
/// time: typing does not pile up lookups behind one that hangs. `current` is
/// `None` when there is nothing to look up.
pub(super) fn show_live<T: Send + 'static>(
    busy: Rc<Cell<bool>>,
    current: Rc<dyn Fn() -> Option<PathBuf>>,
    look: Arc<dyn Fn(&Path) -> T + Send + Sync>,
    show: Rc<dyn Fn(T)>,
) {
    let Some(path) = current() else {
        return;
    };
    if busy.replace(true) {
        return;
    }
    let asked = path.clone();
    let worker = Arc::clone(&look);
    answer_within(
        LOCAL_ANSWER,
        move || {
            held();
            worker(&asked)
        },
        move |found| {
            busy.set(false);
            if current().as_ref() == Some(&path) {
                show(found);
            } else {
                show_live(busy, current, look, show);
            }
        },
    );
}

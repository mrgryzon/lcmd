//! Lets a dialog that is not a [`QuestionDialog`](super::question_dialog::QuestionDialog)
//! (the password and certificate prompts of a job) move to another main window
//! when its window is closed.
//!
//! libadwaita closes the dialogs of a window before the window itself, and
//! only Escape and the dialog's own buttons are meant to answer the question.
//! A dialog with [`install`] cannot be closed by anything else without asking
//! the `take_over` function first: when that moved the question to another
//! window the dialog just goes away, otherwise it closes as before and its
//! owner sees a cancel.

use std::cell::Cell;
use std::rc::Rc;

use gtk::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

/// Sets `take_over` as what happens when `dialog` is closed by something else
/// than Escape or its own buttons (which must close it with
/// `AdwDialog::force_close`): it may show the question over another window and
/// returns true when it did.
pub(crate) fn install(dialog: &adw::Dialog, take_over: impl Fn() -> bool + 'static) {
    let escape = Rc::new(Cell::new(false));
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    keys.connect_key_pressed({
        let escape = escape.clone();
        move |_, key, _, _| {
            if key == gtk::gdk::Key::Escape {
                escape.set(true);
                let escape = escape.clone();
                glib::idle_add_local_once(move || escape.set(false));
            }
            glib::Propagation::Proceed
        }
    });
    dialog.add_controller(keys);
    dialog.set_can_close(false);
    dialog.connect_close_attempt(move |dialog| {
        if !escape.get() && take_over() {
            return;
        }
        dialog.force_close();
    });
}

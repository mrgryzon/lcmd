//! Keeps the keyboard focus ring (the frame around the panel's cursor row)
//! visible for as long as the keyboard is in use.
//!
//! GTK clears a window's `focus-visible` a few seconds after the last key
//! press, so the frame around the cursor row vanished while the row kept its
//! selection fill. [`install`] watches every toplevel of the application and
//! undoes such a change at once, with the window's own `notify::focus-visible`
//! signal: nothing polls and no frame clock runs.
//!
//! The pointer keeps GTK's behaviour. A button press in a window means the
//! user switched to the mouse, so the ring may go away then (and stays away
//! until the next key press, which brings it back at once). Before the first
//! key press a window also keeps GTK's initial state (no ring).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gio, glib};

/// Starts keeping the focus ring on in every present and future toplevel.
/// Safe to call more than once.
pub(crate) fn install() {
    thread_local! {
        static INSTALLED: Cell<bool> = const { Cell::new(false) };
    }
    if INSTALLED.with(|installed| installed.replace(true)) {
        return;
    }
    let toplevels = gtk::Window::toplevels();
    watch_new(&toplevels);
    toplevels.connect_items_changed(|model, _, _, added| {
        if added > 0 {
            watch_new(model);
        }
    });
}

fn watch_new(toplevels: &gio::ListModel) {
    thread_local! {
        static WATCHED: RefCell<Vec<glib::WeakRef<gtk::Window>>> = const { RefCell::new(Vec::new()) };
    }
    WATCHED.with(|watched| {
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
            watch(&window);
        }
    });
}

fn watch(window: &gtk::Window) {
    // True until the first key press, and again after each pointer press:
    // the state in which GTK may hide the ring.
    let pointer = Rc::new(Cell::new(true));

    let clicks = gtk::GestureClick::new();
    clicks.set_button(0);
    clicks.set_propagation_phase(gtk::PropagationPhase::Capture);
    clicks.connect_pressed({
        let pointer = Rc::clone(&pointer);
        move |gesture, _, _, _| {
            pointer.set(true);
            // Never claim the sequence: the widgets below handle the click.
            gesture.set_state(gtk::EventSequenceState::None);
        }
    });
    window.add_controller(clicks);

    window.connect_notify_local(Some("focus-visible"), move |window, _| {
        if window.gets_focus_visible() {
            pointer.set(false);
        } else if !pointer.get() {
            window.set_focus_visible(true);
        }
    });
}

//! The divider between the items list and the settings of the multi-rename
//! window. Its position is remembered as a fraction of the height (layout state
//! in the session, like the main window's panel ratio), so it fits other window
//! sizes, and it stays proportional when the window is resized.
//!
//! A change of `position` counts as the user's only while the pointer is down
//! (a drag) or while a key is being handled with the divider focused, and only
//! when the paned already has the height the ratio was applied to. Positions GTK
//! computes itself (while it allocates a new size, or when it keeps the settings
//! at their minimum height) are never stored.

use std::cell::Cell;
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::{SessionMultiRename, split_position_of, split_ratio_of};
use libadwaita as adw;

thread_local! {
    /// The ratio of the session, updated by every user move and written back
    /// with the session when the application shuts down.
    static RATIO: Cell<f64> = const { Cell::new(lcmd_core::DEFAULT_SPLIT_RATIO) };
}

/// Takes the ratio from the loaded session.
pub(crate) fn load(session: &SessionMultiRename) {
    RATIO.with(|ratio| ratio.set(session.split_ratio()));
}

/// Stores the current ratio in the session.
pub(crate) fn dump(session: &mut SessionMultiRename) {
    session.split_ratio = ratio();
}

pub(crate) fn ratio() -> f64 {
    RATIO.with(Cell::get)
}

struct Split {
    paned: glib::WeakRef<gtk::Paned>,
    /// The divider is used only on the Script page; on the Steps page the
    /// fields take their natural height.
    stack: glib::WeakRef<adw::ViewStack>,
    /// The height the position was last applied to.
    extent: Cell<i32>,
    applying: Cell<bool>,
    pointer_down: Cell<bool>,
    key_down: Cell<bool>,
}

impl Split {
    fn used(&self) -> bool {
        self.stack
            .upgrade()
            .is_some_and(|stack| stack.visible_child_name().as_deref() == Some("script"))
    }

    fn apply(&self) {
        if let Some(paned) = self.paned.upgrade() {
            if !self.used() {
                paned.set_property("position-set", false);
                return;
            }
            self.applying.set(true);
            paned.set_position(split_position_of(ratio(), self.extent.get()));
            self.applying.set(false);
        }
    }
}

/// Makes `paned` restore and keep the remembered ratio while `stack` shows its
/// Script page.
pub(crate) fn install(paned: &gtk::Paned, stack: &adw::ViewStack) {
    let this = Rc::new(Split {
        paned: paned.downgrade(),
        stack: stack.downgrade(),
        extent: Cell::new(0),
        applying: Cell::new(false),
        pointer_down: Cell::new(false),
        key_down: Cell::new(false),
    });
    {
        let this = Rc::clone(&this);
        paned.connect_position_notify(move |paned| {
            if !this.applying.get()
                && this.used()
                && (this.pointer_down.get() || (this.key_down.get() && paned.has_focus()))
                && this.extent.get() > 0
                && this.extent.get() == paned.height()
                && let Some(value) = split_ratio_of(paned.position(), paned.height())
            {
                RATIO.with(|ratio| ratio.set(value));
            }
        });
    }
    let pointer = gtk::EventControllerLegacy::new();
    pointer.set_propagation_phase(gtk::PropagationPhase::Capture);
    {
        let this = Rc::clone(&this);
        pointer.connect_event(move |_, event| {
            match event.event_type() {
                gtk::gdk::EventType::ButtonPress => this.pointer_down.set(true),
                gtk::gdk::EventType::ButtonRelease => this.pointer_down.set(false),
                _ => {}
            }
            glib::Propagation::Proceed
        });
    }
    paned.add_controller(pointer);
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    {
        let this = Rc::clone(&this);
        keys.connect_key_pressed(move |_, _, _, _| {
            this.key_down.set(true);
            // The handler of the key runs within this event; clear the flag
            // afterwards so a key held down does not outlive its effect.
            let this = Rc::clone(&this);
            glib::idle_add_local_once(move || this.key_down.set(false));
            glib::Propagation::Proceed
        });
    }
    paned.add_controller(keys);
    {
        let this = Rc::clone(&this);
        stack.connect_visible_child_name_notify(move |_| this.apply());
    }
    // The height is known only after the first allocation; a later change (the
    // window was resized) moves the divider proportionally. `max-position` is
    // recomputed in every size allocation, so it signals both; no frame-clock
    // tick callback (which would keep the clock running) is needed.
    let settle = {
        let this = Rc::clone(&this);
        move |paned: &gtk::Paned| {
            let height = paned.height();
            if height > 0 && height != this.extent.get() {
                this.extent.set(height);
                this.apply();
                // GtkPaned may still adjust the position in the allocation that
                // follows (GTK 4.14): apply again once it has settled.
                let weak = Rc::downgrade(&this);
                glib::idle_add_local_once(move || {
                    if let Some(this) = weak.upgrade()
                        && this
                            .paned
                            .upgrade()
                            .is_some_and(|p| p.height() == this.extent.get())
                    {
                        this.apply();
                    }
                });
            }
        }
    };
    let first = settle.clone();
    paned.connect_max_position_notify(move |paned| settle(paned));
    // In case the first allocation does not change `max-position`.
    paned.connect_map(move |paned| {
        let paned = paned.clone();
        let first = first.clone();
        glib::idle_add_local_once(move || first(&paned));
    });
}

/// Sets the remembered ratio (tests, resetting after a simulated restart).
#[cfg(test)]
pub(crate) fn set_ratio(value: f64) {
    RATIO.with(|ratio| ratio.set(lcmd_core::sanitize_split_ratio(value)));
}

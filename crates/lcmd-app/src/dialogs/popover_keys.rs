//! Keys that GTK does not deliver inside popovers.

use gtk::prelude::*;

/// Makes Space activate the focused row of `popover`'s lists (switch rows,
/// combo rows), as it does in windows and dialogs: there the window's Space
/// binding activates the focused widget, which an open popover's key grab
/// never reaches, so only Enter worked. A key that a text field or a button
/// inside a row takes is theirs.
pub(crate) fn space_activates_rows(popover: &gtk::Popover) {
    let keys = gtk::EventControllerKey::new();
    let weak = popover.downgrade();
    keys.connect_key_pressed(move |_, key, _, modifiers| {
        let row = matches!(key, gtk::gdk::Key::space | gtk::gdk::Key::KP_Space)
            .then(|| weak.upgrade())
            .flatten()
            .and_then(|popover| popover.root())
            .and_then(|root| root.focus())
            .and_downcast::<gtk::ListBoxRow>();
        let plain = !modifiers.intersects(
            gtk::gdk::ModifierType::CONTROL_MASK
                | gtk::gdk::ModifierType::ALT_MASK
                | gtk::gdk::ModifierType::SUPER_MASK
                | gtk::gdk::ModifierType::SHIFT_MASK,
        );
        match row {
            Some(row) if plain => {
                row.activate();
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        }
    });
    popover.add_controller(keys);
}

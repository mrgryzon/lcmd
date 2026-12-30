//! What a file chooser of the desktop needs from the button that opens it.

use gtk::glib;
use gtk::prelude::*;

/// Keeps the tooltip of the button that opened a chooser away while this
/// lives, so that it is held until the chooser answers. With the pointer
/// still on the button, Windows showed the tooltip on top of the chooser.
#[must_use]
pub(crate) struct TooltipAway(Option<glib::WeakRef<gtk::Widget>>);

impl TooltipAway {
    pub(crate) fn of(button: &impl IsA<gtk::Widget>) -> Self {
        let button = button.upcast_ref::<gtk::Widget>();
        let had = button.has_tooltip();
        button.set_has_tooltip(false);
        Self(had.then(|| button.downgrade()))
    }
}

impl Drop for TooltipAway {
    fn drop(&mut self) {
        if let Some(button) = self.0.as_ref().and_then(glib::WeakRef::upgrade) {
            button.set_has_tooltip(true);
        }
    }
}

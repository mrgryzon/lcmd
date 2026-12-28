//! Tells a screen reader "marked" when the cursor lands on a marked item.
//!
//! A row cannot carry the mark as an accessible state (see `set_marked` in
//! `column_view.rs`), so it is said after the row has been read, once the
//! cursor has rested: a held arrow key then does not repeat it for every row
//! on the way, and it does not cut off the name. Only the focused panel
//! speaks. A mark the user has just set or removed is already told by the
//! status line (`render.rs`), so a step that changes the number of marks says
//! nothing here.

use std::time::Duration;

use glib::subclass::prelude::*;
use gtk::prelude::*;
use lcmd_core::{AppState, EntryKey, Side};

use crate::i18n::pgettext;
use crate::window::LcmdWindow;

/// How long the cursor rests on an item before "marked" is said: long enough
/// for the screen reader to have taken the item's name first.
const REST: Duration = Duration::from_millis(300);

/// Where the cursor of the active panel is.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Place {
    side: Side,
    tab: u64,
    key: Option<EntryKey>,
}

/// What was last seen of the cursor, and the announcement that is waiting.
#[derive(Debug, Default)]
pub struct MarkedCursor {
    place: Option<Place>,
    marks: usize,
    /// The number of marks changed in the current turn of the main loop: the
    /// key that did it may still move the cursor on.
    toggling: bool,
    /// Raised by every change, so that an older timer finds it is out of date.
    generation: u64,
}

impl MarkedCursor {
    /// Takes in where the cursor is now; returns the generation to announce
    /// for when it came to rest on a new place that holds a marked item.
    fn follow(&mut self, state: &AppState) -> Option<u64> {
        let side = state.active;
        let tab = state.panel(side).active_tab();
        let place = Place {
            side,
            tab: tab.id,
            key: tab.cursor.clone(),
        };
        let marks = tab.marks.len();
        let toggled = self.marks != marks
            && self
                .place
                .as_ref()
                .is_some_and(|before| before.side == side && before.tab == tab.id);
        let moved = self.place.as_ref() != Some(&place);
        self.toggling |= toggled;
        self.marks = marks;
        if !moved && !toggled {
            return None;
        }
        self.generation = self.generation.wrapping_add(1);
        let marked = place
            .key
            .as_ref()
            .is_some_and(|key| tab.marks.contains(key));
        self.place = Some(place);
        (moved && !self.toggling && marked).then_some(self.generation)
    }
}

impl LcmdWindow {
    /// Called after every change of the state.
    pub(crate) fn follow_marked_cursor(&self, state: &AppState) {
        let (generation, toggling) = {
            let mut cursor = self.imp().marked_cursor.borrow_mut();
            let was_toggling = cursor.toggling;
            let generation = cursor.follow(state);
            (generation, cursor.toggling && !was_toggling)
        };
        if toggling {
            let window = self.downgrade();
            glib::idle_add_local_once(move || {
                if let Some(window) = window.upgrade() {
                    window.imp().marked_cursor.borrow_mut().toggling = false;
                }
            });
        }
        let Some(generation) = generation else {
            return;
        };
        let window = self.downgrade();
        glib::timeout_add_local_once(REST, move || {
            if let Some(window) = window.upgrade() {
                window.say_marked(generation);
            }
        });
    }

    fn say_marked(&self, generation: u64) {
        if self.imp().marked_cursor.borrow().generation != generation {
            return;
        }
        let panel = self.panel(self.active()).active_content();
        // The screen reader is on the row only while the list has the focus.
        if panel.list_has_focus() {
            crate::a11y::announce(
                &panel,
                // Translators: said by a screen reader after the name of a file, when the cursor lands on a marked (selected for an operation) item.
                &pgettext("state of a file in the list", "marked"),
            );
        }
    }
}

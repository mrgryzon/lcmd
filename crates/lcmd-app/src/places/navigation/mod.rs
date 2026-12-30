#[cfg(all(test, unix))]
#[path = "tests/address_tests.rs"]
mod address_tests;
#[cfg(test)]
#[path = "tests/archive_tests.rs"]
mod archive_tests;
mod completion;
#[cfg(all(test, unix))]
#[path = "tests/completion_tests.rs"]
mod completion_tests;
mod path_bar;
mod populate;
mod popup;
mod rows;
mod typed_path;

#[cfg(test)]
pub(crate) use typed_path::drop_mount_for_test;
pub(crate) use typed_path::{
    LOCAL_ANSWER, answer_within, dropped, mounted, start_pulsing, typed_target, wait_for,
};

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::{Location, Msg, Side};

use self::completion::install_completion;
pub(crate) use self::path_bar::resolve_path;
pub(crate) use self::populate::populate_places;
use self::populate::{current_mounts, path_text, watch_mounts_while_open};
pub(crate) use self::popup::info_row;
use self::popup::{
    fit_places_popup, fit_popup_width, history_row, initial_row, install_row_navigation,
    location_name, lock_focus_ring, path_label, popup_scroller, prepare_popup_focus,
    return_focus_on_close, row, scroll_to_top, trash_row,
};
#[cfg(all(test, unix))]
pub(crate) use self::rows::tooltip_repeats_row;
pub(crate) use self::rows::{
    SpaceRows, append_mount_rows, caption_label, clear_detail, heading_row, mark_current_places,
    place_row, row_labels, row_location, show_focus_ring,
};
use self::rows::{focusable_rows, is_within, set_detail, shown_location};
use crate::places::bookmarks::{self, Focus};
use crate::window::LcmdWindow;

pub struct Navigation {
    entry: gtk::Entry,
    completion: gtk::Popover,
    completion_state: Rc<CompletionState>,
    displayed: RefCell<Option<(u64, Location)>>,
    history: gtk::Box,
    history_popover: gtk::Popover,
    places_button: gtk::MenuButton,
    places: gtk::Popover,
    places_ctx: bookmarks::Ctx,
    /// What the next opening of Places should focus (a bookmark just added).
    pending_focus: Rc<Cell<Option<Focus>>>,
    /// Shown while the location is opened as administrator.
    elevated_badge: gtk::Button,
}

#[derive(Default)]
struct CompletionState {
    generation: Cell<u64>,
    setting_text: Cell<bool>,
    /// The request whose slow answer is waited for.
    waiting: Cell<Option<u64>>,
    /// The line under the path bar that says so, or why a typed address was
    /// not opened.
    notice: RefCell<Option<gtk::Label>>,
}

impl CompletionState {
    fn set_text(&self, entry: &gtk::Entry, text: &str) {
        self.generation.set(self.generation.get().wrapping_add(1));
        self.setting_text.set(true);
        entry.set_text(text);
        self.setting_text.set(false);
    }

    /// Marks the field as wrong and says why below the path bar, also to a
    /// screen reader, until the text or the panel's location changes.
    fn show_reason(&self, window: &LcmdWindow, entry: &gtk::Entry, reason: &str) {
        entry.add_css_class("error");
        entry.set_tooltip_text(Some(reason));
        entry.update_state(&[gtk::accessible::State::Invalid(
            gtk::AccessibleInvalidState::True,
        )]);
        if let Some(notice) = self.notice.borrow().as_ref() {
            notice.remove_css_class("dim-label");
            notice.add_css_class("error");
            notice.set_ellipsize(gtk::pango::EllipsizeMode::None);
            notice.set_wrap(true);
            notice.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            notice.set_text(reason);
            notice.set_visible(true);
            entry.update_relation(&[gtk::accessible::Relation::DescribedBy(&[
                notice.upcast_ref()
            ])]);
        }
        crate::a11y::announce(window, reason);
    }

    /// Takes the mark and the reason of [`Self::show_reason`] away; a wait
    /// that goes on keeps its line.
    fn clear_reason(&self, entry: &gtk::Entry) {
        entry.remove_css_class("error");
        entry.set_tooltip_text(Some(&crate::i18n::gettext("Location")));
        entry.reset_state(gtk::AccessibleState::Invalid);
        entry.reset_relation(gtk::AccessibleRelation::DescribedBy);
        if self.waiting.get().is_none()
            && let Some(notice) = self.notice.borrow().as_ref()
        {
            notice.set_visible(false);
        }
    }
}

impl Drop for Navigation {
    fn drop(&mut self) {
        self.completion.unparent();
    }
}

fn clear(container: &gtk::Box) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}

fn go(window: &LcmdWindow, side: Side, path: PathBuf) {
    window.dispatch(Msg::SwitchActiveTo(side));
    window.dispatch(Msg::Navigate(Location::local(path)));
}

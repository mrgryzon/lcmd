//! An entry with its history: the text field and, joined to it, a down-arrow
//! button that opens a list of earlier entries (the Copy, Move, Unpack, Pack,
//! Split, Combine, Encode and Decode dialogs).
//!
//! It is the editable combo box of the GNOME HIG built from current widgets:
//! `GtkComboBoxText` with an entry and `GtkEntryCompletion` are deprecated.
//! The list is a `gtk::Popover` as wide as the entry that never takes the
//! keyboard focus, so typing goes on in the entry:
//!
//! - Alt+Down and F4 open the list (F4, Alt+Up and Escape close it), Up and
//!   Down move in it, Enter puts the row into the entry and closes the list.
//!   Enter without a row, and Escape with the list closed, behave as in any
//!   entry of the dialog (accept, close the dialog).
//! - Typing while the list is open narrows it to the rows that contain the
//!   text.
//! - A click on a row picks it; a click elsewhere or leaving the entry closes
//!   the list.
//! - The entry has the combo box role and reports whether the list is open
//!   (`expanded`); the arrow button is insensitive while there is no history.
//!
//! The state lives in an `Rc` that only the signal handlers and the returned
//! handle own, and refers to the widgets weakly, so that a closed dialog is
//! freed.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;

use crate::i18n::gettext;

/// Entries kept in a history, most recent first.
pub(crate) const HISTORY_LIMIT: usize = 20;
/// Rows shown without scrolling.
const VISIBLE_ROWS: i32 = 6;

/// Puts `text` first in `history`, once, and keeps at most [`HISTORY_LIMIT`]
/// entries. Blank text is not remembered.
pub(crate) fn remember(history: &RefCell<Vec<String>>, text: &str) {
    if text.trim().is_empty() {
        return;
    }
    let mut history = history.borrow_mut();
    history.retain(|old| old != text);
    history.insert(0, text.to_owned());
    history.truncate(HISTORY_LIMIT);
}

/// The rows of `history` that contain `needle`, ignoring case; all rows for a
/// blank needle.
fn matching(history: &[String], needle: &str) -> Vec<String> {
    let needle = needle.trim().to_lowercase();
    history
        .iter()
        .filter(|item| needle.is_empty() || item.to_lowercase().contains(&needle))
        .cloned()
        .collect()
}

struct State {
    root: glib::WeakRef<gtk::Box>,
    entry: glib::WeakRef<gtk::Entry>,
    button: glib::WeakRef<gtk::Button>,
    popover: glib::WeakRef<gtk::Popover>,
    list: glib::WeakRef<gtk::ListView>,
    history: RefCell<Vec<String>>,
    model: gtk::StringList,
    selection: gtk::SingleSelection,
    /// Set while the entry text is replaced from code (picking a row).
    setting: Cell<bool>,
    /// The rows are suggestions, not earlier entries: typing opens the list.
    suggests: Cell<bool>,
}

/// The widget and its handle: [`HistoryEntry::widget`] goes into the dialog,
/// the rest reads and sets the text and the history.
#[derive(Clone)]
pub(crate) struct HistoryEntry {
    root: gtk::Box,
    entry: gtk::Entry,
    state: Rc<State>,
}

impl HistoryEntry {
    pub(crate) fn new(history: &[String]) -> Self {
        let entry = gtk::Entry::new();
        entry.set_hexpand(true);
        entry.set_accessible_role(gtk::AccessibleRole::ComboBox);
        let button = gtk::Button::from_icon_name("pan-down-symbolic");
        button.set_focus_on_click(false);
        let model = gtk::StringList::new(&[]);
        let selection = gtk::SingleSelection::new(Some(model.clone()));
        selection.set_autoselect(false);
        selection.set_can_unselect(true);
        selection.set_selected(gtk::INVALID_LIST_POSITION);
        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(|_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            let label = gtk::Label::new(None);
            label.set_xalign(0.0);
            label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            item.set_focusable(false);
            item.set_child(Some(&label));
        });
        factory.connect_bind(|_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            if let (Some(label), Some(text)) = (
                item.child().and_downcast::<gtk::Label>(),
                item.item().and_downcast::<gtk::StringObject>(),
            ) {
                label.set_label(&text.string());
                label.set_tooltip_text(Some(&text.string()));
            }
        });
        let list = gtk::ListView::new(Some(selection.clone()), Some(factory));
        list.set_single_click_activate(true);
        list.set_focusable(false);
        list.add_css_class("navigation-sidebar");
        let scroller = gtk::ScrolledWindow::new();
        scroller.set_child(Some(&list));
        scroller.set_focusable(false);
        scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroller.set_propagate_natural_height(true);
        scroller.set_max_content_height(VISIBLE_ROWS * 34);

        let root = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        root.add_css_class("linked");
        root.append(&entry);
        root.append(&button);
        let popover = gtk::Popover::new();
        popover.set_autohide(false);
        popover.set_has_arrow(false);
        popover.set_focusable(false);
        popover.set_position(gtk::PositionType::Bottom);
        popover.set_child(Some(&scroller));
        popover.set_parent(&root);
        // A popover parented by code is not freed with its parent.
        root.connect_destroy({
            let popover = popover.clone();
            move |_| popover.unparent()
        });

        let state = Rc::new(State {
            root: root.downgrade(),
            entry: entry.downgrade(),
            button: button.downgrade(),
            popover: popover.downgrade(),
            list: list.downgrade(),
            history: RefCell::new(Vec::new()),
            model,
            selection,
            setting: Cell::new(false),
            suggests: Cell::new(false),
        });
        let this = Self { root, entry, state };
        this.set_history(history);
        this.connect();
        this.state.update_expanded(false);
        this
    }

    /// The same field for values offered while typing: the list opens as the
    /// user types something one of them contains, and other text is allowed.
    pub(crate) fn suggestions(suggestions: &[String]) -> Self {
        let this = Self::new(suggestions);
        this.state.suggests.set(true);
        this.state.update_button();
        this
    }

    /// The widget to put into the dialog.
    pub(crate) fn widget(&self) -> &gtk::Box {
        &self.root
    }

    /// The text field, for the placeholder, the focus and the accessible name.
    pub(crate) fn entry(&self) -> &gtk::Entry {
        &self.entry
    }

    /// Replaces the history (most recent first) and updates the arrow button.
    pub(crate) fn set_history(&self, history: &[String]) {
        *self.state.history.borrow_mut() = history.to_vec();
        self.state.update_button();
        if self.state.is_open() {
            self.state.refresh(false);
        }
    }

    /// The list goes when the entry loses the keyboard focus. On Windows a
    /// press on a popover activates its surface, which takes the focus from
    /// the window before the press arrives: the list stays there while the
    /// window is inactive (it is behind whatever else was activated).
    fn close_on_focus_leave(&self) {
        let focus = gtk::EventControllerFocus::new();
        focus.connect_leave({
            let state = self.state.clone();
            move |_| {
                let inactive = state
                    .entry
                    .upgrade()
                    .and_then(|entry| entry.root())
                    .and_downcast::<gtk::Window>()
                    .is_some_and(|window| !window.is_active());
                if !(cfg!(windows) && inactive) {
                    state.close();
                }
            }
        });
        self.entry.add_controller(focus);
    }

    /// An open list follows what is typed, and typing opens suggestions.
    fn follow_typing(&self) {
        let state = self.state.clone();
        self.entry.connect_changed(move |entry| {
            if state.setting.get() {
                return;
            }
            // Text set by code, in a field nobody is in, opens nothing.
            let typed =
                state.suggests.get() && entry.state_flags().contains(gtk::StateFlags::FOCUS_WITHIN);
            if state.is_open() || typed && !entry.text().is_empty() {
                state.refresh(true);
            }
        });
    }

    fn connect(&self) {
        let state = &self.state;
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed({
            let state = state.clone();
            move |_, key, _, modifiers| state.key(key, modifiers)
        });
        self.entry.add_controller(keys);

        self.close_on_focus_leave();

        self.follow_typing();
        if let Some(button) = state.button.upgrade() {
            button.connect_clicked({
                let state = state.clone();
                move |_| {
                    if state.is_open() {
                        state.close();
                    } else {
                        state.open();
                        if let Some(entry) = state.entry.upgrade() {
                            entry.grab_focus_without_selecting();
                        }
                    }
                }
            });
        }
        if let Some(list) = state.list.upgrade() {
            list.connect_activate({
                let state = state.clone();
                move |_, position| state.pick(position)
            });
        }
        if let Some(popover) = state.popover.upgrade() {
            popover.connect_closed({
                let state = state.clone();
                move |_| state.update_expanded(false)
            });
        }
        // A click anywhere else closes the list; the gesture is there only
        // while the field is shown. It sits on the dialog: an open
        // `AdwDialog` takes the pointer events, so that the window's own
        // controllers never see them.
        let installed: Rc<RefCell<Option<(gtk::Widget, gtk::GestureClick)>>> =
            Rc::new(RefCell::new(None));
        self.root.connect_map({
            let state = state.clone();
            let installed = installed.clone();
            move |root| {
                let Some(host) = root
                    .ancestor(libadwaita::Dialog::static_type())
                    .or_else(|| root.root().map(glib::object::Cast::upcast))
                else {
                    return;
                };
                let click = gtk::GestureClick::new();
                click.set_propagation_phase(gtk::PropagationPhase::Capture);
                let guarded = root.downgrade();
                let state = state.clone();
                click.connect_pressed(move |gesture, _, x, y| {
                    let (Some(root), Some(host)) = (guarded.upgrade(), gesture.widget()) else {
                        return;
                    };
                    // A press on a row arrives here too, but the list has a
                    // surface of its own, which `pick` does not look into.
                    let in_list = gesture
                        .current_event()
                        .and_then(|event| event.surface())
                        .zip(
                            state
                                .popover
                                .upgrade()
                                .and_then(|popover| popover.surface()),
                        )
                        .is_some_and(|(pressed, list)| pressed == list);
                    let inside = in_list
                        || host
                            .pick(x, y, gtk::PickFlags::DEFAULT)
                            .is_some_and(|hit| hit == root || hit.is_ancestor(&root));
                    if !inside {
                        state.close();
                    }
                });
                host.add_controller(click.clone());
                *installed.borrow_mut() = Some((host, click));
            }
        });
        self.root.connect_unmap({
            let state = state.clone();
            move |_| {
                if let Some((host, click)) = installed.borrow_mut().take() {
                    host.remove_controller(&click);
                }
                state.close();
            }
        });
    }
}

impl State {
    fn is_open(&self) -> bool {
        self.popover
            .upgrade()
            .is_some_and(|popover| popover.is_visible())
    }

    fn update_button(&self) {
        let Some(button) = self.button.upgrade() else {
            return;
        };
        let empty = self.history.borrow().is_empty();
        button.set_sensitive(!empty);
        let tip = if self.suggests.get() {
            gettext("Show suggestions")
        } else if empty {
            gettext("No earlier entries yet")
        } else {
            gettext("Show earlier entries")
        };
        button.set_tooltip_text(Some(&tip));
        crate::a11y::label(&button, &tip);
    }

    fn update_expanded(&self, open: bool) {
        if let Some(entry) = self.entry.upgrade() {
            entry.update_state(&[gtk::accessible::State::Expanded(Some(open))]);
            entry.update_property(&[gtk::accessible::Property::HasPopup(true)]);
        }
    }

    /// Fills the list with the history (narrowed by the entry text when
    /// `filter`) and shows or, when nothing matches, hides it.
    fn refresh(&self, filter: bool) {
        let (Some(entry), Some(popover)) = (self.entry.upgrade(), self.popover.upgrade()) else {
            return;
        };
        let needle = if filter { entry.text() } else { "".into() };
        let rows = matching(&self.history.borrow(), needle.as_str());
        let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
        self.model.splice(0, self.model.n_items(), &rows);
        self.selection.set_selected(gtk::INVALID_LIST_POSITION);
        if rows.is_empty() {
            popover.popdown();
            self.update_expanded(false);
        } else if !popover.is_visible() {
            self.show(&popover);
        }
    }

    fn show(&self, popover: &gtk::Popover) {
        // The width goes to the content: the popover's own request would also
        // count the margins a popover surface may have (Windows adds some).
        if let (Some(root), Some(content)) = (self.root.upgrade(), popover.child()) {
            content.set_size_request(root.width(), -1);
        }
        popover.popup();
        self.update_expanded(true);
        if let (Some(entry), Some(list)) = (self.entry.upgrade(), self.list.upgrade()) {
            entry.update_relation(&[gtk::accessible::Relation::Controls(&[
                list.upcast_ref::<gtk::Accessible>()
            ])]);
        }
    }

    fn open(&self) {
        if self.history.borrow().is_empty() || self.is_open() {
            return;
        }
        self.refresh(false);
    }

    fn close(&self) {
        if let Some(popover) = self.popover.upgrade()
            && popover.is_visible()
        {
            popover.popdown();
        }
        self.update_expanded(false);
    }

    /// Moves the selection by `delta` rows (no row yet: the first or last).
    fn step(&self, delta: i32) {
        let count = self.model.n_items();
        if count == 0 {
            return;
        }
        let current = self.selection.selected();
        let next = if current == gtk::INVALID_LIST_POSITION {
            if delta > 0 { 0 } else { count - 1 }
        } else {
            current.saturating_add_signed(delta).min(count - 1)
        };
        self.selection.set_selected(next);
        if let Some(list) = self.list.upgrade() {
            list.scroll_to(next, gtk::ListScrollFlags::NONE, None);
        }
    }

    /// Puts the row at `position` into the entry and closes the list.
    fn pick(&self, position: u32) {
        let text = self.model.string(position).map(|text| text.to_string());
        self.close();
        let (Some(text), Some(entry)) = (text, self.entry.upgrade()) else {
            return;
        };
        self.setting.set(true);
        entry.set_text(&text);
        self.setting.set(false);
        entry.grab_focus_without_selecting();
        entry.set_position(-1);
    }

    fn key(&self, key: gtk::gdk::Key, modifiers: gtk::gdk::ModifierType) -> glib::Propagation {
        use gtk::gdk::{Key, ModifierType};
        let modifiers = modifiers & gtk::accelerator_get_default_mod_mask();
        let plain = modifiers.is_empty();
        let alt = modifiers == ModifierType::ALT_MASK;
        let open = self.is_open();
        match key {
            Key::Down if alt => {
                self.open();
                glib::Propagation::Stop
            }
            Key::Up if alt && open => {
                self.close();
                glib::Propagation::Stop
            }
            Key::F4 if plain => {
                if open {
                    self.close();
                } else {
                    self.open();
                }
                glib::Propagation::Stop
            }
            _ if !open || !plain => glib::Propagation::Proceed,
            Key::Down => {
                self.step(1);
                glib::Propagation::Stop
            }
            Key::Up => {
                self.step(-1);
                glib::Propagation::Stop
            }
            Key::Return | Key::KP_Enter | Key::ISO_Enter => {
                let selected = self.selection.selected();
                if selected == gtk::INVALID_LIST_POSITION {
                    // No row chosen: the list only closes, Enter goes on.
                    self.close();
                    glib::Propagation::Proceed
                } else {
                    self.pick(selected);
                    glib::Propagation::Stop
                }
            }
            Key::Escape => {
                self.close();
                glib::Propagation::Stop
            }
            Key::Tab | Key::ISO_Left_Tab => {
                self.close();
                glib::Propagation::Proceed
            }
            _ => glib::Propagation::Proceed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(texts: &[&str]) -> Vec<String> {
        texts.iter().map(|text| (*text).to_owned()).collect()
    }

    #[test]
    fn remember_puts_the_newest_first_without_duplicates() {
        let history = RefCell::new(items(&["/a", "/b"]));
        remember(&history, "/b");
        assert_eq!(*history.borrow(), items(&["/b", "/a"]));
        remember(&history, "/c");
        assert_eq!(*history.borrow(), items(&["/c", "/b", "/a"]));
    }

    #[test]
    fn remember_ignores_blank_text_and_keeps_twenty() {
        let history = RefCell::new(Vec::new());
        remember(&history, "  ");
        assert!(history.borrow().is_empty());
        for index in 0..30 {
            remember(&history, &format!("/dir/{index}"));
        }
        assert_eq!(history.borrow().len(), HISTORY_LIMIT);
        assert_eq!(history.borrow()[0], "/dir/29");
    }

    #[test]
    fn typing_narrows_the_list_ignoring_case() {
        let history = items(&["/home/Docs", "/tmp/docs-old", "/var"]);
        assert_eq!(matching(&history, ""), history);
        assert_eq!(matching(&history, " "), history);
        assert_eq!(
            matching(&history, "DOCS"),
            items(&["/home/Docs", "/tmp/docs-old"])
        );
        assert_eq!(matching(&history, "zzz"), Vec::<String>::new());
    }
}

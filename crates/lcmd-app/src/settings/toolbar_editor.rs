//! The Preferences > Toolbar editor: the buttons in the toolbar, in order
//! (reordered with buttons, Alt+Up/Alt+Down or drag and drop), and the
//! commands that can still be added.

use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::removal::{self, Removed};
use libadwaita as adw;
use libadwaita::prelude::*;

use super::{Section, save};
use crate::i18n::{Fill, gettext, pgettext};
use crate::window::LcmdWindow;
use crate::window::removal::on_undone;

/// Id of the toolbar's view mode menu (not a registry command).
const VIEW_MODE_ID: &str = "view-mode";

// ---------------------------------------------------------------------
// List operations (no GTK).
// ---------------------------------------------------------------------

/// The id a toolbar entry stands for: aliases such as `back` resolve to the
/// command's own id; unknown ids stay as they are.
fn canonical(id: &str) -> String {
    lcmd_app::command_surfaces::lookup(id).map_or_else(|| id.to_owned(), |c| c.id().to_owned())
}

/// Whether `ids` already holds the command `id` (under any alias).
fn contains(ids: &[String], id: &str) -> bool {
    let wanted = canonical(id);
    ids.iter().any(|entry| canonical(entry) == wanted)
}

/// Appends `id` unless the toolbar already has it; reports whether it did.
fn append(ids: &mut Vec<String>, id: &str) -> bool {
    if contains(ids, id) {
        return false;
    }
    ids.push(id.to_owned());
    true
}

/// Moves the entry at `from` so that it ends up at `to` (an index in the
/// resulting list); returns the final index when the order changed.
fn move_to(ids: &mut Vec<String>, from: usize, to: usize) -> Option<usize> {
    if from >= ids.len() {
        return None;
    }
    let to = to.min(ids.len() - 1);
    if from == to {
        return None;
    }
    let id = ids.remove(from);
    ids.insert(to, id);
    Some(to)
}

/// Moves the entry at `index` one place up (`delta` -1) or down (+1).
fn move_by(ids: &mut Vec<String>, index: usize, delta: isize) -> Option<usize> {
    let to = index.checked_add_signed(delta)?;
    if to >= ids.len() {
        return None;
    }
    move_to(ids, index, to)
}

/// The final index of a row dragged from `from` and dropped on the upper
/// (`after` false) or lower half of the row at `target`.
fn drop_index(from: usize, target: usize, after: bool) -> usize {
    let slot = target + usize::from(after);
    if from < slot { slot - 1 } else { slot }
}

// ---------------------------------------------------------------------
// The editor.
// ---------------------------------------------------------------------

/// What gets the keyboard focus after the lists are rebuilt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Row,
    Up,
    Down,
    Remove,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus {
    /// A part of the toolbar row at this index (the row itself when that
    /// part is insensitive).
    Toolbar(usize, Part),
    /// The "Add to toolbar" button of the available row at this index
    /// (clamped to the last one).
    Available(usize),
}

/// Display data of one toolbar entry.
struct Entry {
    canonical: String,
    icon: String,
    title: String,
    subtitle: String,
}

fn entry_for(id: &str) -> Entry {
    if id == VIEW_MODE_ID {
        return Entry {
            canonical: id.to_owned(),
            icon: "view-list-symbolic".to_owned(),
            title: gettext("View mode menu"),
            subtitle: pgettext("toolbar entry kind", "Menu"),
        };
    }
    match lcmd_app::command_surfaces::lookup(id) {
        Some(command) => Entry {
            canonical: command.id().to_owned(),
            icon: command.icon().to_owned(),
            title: command.title(),
            subtitle: command.category(),
        },
        None => Entry {
            canonical: id.to_owned(),
            icon: "dialog-question-symbolic".to_owned(),
            title: id.to_owned(),
            subtitle: gettext("Unknown command"),
        },
    }
}

/// Entries that can be added: the view mode menu, then the registry's
/// commands that have a toolbar button, in registry order.
fn available_entries() -> Vec<Entry> {
    let mut entries = vec![entry_for(VIEW_MODE_ID)];
    entries.extend(
        lcmd_app::command_surfaces::registry()
            .iter()
            .filter(|spec| lcmd_app::command_surfaces::lookup(&spec.id).is_some())
            .map(|spec| entry_for(&spec.id)),
    );
    entries
}

/// Holds only weak references to widgets: the rows' handlers own the editor,
/// so a strong reference back would be a cycle.
struct Editor {
    window: glib::WeakRef<LcmdWindow>,
    toolbar_group: glib::WeakRef<adw::PreferencesGroup>,
    available_group: glib::WeakRef<adw::PreferencesGroup>,
    toolbar_rows: RefCell<Vec<glib::WeakRef<gtk::Widget>>>,
    available_rows: RefCell<Vec<glib::WeakRef<gtk::Widget>>>,
    filter_row: glib::WeakRef<adw::EntryRow>,
}

pub(super) fn add_toolbar_editor(window: &LcmdWindow, section: &Section) {
    let toolbar_group = section.new_group(Some(&gettext("Toolbar buttons")));
    toolbar_group.widget.set_description(Some(&gettext(
        "In the order of the toolbar. Alt+Up and Alt+Down on a row, or dragging it, change the order.",
    )));
    let available_group = section.new_group(Some(&gettext("Available commands")));
    for group in [&toolbar_group, &available_group] {
        *group.block_text.borrow_mut() =
            // Translators: search keywords of the Toolbar page in Preferences, separated by spaces.
            Some(gettext("toolbar buttons available commands reorder move add remove"));
    }

    let reset = gtk::Button::with_label(&gettext("Restore default buttons"));
    reset.set_widget_name("toolbar-reset");
    reset.set_valign(gtk::Align::Center);
    reset.set_tooltip_text(Some(&gettext(
        "Restore the default toolbar buttons and order",
    )));
    toolbar_group.widget.set_header_suffix(Some(&reset));

    let filter_row = adw::EntryRow::builder()
        .title(gettext("Filter commands"))
        .build();
    filter_row.set_widget_name("toolbar-filter");
    available_group.add(&filter_row);

    let editor = Rc::new(Editor {
        window: window.downgrade(),
        toolbar_group: toolbar_group.widget.downgrade(),
        available_group: available_group.widget.downgrade(),
        toolbar_rows: RefCell::default(),
        available_rows: RefCell::default(),
        filter_row: filter_row.downgrade(),
    });
    {
        let editor = editor.clone();
        filter_row.connect_changed(move |_| editor.render(None));
    }
    {
        // Commands added or removed while Preferences is open.
        let editor = Rc::downgrade(&editor);
        lcmd_app::dynamic_commands::connect_changed(move || match editor.upgrade() {
            Some(editor) if editor.toolbar_group.upgrade().is_some() => {
                editor.render(None);
                glib::ControlFlow::Continue
            }
            _ => glib::ControlFlow::Break,
        });
    }
    {
        let editor = editor.clone();
        reset.connect_clicked(move |button| editor.confirm_reset(button));
    }
    {
        let weak = Rc::downgrade(&editor);
        on_undone(move |undone_in, removal, restored| {
            let Some(editor) = weak.upgrade() else {
                return false;
            };
            if editor.toolbar_group.upgrade().is_none() {
                return false;
            }
            if matches!(removal.item, Removed::ToolbarButton(_)) {
                let focus = (editor.window.upgrade().as_ref() == Some(undone_in))
                    .then_some(Focus::Toolbar(restored.index, Part::Remove));
                editor.render(focus);
            }
            true
        });
    }
    editor.render(None);
}

thread_local! {
    /// The open reset confirmation (tests answer it).
    #[cfg(test)]
    static RESET_DIALOG: RefCell<Option<crate::dialogs::question_dialog::QuestionDialog>> = const { RefCell::new(None) };
}

fn icon_button(icon: &str, name: &str, tooltip: &str, label: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon);
    button.add_css_class("flat");
    button.set_valign(gtk::Align::Center);
    button.set_widget_name(name);
    button.set_tooltip_text(Some(tooltip));
    button.update_property(&[gtk::accessible::Property::Label(label)]);
    button
}

fn clear(rows: &RefCell<Vec<glib::WeakRef<gtk::Widget>>>, group: &adw::PreferencesGroup) {
    for row in rows.take() {
        if let Some(row) = row.upgrade() {
            group.remove(&row);
        }
    }
}

/// The widgets of one toolbar row, for focusing after a rebuild.
struct ToolbarRow {
    row: adw::ActionRow,
    up: gtk::Button,
    down: gtk::Button,
    remove: gtk::Button,
}

impl Editor {
    fn toolbar(&self) -> Vec<String> {
        self.window
            .upgrade()
            .map_or_else(Vec::new, |window| window.config_snapshot().toolbar)
    }

    /// Saves `ids` (the real toolbar rebuilds from the setting) and shows
    /// the result.
    fn commit(self: &Rc<Self>, ids: Vec<String>, focus: Option<Focus>) {
        save(self.window.upgrade(), "toolbar", ids);
        self.render(focus);
    }

    fn move_row(self: &Rc<Self>, index: usize, delta: isize, part: Part) {
        let mut ids = self.toolbar();
        if let Some(to) = move_by(&mut ids, index, delta) {
            self.commit(ids, Some(Focus::Toolbar(to, part)));
        }
    }

    fn drop_row(self: &Rc<Self>, from: usize, target: usize, after: bool) -> bool {
        let mut ids = self.toolbar();
        match move_to(&mut ids, from, drop_index(from, target, after)) {
            Some(to) => {
                self.commit(ids, Some(Focus::Toolbar(to, Part::Row)));
                true
            }
            None => false,
        }
    }

    fn remove_row(self: &Rc<Self>, index: usize) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        if window
            .remove_entry(None, |config| removal::remove_toolbar_button(config, index))
            .is_none()
        {
            return;
        }
        let count = self.toolbar().len();
        let focus = match count.checked_sub(1) {
            Some(last) => Focus::Toolbar(index.min(last), Part::Remove),
            None => Focus::Available(0),
        };
        self.render(Some(focus));
    }

    fn add_command(self: &Rc<Self>, id: &str, available_index: usize) {
        let mut ids = self.toolbar();
        if append(&mut ids, id) {
            self.commit(ids, Some(Focus::Available(available_index)));
        }
    }

    fn confirm_reset(self: &Rc<Self>, button: &gtk::Button) {
        let dialog = crate::dialogs::question_dialog::QuestionDialog::new(
            Some(&gettext("Reset the toolbar?")),
            Some(&gettext(
                "The default buttons and order replace the current toolbar.",
            )),
        );
        dialog.add_response("cancel", &gettext("Cancel"));
        dialog.add_response("reset", &pgettext("button", "Reset"));
        dialog.set_response_appearance("reset", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        let editor = self.clone();
        dialog.connect_response(Some("reset"), move |_, _| {
            editor.commit(lcmd_core::Config::default().toolbar, None);
        });
        #[cfg(test)]
        RESET_DIALOG.with(|slot| *slot.borrow_mut() = Some(dialog.clone()));
        dialog.present(Some(button));
    }

    /// Rebuilds both lists from the configuration and moves the focus.
    fn render(self: &Rc<Self>, focus: Option<Focus>) {
        let (Some(toolbar_group), Some(available_group)) =
            (self.toolbar_group.upgrade(), self.available_group.upgrade())
        else {
            return;
        };
        clear(&self.toolbar_rows, &toolbar_group);
        clear(&self.available_rows, &available_group);
        let ids = self.toolbar();

        let mut toolbar_rows = Vec::new();
        for (index, id) in ids.iter().enumerate() {
            let rows = self.toolbar_row(index, ids.len(), &entry_for(id));
            toolbar_group.add(&rows.row);
            self.toolbar_rows
                .borrow_mut()
                .push(rows.row.upcast_ref::<gtk::Widget>().downgrade());
            toolbar_rows.push(rows);
        }
        if ids.is_empty() {
            let row = adw::ActionRow::builder()
                .title(gettext("No buttons in the toolbar"))
                .subtitle(gettext("Add commands from the list below."))
                .build();
            row.add_css_class("dim-label");
            toolbar_group.add(&row);
            self.toolbar_rows
                .borrow_mut()
                .push(row.upcast_ref::<gtk::Widget>().downgrade());
        }

        let query = self
            .filter_row
            .upgrade()
            .map(|row| row.text().to_lowercase())
            .unwrap_or_default();
        let mut add_buttons = Vec::new();
        for entry in available_entries() {
            if contains(&ids, &entry.canonical)
                || !(query.is_empty()
                    || entry.title.to_lowercase().contains(&query)
                    || entry.subtitle.to_lowercase().contains(&query))
            {
                continue;
            }
            let (row, add) = self.available_row(add_buttons.len(), &entry);
            available_group.add(&row);
            self.available_rows
                .borrow_mut()
                .push(row.upcast_ref::<gtk::Widget>().downgrade());
            add_buttons.push(add);
        }
        if add_buttons.is_empty() {
            let row = adw::ActionRow::builder()
                .title(if query.is_empty() {
                    gettext("Every command is in the toolbar")
                } else {
                    gettext("No matching commands")
                })
                .build();
            row.add_css_class("dim-label");
            available_group.add(&row);
            self.available_rows
                .borrow_mut()
                .push(row.upcast_ref::<gtk::Widget>().downgrade());
        }

        match focus {
            Some(Focus::Toolbar(index, part)) => {
                if let Some(rows) = toolbar_rows.get(index) {
                    let button = match part {
                        Part::Up => Some(&rows.up),
                        Part::Down => Some(&rows.down),
                        Part::Remove => Some(&rows.remove),
                        Part::Row => None,
                    };
                    match button {
                        Some(button) if button.is_sensitive() => button.grab_focus(),
                        _ => rows.row.grab_focus(),
                    };
                }
            }
            Some(Focus::Available(index)) => {
                if let Some(button) = add_buttons.get(index).or(add_buttons.last()) {
                    button.grab_focus();
                } else if let Some(filter) = self.filter_row.upgrade() {
                    filter.grab_focus();
                }
            }
            None => {}
        }
    }

    fn toolbar_row(self: &Rc<Self>, index: usize, count: usize, entry: &Entry) -> ToolbarRow {
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(&entry.title))
            .subtitle(glib::markup_escape_text(&entry.subtitle))
            .build();
        row.set_widget_name(&format!("toolbar-row-{}", entry.canonical));
        row.set_focusable(true);
        let handle = gtk::Image::from_icon_name("list-drag-handle-symbolic");
        handle.set_tooltip_text(Some(&gettext("Drag to reorder")));
        handle.add_css_class("dim-label");
        row.add_prefix(&handle);
        row.add_prefix(&gtk::Image::from_icon_name(&entry.icon));

        let title = &entry.title;
        let up = icon_button(
            "go-up-symbolic",
            "toolbar-move-up",
            &gettext("Move up (Alt+Up)"),
            // Translators: accessible label; {command} is the name of a command.
            &gettext("Move {command} up").fill(&[("command", title)]),
        );
        let down = icon_button(
            "go-down-symbolic",
            "toolbar-move-down",
            &gettext("Move down (Alt+Down)"),
            // Translators: accessible label; {command} is the name of a command.
            &gettext("Move {command} down").fill(&[("command", title)]),
        );
        let remove = icon_button(
            "list-remove-symbolic",
            "toolbar-remove",
            &gettext("Remove from toolbar"),
            // Translators: accessible label; {command} is the name of a command.
            &gettext("Remove {command} from the toolbar").fill(&[("command", title)]),
        );
        up.set_sensitive(index > 0);
        down.set_sensitive(index + 1 < count);
        for button in [&up, &down, &remove] {
            row.add_suffix(button);
        }
        {
            let editor = self.clone();
            up.connect_clicked(move |_| editor.move_row(index, -1, Part::Up));
            let editor = self.clone();
            down.connect_clicked(move |_| editor.move_row(index, 1, Part::Down));
            let editor = self.clone();
            remove.connect_clicked(move |_| editor.remove_row(index));
        }

        let keys = gtk::EventControllerKey::new();
        let editor = self.clone();
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            let relevant = modifiers
                & (gtk::gdk::ModifierType::ALT_MASK
                    | gtk::gdk::ModifierType::CONTROL_MASK
                    | gtk::gdk::ModifierType::SHIFT_MASK
                    | gtk::gdk::ModifierType::SUPER_MASK);
            if relevant != gtk::gdk::ModifierType::ALT_MASK {
                return glib::Propagation::Proceed;
            }
            let delta = match key {
                gtk::gdk::Key::Up => -1,
                gtk::gdk::Key::Down => 1,
                _ => return glib::Propagation::Proceed,
            };
            editor.move_row(index, delta, Part::Row);
            glib::Propagation::Stop
        });
        row.add_controller(keys);

        self.install_drag(&row, index);
        ToolbarRow {
            row,
            up,
            down,
            remove,
        }
    }

    fn install_drag(self: &Rc<Self>, row: &adw::ActionRow, index: usize) {
        let drag = gtk::DragSource::new();
        drag.set_actions(gtk::gdk::DragAction::MOVE);
        drag.connect_prepare(move |_, _, _| {
            Some(gtk::gdk::ContentProvider::for_value(
                &index.to_string().to_value(),
            ))
        });
        let dragged = row.downgrade();
        drag.connect_drag_begin(move |source, _| {
            if let Some(row) = dragged.upgrade() {
                let paintable = gtk::WidgetPaintable::new(Some(&row));
                source.set_icon(Some(&paintable), 0, 0);
            }
        });
        row.add_controller(drag);

        let drop = gtk::DropTarget::new(String::static_type(), gtk::gdk::DragAction::MOVE);
        let indicator = |row: &adw::ActionRow, after: Option<bool>| {
            row.remove_css_class("toolbar-drop-before");
            row.remove_css_class("toolbar-drop-after");
            match after {
                Some(false) => row.add_css_class("toolbar-drop-before"),
                Some(true) => row.add_css_class("toolbar-drop-after"),
                None => {}
            }
        };
        let target = row.downgrade();
        drop.connect_motion(move |_, _, y| {
            if let Some(row) = target.upgrade() {
                indicator(&row, Some(y > f64::from(row.height()) / 2.0));
            }
            gtk::gdk::DragAction::MOVE
        });
        let target = row.downgrade();
        drop.connect_leave(move |_| {
            if let Some(row) = target.upgrade() {
                indicator(&row, None);
            }
        });
        let target = row.downgrade();
        let editor = self.clone();
        drop.connect_drop(move |_, value, _, y| {
            let Some(row) = target.upgrade() else {
                return false;
            };
            indicator(&row, None);
            let Some(from) = value
                .get::<String>()
                .ok()
                .and_then(|text| text.parse::<usize>().ok())
            else {
                return false;
            };
            editor.drop_row(from, index, y > f64::from(row.height()) / 2.0)
        });
        row.add_controller(drop);
    }

    fn available_row(
        self: &Rc<Self>,
        available_index: usize,
        entry: &Entry,
    ) -> (adw::ActionRow, gtk::Button) {
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(&entry.title))
            .subtitle(glib::markup_escape_text(&entry.subtitle))
            .build();
        row.set_widget_name(&format!("toolbar-available-{}", entry.canonical));
        row.add_prefix(&gtk::Image::from_icon_name(&entry.icon));
        let add = icon_button(
            "list-add-symbolic",
            "toolbar-add",
            &gettext("Add to toolbar"),
            // Translators: accessible label; {command} is the name of a command.
            &gettext("Add {command} to the toolbar").fill(&[("command", &entry.title)]),
        );
        row.add_suffix(&add);
        row.set_activatable_widget(Some(&add));
        let editor = self.clone();
        let id = entry.canonical.clone();
        add.connect_clicked(move |_| editor.add_command(&id, available_index));
        (row, add)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::tests::{pump, settle, test_window};

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|id| (*id).to_owned()).collect()
    }

    #[test]
    fn move_by_swaps_neighbours_and_stops_at_the_ends() {
        let mut list = ids(&["a", "b", "c"]);
        assert_eq!(move_by(&mut list, 1, -1), Some(0));
        assert_eq!(list, ids(&["b", "a", "c"]));
        assert_eq!(move_by(&mut list, 0, -1), None);
        assert_eq!(move_by(&mut list, 2, 1), None);
        assert_eq!(move_by(&mut list, 0, 1), Some(1));
        assert_eq!(list, ids(&["a", "b", "c"]));
        assert_eq!(move_by(&mut Vec::new(), 0, 1), None);
    }

    #[test]
    fn drop_positions_account_for_the_removed_row() {
        let mut list = ids(&["a", "b", "c", "d"]);
        // a dropped below c lands between c and d.
        assert_eq!(drop_index(0, 2, true), 2);
        assert_eq!(move_to(&mut list, 0, 2), Some(2));
        assert_eq!(list, ids(&["b", "c", "a", "d"]));
        // d dropped above b becomes first.
        let to = drop_index(3, 0, false);
        assert_eq!(move_to(&mut list, 3, to), Some(0));
        assert_eq!(list, ids(&["d", "b", "c", "a"]));
        // Dropping a row next to itself changes nothing.
        assert_eq!(move_to(&mut list, 1, drop_index(1, 1, false)), None);
        assert_eq!(move_to(&mut list, 1, drop_index(1, 1, true)), None);
        assert_eq!(move_to(&mut list, 1, drop_index(1, 0, true)), None);
        assert_eq!(move_to(&mut list, 9, 0), None);
    }

    #[test]
    fn append_keeps_entries_unique_across_aliases() {
        let mut list = ids(&["back", "view-mode"]);
        assert!(!append(&mut list, "nav.back"));
        assert!(!append(&mut list, "back"));
        assert!(!append(&mut list, "view-mode"));
        assert!(append(&mut list, "file.copy"));
        assert_eq!(list, ids(&["back", "view-mode", "file.copy"]));
        // Unknown ids are kept as they are.
        assert!(append(&mut list, "plugin.thing"));
        assert!(!append(&mut list, "plugin.thing"));
    }

    #[test]
    fn available_entries_are_unique_and_have_buttons() {
        let entries = available_entries();
        let mut seen = std::collections::HashSet::new();
        for entry in &entries {
            assert!(seen.insert(entry.canonical.clone()), "{}", entry.canonical);
            assert!(entry.icon.len() > 1);
        }
        assert_eq!(entries[0].canonical, VIEW_MODE_ID);
    }

    /// The widget and its descendants in tree order.
    fn descendants(root: &gtk::Widget) -> Vec<gtk::Widget> {
        let mut found = vec![root.clone()];
        let mut child = root.first_child();
        while let Some(next) = child {
            child = next.next_sibling();
            found.extend(descendants(&next));
        }
        found
    }

    fn named(root: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
        descendants(root)
            .into_iter()
            .find(|widget| widget.widget_name() == name)
    }

    /// Toolbar row names in on-screen order.
    fn toolbar_rows(root: &gtk::Widget) -> Vec<String> {
        let rows: Vec<_> = descendants(root)
            .into_iter()
            .filter(|widget| widget.widget_name().starts_with("toolbar-row-"))
            .collect();
        rows.iter()
            .map(|row| {
                row.widget_name()
                    .trim_start_matches("toolbar-row-")
                    .to_owned()
            })
            .collect()
    }

    /// Canonical ids of the header toolbar's buttons, in order.
    fn header_buttons(window: &LcmdWindow) -> Vec<String> {
        let slot = window.toolbar_slot();
        let toolbar = slot.child().and_then(|child| {
            child
                .downcast_ref::<gtk::Viewport>()
                .and_then(gtk::Viewport::child)
                .or(Some(child))
        });
        let mut names = Vec::new();
        let mut child = toolbar.and_then(|toolbar| toolbar.first_child());
        while let Some(widget) = child {
            child = widget.next_sibling();
            let name = if widget.is::<gtk::MenuButton>() {
                VIEW_MODE_ID.to_owned()
            } else {
                widget
                    .downcast_ref::<gtk::Button>()
                    .and_then(gtk::Button::action_name)
                    .map(|action| action.trim_start_matches("win.").to_owned())
                    .unwrap_or_default()
            };
            names.push(name);
        }
        names
    }

    fn action_of(id: &str) -> String {
        if id == VIEW_MODE_ID {
            return id.to_owned();
        }
        lcmd_app::command_surfaces::resolve(id)
            .map(|command| command.action.to_owned())
            .unwrap()
    }

    fn click(root: &gtk::Widget, row: &str, button: &str) {
        let row = named(root, row).unwrap_or_else(|| panic!("row {row}"));
        let button = named(&row, button).unwrap_or_else(|| panic!("button {button}"));
        button.downcast::<gtk::Button>().unwrap().emit_clicked();
    }

    fn focused(window: &LcmdWindow) -> Option<gtk::Widget> {
        gtk::prelude::RootExt::focus(window)
    }

    #[test]
    #[ignore = "requires isolated X11 and a dedicated GTK thread"]
    #[allow(clippy::too_many_lines)]
    fn toolbar_editor_reorders_adds_removes_and_resets() {
        let (window, _directory) = test_window("toolbareditortest");
        let preferences = crate::settings::present_page(&window, Some("toolbar"));
        settle();
        let root = preferences.root.clone();
        let default = lcmd_core::Config::default().toolbar;

        // The rows show the current toolbar in order; the ends cannot move.
        assert_eq!(
            toolbar_rows(&root),
            [
                "nav.back",
                "nav.forward",
                "nav.up",
                "nav.home",
                "panel.refresh",
                "panel.new-tab",
                "view-mode",
                "panel.quick-search",
                "file.search"
            ]
        );
        let first = named(&root, "toolbar-row-nav.back").unwrap();
        assert!(!named(&first, "toolbar-move-up").unwrap().is_sensitive());
        assert!(named(&first, "toolbar-move-down").unwrap().is_sensitive());
        let last = named(&root, "toolbar-row-file.search").unwrap();
        assert!(named(&last, "toolbar-move-up").unwrap().is_sensitive());
        assert!(!named(&last, "toolbar-move-down").unwrap().is_sensitive());
        assert!(named(&root, "toolbar-available-nav.back").is_none());
        assert!(named(&root, "toolbar-available-file.copy").is_some());

        // Add two commands, then move the second one up.
        click(&root, "toolbar-available-file.copy", "toolbar-add");
        click(&root, "toolbar-available-file.move", "toolbar-add");
        let mut expected = default.clone();
        expected.extend(ids(&["file.copy", "file.move"]));
        assert_eq!(window.config_snapshot().toolbar, expected);
        assert!(named(&root, "toolbar-available-file.copy").is_none());
        click(&root, "toolbar-row-file.move", "toolbar-move-up");
        let n = default.len();
        expected.swap(n, n + 1);
        assert_eq!(window.config_snapshot().toolbar, expected);
        let real: Vec<_> = expected.iter().map(|id| action_of(id)).collect();
        assert_eq!(header_buttons(&window), real);
        assert_eq!(&toolbar_rows(&root)[n..], ["file.move", "file.copy"]);
        // Focus stays on the moved row's button.
        let up = named(&root, "toolbar-row-file.move")
            .and_then(|row| named(&row, "toolbar-move-up"))
            .unwrap();
        assert_eq!(focused(&window).as_ref(), Some(&up));

        // Alt+Down on the focused row moves it and keeps the focus.
        let row = named(&root, "toolbar-row-file.move").unwrap();
        row.grab_focus();
        let controller = row
            .observe_controllers()
            .into_iter()
            .flatten()
            .find_map(|object| object.downcast::<gtk::EventControllerKey>().ok())
            .unwrap();
        assert!(controller.emit_by_name::<bool>(
            "key-pressed",
            &[
                &gtk::gdk::Key::Down,
                &0_u32,
                &gtk::gdk::ModifierType::ALT_MASK
            ],
        ));
        expected.swap(n, n + 1);
        assert_eq!(window.config_snapshot().toolbar, expected);
        let moved = named(&root, "toolbar-row-file.move").unwrap();
        assert_eq!(focused(&window).as_ref(), Some(&moved));
        // A plain arrow key does nothing.
        let controller = moved
            .observe_controllers()
            .into_iter()
            .flatten()
            .find_map(|object| object.downcast::<gtk::EventControllerKey>().ok())
            .unwrap();
        assert!(!controller.emit_by_name::<bool>(
            "key-pressed",
            &[
                &gtk::gdk::Key::Down,
                &0_u32,
                &gtk::gdk::ModifierType::empty()
            ],
        ));

        // Dropping a row on another reorders as well.
        let editor_drop = {
            // Row 0 (back) dropped on the lower half of row 2 (up).
            let mut dropped = window.config_snapshot().toolbar;
            move_to(&mut dropped, 0, drop_index(0, 2, true));
            dropped
        };
        let target = named(&root, "toolbar-row-nav.up").unwrap();
        pump(|| target.height() > 0);
        let drop = target
            .observe_controllers()
            .into_iter()
            .flatten()
            .find_map(|object| object.downcast::<gtk::DropTarget>().ok())
            .unwrap();
        assert!(drop.emit_by_name::<bool>(
            "drop",
            &[
                &glib::BoxedValue("0".to_value()),
                &1.0f64,
                &f64::from(target.height())
            ],
        ));
        assert_eq!(window.config_snapshot().toolbar, editor_drop);

        // Remove returns the command to the available list.
        click(&root, "toolbar-row-file.move", "toolbar-remove");
        assert!(
            !window
                .config_snapshot()
                .toolbar
                .contains(&"file.move".to_owned())
        );
        assert!(named(&root, "toolbar-available-file.move").is_some());
        assert_eq!(
            header_buttons(&window).len(),
            window.config_snapshot().toolbar.len()
        );

        // The filter narrows the available commands.
        let filter = named(&root, "toolbar-filter").unwrap();
        filter
            .downcast::<adw::EntryRow>()
            .unwrap()
            .set_text("delete");
        assert!(named(&root, "toolbar-available-file.delete").is_some());
        assert!(named(&root, "toolbar-available-file.move").is_none());

        // Reset asks first, then restores the default order.
        crate::settings::toolbar_editor::RESET_DIALOG.with(|slot| *slot.borrow_mut() = None);
        named(&root, "toolbar-reset")
            .unwrap()
            .downcast::<gtk::Button>()
            .unwrap()
            .emit_clicked();
        let dialog = RESET_DIALOG
            .with(|slot| slot.borrow().clone())
            .expect("dialog");
        assert_ne!(window.config_snapshot().toolbar, default);
        dialog.emit_by_name_with_details::<()>(
            "response",
            glib::Quark::from_str("reset"),
            &[&"reset"],
        );
        assert_eq!(window.config_snapshot().toolbar, default);
        assert_eq!(
            toolbar_rows(&root),
            default.iter().map(|id| canonical(id)).collect::<Vec<_>>()
        );
        dialog.force_close();
        named(&root, "toolbar-filter")
            .unwrap()
            .downcast::<adw::EntryRow>()
            .unwrap()
            .set_text("");
        // Screenshots (when LCMD_SHOT_DIR is set): light and dark.
        let manager = adw::StyleManager::default();
        manager.set_color_scheme(adw::ColorScheme::ForceLight);
        crate::places::gui_tests::places_tests::screenshot("toolbar-editor-light");
        manager.set_color_scheme(adw::ColorScheme::ForceDark);
        crate::places::gui_tests::places_tests::screenshot("toolbar-editor-dark");
    }
}

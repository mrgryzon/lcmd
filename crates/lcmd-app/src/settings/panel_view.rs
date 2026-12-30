use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::optional_columns::{is_listed_column, is_usual_column, move_view_column};
use lcmd_core::removal::{self, Removed};
use lcmd_core::{ColumnConfig, Side, set_view_column};
use libadwaita as adw;
use libadwaita::prelude::*;

use super::editors::icon_button;
use super::{Section, column_chooser, save, window_weak};
use crate::i18n::{Fill, gettext};
use crate::window::LcmdWindow;
use crate::window::removal::on_undone;

pub(super) fn add_panel_view_editor(window: &LcmdWindow, section: &Section) {
    let group = section.new_block_group(
        &gettext("View modes"),
        &gettext("Columns shown in each panel view mode."),
        // Translators: search keywords of the View modes group in Preferences,
        // separated by spaces. Add words people may type to find it.
        &gettext("view mode columns custom width visible order hide narrow add remove"),
    );
    let modes = window.config_snapshot().view_modes;
    let names: Vec<_> = modes.iter().map(|mode| mode.name.as_str()).collect();
    let mode_model = gtk::StringList::new(&names);
    let chooser = adw::ComboRow::builder()
        .title(gettext("View mode"))
        .model(&mode_model)
        .selected(0)
        .build();
    // Only custom views have a name of their own to change, and can be removed.
    let name = adw::EntryRow::builder().title(gettext("Name")).build();
    let remove = icon_button("user-trash-symbolic", &gettext("Remove view"));
    name.add_suffix(&remove);
    // What a threshold of "Hide below" is compared with.
    let widths = gtk::Label::new(Some(&panel_widths(window)));
    widths.set_xalign(0.0);
    widths.set_wrap(true);
    widths.set_margin_top(12);
    widths.add_css_class("dim-label");
    widths.set_widget_name("panel-widths");
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    list.add_css_class("boxed-list");
    list.set_margin_top(12);
    let add_column = gtk::Button::with_label(&gettext("Add column…"));
    add_column.set_widget_name("view-add-column");
    add_column.set_halign(gtk::Align::Start);
    add_column.set_margin_top(12);
    let editor = Rc::new(ViewEditor {
        window: window.downgrade(),
        modes: Rc::new(RefCell::new(modes)),
        model: mode_model,
        chooser: chooser.downgrade(),
        name: name.downgrade(),
        list: list.downgrade(),
        add_column: add_column.downgrade(),
        shown: RefCell::default(),
        updating: Cell::new(false),
    });
    editor.show_selected();
    ViewEditor::follow_room(&editor);
    // The custom columns are listed by their titles and shown by the modes.
    let for_reload = Rc::downgrade(&editor);
    super::on_custom_columns_changed(move || {
        let Some(editor) = for_reload.upgrade() else {
            return false;
        };
        editor.reload()
    });
    let for_select = editor.clone();
    chooser.connect_selected_notify(move |_| {
        if !for_select.updating.get() {
            for_select.show_selected();
        }
    });
    let for_rename = editor.clone();
    name.connect_apply(move |_| for_rename.rename());
    let for_remove = editor.clone();
    let remove_button = remove.downgrade();
    remove.connect_clicked(move |_| for_remove.remove(&remove_button));
    let for_undo = Rc::downgrade(&editor);
    let remove_button = remove.downgrade();
    on_undone(move |undone_in, removal, restored| {
        let Some(editor) = for_undo.upgrade() else {
            return false;
        };
        if !matches!(removal.item, Removed::ViewMode(_)) {
            return true;
        }
        if !editor.reload() {
            return false;
        }
        editor.change_model(restored.index, |_| {});
        if editor.window.upgrade().as_ref() == Some(undone_in)
            && let Some(remove) = remove_button.upgrade()
        {
            remove.grab_focus();
        }
        true
    });
    group.add(&chooser);
    group.add(&name);
    group.add(&widths);
    group.add(&list);
    group.add(&add_column);
    let for_column = Rc::downgrade(&editor);
    add_column.connect_clicked(move |_| {
        if let Some(editor) = for_column.upgrade() {
            ViewEditor::choose_column(&editor);
        }
    });
    let add_mode = gtk::Button::with_label(&gettext("Add custom view mode"));
    add_mode.set_margin_top(12);
    add_mode.connect_clicked(move |_| editor.add());
    group.add(&add_mode);
}

/// How wide the two panels are now, in logical pixels.
fn panel_widths(window: &LcmdWindow) -> String {
    let width = |side| {
        let panel = window.panel(side);
        Some(panel.panel_width()).filter(|width| *width > 0 && panel.is_visible())
    };
    match (width(Side::Left), width(Side::Right)) {
        (Some(left), Some(right)) => {
            // Translators: {left} and {right} are widths of the two file panels, in pixels.
            gettext("Panel widths now: left {left} px, right {right} px.")
                .fill(&[("left", &left), ("right", &right)])
        }
        (Some(width), None) => {
            // Translators: {width} is the width of the left file panel, in pixels.
            gettext("Panel width now: left {width} px (the right panel is hidden).")
                .fill(&[("width", &width)])
        }
        (None, Some(width)) => {
            // Translators: {width} is the width of the right file panel, in pixels.
            gettext("Panel width now: right {width} px (the left panel is hidden).")
                .fill(&[("width", &width)])
        }
        (None, None) => String::new(),
    }
}

/// The View modes group: a chooser and what it shows of the chosen mode.
struct ViewEditor {
    window: glib::WeakRef<LcmdWindow>,
    modes: Rc<RefCell<Vec<lcmd_core::ViewModeConfig>>>,
    model: gtk::StringList,
    // Weak: the handlers of these widgets hold the editor.
    chooser: glib::WeakRef<adw::ComboRow>,
    name: glib::WeakRef<adw::EntryRow>,
    list: glib::WeakRef<gtk::ListBox>,
    add_column: glib::WeakRef<gtk::Button>,
    /// The id of the view whose columns are listed.
    shown: RefCell<String>,
    /// The model of the chooser is being changed: what is shown follows after.
    updating: Cell<bool>,
}

impl ViewEditor {
    fn selected(&self) -> Option<lcmd_core::ViewModeConfig> {
        let index = self.chooser.upgrade()?.selected() as usize;
        self.modes.borrow().get(index).cloned()
    }

    fn show_selected(&self) {
        let (Some(list), Some(name)) = (self.list.upgrade(), self.name.upgrade()) else {
            return;
        };
        while let Some(child) = list.first_child() {
            list.remove(&child);
        }
        let mode = self.selected();
        let custom = mode
            .as_ref()
            .filter(|mode| lcmd_core::is_custom_view(&mode.id));
        name.set_visible(custom.is_some());
        // Setting the text must not offer to apply it.
        name.set_show_apply_button(false);
        name.set_text(custom.map_or("", |mode| &mode.name));
        name.set_show_apply_button(true);
        name.remove_css_class("error");
        if let Some(add) = self.add_column.upgrade() {
            add.set_visible(mode.as_ref().is_some_and(|mode| mode.kind == "columns"));
        }
        if let Some(mode) = mode {
            append_column_rows(
                window_weak(&self.window),
                &list,
                &self.modes,
                &mode.id,
                &self.add_column,
            );
            mode.id.clone_into(&mut self.shown.borrow_mut());
            self.note_room();
        }
    }

    /// Keeps the notes of [`Self::note_room`] right from now on.
    fn follow_room(editor: &Rc<Self>) {
        let weak = Rc::downgrade(editor);
        super::on_columns_fit_changed(move || {
            weak.upgrade().is_some_and(|editor| editor.note_room())
        });
    }

    /// Says under each column that the view shows, but that no panel with this
    /// view has room for now, that it is not visible. `false` once the group
    /// is gone.
    fn note_room(&self) -> bool {
        let (Some(window), Some(list)) = (self.window.upgrade(), self.list.upgrade()) else {
            return false;
        };
        let mode_id = self.shown.borrow().clone();
        // The window's modes: the editor's own may be borrowed for a change.
        let modes = window.view_modes();
        let Some(mode) = modes.iter().find(|mode| mode.id == mode_id) else {
            return true;
        };
        let panels: Vec<Side> = [Side::Left, Side::Right]
            .into_iter()
            .filter(|side| {
                let panel = window.panel(*side);
                panel.is_visible() && panel.panel_width() > 0 && panel.configured_mode() == mode_id
            })
            .collect();
        for column in &mode.columns {
            let Some(row) = find_column_row(&list, &column.id) else {
                continue;
            };
            let no_room = column.visible
                && !panels.is_empty()
                && !panels
                    .iter()
                    .any(|side| window.view_mode_shows(*side, &mode_id, &column.id));
            set_note(&row, no_room);
        }
        true
    }

    /// Opens the dialog that adds columns to the shown view.
    fn choose_column(editor: &Rc<Self>) {
        let (Some(window), Some(mode)) = (editor.window.upgrade(), editor.selected()) else {
            return;
        };
        let id = mode.id.clone();
        let weak = Rc::downgrade(editor);
        let button = editor.add_column.clone();
        column_chooser::open(
            &window,
            &mode,
            move |column| {
                if let Some(editor) = weak.upgrade() {
                    editor.add_to_view(&id, column);
                }
            },
            move || {
                if let Some(button) = button.upgrade() {
                    button.grab_focus();
                }
            },
        );
    }

    fn add_to_view(&self, mode_id: &str, column: &str) {
        match self.modes.borrow_mut().iter_mut().find(|m| m.id == mode_id) {
            Some(mode) => set_view_column(mode, column, true),
            None => return,
        }
        self.save();
        self.show_selected();
    }

    /// Changes the chooser's model, then shows the mode `index`.
    fn change_model(&self, index: usize, change: impl FnOnce(&gtk::StringList)) {
        let Some(chooser) = self.chooser.upgrade() else {
            return;
        };
        self.updating.set(true);
        change(&self.model);
        chooser.set_selected(u32::try_from(index).unwrap_or(u32::MAX));
        self.updating.set(false);
        self.show_selected();
    }

    /// Reads the view modes again; `false` once the group is gone.
    fn reload(&self) -> bool {
        let (Some(window), Some(chooser)) = (self.window.upgrade(), self.chooser.upgrade()) else {
            return false;
        };
        let selected = chooser.selected() as usize;
        let modes = window.config_snapshot().view_modes;
        let names: Vec<String> = modes.iter().map(|mode| mode.name.clone()).collect();
        let selected = selected.min(names.len().saturating_sub(1));
        *self.modes.borrow_mut() = modes;
        self.change_model(selected, |model| {
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            model.splice(0, model.n_items(), &names);
        });
        true
    }

    fn save(&self) {
        let modes = self.modes.borrow().clone();
        save(window_weak(&self.window), "view_modes", &modes);
    }

    fn add(&self) {
        let mut modes = self.modes.borrow_mut();
        let index = modes.len();
        let suffix = (1..=index + 1)
            .find(|suffix| {
                !modes
                    .iter()
                    .any(|mode| mode.id == format!("custom-{suffix}"))
            })
            .unwrap_or(index + 1);
        let mut mode = modes
            .first()
            .cloned()
            .unwrap_or_else(lcmd_core::ViewModeConfig::default);
        mode.columns.retain(is_listed_column);
        mode.id = format!("custom-{suffix}");
        // Translators: name of a new custom view mode; {number} is a counter.
        mode.name = gettext("Custom {number}").fill(&[("number", &suffix)]);
        "columns".clone_into(&mut mode.kind);
        let name = mode.name.clone();
        modes.push(mode);
        drop(modes);
        self.change_model(index, |model| model.append(&name));
        self.save();
    }

    /// Gives the chosen custom view the name in the entry; its id stays.
    fn rename(&self) {
        let (Some(chooser), Some(entry)) = (self.chooser.upgrade(), self.name.upgrade()) else {
            return;
        };
        let index = chooser.selected() as usize;
        let name = entry.text().trim().to_owned();
        if name.is_empty() {
            entry.add_css_class("error");
            if let Some(window) = window_weak(&self.window) {
                window.show_setting_error(&gettext("A view mode needs a name."));
            }
            return;
        }
        match self.modes.borrow_mut().get_mut(index) {
            Some(mode) if lcmd_core::is_custom_view(&mode.id) => mode.name.clone_from(&name),
            _ => return,
        }
        let position = u32::try_from(index).unwrap_or(u32::MAX);
        self.change_model(index, |model| model.splice(position, 1, &[&name]));
        self.save();
    }

    /// Removes the shown custom view; the next one is shown, and has the
    /// focus on its own Remove button.
    fn remove(&self, button: &glib::WeakRef<gtk::Button>) {
        let Some(mode) = self
            .selected()
            .filter(|mode| lcmd_core::is_custom_view(&mode.id))
        else {
            return;
        };
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let Some(index) =
            window.remove_entry(None, |config| removal::remove_view_mode(config, &mode.id))
        else {
            return;
        };
        self.reload();
        let modes = self.modes.borrow().clone();
        let is_custom = |index: usize| {
            modes
                .get(index)
                .is_some_and(|mode| lcmd_core::is_custom_view(&mode.id))
        };
        let next = if is_custom(index) {
            index
        } else {
            index.saturating_sub(1)
        };
        self.change_model(next, |_| {});
        if is_custom(next)
            && let Some(button) = button.upgrade()
        {
            button.grab_focus();
        } else if let Some(chooser) = self.chooser.upgrade() {
            chooser.grab_focus();
        }
    }
}

/// A column is listed by the title of its header, a custom column by its
/// configured title; one without a definition by its id.
pub(super) fn column_label(id: &str) -> String {
    crate::panel::column_view::builtin_column_title(id).unwrap_or_else(|| {
        crate::panel::custom_columns::current()
            .get_view(id)
            .map_or_else(|| id.to_owned(), |custom| custom.title.clone())
    })
}

pub(super) fn append_column_rows(
    window: Option<LcmdWindow>,
    list: &gtk::ListBox,
    modes: &Rc<RefCell<Vec<lcmd_core::ViewModeConfig>>>,
    mode_id: &str,
    add_column: &glib::WeakRef<gtk::Button>,
) {
    let Some(window) = window else {
        return;
    };
    let mut columns = modes
        .borrow()
        .iter()
        .find(|mode| mode.id == mode_id)
        .map(|mode| mode.columns.clone())
        .unwrap_or_default();
    // A usual column has a check box; any other one is listed while the view
    // shows it, and can be removed.
    columns.retain(is_listed_column);
    // The titles share a width, so that the width fields line up.
    let titles = gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal);
    // So do the Remove buttons and the room kept for them in the other rows,
    // so that every row wraps alike.
    let ends = gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal);
    for column in columns {
        let row = gtk::ListBoxRow::new();
        row.set_widget_name(&column.id);
        row.set_activatable(false);
        row.set_tooltip_text(Some(&gettext("Drag to reorder columns")));
        // Wraps in a narrow window.
        let line = adw::WrapBox::new();
        line.set_child_spacing(12);
        line.set_line_spacing(6);
        line.set_hexpand(true);
        let title = column_label(&column.id);
        let enabled = is_usual_column(&column.id).then(|| {
            let check = gtk::CheckButton::with_label(&title);
            check.set_active(column.visible);
            check
        });
        let name: gtk::Widget = match &enabled {
            Some(check) => check.clone().upcast(),
            None => plain_title(&title),
        };
        titles.add_widget(&name);
        let width = gtk::SpinButton::with_range(0.0, 2048.0, 8.0);
        width.set_value(f64::from(column.width));
        line.append(&name);
        line.append(&move_buttons(&window, list, modes, mode_id, &column.id));
        crate::a11y::label(&width, &gettext("Column width (0 is automatic)"));
        let width_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        width_box.append(&field_label(&gettext("Width (0 is automatic)")));
        width_box.append(&width);
        line.append(&width_box);
        // The Name column is never hidden.
        let threshold = (column.id != "name").then(|| threshold_field(column.hide_below));
        if let Some((hide_box, _)) = &threshold {
            line.append(hide_box);
        }
        // At the right edge, after the fields.
        let end: gtk::Widget = if enabled.is_none() {
            remove_column_button(&window, list, modes, mode_id, &column.id, add_column).upcast()
        } else {
            gtk::Box::new(gtk::Orientation::Horizontal, 0).upcast()
        };
        ends.add_widget(&end);
        row.set_child(Some(&row_content(&line, &end)));
        list.append(&row);
        install_column_drag(&window, list, modes, mode_id, &column.id, &row);
        let weak = window.downgrade();
        let (width_modes, width_mode, width_column) =
            (modes.clone(), mode_id.to_owned(), column.id.clone());
        width.connect_value_changed(move |spin| {
            let value = spin.value_as_int().max(0).cast_unsigned();
            change_column(&weak, &width_modes, &width_mode, &width_column, |column| {
                column.width = value;
            });
        });
        if let Some((_, spin)) = threshold {
            let weak = window.downgrade();
            let (modes, mode_id, column_id) =
                (modes.clone(), mode_id.to_owned(), column.id.clone());
            spin.connect_value_changed(move |spin| {
                let value = spin.value_as_int().max(0).cast_unsigned();
                change_column(&weak, &modes, &mode_id, &column_id, |column| {
                    column.hide_below = value;
                });
            });
        }
        if let Some(check) = enabled {
            let weak = window.downgrade();
            let (modes, mode_id, column_id) = (modes.clone(), mode_id.to_owned(), column.id);
            check.connect_toggled(move |check| {
                let active = check.is_active();
                change_column(&weak, &modes, &mode_id, &column_id, |column| {
                    column.visible = active;
                });
            });
        }
    }
    update_move_buttons(list);
}

/// The fields of a column row with what ends it, and the line under them that
/// [`set_note`] shows.
fn row_content(fields: &adw::WrapBox, end: &gtk::Widget) -> gtk::Box {
    let line = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    line.append(fields);
    line.append(end);
    let note = gtk::Label::new(Some(&gettext("Not visible now: the panel is too narrow.")));
    note.set_widget_name("no-room");
    note.set_xalign(0.0);
    note.set_wrap(true);
    note.add_css_class("caption");
    note.add_css_class("dim-label");
    note.set_visible(false);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
    content.set_margin_start(12);
    content.set_margin_end(12);
    content.set_margin_top(6);
    content.set_margin_bottom(6);
    content.append(&line);
    content.append(&note);
    content
}

/// Shows or hides the note of a row; a screen reader has it as the row's
/// description.
fn set_note(row: &gtk::ListBoxRow, shown: bool) {
    let Some(note) = find_named(row.upcast_ref(), "no-room").and_downcast::<gtk::Label>() else {
        return;
    };
    note.set_visible(shown);
    if shown {
        row.update_property(&[gtk::accessible::Property::Description(&note.label())]);
    } else {
        row.reset_property(gtk::AccessibleProperty::Description);
    }
}

/// The title of a column without a check box, in line with the titles of
/// those with one: an unseen check box keeps its place.
fn plain_title(title: &str) -> gtk::Widget {
    let space = gtk::CheckButton::builder()
        .label("")
        .accessible_role(gtk::AccessibleRole::Presentation)
        .sensitive(false)
        .can_target(false)
        .focusable(false)
        .opacity(0.0)
        .build();
    let line = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    line.append(&space);
    line.append(&gtk::Label::new(Some(title)));
    line.upcast()
}

/// The button that takes a column out of the view. The focus goes to the next
/// such button, else to "Add column…".
fn remove_column_button(
    window: &LcmdWindow,
    list: &gtk::ListBox,
    modes: &Rc<RefCell<Vec<lcmd_core::ViewModeConfig>>>,
    mode_id: &str,
    column_id: &str,
    add_column: &glib::WeakRef<gtk::Button>,
) -> gtk::Button {
    let button = icon_button("user-trash-symbolic", &gettext("Remove from view"));
    button.set_widget_name("remove-column");
    let weak = window.downgrade();
    let (modes, list, add_column) = (modes.clone(), list.downgrade(), add_column.clone());
    let (mode_id, column_id) = (mode_id.to_owned(), column_id.to_owned());
    button.connect_clicked(move |_| {
        let Some(list) = list.upgrade() else { return };
        let Some(row) = find_column_row(&list, &column_id) else {
            return;
        };
        let mut next = row.next_sibling();
        let next = loop {
            let Some(widget) = next else { break None };
            if let Some(button) = find_named(&widget, "remove-column") {
                break Some(button);
            }
            next = widget.next_sibling();
        };
        match next {
            Some(next) => {
                next.grab_focus();
            }
            None => {
                if let Some(add) = add_column.upgrade() {
                    add.grab_focus();
                }
            }
        }
        // Hidden, not dropped: its width is there when it is added again.
        change_column(&weak, &modes, &mode_id, &column_id, |column| {
            column.visible = false;
        });
        list.remove(&row);
        update_move_buttons(&list);
    });
    button
}

fn find_named(root: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
    if root.widget_name() == name {
        return Some(root.clone());
    }
    let mut child = root.first_child();
    while let Some(widget) = child {
        if let Some(found) = find_named(&widget, name) {
            return Some(found);
        }
        child = widget.next_sibling();
    }
    None
}

/// The label of a field of a column row: on one line where there is room, and
/// wrapped in a narrow window.
fn field_label(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_wrap(true);
    label.set_natural_wrap_mode(gtk::NaturalWrapMode::None);
    label.set_xalign(0.0);
    label
}

/// The "Hide below" field of a column row.
fn threshold_field(value: u32) -> (gtk::Box, gtk::SpinButton) {
    let tooltip = gettext(
        "Show this column only while its panel is at least this many pixels wide (0: only hidden when the Name column would get too narrow)",
    );
    let spin = gtk::SpinButton::with_range(0.0, 9999.0, 10.0);
    spin.set_value(f64::from(value));
    spin.set_widget_name("hide-below");
    spin.set_tooltip_text(Some(&tooltip));
    crate::a11y::label(&spin, &gettext("Hide below (0 is automatic)"));
    let field = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let label = field_label(&gettext("Hide below"));
    label.set_tooltip_text(Some(&tooltip));
    field.append(&label);
    field.append(&spin);
    (field, spin)
}

/// The "Move column up" and "Move column down" buttons of a column row.
fn move_buttons(
    window: &LcmdWindow,
    list: &gtk::ListBox,
    modes: &Rc<RefCell<Vec<lcmd_core::ViewModeConfig>>>,
    mode_id: &str,
    column_id: &str,
) -> gtk::Box {
    let arrows = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    for (name, icon, tooltip, delta) in [
        (
            "move-up",
            "go-up-symbolic",
            gettext("Move column up"),
            -1_isize,
        ),
        (
            "move-down",
            "go-down-symbolic",
            gettext("Move column down"),
            1,
        ),
    ] {
        let button = icon_button(icon, &tooltip);
        button.set_widget_name(name);
        let weak = window.downgrade();
        let modes = modes.clone();
        let list = list.downgrade();
        let mode_id = mode_id.to_owned();
        let column_id = column_id.to_owned();
        button.connect_clicked(move |button| {
            let Some(list) = list.upgrade() else { return };
            let target = modes
                .borrow()
                .iter()
                .find(|mode| mode.id == mode_id)
                .and_then(|mode| {
                    let mut listed = mode.columns.iter().filter(|c| is_listed_column(c));
                    let index = listed.clone().position(|c| c.id == column_id)?;
                    let target = listed.nth(index.checked_add_signed(delta)?)?;
                    Some(target.id.clone())
                });
            let Some(target) = target else { return };
            reorder(&weak, &list, &modes, &mode_id, &column_id, &target);
            // Moving the row dropped the focus: put it back, on the other
            // button when the column has reached the end of the list.
            if button.is_sensitive() {
                button.grab_focus();
            } else if let Some(other) = button.next_sibling().or_else(|| button.prev_sibling()) {
                other.grab_focus();
            }
        });
        arrows.append(&button);
    }
    arrows
}

/// Lets a column row be dragged onto another one, to reorder with the pointer.
fn install_column_drag(
    window: &LcmdWindow,
    list: &gtk::ListBox,
    modes: &Rc<RefCell<Vec<lcmd_core::ViewModeConfig>>>,
    mode_id: &str,
    column_id: &str,
    row: &gtk::ListBoxRow,
) {
    let drag = gtk::DragSource::new();
    drag.set_actions(gtk::gdk::DragAction::MOVE);
    let dragged_id = column_id.to_owned();
    drag.connect_prepare(move |_, _, _| {
        Some(gtk::gdk::ContentProvider::for_value(&dragged_id.to_value()))
    });
    // The default picture would be the dragged value, the column's id.
    let title = column_label(column_id);
    drag.connect_drag_begin(move |_, drag| {
        if let Ok(icon) = gtk::DragIcon::for_drag(drag).downcast::<gtk::DragIcon>() {
            icon.set_child(Some(&gtk::Label::new(Some(&title))));
        }
    });
    row.add_controller(drag);
    let drop = gtk::DropTarget::new(String::static_type(), gtk::gdk::DragAction::MOVE);
    let weak = window.downgrade();
    let modes_for_drop = modes.clone();
    let list_for_drop = list.downgrade();
    let drop_mode_id = mode_id.to_owned();
    let target_id = column_id.to_owned();
    drop.connect_drop(move |_, value, _, _| {
        let (Ok(source_id), Some(list)) = (value.get::<String>(), list_for_drop.upgrade()) else {
            return false;
        };
        reorder(
            &weak,
            &list,
            &modes_for_drop,
            &drop_mode_id,
            &source_id,
            &target_id,
        )
    });
    row.add_controller(drop);
}

/// Moves the column `source` to the place of `target`, in the configuration and
/// in the list.
fn reorder(
    weak: &glib::WeakRef<LcmdWindow>,
    list: &gtk::ListBox,
    modes: &Rc<RefCell<Vec<lcmd_core::ViewModeConfig>>>,
    mode_id: &str,
    source: &str,
    target: &str,
) -> bool {
    let Some(source_row) = find_column_row(list, source) else {
        return false;
    };
    let Some(position) = move_column(modes, mode_id, source, target) else {
        return false;
    };
    list.remove(&source_row);
    list.insert(&source_row, i32::try_from(position).unwrap_or(i32::MAX));
    update_move_buttons(list);
    let saved = modes.borrow().clone();
    save(window_weak(weak), "view_modes", &saved);
    true
}

/// The first column cannot move up and the last one cannot move down.
fn update_move_buttons(list: &gtk::ListBox) {
    fn set(root: &gtk::Widget, name: &str, sensitive: bool) {
        if root.widget_name() == name {
            root.set_sensitive(sensitive);
        }
        let mut child = root.first_child();
        while let Some(widget) = child {
            set(&widget, name, sensitive);
            child = widget.next_sibling();
        }
    }
    let mut child = list.first_child();
    let mut first = true;
    while let Some(row) = child {
        child = row.next_sibling();
        set(&row, "move-up", !first);
        set(&row, "move-down", child.is_some());
        first = false;
    }
}

pub(super) fn find_column_row(list: &gtk::ListBox, column_id: &str) -> Option<gtk::ListBoxRow> {
    let mut child = list.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        if let Ok(row) = widget.downcast::<gtk::ListBoxRow>()
            && row.widget_name() == column_id
        {
            return Some(row);
        }
    }
    None
}

pub(super) fn move_column(
    modes: &Rc<RefCell<Vec<lcmd_core::ViewModeConfig>>>,
    mode_id: &str,
    source_id: &str,
    target_id: &str,
) -> Option<usize> {
    let mut modes = modes.borrow_mut();
    let mode = modes.iter_mut().find(|mode| mode.id == mode_id)?;
    move_view_column(mode, source_id, target_id)
}

pub(super) fn change_column(
    weak: &glib::WeakRef<LcmdWindow>,
    modes: &Rc<RefCell<Vec<lcmd_core::ViewModeConfig>>>,
    mode_id: &str,
    column_id: &str,
    change: impl FnOnce(&mut ColumnConfig),
) {
    let mut modes = modes.borrow_mut();
    if let Some(column) = modes
        .iter_mut()
        .find(|mode| mode.id == mode_id)
        .and_then(|mode| {
            mode.columns
                .iter_mut()
                .find(|column| column.id == column_id)
        })
    {
        change(column);
    }
    if let Some(window) = window_weak(weak) {
        save(Some(window), "view_modes", &*modes);
    }
}

/// How a captured shortcut changes a command's bindings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CaptureMode {
    /// The captured key becomes the command's only binding.
    Replace,
    /// The captured key is added to the command's existing bindings.
    Add,
}

/// The open shortcut-capture dialog and its key controller (kept so tests
/// can deliver key presses without a display server).
pub(super) type CaptureSlot = Rc<
    RefCell<
        Option<(
            crate::dialogs::question_dialog::QuestionDialog,
            gtk::EventControllerKey,
        )>,
    >,
>;

//! The select / unselect / filter-by-pattern dialog: a pattern entry with a
//! Glob/Regex switch and a case option, a live match preview with inline
//! errors, recently used patterns and user-defined saved patterns.
//!
//! Recents are one list shared by the three commands (a pattern typed for
//! "select" is just as likely to be wanted for "filter"); they live in the
//! session (`dialog_histories.patterns`). Saved patterns live in the
//! configuration (`patterns.saved`).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::SystemTime;
use std::{cell::Cell, rc::Rc};

use adw::prelude::*;
use gtk::glib;
use lcmd_core::removal;
use lcmd_core::{
    Entry, EntryKey, MarkConditions, MarkMatching, Msg, Pattern, PatternKind, RECENT_PATTERN_LIMIT,
    SavedPattern,
};
use libadwaita as adw;

use crate::dialogs::mark_conditions_ui::{ConditionsUi, problem_text};
use crate::i18n::{Fill, gettext, pgettext};
use crate::window::LcmdWindow;
use crate::window::removal::{accept_undo_key, on_undone, toasts_in_popover};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PatternAction {
    Mark,
    Unmark,
    Filter,
}

impl PatternAction {
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        match name {
            "mark" => Some(Self::Mark),
            "unmark" => Some(Self::Unmark),
            "filter" => Some(Self::Filter),
            _ => None,
        }
    }

    pub(crate) fn title(self) -> String {
        match self {
            Self::Mark => gettext("Select by pattern"),
            Self::Unmark => gettext("Unselect by pattern"),
            Self::Filter => gettext("Filter by pattern"),
        }
    }

    fn button(self) -> String {
        match self {
            Self::Mark => pgettext("button", "Select"),
            Self::Unmark => pgettext("button", "Unselect"),
            Self::Filter => pgettext("button", "Filter"),
        }
    }
}

struct Ui {
    window: glib::WeakRef<LcmdWindow>,
    dialog: glib::WeakRef<adw::Dialog>,
    entry: gtk::Entry,
    glob: gtk::ToggleButton,
    regex: gtk::ToggleButton,
    case: gtk::CheckButton,
    preview: gtk::Label,
    error: gtk::Label,
    apply: gtk::Button,
    names: Vec<String>,
    /// Select and unselect: the visible entries, what the conditions look at.
    entries: Vec<Arc<Entry>>,
    /// The calculated sizes of folders (a size condition needs them).
    folder_sizes: Arc<HashMap<EntryKey, u64>>,
    /// Select and unselect: the size, date and attribute conditions.
    conditions: Option<Rc<ConditionsUi>>,
    recents_button: gtk::MenuButton,
    recents_list: gtk::ListBox,
    saved_button: gtk::MenuButton,
    saved_list: gtk::ListBox,
    save_row: gtk::Box,
    save_name: gtk::Entry,
    save_confirm: gtk::Button,
    editing: Cell<Option<usize>>,
    action: PatternAction,
}

impl Ui {
    /// `run` as a handler of one of the widgets: it holds this form weakly, or
    /// the widgets and the form would keep each other in memory.
    fn weakly<T>(self: &Rc<Self>, run: impl Fn(&Rc<Self>, &T) + 'static) -> impl Fn(&T) + 'static {
        let weak = Rc::downgrade(self);
        move |value| {
            if let Some(ui) = weak.upgrade() {
                run(&ui, value);
            }
        }
    }

    fn pattern(&self) -> Pattern {
        Pattern {
            kind: if self.regex.is_active() {
                PatternKind::Regex
            } else {
                PatternKind::Glob
            },
            text: self.entry.text().to_string(),
            case_sensitive: self.case.is_active(),
        }
    }

    fn set_pattern(&self, pattern: &Pattern) {
        self.glob.set_active(pattern.kind == PatternKind::Glob);
        self.regex.set_active(pattern.kind == PatternKind::Regex);
        self.case.set_active(pattern.case_sensitive);
        self.entry.set_text(&pattern.text);
        self.entry.set_position(-1);
        self.refresh();
    }

    /// The conditions as typed, validated; none for the filter. A problem is
    /// shown at its field.
    fn checked_conditions(&self) -> Result<Option<MarkConditions>, String> {
        let Some(ui) = &self.conditions else {
            return Ok(None);
        };
        match ui.config().conditions() {
            Ok(conditions) => {
                ui.show_errors(&[]);
                Ok(Some(conditions))
            }
            Err(errors) => {
                ui.show_errors(&errors);
                Err(problem_text(errors[0].problem))
            }
        }
    }

    /// How many entries the pattern (and the conditions) select.
    fn count(&self, mask: &lcmd_core::Mask, conditions: Option<&MarkConditions>) -> (usize, usize) {
        match conditions {
            Some(conditions) => (
                conditions
                    .select(&self.entries, mask, &self.folder_sizes, SystemTime::now())
                    .count(),
                self.entries.len(),
            ),
            None => (
                self.names.iter().filter(|name| mask.matches(name)).count(),
                self.names.len(),
            ),
        }
    }

    /// Recomputes the preview and the inline error; the apply button follows.
    fn refresh(&self) {
        let conditions = self.checked_conditions();
        match (self.pattern().compile(), conditions) {
            (Ok(mask), Ok(conditions)) => {
                self.entry.remove_css_class("error");
                self.error.set_visible(false);
                let (count, total) = self.count(&mask, conditions.as_ref());
                // Translators: {count} is how many entries match the pattern.
                self.preview.set_label(
                    &lcmd_core::plural::plural_len(
                        total,
                        "Matches {count} of 1 entry",
                        "Matches {count} of {n} entries",
                    )
                    .fill(&[("count", &count)]),
                );
                self.preview.set_visible(true);
                self.apply.set_sensitive(true);
            }
            (Err(error), _) => {
                self.entry.add_css_class("error");
                self.error.set_label(&error.to_string());
                self.error.set_visible(true);
                self.preview.set_visible(false);
                self.apply.set_sensitive(false);
            }
            (Ok(_), Err(message)) => {
                self.entry.remove_css_class("error");
                self.error.set_label(&message);
                self.error.set_visible(true);
                self.preview.set_visible(false);
                self.apply.set_sensitive(false);
            }
        }
    }

    fn pick(&self, pattern: &Pattern, button: &gtk::MenuButton) {
        self.set_pattern(pattern);
        button.popdown();
        self.entry.grab_focus();
        self.entry.set_position(-1);
    }

    fn submit(&self) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let pattern = self.pattern();
        let Ok(mask) = pattern.compile() else {
            self.refresh();
            return;
        };
        let Ok(conditions) = self.checked_conditions() else {
            self.refresh();
            return;
        };
        let side = window.active();
        window.dispatch(Msg::SwitchActiveTo(side));
        window.pattern_history_edit(|recents| {
            lcmd_core::push_recent(recents, pattern, RECENT_PATTERN_LIMIT);
        });
        let marked = self.action == PatternAction::Mark;
        match (self.action, conditions) {
            (PatternAction::Filter, _) => window.dispatch(Msg::SetFilter(mask)),
            (_, Some(conditions)) if !conditions.is_empty() => {
                window.dispatch(Msg::MarkMatching(Box::new(MarkMatching {
                    mask,
                    conditions: Arc::new(conditions),
                    folder_sizes: self.folder_sizes.clone(),
                    now: SystemTime::now(),
                    marked,
                })));
            }
            _ => window.dispatch(Msg::MarkMask { mask, marked }),
        }
        if let Some(ui) = &self.conditions {
            let remembered = ui.config();
            if remembered != window.config_snapshot().mark_conditions {
                // A failure to write the state file must not undo the marking.
                let _ = window.save_config_setting("mark_conditions", &remembered);
            }
        }
        if let Some(dialog) = self.dialog.upgrade() {
            dialog.close();
        }
        // A filter can move the cursor, but the closed dialog gives the focus
        // back to the row that had it before.
        if self.action == PatternAction::Filter {
            window.panel(side).focus_list();
        }
    }

    fn say(&self, message: &str) {
        self.preview.set_label(message);
        self.preview.set_visible(true);
    }

    fn rebuild_recents(self: &Rc<Self>) {
        clear(&self.recents_list);
        let recents = self
            .window
            .upgrade()
            .map(|window| window.pattern_history())
            .unwrap_or_default();
        if recents.is_empty() {
            self.recents_list
                .append(&placeholder(&gettext("No recent patterns")));
        }
        for (index, pattern) in recents.iter().enumerate() {
            let row = pattern_row(
                &pattern.text,
                &describe(pattern.kind, pattern.case_sensitive),
            );
            let remove = row_button(
                "window-close-symbolic",
                &gettext("Remove from recent patterns"),
            );
            remove.connect_clicked(self.weakly(move |ui, _| ui.remove_recent(index)));
            row.child()
                .and_downcast::<gtk::Box>()
                .expect("row box")
                .append(&remove);
            self.recents_list.append(&row);
        }
        focus_first_row(&self.recents_list);
    }

    fn remove_recent(self: &Rc<Self>, index: usize) {
        if let Some(window) = self.window.upgrade() {
            window.pattern_history_edit(|recents| {
                lcmd_core::remove_recent(recents, index);
            });
        }
        self.rebuild_recents();
    }

    fn clear_recents(self: &Rc<Self>) {
        if let Some(window) = self.window.upgrade() {
            window.pattern_history_edit(Vec::clear);
        }
        self.rebuild_recents();
    }

    fn saved(&self) -> Vec<SavedPattern> {
        self.window
            .upgrade()
            .map(|window| window.config_snapshot().patterns.saved)
            .unwrap_or_default()
    }

    fn store_saved(&self, saved: &[SavedPattern]) -> bool {
        let Some(window) = self.window.upgrade() else {
            return false;
        };
        match window.save_config_setting("patterns.saved", &saved.to_vec()) {
            Ok(()) => true,
            Err(error) => {
                self.error.set_label(&error);
                self.error.set_visible(true);
                false
            }
        }
    }

    fn rebuild_saved(self: &Rc<Self>) {
        clear(&self.saved_list);
        let saved = self.saved();
        if saved.is_empty() {
            self.saved_list
                .append(&placeholder(&gettext("No saved patterns")));
        }
        for (index, item) in saved.iter().enumerate() {
            // Translators: subtitle of a saved pattern; {pattern} is the pattern text and
            // {kind} its description, for example "glob, ignore case".
            let subtitle = gettext("{pattern}  {kind}").fill(&[
                ("pattern", &item.text),
                ("kind", &describe(item.kind, item.case_sensitive)),
            ]);
            let row = pattern_row(&item.name, &subtitle);
            let edit = row_button(
                "document-edit-symbolic",
                &gettext("Edit saved pattern (F2)"),
            );
            edit.connect_clicked(self.weakly(move |ui, _| ui.edit_saved(index)));
            let delete = row_button(
                "user-trash-symbolic",
                &gettext("Delete saved pattern (Delete)"),
            );
            delete.connect_clicked(self.weakly(move |ui, _| ui.delete_saved(index)));
            let content = row.child().and_downcast::<gtk::Box>().expect("row box");
            content.append(&edit);
            content.append(&delete);
            self.saved_list.append(&row);
        }
        focus_first_row(&self.saved_list);
    }

    fn edit_saved(self: &Rc<Self>, index: usize) {
        let Some(item) = self.saved().get(index).cloned() else {
            return;
        };
        self.saved_button.popdown();
        self.set_pattern(&item.pattern());
        self.editing.set(Some(index));
        self.save_name.set_text(&item.name);
        self.save_confirm.set_label(&pgettext("button", "Update"));
        self.save_row.set_visible(true);
        self.save_name.grab_focus();
    }

    fn delete_saved(self: &Rc<Self>, index: usize) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let toasts = self
            .saved_button
            .popover()
            .and_then(|popover| popover.child())
            .and_downcast::<adw::ToastOverlay>();
        if window
            .remove_entry(toasts.as_ref(), |config| {
                removal::remove_saved_pattern(config, index)
            })
            .is_none()
        {
            return;
        }
        match self.editing.get() {
            Some(editing) if editing == index => self.hide_save_row(),
            Some(editing) if editing > index => self.editing.set(Some(editing - 1)),
            _ => {}
        }
        self.rebuild_saved();
        self.focus_saved(index);
    }

    /// Focuses the saved pattern at `index`, or the last one.
    fn focus_saved(&self, index: usize) {
        let count = self.saved().len();
        let row = count
            .checked_sub(1)
            .and_then(|last| i32::try_from(index.min(last)).ok())
            .and_then(|index| self.saved_list.row_at_index(index));
        if let Some(row) = row {
            self.saved_list.select_row(Some(&row));
            row.grab_focus();
        }
    }

    /// Lists a saved pattern again when its removal is undone.
    fn follow_undo(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        on_undone(move |_, removal, restored| {
            let Some(ui) = weak.upgrade() else {
                return false;
            };
            if ui.dialog.upgrade().is_none() {
                return false;
            }
            if matches!(removal.item, removal::Removed::SavedPattern(_)) {
                if let Some(editing) = ui.editing.get()
                    && editing >= restored.index
                {
                    ui.editing.set(Some(editing + 1));
                }
                ui.rebuild_saved();
                if ui.saved_list.is_mapped() {
                    ui.focus_saved(restored.index);
                }
            }
            true
        });
    }

    fn show_save_row(&self) {
        self.editing.set(None);
        self.save_name.set_text("");
        self.save_confirm.set_label(&pgettext("button", "Save"));
        self.save_row.set_visible(true);
        self.save_name.grab_focus();
    }

    fn hide_save_row(&self) {
        self.editing.set(None);
        self.save_row.set_visible(false);
        self.entry.grab_focus();
    }

    fn confirm_save(&self) {
        let name = self.save_name.text().trim().to_owned();
        let pattern = self.pattern();
        if name.is_empty() {
            self.save_name.add_css_class("error");
            self.error
                .set_label(&gettext("Enter a name for the saved pattern."));
            self.error.set_visible(true);
            return;
        }
        if pattern.text.trim().is_empty() || pattern.compile().is_err() {
            self.error
                .set_label(&gettext("Only a valid, non-empty pattern can be saved."));
            self.error.set_visible(true);
            return;
        }
        self.save_name.remove_css_class("error");
        let mut saved = self.saved();
        let item = SavedPattern::new(&name, &pattern);
        let position = self
            .editing
            .get()
            .filter(|index| *index < saved.len())
            .or_else(|| saved.iter().position(|old| old.name == name));
        match position {
            Some(index) => saved[index] = item,
            None => saved.push(item),
        }
        if self.store_saved(&saved) {
            self.hide_save_row();
            self.refresh();
            // Translators: {name} is the name given to the saved pattern.
            self.say(&gettext("Saved as \u{201c}{name}\u{201d}").fill(&[("name", &name)]));
        }
    }
}

fn describe(kind: PatternKind, case_sensitive: bool) -> String {
    let kind = match kind {
        PatternKind::Glob => gettext("glob"),
        PatternKind::Regex => gettext("regex"),
    };
    if case_sensitive {
        kind
    } else {
        // Translators: {kind} is "glob" or "regex".
        gettext("{kind}, ignore case").fill(&[("kind", &kind)])
    }
}

fn clear(list: &gtk::ListBox) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
}

fn placeholder(text: &str) -> gtk::ListBoxRow {
    let label = gtk::Label::new(Some(text));
    label.add_css_class("dim-label");
    label.set_margin_top(8);
    label.set_margin_bottom(8);
    label.set_margin_start(12);
    label.set_margin_end(12);
    let row = gtk::ListBoxRow::new();
    row.set_child(Some(&label));
    row.set_activatable(false);
    row.set_selectable(false);
    // A note, not a choice: not a Tab stop.
    row.set_focusable(false);
    row
}

fn pattern_row(title: &str, subtitle: &str) -> gtk::ListBoxRow {
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    content.set_margin_top(4);
    content.set_margin_bottom(4);
    content.set_margin_start(8);
    content.set_margin_end(4);
    let text = gtk::Box::new(gtk::Orientation::Vertical, 0);
    text.set_hexpand(true);
    let title = gtk::Label::builder()
        .label(title)
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .max_width_chars(36)
        .build();
    let subtitle = gtk::Label::builder()
        .label(subtitle)
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .max_width_chars(44)
        .build();
    subtitle.add_css_class("dim-label");
    subtitle.add_css_class("caption");
    text.append(&title);
    text.append(&subtitle);
    content.append(&text);
    let row = gtk::ListBoxRow::new();
    row.set_child(Some(&content));
    row
}

fn row_button(icon: &str, tooltip: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon);
    button.add_css_class("flat");
    button.set_tooltip_text(Some(tooltip));
    button.set_focusable(false);
    button.set_valign(gtk::Align::Center);
    button
}

fn focus_first_row(list: &gtk::ListBox) {
    if let Some(row) = list.row_at_index(0) {
        list.select_row(Some(&row));
    }
}

/// Moves keyboard focus to the first row once the popover is mapped.
fn focus_rows_on_show(popover: &gtk::Popover, list: &gtk::ListBox) {
    let list = list.clone();
    popover.connect_show(move |_| {
        let list = list.clone();
        glib::idle_add_local_once(move || {
            if let Some(row) = list.selected_row().or_else(|| list.row_at_index(0)) {
                row.grab_focus();
            }
        });
    });
}

fn list_popover(list: &gtk::ListBox, footer: Option<&gtk::Button>) -> gtk::Popover {
    list.set_selection_mode(gtk::SelectionMode::Single);
    list.set_activate_on_single_click(true);
    let scroll = gtk::ScrolledWindow::builder()
        .child(list)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .max_content_height(280)
        .min_content_width(300)
        .build();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 4);
    content.set_width_request(300);
    content.append(&scroll);
    if let Some(footer) = footer {
        content.append(footer);
    }
    let popover = gtk::Popover::new();
    popover.set_child(Some(&content));
    focus_rows_on_show(&popover, list);
    popover
}

/// Calls `action` with the row index when `key` is pressed on a list row.
fn on_row_key(list: &gtk::ListBox, key: gtk::gdk::Key, action: impl Fn(&usize) + 'static) {
    let controller = gtk::EventControllerKey::new();
    let weak = list.downgrade();
    controller.connect_key_pressed(move |_, pressed, _, _| {
        if pressed != key {
            return glib::Propagation::Proceed;
        }
        let Some(list) = weak.upgrade() else {
            return glib::Propagation::Proceed;
        };
        match list.selected_row().map(|row| row.index()) {
            Some(index) if index >= 0 => {
                action(&(index.unsigned_abs() as usize));
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        }
    });
    list.add_controller(controller);
}

#[allow(clippy::too_many_lines)]
pub(crate) fn open(window: &LcmdWindow, action: PatternAction) {
    let state = window.state_snapshot();
    let tab = state.panel(state.active).active_tab();
    let names: Vec<String> = match action {
        PatternAction::Filter => tab
            .listing
            .entries
            .iter()
            .filter(|entry| {
                (tab.filter.show_hidden || !entry.attrs.hidden)
                    && tab
                        .filter
                        .quick_filter
                        .matches(&entry.name.to_string_lossy())
            })
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect(),
        _ => tab
            .visible_entries()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect(),
    };
    let (entries, folder_sizes): (Vec<Arc<Entry>>, _) = match action {
        PatternAction::Filter => (Vec::new(), HashMap::new()),
        _ => (
            tab.visible_entries().cloned().collect(),
            window.panel(state.active).known_folder_sizes(),
        ),
    };
    let initial = match action {
        PatternAction::Filter if tab.filter.mask.pattern() != "*" => {
            Pattern::from_mask_source(tab.filter.mask.pattern())
        }
        _ => window
            .pattern_history()
            .first()
            .cloned()
            .unwrap_or_else(|| Pattern::glob("*")),
    };

    // "More conditions" can be taller than the window.
    let (dialog, content, footer) = crate::dialogs::dialog_defaults::scrolled_form(
        &action.title(),
        crate::dialogs::dialog_defaults::WIDE_FORM_WIDTH,
    );

    let entry = gtk::Entry::builder()
        .hexpand(true)
        .placeholder_text(gettext("Pattern, e.g. *.txt;*.md or ^file[0-9]+$"))
        .build();
    entry.set_tooltip_text(Some(&gettext("Press Down for recent patterns")));
    let recents_list = gtk::ListBox::new();
    let clear_recents = gtk::Button::with_label(&gettext("Clear recent patterns"));
    clear_recents.add_css_class("flat");
    let recents_button = gtk::MenuButton::builder()
        .icon_name("document-open-recent-symbolic")
        .tooltip_text(gettext("Recent patterns (Down)"))
        .popover(&list_popover(&recents_list, Some(&clear_recents)))
        .build();
    let entry_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    entry_row.append(&entry);
    entry_row.append(&recents_button);
    content.append(&entry_row);

    let glob = gtk::ToggleButton::with_label(&pgettext("pattern kind", "Glob"));
    glob.set_tooltip_text(Some(&gettext(
        "* ? [abc]; separate masks with ; and exclude with |",
    )));
    let regex = gtk::ToggleButton::with_label(&pgettext("pattern kind", "Regex"));
    regex.set_tooltip_text(Some(&gettext(
        "Regular expression matched anywhere in the name",
    )));
    regex.set_group(Some(&glob));
    let kind_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    kind_box.add_css_class("linked");
    kind_box.append(&glob);
    kind_box.append(&regex);
    let case = gtk::CheckButton::with_label(&gettext("Case sensitive"));
    let saved_list = gtk::ListBox::new();
    let saved_button = gtk::MenuButton::builder()
        .label(pgettext("button", "Saved"))
        .tooltip_text(gettext("Saved patterns"))
        .popover(&list_popover(&saved_list, None))
        .build();
    let save_as = gtk::Button::with_label(&gettext("Save\u{2026}"));
    save_as.set_tooltip_text(Some(&gettext("Save the current pattern under a name")));
    // Two groups that go below each other in a narrow window.
    let kind_group = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    kind_group.append(&kind_box);
    kind_group.append(&case);
    let saved_group = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    saved_group.append(&saved_button);
    saved_group.append(&save_as);
    let options = adw::WrapBox::new();
    options.set_child_spacing(6);
    options.set_line_spacing(6);
    options.set_justify(adw::JustifyMode::Spread);
    options.set_justify_last_line(true);
    options.append(&kind_group);
    options.append(&saved_group);
    content.append(&options);

    let save_name = gtk::Entry::builder()
        .hexpand(true)
        .placeholder_text(gettext("Name for this pattern"))
        .build();
    let save_confirm = gtk::Button::with_label(&pgettext("button", "Save"));
    let save_cancel = gtk::Button::with_label(&gettext("Cancel"));
    let save_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    save_row.append(&save_name);
    save_row.append(&save_confirm);
    save_row.append(&save_cancel);
    save_row.set_visible(false);
    content.append(&save_row);

    let preview = gtk::Label::builder().xalign(0.0).wrap(true).build();
    preview.add_css_class("dim-label");
    let error = gtk::Label::builder().xalign(0.0).wrap(true).build();
    error.add_css_class("error");
    error.set_visible(false);
    let conditions = (action != PatternAction::Filter).then(|| Rc::new(ConditionsUi::new()));
    if let Some(conditions) = &conditions {
        content.append(&conditions.expander);
    }
    content.append(&preview);
    content.append(&error);

    let buttons = crate::dialogs::dialog_defaults::button_row();
    buttons.set_halign(gtk::Align::End);
    let cancel = gtk::Button::with_label(&gettext("Cancel"));
    let apply = gtk::Button::with_label(&action.button());
    apply.add_css_class("suggested-action");
    buttons.append(&cancel);
    buttons.append(&apply);
    footer.append(&buttons);

    let ui = Rc::new(Ui {
        window: window.downgrade(),
        dialog: dialog.downgrade(),
        entry: entry.clone(),
        glob,
        regex,
        case,
        preview,
        error,
        apply: apply.clone(),
        names,
        entries,
        folder_sizes: Arc::new(folder_sizes),
        conditions: conditions.clone(),
        recents_button: recents_button.clone(),
        recents_list: recents_list.clone(),
        saved_button: saved_button.clone(),
        saved_list: saved_list.clone(),
        save_row,
        save_name: save_name.clone(),
        save_confirm: save_confirm.clone(),
        editing: Cell::new(None),
        action,
    });
    crate::dialogs::dialog_defaults::keep_in(&dialog, ui.clone());

    entry.connect_changed(ui.weakly(|ui, _| ui.refresh()));
    for button in [&ui.glob, &ui.regex] {
        button.connect_toggled(ui.weakly(|ui, _| ui.refresh()));
    }
    ui.case.connect_toggled(ui.weakly(|ui, _| ui.refresh()));
    cancel.connect_clicked({
        let dialog = dialog.downgrade();
        move |_| {
            if let Some(dialog) = dialog.upgrade() {
                dialog.close();
            }
        }
    });
    apply.connect_clicked(ui.weakly(|ui, _| ui.submit()));
    save_as.connect_clicked(ui.weakly(|ui, _| ui.show_save_row()));
    save_cancel.connect_clicked(ui.weakly(|ui, _| ui.hide_save_row()));
    save_confirm.connect_clicked(ui.weakly(|ui, _| ui.confirm_save()));
    save_name.connect_activate(ui.weakly(|ui, _| ui.confirm_save()));
    clear_recents.connect_clicked(ui.weakly(|ui, _| ui.clear_recents()));

    // Down in the pattern entry opens the recent list; Enter on a row picks it.
    let keys = gtk::EventControllerKey::new();
    keys.connect_key_pressed({
        let button = recents_button.clone();
        move |_, key, _, modifiers| {
            if key == gtk::gdk::Key::Down && modifiers.is_empty() {
                button.popup();
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        }
    });
    entry.add_controller(keys);

    recents_list.connect_row_activated({
        let ui = Rc::downgrade(&ui);
        move |_, row| {
            let Some(ui) = ui.upgrade() else {
                return;
            };
            let index = usize::try_from(row.index()).unwrap_or(usize::MAX);
            let recent = ui
                .window
                .upgrade()
                .and_then(|window| window.pattern_history().get(index).cloned());
            if let Some(recent) = recent {
                ui.pick(&recent, &ui.recents_button);
            }
        }
    });
    on_row_key(
        &recents_list,
        gtk::gdk::Key::Delete,
        ui.weakly(|ui, index| ui.remove_recent(*index)),
    );
    saved_list.connect_row_activated({
        let ui = Rc::downgrade(&ui);
        move |_, row| {
            let Some(ui) = ui.upgrade() else {
                return;
            };
            let index = usize::try_from(row.index()).unwrap_or(usize::MAX);
            if let Some(item) = ui.saved().get(index) {
                ui.pick(&item.pattern(), &ui.saved_button);
            }
        }
    });
    on_row_key(
        &saved_list,
        gtk::gdk::Key::Delete,
        ui.weakly(|ui, index| ui.delete_saved(*index)),
    );
    on_row_key(
        &saved_list,
        gtk::gdk::Key::F2,
        ui.weakly(|ui, index| ui.edit_saved(*index)),
    );
    recents_button
        .popover()
        .expect("recents popover")
        .connect_show(ui.weakly(|ui, _| ui.rebuild_recents()));
    saved_button
        .popover()
        .expect("saved popover")
        .connect_show(ui.weakly(|ui, _| ui.rebuild_saved()));

    // Stable names let GUI tests find the widgets.
    for (widget, name) in [
        (entry.upcast_ref::<gtk::Widget>(), "pattern-entry"),
        (ui.regex.upcast_ref(), "pattern-regex"),
        (ui.glob.upcast_ref(), "pattern-glob"),
        (ui.case.upcast_ref(), "pattern-case"),
        (ui.preview.upcast_ref(), "pattern-preview"),
        (ui.error.upcast_ref(), "pattern-error"),
        (apply.upcast_ref(), "pattern-apply"),
        (recents_button.upcast_ref(), "pattern-recents"),
        (saved_button.upcast_ref(), "pattern-saved"),
        (save_as.upcast_ref(), "pattern-save"),
        (save_name.upcast_ref(), "pattern-save-name"),
        (clear_recents.upcast_ref(), "pattern-clear-recents"),
        (recents_list.upcast_ref(), "pattern-recents-list"),
        (saved_list.upcast_ref(), "pattern-saved-list"),
    ] {
        widget.set_widget_name(name);
    }
    if let Some(conditions) = &conditions {
        conditions.set(&window.config_snapshot().mark_conditions);
        conditions.connect_changed({
            let changed = ui.weakly(|ui, (): &()| ui.refresh());
            move || changed(&())
        });
    }
    ui.set_pattern(&initial);
    crate::dialogs::dialog_defaults::set_dialog_default(&dialog, &apply);
    // Enter in the name field saves the pattern rather than applying it.
    save_name.set_activates_default(false);
    entry.select_region(0, -1);
    dialog.set_focus(Some(&entry));
    window.host_toasts_in(&dialog);
    accept_undo_key(window, &dialog);
    if let Some(popover) = ui.saved_button.popover() {
        toasts_in_popover(window, &popover);
    }
    ui.follow_undo();
    dialog.present(Some(window));
}

/// The recents to start a session with (legacy `masks` are already converted
/// when the session is loaded).
pub(crate) fn load_history(histories: &lcmd_core::DialogHistories) -> Vec<Pattern> {
    let mut recents = histories.patterns.clone();
    recents.truncate(RECENT_PATTERN_LIMIT);
    recents
}

fn descendants(root: &gtk::Widget, found: &mut Vec<gtk::Widget>) {
    found.push(root.clone());
    let mut child = root.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        descendants(&widget, found);
    }
}

/// The pattern entry of the open pattern dialog, if any (used by GUI tests).
pub(crate) fn find_pattern_entry(window: &LcmdWindow) -> Option<gtk::Entry> {
    let mut widgets = Vec::new();
    descendants(window.upcast_ref(), &mut widgets);
    widgets
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Entry>().ok())
        .find(|entry| entry.widget_name() == "pattern-entry")
}

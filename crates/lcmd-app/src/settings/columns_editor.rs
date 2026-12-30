//! The "Custom columns" group of Preferences (`[[custom_columns]]`): a list
//! with add, edit, duplicate and remove, and a form for one column with a
//! template editor (colours, completion), a preview on the files of the active
//! panel and the view modes that show it. Every change is saved at once; the
//! windows follow through the setting keys.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use gtk::prelude::*;
use lcmd_core::plugin_fields::FieldType;
use lcmd_core::removal::{self, Removed};
use lcmd_core::script::{ScriptError, Template};
use lcmd_core::{
    CUSTOM_COLUMN_SAMPLES, ColumnAlign, CustomColumnConfig, Entry, ViewModeConfig,
    custom_column_view_id, set_view_column, suggest_custom_column_id, valid_custom_column_id,
    view_shows_column,
};
use libadwaita as adw;
use libadwaita::prelude::*;

use super::{Section, icon_button};
use crate::dialogs::dialog_defaults::{WIDE_FORM_WIDTH, button_row, set_dialog_default};
use crate::dialogs::script_editor::Sample;
use crate::i18n::{Fill, gettext};
use crate::plugins::fields::{self, Waiting};
use crate::window::LcmdWindow;
use crate::window::removal::{focus_nth, on_undone};

const KEY: &str = "custom_columns";
const REMOVE: &str = "custom-column-remove";
/// How many files the preview shows.
const PREVIEW_FILES: usize = 5;

pub(super) fn add_columns_editor(window: &LcmdWindow, section: &Section) {
    let group = section
        .new_block_group(
            &gettext("Custom columns"),
            &gettext("Columns of your own, filled from a template for each file."),
            // Translators: search keywords of the Custom columns group in Preferences,
            // separated by spaces.
            &gettext("custom columns template expression property add view"),
        )
        .widget;
    let editor = gtk::Box::new(gtk::Orientation::Vertical, 12);
    editor.set_widget_name("custom-columns-editor");
    rebuild(window, &editor);
    group.add(&editor);
    let (weak_window, weak_editor) = (window.downgrade(), editor.downgrade());
    super::on_custom_columns_changed(move || {
        let (Some(window), Some(editor)) = (weak_window.upgrade(), weak_editor.upgrade()) else {
            return false;
        };
        rebuild(&window, &editor);
        true
    });
    // The list is rebuilt by the above: this only moves the focus to it.
    let (weak_window, weak_editor) = (window.downgrade(), editor.downgrade());
    on_undone(move |undone_in, removal, restored| {
        let (Some(window), Some(editor)) = (weak_window.upgrade(), weak_editor.upgrade()) else {
            return false;
        };
        if matches!(removal.item, Removed::CustomColumn { .. }) && window == *undone_in {
            focus_nth(&editor, REMOVE, restored.index);
        }
        true
    });
}

/// Why the column `index` is ignored, if it is.
fn problem(columns: &[CustomColumnConfig], index: usize) -> Option<String> {
    let id = &columns[index].id;
    if !valid_custom_column_id(id) {
        // Translators: {id} is the id of a custom column in the configuration file.
        Some(gettext("Ignored: “{id}” is not a valid id").fill(&[("id", id)]))
    } else if columns[..index].iter().any(|other| other.id == *id) {
        // Translators: {id} is the id of a custom column in the configuration file.
        Some(gettext("Ignored: another column has the id “{id}”").fill(&[("id", id)]))
    } else {
        None
    }
}

fn title_of(column: &CustomColumnConfig) -> &str {
    if column.title.trim().is_empty() {
        &column.id
    } else {
        &column.title
    }
}

fn rebuild(window: &LcmdWindow, editor: &gtk::Box) {
    while let Some(child) = editor.first_child() {
        editor.remove(&child);
    }
    let columns = window.config_snapshot().custom_columns;
    if !columns.is_empty() {
        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::None);
        list.add_css_class("boxed-list");
        list.set_widget_name("custom-columns-list");
        for index in 0..columns.len() {
            list.append(&column_row(window, &columns, index));
        }
        editor.append(&list);
    }
    let add = gtk::Button::with_label(&gettext("New custom column…"));
    add.set_widget_name("custom-columns-add");
    add.set_halign(gtk::Align::Start);
    let weak = window.downgrade();
    add.connect_clicked(move |_| {
        if let Some(window) = weak.upgrade() {
            open_form(&window, &Target::New(None));
        }
    });
    editor.append(&add);
}

fn column_row(window: &LcmdWindow, columns: &[CustomColumnConfig], index: usize) -> adw::ActionRow {
    let column = &columns[index];
    let row = adw::ActionRow::new();
    row.set_use_markup(false);
    row.set_title(title_of(column));
    row.set_widget_name(&format!("custom-column-row-{index}"));
    if let Some(problem) = problem(columns, index) {
        row.set_subtitle(&problem);
        row.add_css_class("error");
    } else {
        row.set_subtitle(&column.template);
    }
    row.set_subtitle_lines(1);

    let edit = icon_button("document-edit-symbolic", &gettext("Edit column"));
    edit.set_widget_name("custom-column-edit");
    let duplicate = icon_button("edit-copy-symbolic", &gettext("Duplicate column"));
    duplicate.set_widget_name("custom-column-duplicate");
    let remove = icon_button("user-trash-symbolic", &gettext("Remove column"));
    remove.set_widget_name(REMOVE);
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    for button in [&edit, &duplicate, &remove] {
        buttons.append(button);
    }
    row.add_suffix(&buttons);
    row.set_activatable_widget(Some(&edit));

    let weak = window.downgrade();
    edit.connect_clicked(move |_| {
        if let Some(window) = weak.upgrade() {
            open_form(&window, &Target::Existing(index));
        }
    });
    let weak = window.downgrade();
    duplicate.connect_clicked(move |_| {
        if let Some(window) = weak.upgrade() {
            open_form(&window, &Target::New(Some(index)));
        }
    });
    let weak = window.downgrade();
    remove.connect_clicked(move |button| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        // The list is rebuilt under the button: it is kept to find the list.
        let editor = editor_of(button.upcast_ref());
        remove_column(&window, editor.as_ref(), index);
    });
    row
}

/// The box of the list around `widget`.
fn editor_of(widget: &gtk::Widget) -> Option<gtk::Widget> {
    let mut current = Some(widget.clone());
    while let Some(widget) = current {
        if widget.widget_name() == "custom-columns-editor" {
            return Some(widget);
        }
        current = widget.parent();
    }
    None
}

fn remove_column(window: &LcmdWindow, editor: Option<&gtk::Widget>, index: usize) {
    let removed = window.remove_entry(None, |config| removal::remove_custom_column(config, index));
    if let Some(index) = removed
        && let Some(editor) = editor
        && !focus_nth(editor, REMOVE, index)
    {
        focus_nth(editor, "custom-columns-add", 0);
    }
}

/// Saves the view modes (when they changed), then the columns: the columns
/// are compiled last, which shows them in the panels and in Preferences.
fn commit(window: &LcmdWindow, modes: &[ViewModeConfig], columns: &[CustomColumnConfig]) -> bool {
    let mut saved = Ok(());
    if window.config_snapshot().view_modes != modes {
        saved = window.save_config_setting("view_modes", &modes.to_vec());
    }
    let saved = saved.and_then(|()| window.save_config_setting(KEY, &columns.to_vec()));
    match saved {
        Ok(()) => true,
        Err(error) => {
            window.show_setting_error(&error);
            false
        }
    }
}

/// What the form edits: a column of the list, or a new one (a copy of one).
#[derive(Clone, Copy)]
enum Target {
    Existing(usize),
    New(Option<usize>),
}

/// The files the preview shows: the one under the cursor of the active panel
/// and its neighbours; the second value is the place of the cursor's file.
fn preview_files(window: &LcmdWindow) -> (Vec<Arc<Entry>>, Option<usize>) {
    let panel = window.panel(window.active());
    let mut entries = panel.entries();
    let cursor = panel.selected_entry().and_then(|selected| {
        entries
            .iter()
            .position(|entry| entry.location == selected.location)
    });
    let start = cursor
        .unwrap_or(0)
        .saturating_sub(PREVIEW_FILES / 2)
        .min(entries.len().saturating_sub(PREVIEW_FILES));
    entries.drain(..start);
    entries.truncate(PREVIEW_FILES);
    (entries, cursor.map(|cursor| cursor - start))
}

fn sample(window: &LcmdWindow) -> Sample {
    let side = window.active();
    let mut sample = Sample::default();
    if let Some(info) = window.panel_fs_info(side) {
        sample.declared = Arc::clone(&info.properties);
    }
    let plugin_fields = fields::store().descriptors();
    if !plugin_fields.is_empty() {
        sample.declared = sample
            .declared
            .iter()
            .cloned()
            .chain(plugin_fields)
            .collect();
    }
    sample.entry = window
        .panel(side)
        .selected_entry()
        .or_else(|| preview_files(window).0.into_iter().next());
    sample
}

/// One file of the preview: its name, and the cell or why it stays empty.
struct PreviewRow {
    name: String,
    cell: Result<String, ScriptError>,
    folder: bool,
}

fn render(template: &Template, files: &[Arc<Entry>]) -> Vec<PreviewRow> {
    files
        .iter()
        .map(|entry| PreviewRow {
            name: entry.name.to_string_lossy().into_owned(),
            cell: template.render(entry),
            folder: entry.is_dir_like(),
        })
        .collect()
}

/// Why a column with this preview must not be saved: a file ran into a limit of
/// the sandbox (the column would stop, or freeze the panel on its way there), or
/// the template fails for every file. Folders alone say nothing, as many
/// templates are only about files, and one failing file of several is that
/// file's matter.
fn failure(rows: &[PreviewRow]) -> Option<&ScriptError> {
    let limit = rows
        .iter()
        .filter_map(|row| row.cell.as_ref().err())
        .find(|error| matches!(error, ScriptError::Limit { .. }));
    limit.or_else(|| {
        let mut files = rows.iter().filter(|row| !row.folder).peekable();
        files.peek()?;
        let errors: Option<Vec<_>> = files.map(|row| row.cell.as_ref().err()).collect();
        errors?.first().copied()
    })
}

fn show_preview(list: &gtk::ListBox, rows: &[PreviewRow]) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
    for row in rows {
        let line = adw::ActionRow::new();
        line.set_use_markup(false);
        line.set_title(&row.name);
        line.set_title_lines(1);
        match &row.cell {
            // Translators: a preview of a custom column whose cell stays empty.
            Ok(cell) if cell.is_empty() => line.set_subtitle(&gettext("(empty)")),
            Ok(cell) => line.set_subtitle(cell),
            Err(error) => {
                line.set_subtitle(&error.to_string());
                line.add_css_class("error");
            }
        }
        line.set_subtitle_lines(2);
        list.append(&line);
    }
}

/// The widgets of the form.
struct Form {
    title: adw::EntryRow,
    template: gtk::Entry,
    align: adw::ComboRow,
    views: Vec<(String, adw::SwitchRow)>,
    error: gtk::Label,
    preview: gtk::ListBox,
    preview_note: gtk::Label,
    save: gtk::Button,
    /// Whether an empty title is allowed: a hand-written column had none.
    untitled: bool,
    /// Counts the templates, so that a preview of an earlier one is dropped.
    revision: Cell<u64>,
    /// The fields of plugins the preview waits for.
    waiting: RefCell<Option<Waiting>>,
}

impl Form {
    /// The preview fails: nothing is saved, and the form says why.
    fn refuse(&self, error: &ScriptError) {
        self.save.set_sensitive(false);
        self.error.set_label(
            // Translators: {error} is why the template of a custom column fails.
            &gettext("The column cannot be saved while its preview fails: {error}")
                .fill(&[("error", error)]),
        );
        self.error.set_visible(true);
    }

    /// Whether the preview of what the form shows now would not fail. Asked
    /// when saving: the preview on screen may still be on its way.
    fn usable(&self, window: &LcmdWindow) -> bool {
        let Ok(template) = Template::compile(
            crate::panel::custom_columns::engine(),
            &self.template.text(),
        ) else {
            return false;
        };
        // A column of one field of a plugin is not rendered by the script.
        let keys = lcmd_core::plugin_fields::keys_in(&self.template.text());
        if keys
            .iter()
            .any(|key| lcmd_core::plugin_field_template(key) == self.template.text().trim())
        {
            return true;
        }
        let rows = render(&template, &preview_files(window).0);
        match failure(&rows) {
            Some(error) => {
                self.refuse(error);
                false
            }
            None => true,
        }
    }

    /// Compiles the template, shows its error, and fills the preview off the
    /// main thread.
    fn update(self: &Rc<Self>, window: &LcmdWindow) {
        let revision = self.revision.get() + 1;
        self.revision.set(revision);
        let text = self.template.text();
        let engine = crate::panel::custom_columns::engine();
        let compiled = Template::compile(engine, &text);
        let error = compiled.as_ref().err().map(ToString::to_string);
        self.error.set_label(error.as_deref().unwrap_or_default());
        self.error.set_visible(error.is_some());
        let invalid = if error.is_some() {
            self.template.add_css_class("error");
            gtk::AccessibleInvalidState::True
        } else {
            self.template.remove_css_class("error");
            gtk::AccessibleInvalidState::False
        };
        self.template
            .update_state(&[gtk::accessible::State::Invalid(invalid)]);
        let titled = self.untitled || !self.title.text().trim().is_empty();
        self.save
            .set_sensitive(titled && !text.is_empty() && error.is_none());
        let (files, _) = preview_files(window);
        let compiled = compiled.ok().filter(|_| !text.is_empty());
        let keys = lcmd_core::plugin_fields::keys_in(&text);
        let requests: Vec<_> = files
            .iter()
            .filter_map(|entry| fields::request(entry, &keys, true))
            .collect();
        let waiting = (!requests.is_empty()).then(|| {
            let (form, window) = (Rc::downgrade(self), window.downgrade());
            fields::when_done(requests, move |_| {
                if let (Some(form), Some(window)) = (form.upgrade(), window.upgrade()) {
                    form.update(&window);
                }
            })
        });
        self.waiting.replace(waiting);
        let note = if compiled.is_none() {
            // Translators: shown instead of the preview of a custom column.
            Some(gettext(
                "The preview shows here once the template is complete.",
            ))
        } else if files.is_empty() {
            Some(gettext("The active panel has no files to preview."))
        } else {
            None
        };
        self.preview_note.set_visible(note.is_some());
        self.preview_note
            .set_label(note.as_deref().unwrap_or_default());
        let Some(template) = compiled.filter(|_| !files.is_empty()) else {
            self.preview.set_visible(false);
            show_preview(&self.preview, &[]);
            return;
        };
        // A column of one field of a plugin is written as its type says.
        if let Some(field) = keys
            .first()
            .filter(|key| lcmd_core::plugin_field_template(key) == text.trim())
            .and_then(|key| fields::store().field(key))
        {
            let rows: Vec<PreviewRow> = files
                .iter()
                .map(|entry| PreviewRow {
                    name: entry.name.to_string_lossy().into_owned(),
                    cell: Ok(fields::store()
                        .value(entry, &field.key)
                        .map(|value| fields::text(&field, &value))
                        .unwrap_or_default()),
                    folder: entry.is_dir_like(),
                })
                .collect();
            show_preview(&self.preview, &rows);
            self.preview.set_visible(true);
            return;
        }
        // The limits of the engine bound each cell; a long template on a few
        // files can still take a moment.
        let task = gio::spawn_blocking(move || render(&template, &files));
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let Ok(rows) = task.await else {
                return;
            };
            let Some(form) = weak.upgrade() else {
                return;
            };
            if form.revision.get() == revision {
                show_preview(&form.preview, &rows);
                form.preview.set_visible(true);
                if let Some(error) = failure(&rows) {
                    form.refuse(error);
                }
            }
        });
    }
}

fn caption(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.add_css_class("dim-label");
    label
}

/// One choice of "Ready-made": its name in the list, and what it fills in.
struct ReadyMade {
    name: String,
    title: String,
    template: String,
    align: ColumnAlign,
}

/// The samples, then a column for each field of the plugins that are on.
fn ready_made() -> Vec<ReadyMade> {
    let samples = CUSTOM_COLUMN_SAMPLES.iter().map(|sample| ReadyMade {
        name: gettext(sample.title),
        title: gettext(sample.title),
        template: sample.template.to_owned(),
        align: sample.align,
    });
    let plugins = fields::store().fields().into_iter().map(|field| ReadyMade {
        // Translators: a ready-made custom column: {field} is the name of a
        // field, {plugin} the name of the plugin that reads it.
        name: gettext("{field} ({plugin})")
            .fill(&[("field", &field.label), ("plugin", &field.plugin_name)]),
        template: lcmd_core::plugin_field_template(&field.key),
        align: match field.kind {
            FieldType::Number | FieldType::Size | FieldType::Duration => ColumnAlign::End,
            FieldType::Text | FieldType::Date | FieldType::Bool => ColumnAlign::Start,
        },
        title: field.label,
    });
    samples.chain(plugins).collect()
}

/// The add and edit form of one column.
#[allow(clippy::too_many_lines)]
fn open_form(window: &LcmdWindow, target: &Target) {
    let target = *target;
    let columns = window.config_snapshot().custom_columns;
    let modes = window.view_modes();
    let (original, source) = match target {
        Target::Existing(index) => {
            let Some(column) = columns.get(index) else {
                return;
            };
            (column.clone(), Some(column.id.clone()))
        }
        Target::New(Some(index)) => {
            let Some(column) = columns.get(index) else {
                return;
            };
            let mut copy = column.clone();
            copy.id.clear();
            // Translators: {title} is the header of a custom column; the copy gets this title.
            copy.title = gettext("{title} (copy)").fill(&[("title", &title_of(column))]);
            (copy, Some(column.id.clone()))
        }
        Target::New(None) => (CustomColumnConfig::default(), None),
    };
    let existing = matches!(target, Target::Existing(_));
    let heading = if existing {
        gettext("Edit column")
    } else {
        gettext("New custom column")
    };
    let (dialog, content, footer) =
        crate::dialogs::dialog_defaults::scrolled_form(&heading, WIDE_FORM_WIDTH);
    content.set_widget_name("custom-column-form");
    let fields = gtk::Box::new(gtk::Orientation::Vertical, 12);

    let title = adw::EntryRow::new();
    title.set_title(&gettext("Title"));
    title.set_widget_name("custom-column-title");
    title.set_tooltip_text(Some(&gettext("The text of the column header")));
    title.set_text(&original.title);
    let choices = Rc::new(ready_made());
    let mut samples = vec![gettext("Choose a template")];
    samples.extend(choices.iter().map(|choice| choice.name.clone()));
    let samples: Vec<&str> = samples.iter().map(String::as_str).collect();
    let ready = adw::ComboRow::new();
    ready.set_title(&gettext("Ready-made"));
    ready.set_widget_name("custom-column-sample");
    ready.set_model(Some(&gtk::StringList::new(&samples)));
    crate::dialogs::dialog_defaults::show_whole_choice(&ready);
    let identity = adw::PreferencesGroup::new();
    identity.add(&title);
    identity.add(&ready);
    fields.append(&identity);

    let template = gtk::Entry::new();
    template.set_widget_name("custom-column-template");
    template.add_css_class("monospace");
    template.set_text(&original.template);
    let template_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    template_box.append(&crate::dialogs::dialog_defaults::caption(
        &gettext("Template"),
        &template,
    ));
    template_box.append(&template);
    let error = gtk::Label::new(None);
    error.set_widget_name("custom-column-error");
    error.set_xalign(0.0);
    error.set_wrap(true);
    error.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    error.add_css_class("error");
    template.update_relation(&[gtk::accessible::Relation::DescribedBy(
        &[error.upcast_ref()],
    )]);
    template_box.append(&error);
    template_box.append(&caption(&gettext(
        "Text with expressions in braces, such as {name}. Ctrl+Space lists what can be used.",
    )));
    fields.append(&template_box);

    let align = adw::ComboRow::new();
    align.set_title(&gettext("Alignment"));
    align.set_widget_name("custom-column-align");
    align.set_model(Some(&gtk::StringList::new(&[
        &gettext("Start"),
        &gettext("End, for numbers"),
    ])));
    align.set_selected(u32::from(original.align == ColumnAlign::End));
    crate::dialogs::dialog_defaults::show_whole_choice(&align);
    let alignment = adw::PreferencesGroup::new();
    alignment.add(&align);
    fields.append(&alignment);

    let preview_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    preview_box.append(&crate::dialogs::dialog_defaults::group_caption(&gettext(
        "Preview",
    )));
    let preview = gtk::ListBox::new();
    preview.set_selection_mode(gtk::SelectionMode::None);
    preview.add_css_class("boxed-list");
    preview.set_widget_name("custom-column-preview");
    crate::a11y::label(&preview, &gettext("Preview"));
    preview_box.append(&preview);
    let preview_note = caption("");
    preview_box.append(&preview_note);
    fields.append(&preview_box);

    // Which view modes show the column. A new one is offered in the view of
    // the active panel.
    let shown = adw::PreferencesGroup::new();
    shown.set_title(&gettext("Show in views"));
    let active_view = window.tab_settings(window.active()).1;
    let mut views = Vec::new();
    for mode in modes.iter().filter(|mode| mode.kind == "columns") {
        let row = adw::SwitchRow::new();
        row.set_use_markup(false);
        row.set_title(&mode.name);
        row.set_widget_name(&format!("custom-column-view-{}", mode.id));
        row.set_active(match &source {
            Some(id) => view_shows_column(mode, &custom_column_view_id(id)),
            None => mode.id == active_view,
        });
        shown.add(&row);
        views.push((mode.id.clone(), row));
    }
    fields.append(&shown);
    content.append(&fields);

    let row = button_row();
    let cancel = gtk::Button::with_label(&gettext("Cancel"));
    let save = gtk::Button::with_label(&if existing {
        gettext("Save")
    } else {
        gettext("Add")
    });
    save.set_widget_name("custom-column-save");
    save.add_css_class("suggested-action");
    row.append(&cancel);
    row.append(&save);
    footer.append(&row);

    let form = Rc::new(Form {
        title: title.clone(),
        template: template.clone(),
        align: align.clone(),
        views,
        error,
        preview,
        preview_note,
        save: save.clone(),
        untitled: existing && original.title.trim().is_empty(),
        revision: Cell::new(0),
        waiting: RefCell::new(None),
    });
    if let Some(attached) = crate::dialogs::script_editor::attach_template(&template) {
        let weak = window.downgrade();
        attached.set_source(move || {
            weak.upgrade()
                .map_or_else(Sample::default, |window| sample(&window))
        });
        #[cfg(test)]
        LAST_EDITOR.with(|editor| *editor.borrow_mut() = Some(attached));
    }
    // The handlers keep the form; it goes with the dialog's widgets.
    for editable in [
        title.upcast_ref::<gtk::Editable>(),
        template.upcast_ref::<gtk::Editable>(),
    ] {
        let form = Rc::downgrade(&form);
        let weak = window.downgrade();
        editable.connect_changed(move |_| {
            if let (Some(form), Some(window)) = (form.upgrade(), weak.upgrade()) {
                form.update(&window);
            }
        });
    }
    {
        let form = Rc::downgrade(&form);
        ready.connect_selected_notify(move |ready| {
            let Some(form) = form.upgrade() else { return };
            let Some(choice) = (ready.selected() as usize)
                .checked_sub(1)
                .and_then(|index| choices.get(index))
            else {
                return;
            };
            if form.title.text().trim().is_empty() {
                form.title.set_text(&choice.title);
            }
            form.align
                .set_selected(u32::from(choice.align == ColumnAlign::End));
            form.template.set_text(&choice.template);
        });
    }
    form.update(window);

    let weak = dialog.downgrade();
    cancel.connect_clicked(move |_| {
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    });
    let weak_window = window.downgrade();
    let weak = dialog.downgrade();
    save.connect_clicked(move |_| {
        let Some(window) = weak_window.upgrade() else {
            return;
        };
        if form.usable(&window)
            && store(&window, target, &original, &form)
            && let Some(dialog) = weak.upgrade()
        {
            dialog.close();
        }
    });
    set_dialog_default(&dialog, &save);
    dialog.present(Some(window));
}

/// Saves what the form shows.
fn store(window: &LcmdWindow, target: Target, original: &CustomColumnConfig, form: &Form) -> bool {
    let mut columns = window.config_snapshot().custom_columns;
    let mut modes = window.view_modes();
    // The list may have changed meanwhile, in another window: the column is
    // found by what it was. One that was changed or removed there is added as
    // a new column.
    let index = match target {
        Target::Existing(index) if columns.get(index) == Some(original) => Some(index),
        Target::Existing(_) => columns.iter().position(|column| column == original),
        Target::New(_) => None,
    };
    // Unknown keys of the definition stay.
    let mut column = original.clone();
    form.title.text().trim().clone_into(&mut column.title);
    column.template = form.template.text().into();
    column.align = if form.align.selected() == 1 {
        ColumnAlign::End
    } else {
        ColumnAlign::Start
    };
    let repeated =
        index.is_some_and(|index| columns[..index].iter().any(|other| other.id == original.id));
    // A new column, and one that is ignored for its id, get an id from the
    // title; one that a view mode names already is not taken.
    if index.is_none() || repeated || !valid_custom_column_id(&column.id) {
        column.id = suggest_custom_column_id(&column.title, |id| {
            let view_id = custom_column_view_id(id);
            columns.iter().any(|other| other.id == id)
                || modes
                    .iter()
                    .any(|mode| mode.columns.iter().any(|c| c.id == view_id))
        });
        if index.is_some() && !repeated {
            let old = custom_column_view_id(&original.id);
            let new = custom_column_view_id(&column.id);
            for mode in &mut modes {
                for listed in mode.columns.iter_mut().filter(|c| c.id == old) {
                    listed.id.clone_from(&new);
                }
            }
        }
    }
    let view_id = custom_column_view_id(&column.id);
    for (mode_id, row) in &form.views {
        if let Some(mode) = modes.iter_mut().find(|mode| mode.id == *mode_id) {
            set_view_column(mode, &view_id, row.is_active());
        }
    }
    let position = index.unwrap_or(columns.len());
    match index {
        Some(index) => columns[index] = column,
        None => columns.push(column),
    }
    if !commit(window, &modes, &columns) {
        return false;
    }
    // The button that opened the form was rebuilt: give the focus to the row.
    let weak = window.downgrade();
    glib::idle_add_local_once(move || {
        if let Some(window) = weak.upgrade() {
            focus_row(window.upcast_ref(), position);
        }
    });
    true
}

/// Focuses the edit button of the column `index` in the list below `root`.
fn focus_row(root: &gtk::Widget, index: usize) {
    fn find(widget: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
        if widget.widget_name() == name {
            return Some(widget.clone());
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            if let Some(found) = find(&current, name) {
                return Some(found);
            }
            child = current.next_sibling();
        }
        None
    }
    if let Some(button) = find(root, &format!("custom-column-row-{index}"))
        .and_then(|row| find(&row, "custom-column-edit"))
    {
        button.grab_focus();
    }
}

#[cfg(test)]
thread_local! {
    /// The template editor of the form opened last, for the GUI tests.
    pub(super) static LAST_EDITOR: RefCell<Option<crate::dialogs::script_editor::Attached>> =
        const { RefCell::new(None) };
}

//! "Save file list…" and "Copy file list…": one dialog for the items, columns
//! and format of the list, then a file chooser (save) or the clipboard (copy).
//!
//! The text itself is core's (`lcmd_core::file_list`). This file renders the
//! dialog, remembers its choices (`[file_list]` in `state.toml`), and runs the
//! walk through folders and the formatting on a worker thread that a
//! "Cancel" button of a progress dialog can stop.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use adw::prelude::*;
use lcmd_core::file_list::{
    Column, DateStyle, FileListConfig, Format, RenderOptions, Row, SizeStyle, collect, iso8601_utc,
    read_comments, render,
};
use lcmd_core::{CancelToken, CustomColumns, Entry, EntryKey, Location, Side, VfsError};
use libadwaita as adw;

use crate::i18n::{Fill, gettext, ngettext, pgettext};
use crate::window::LcmdWindow;
use crate::window::notice::Notice;

#[cfg(test)]
thread_local! {
    /// Tests choose the file to save to here instead of through the file chooser.
    pub(crate) static TEST_TARGET: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

/// Where the list goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    File,
    Clipboard,
}

/// Which items the list is made of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scope {
    /// The marked items, or the focused one when nothing is marked.
    Selected,
    /// Everything the panel shows.
    Folder,
}

/// Everything the worker thread needs.
struct Request {
    entries: Vec<Arc<Entry>>,
    config: FileListConfig,
    columns: Vec<Column>,
    custom_columns: Arc<CustomColumns>,
    folder_sizes: HashMap<EntryKey, u64>,
    comments: lcmd_core::config::CommentsConfig,
    size_format: lcmd_core::SizeFormat,
}

/// What the worker made.
struct Built {
    text: String,
    count: usize,
    unreadable: usize,
}

/// `time` as ISO 8601 with the local offset, or in UTC when it cannot be
/// converted.
fn iso_local(time: SystemTime) -> String {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .and_then(|after| i64::try_from(after.as_secs()).ok())
        .and_then(|seconds| glib::DateTime::from_unix_local(seconds).ok())
        .and_then(|date| date.format("%Y-%m-%dT%H:%M:%S%:z").ok())
        .map_or_else(|| iso8601_utc(time), |text| text.to_string())
}

/// `time` as the panels show it.
fn panel_date(time: SystemTime) -> String {
    crate::appearance::date_format::format_system_time(time).unwrap_or_default()
}

/// Makes the list on the current thread (the worker). `progress` receives the
/// number of items found while walking.
fn build(
    request: &Request,
    registry: &lcmd_core::VfsRegistry,
    cancel: &CancelToken,
    progress: &AtomicUsize,
) -> Result<Built, VfsError> {
    let resolve = |location: &Location| registry.resolve(location);
    let found = collect(
        &request.entries,
        request.config.recursive,
        &resolve,
        cancel,
        &mut |count| progress.store(count, Ordering::Relaxed),
    )?;
    let comments = if request.columns.contains(&Column::Comment) {
        read_comments(&found.entries, &request.comments, &resolve, cancel)
    } else {
        vec![None; found.entries.len()]
    };
    if cancel.is_cancelled() {
        return Err(VfsError::Cancelled);
    }
    let rows: Vec<Row> = found
        .entries
        .iter()
        .cloned()
        .zip(comments)
        .map(|(entry, comment)| Row { entry, comment })
        .collect();
    let date: &dyn Fn(SystemTime) -> String = match request.config.dates {
        DateStyle::Iso => &iso_local,
        DateStyle::Panel => &panel_date,
    };
    let custom_columns = &request.custom_columns;
    let text = render(
        &rows,
        &RenderOptions {
            columns: &request.columns,
            format: request.config.format,
            sizes: request.config.sizes,
            size_format: request.size_format,
            header: request.config.header,
            date,
            custom: &|id, entry| {
                custom_columns
                    .get(id)
                    .map(|column| column.render(entry))
                    .unwrap_or_default()
            },
            custom_title: &|id| {
                custom_columns
                    .get(id)
                    .map_or_else(|| id.to_owned(), |column| column.title.clone())
            },
            folder_sizes: &request.folder_sizes,
        },
    );
    Ok(Built {
        text,
        count: rows.len(),
        unreadable: found.unreadable,
    })
}

/// The widgets whose values make the request.
struct Form {
    items: adw::ComboRow,
    scopes: Vec<Scope>,
    subfolders: adw::SwitchRow,
    columns: Vec<(Column, adw::SwitchRow)>,
    format: adw::ComboRow,
    sizes: adw::ComboRow,
    dates: adw::ComboRow,
    header: adw::SwitchRow,
    ok: gtk::Button,
}

impl Form {
    fn scope(&self) -> Scope {
        self.scopes
            .get(self.items.selected() as usize)
            .copied()
            .unwrap_or(Scope::Folder)
    }

    fn chosen_columns(&self) -> Vec<Column> {
        self.columns
            .iter()
            .filter(|(_, row)| row.is_active())
            .map(|(column, _)| column.clone())
            .collect()
    }

    fn format(&self) -> Format {
        Format::ALL
            .get(self.format.selected() as usize)
            .copied()
            .unwrap_or_default()
    }

    /// The choices as they are remembered.
    fn config(&self, previous: &FileListConfig) -> FileListConfig {
        // The remembered columns also keep the custom columns the config no
        // longer defines, so that they come back with their definition.
        let mut config = previous.clone();
        config.set_columns(&self.chosen_columns());
        config.format = self.format();
        config.sizes = if self.sizes.selected() == 1 {
            SizeStyle::Human
        } else {
            SizeStyle::Bytes
        };
        config.dates = if self.dates.selected() == 1 {
            DateStyle::Panel
        } else {
            DateStyle::Iso
        };
        config.header = self.header.is_active();
        config.recursive = self.subfolders.is_active();
        config
    }

    /// Format dependent rows and the state of the main button.
    fn refresh(&self, has_items: bool) {
        let lines = self.format() == Format::Lines;
        self.header.set_sensitive(!lines);
        self.format.set_subtitle(&if lines {
            gettext("Only the first chosen column is written")
        } else {
            String::new()
        });
        self.ok
            .set_sensitive(has_items && self.columns.iter().any(|(_, row)| row.is_active()));
    }
}

fn combo(title: &str, name: &str, items: &[String], selected: u32) -> adw::ComboRow {
    let row = adw::ComboRow::new();
    row.set_title(title);
    row.set_use_underline(true);
    row.set_widget_name(name);
    row.set_model(Some(&gtk::StringList::new(
        &items.iter().map(String::as_str).collect::<Vec<_>>(),
    )));
    row.set_selected(selected);
    crate::dialogs::dialog_defaults::show_whole_choice(&row);
    row
}

fn switch(title: &str, name: &str, active: bool) -> adw::SwitchRow {
    let row = adw::SwitchRow::new();
    // The title of a custom column is its name: text, not markup.
    row.set_use_markup(false);
    row.set_title(title);
    row.set_widget_name(name);
    row.set_active(active);
    row
}

/// The mnemonic title of a built-in column's switch.
fn column_title(column: &Column) -> String {
    match column {
        Column::Name => gettext("_Name"),
        Column::Path => gettext("_Full path"),
        Column::Size => gettext("Si_ze"),
        Column::Modified => gettext("_Modified"),
        Column::Attributes => gettext("_Attributes"),
        Column::Comment => gettext("_Comment"),
        Column::Custom(id) => id.clone(),
    }
}

/// Opens the dialog for the active panel.
#[allow(clippy::too_many_lines)]
pub(crate) fn open(window: &LcmdWindow, target: Target) {
    let side = window.active();
    let state = window.state_snapshot();
    let tab = state.panel(side).active_tab();
    let whole: Vec<Arc<Entry>> = tab
        .visible_entries()
        .filter(|entry| entry.name != "..")
        .cloned()
        .collect();
    let selected: Vec<Arc<Entry>> = window
        .operation_entries(side)
        .into_iter()
        .filter(|entry| entry.name != "..")
        .collect();
    let marked = tab
        .visible_entries()
        .filter(|entry| tab.marks.contains(&entry.key()))
        .count();
    let config = window.config_snapshot();
    let remembered = config.file_list.clone();
    let custom_columns = crate::panel::custom_columns::current();

    // The choices of the "Items" row.
    let mut scopes = Vec::new();
    let mut labels = Vec::new();
    if marked > 0 {
        scopes.push(Scope::Selected);
        labels.push(gettext("Marked items"));
    } else if !selected.is_empty() {
        scopes.push(Scope::Selected);
        labels.push(gettext("Focused item"));
    }
    scopes.push(Scope::Folder);
    labels.push(gettext("Whole folder"));
    // The marked items when there are some, else the whole folder: a list of
    // the one focused item is what the command does when asked for it.
    let default_scope = if marked > 0 { 0 } else { scopes.len() - 1 };

    let (dialog, content, footer) = crate::dialogs::dialog_defaults::scrolled_form(
        &match target {
            Target::File => gettext("Save file list"),
            Target::Clipboard => gettext("Copy file list"),
        },
        crate::dialogs::dialog_defaults::WIDE_FORM_WIDTH,
    );

    let items = combo(
        &gettext("I_tems"),
        "file-list-items",
        &labels,
        u32::try_from(default_scope).unwrap_or(0),
    );
    let subfolders = switch(
        &gettext("Include _subfolders"),
        "file-list-subfolders",
        remembered.recursive,
    );
    subfolders.set_use_underline(true);
    subfolders.set_subtitle(&gettext("Also list everything inside the folders"));
    let source = adw::PreferencesGroup::new();
    source.add(&items);
    source.add(&subfolders);

    let chosen = remembered.columns();
    let mut available: Vec<Column> = Column::BUILT_IN.to_vec();
    available.extend(
        custom_columns
            .iter()
            .map(|column| Column::Custom(column.id.clone())),
    );
    let columns_group = adw::PreferencesGroup::new();
    columns_group.set_title(&gettext("Columns"));
    columns_group.set_description(Some(&gettext("Written in this order")));
    let mut column_rows = Vec::new();
    for column in available {
        let title = match &column {
            Column::Custom(id) => custom_columns
                .get(id)
                .map_or_else(|| id.clone(), |custom| custom.title.clone()),
            other => column_title(other),
        };
        let row = switch(
            &title,
            &format!("file-list-column-{}", column.id()),
            chosen.contains(&column),
        );
        row.set_use_underline(!matches!(column, Column::Custom(_)));
        columns_group.add(&row);
        column_rows.push((column, row));
    }

    let format = combo(
        &gettext("Fo_rmat"),
        "file-list-format",
        &Format::ALL.map(format_name),
        u32::try_from(
            Format::ALL
                .iter()
                .position(|format| *format == remembered.format)
                .unwrap_or(0),
        )
        .unwrap_or(0),
    );
    let sizes = combo(
        &gettext("S_izes"),
        "file-list-sizes",
        &[gettext("Bytes"), gettext("Human-readable")],
        u32::from(remembered.sizes == SizeStyle::Human),
    );
    let dates = combo(
        &gettext("_Dates"),
        "file-list-dates",
        &[gettext("ISO 8601"), gettext("As in the panels")],
        u32::from(remembered.dates == DateStyle::Panel),
    );
    let header = switch(
        &gettext("_Header row"),
        "file-list-header",
        remembered.header,
    );
    header.set_use_underline(true);
    header.set_subtitle(&gettext("Starts with the titles of the columns"));
    let format_group = adw::PreferencesGroup::new();
    format_group.set_title(&gettext("Format"));
    for row in [
        format.upcast_ref::<gtk::Widget>(),
        sizes.upcast_ref(),
        dates.upcast_ref(),
        header.upcast_ref(),
    ] {
        format_group.add(row);
    }

    content.append(&source);
    content.append(&columns_group);
    content.append(&format_group);

    let cancel = gtk::Button::with_label(&gettext("Cancel"));
    cancel.set_widget_name("file-list-cancel");
    let ok = gtk::Button::with_label(&match target {
        Target::File => pgettext("button", "Save\u{2026}"),
        Target::Clipboard => pgettext("button", "Copy"),
    });
    ok.set_widget_name("file-list-ok");
    ok.add_css_class("suggested-action");
    let buttons = crate::dialogs::dialog_defaults::button_row();
    buttons.append(&cancel);
    buttons.append(&ok);

    footer.append(&buttons);

    let form = Rc::new(Form {
        items,
        scopes,
        subfolders,
        columns: column_rows,
        format,
        sizes,
        dates,
        header,
        ok: ok.clone(),
    });
    let has_items = |form: &Form| match form.scope() {
        Scope::Selected => !selected.is_empty(),
        Scope::Folder => !whole.is_empty(),
    };
    let describe = {
        let (selected, whole) = (selected.len(), whole.len());
        move |form: &Form| {
            let count = match form.scope() {
                Scope::Selected => selected,
                Scope::Folder => whole,
            };
            form.items
                .set_subtitle(&ngettext("1 item", "{n} items", count as u64));
        }
    };
    describe(&form);
    form.refresh(has_items(&form));
    {
        let shown = Rc::clone(&form);
        let (selected_len, whole_len) = (selected.len(), whole.len());
        let update = crate::dialogs::dialog_defaults::while_open(&dialog, move || {
            describe(&shown);
            let has = match shown.scope() {
                Scope::Selected => selected_len > 0,
                Scope::Folder => whole_len > 0,
            };
            shown.refresh(has);
        });
        let again = update.clone();
        form.items.connect_selected_notify(move |_| again());
        let again = update.clone();
        form.format.connect_selected_notify(move |_| again());
        for (_, row) in &form.columns {
            let again = update.clone();
            row.connect_active_notify(move |_| again());
        }
    }
    {
        let dialog = dialog.downgrade();
        cancel.connect_clicked(move |_| {
            if let Some(dialog) = dialog.upgrade() {
                dialog.close();
            }
        });
    }
    {
        let form = Rc::downgrade(&form);
        let weak_window = window.downgrade();
        let dialog = dialog.downgrade();
        ok.connect_clicked(move |_| {
            let (Some(window), Some(form), Some(dialog)) =
                (weak_window.upgrade(), form.upgrade(), dialog.upgrade())
            else {
                return;
            };
            let new = form.config(&window.config_snapshot().file_list);
            if new != window.config_snapshot().file_list {
                // A failure to write the state file must not stop the export.
                let _ = window.save_config_setting("file_list", &new);
            }
            let entries = match form.scope() {
                Scope::Selected => selected.clone(),
                Scope::Folder => whole.clone(),
            };
            let config = window.config_snapshot();
            let request = Request {
                entries,
                columns: new.columns(),
                config: new,
                custom_columns: Arc::clone(&custom_columns),
                folder_sizes: window.panel(side).known_folder_sizes(),
                comments: config.comments.clone(),
                size_format: crate::appearance::size_format::active(),
            };
            dialog.close();
            finish(&window, side, target, request);
        });
    }
    crate::dialogs::dialog_defaults::set_dialog_default(&dialog, &ok);
    dialog.present(Some(window));
}

/// After the dialog: the file chooser for a save, then the work.
fn finish(window: &LcmdWindow, side: Side, target: Target, request: Request) {
    match target {
        Target::Clipboard => run(window, target, None, request),
        Target::File => {
            let format = request.config.format;
            let folder = match window.location(side) {
                Location::Local(path) => Some(path),
                _ => None,
            };
            choose_file(window, format, folder, move |window, file| {
                run(window, target, Some(file), request);
            });
        }
    }
}

fn format_name(format: Format) -> String {
    match format {
        Format::Text => gettext("Aligned text"),
        Format::Lines => gettext("One item per line"),
        Format::Csv => gettext("CSV, comma separated"),
        Format::Tsv => gettext("TSV, tab separated"),
    }
}

/// The file chooser a list of `format` is saved with.
pub(crate) fn save_chooser(format: Format) -> gtk::FileDialog {
    let name = format.default_file_name();
    let chooser = gtk::FileDialog::builder()
        .title(gettext("Save file list"))
        .initial_name(name)
        .modal(true)
        .build();
    if let Some((_, suffix)) = name.rsplit_once('.') {
        crate::dialogs::dialog_defaults::set_file_type(&chooser, &format_name(format), suffix);
    }
    chooser
}

/// Asks for the file to save to; `done` runs with it. Not called when the
/// chooser is dismissed.
fn choose_file(
    window: &LcmdWindow,
    format: Format,
    folder: Option<PathBuf>,
    done: impl FnOnce(&LcmdWindow, gio::File) + 'static,
) {
    #[cfg(test)]
    if let Some(path) = TEST_TARGET.with(|target| target.borrow().clone()) {
        done(window, gio::File::for_path(path));
        return;
    }
    let chooser = save_chooser(format);
    if let Some(folder) = folder {
        chooser.set_initial_folder(Some(&gio::File::for_path(folder)));
    }
    let weak = window.downgrade();
    chooser.save(Some(window), None::<&gio::Cancellable>, move |result| {
        if let (Ok(file), Some(window)) = (result, weak.upgrade()) {
            done(&window, file);
        }
    });
}

/// The dialog shown while a long list is made: how far it is (the returned
/// label, showing `body`), a spinner and Cancel. Closing it cancels, unless
/// the list is `finished`.
fn waiting_dialog(
    body: &str,
    cancel: &CancelToken,
    finished: &Rc<Cell<bool>>,
) -> (adw::Dialog, gtk::Label) {
    let (dialog, content) = crate::dialogs::dialog_defaults::form(
        &gettext("Making the list"),
        None,
        crate::dialogs::dialog_defaults::FORM_WIDTH,
    );
    dialog.set_widget_name("file-list-waiting");
    let line = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    line.append(
        &libadwaita::Spinner::builder()
            .width_request(16)
            .height_request(16)
            .build(),
    );
    let found = gtk::Label::new(Some(body));
    found.set_xalign(0.0);
    found.set_wrap(true);
    line.append(&found);
    content.append(&line);
    let buttons = crate::dialogs::dialog_defaults::button_row();
    let stop = gtk::Button::with_label(&gettext("Cancel"));
    buttons.append(&stop);
    content.append(&buttons);
    let weak = dialog.downgrade();
    stop.connect_clicked(move |_| {
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    });
    let (cancel, finished) = (cancel.clone(), Rc::clone(finished));
    dialog.connect_closed(move |_| {
        if !finished.get() {
            cancel.cancel();
        }
    });
    (dialog, found)
}

/// Makes the list on a worker thread (a progress dialog with Cancel appears
/// when it takes long) and delivers it.
fn run(window: &LcmdWindow, target: Target, file: Option<gio::File>, request: Request) {
    let cancel = CancelToken::default();
    let progress = Arc::new(AtomicUsize::new(0));
    let finished = Rc::new(Cell::new(false));
    let waiting: Rc<RefCell<Option<(adw::Dialog, gtk::Label)>>> = Rc::new(RefCell::new(None));
    {
        // After a moment, and then at every tick, say how far it is.
        let (weak, cancel) = (window.downgrade(), cancel.clone());
        let (progress, finished, waiting) = (
            Arc::clone(&progress),
            Rc::clone(&finished),
            Rc::clone(&waiting),
        );
        glib::timeout_add_local(Duration::from_millis(400), move || {
            if finished.get() {
                return glib::ControlFlow::Break;
            }
            let Some(window) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let body = ngettext(
                "1 item found so far",
                "{n} items found so far",
                progress.load(Ordering::Relaxed) as u64,
            );
            let mut slot = waiting.borrow_mut();
            if let Some((_, found)) = slot.as_ref() {
                found.set_label(&body);
            } else {
                let (dialog, found) = waiting_dialog(&body, &cancel, &finished);
                dialog.present(Some(&window));
                *slot = Some((dialog, found));
            }
            glib::ControlFlow::Continue
        });
    }
    let registry = window.registry();
    let weak = window.downgrade();
    glib::spawn_future_local(async move {
        let worker = cancel.clone();
        let counted = Arc::clone(&progress);
        let result = gio::spawn_blocking(move || build(&request, &registry, &worker, &counted))
            .await
            .unwrap_or(Err(VfsError::Cancelled));
        finished.set(true);
        if let Some((dialog, _)) = waiting.borrow_mut().take() {
            dialog.force_close();
        }
        let Some(window) = weak.upgrade() else {
            return;
        };
        match result {
            Ok(built) => deliver(&window, target, file, built).await,
            Err(VfsError::Cancelled) => {}
            Err(error) => window.notify(
                Notice::new(
                    // Translators: {error} says why the list could not be made.
                    gettext("Could not make the file list: {error}").fill(&[("error", &error)]),
                )
                .high(),
            ),
        }
    });
}

/// Puts the list on the clipboard or into `file`, and says so.
async fn deliver(window: &LcmdWindow, target: Target, file: Option<gio::File>, built: Built) {
    let count = built.count as u64;
    let message = match (target, file) {
        (Target::Clipboard, _) | (Target::File, None) => {
            if let Some(display) = gtk::gdk::Display::default() {
                display.clipboard().set_text(&built.text);
            }
            ngettext(
                "Copied a list of 1 item",
                "Copied a list of {n} items",
                count,
            )
        }
        (Target::File, Some(file)) => {
            let written = file
                .replace_contents_future(
                    built.text.clone().into_bytes(),
                    None,
                    false,
                    gio::FileCreateFlags::NONE,
                )
                .await;
            if let Err((_, error)) = written {
                window.notify(
                    Notice::new(
                        // Translators: {error} says why the file could not be written.
                        gettext("Could not save the file list: {error}").fill(&[("error", &error)]),
                    )
                    .high(),
                );
                return;
            }
            let name = file
                .basename()
                .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
            // Translators: {name} is the file the list was saved to.
            ngettext(
                "Saved a list of 1 item to {name}",
                "Saved a list of {n} items to {name}",
                count,
            )
            .fill(&[("name", &name)])
        }
    };
    let message = if built.unreadable > 0 {
        // Translators: {message} says what was done; {n} folders could not be
        // read and are missing from the list.
        ngettext(
            "{message} 1 folder could not be read.",
            "{message} {n} folders could not be read.",
            built.unreadable as u64,
        )
        .fill(&[("message", &message)])
    } else {
        message
    };
    window.notify(Notice::new(message).high());
}

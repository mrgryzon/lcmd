//! "Split file…" and "Combine files…": the two dialogs and the report after a
//! join. The planning, the formats and the jobs are in `lcmd_core::split`; this
//! file only asks the questions and shows the answer.

use super::JobName;
use std::collections::BTreeMap;
use std::io::Read;

use lcmd_core::split::{
    JoinFiles, JoinSet, MAX_CRC_FILE_BYTES, PRESETS, SizeUnit, SplitFile, custom_part_size,
    find_join_set, is_plain_file_name, parse_crc_file, part_count,
};
use lcmd_core::{Delete, Entry};

use super::checksum_dialog::writable;
use super::destination::Confirmation;
#[allow(clippy::wildcard_imports)]
use super::*;
use crate::dialogs::history_entry::{HistoryEntry, remember};

/// The label of a preset part size.
fn preset_label(id: &str) -> String {
    match id {
        "floppy" => gettext("1.44 MB floppy disk"),
        "100mb" => gettext("100 MB"),
        "cd650" => gettext("650 MB CD"),
        "cd700" => gettext("700 MB CD"),
        "fat32" => gettext("4095 MB (FAT32 limit)"),
        "dvd" => gettext("4.7 GB DVD"),
        _ => id.to_owned(),
    }
}

/// How a folder is written in an entry.
pub(super) fn location_text(location: &Location) -> Option<String> {
    match location {
        Location::Local(path) => Some(path.display().to_string()),
        Location::Remote { uri } => Some(uri.clone()),
        _ => None,
    }
}

/// The location of `name` in `directory` (a local or remote folder).
pub(super) fn child_in(directory: &Location, name: &str) -> Option<Location> {
    match directory {
        Location::Local(path) => Some(Location::local(path.join(name))),
        _ if crate::plugins::places::is_place(directory) => {
            crate::plugins::places::child(directory, name)
        }
        Location::Remote { uri } => Some(Location::Remote {
            uri: lcmd_gio::file_for_uri(uri).child(name).uri().to_string(),
        }),
        _ => None,
    }
}

/// The folder the dialogs suggest: the other panel's, else this panel's, where
/// files can be written.
pub(super) fn default_folder(window: &LcmdWindow, side: Side) -> Option<Location> {
    [side.other(), side].into_iter().find_map(|candidate| {
        let location = window.location(candidate);
        (writable(window, candidate, &location) && location_text(&location).is_some())
            .then_some(location)
    })
}

/// The folder field of the split, combine, encode and decode dialogs: the one
/// of Unpack, with its history, holding `default`. The history is the one of
/// Copy and Move, which read a typed folder the same way; their name masks
/// (`/backup/*.bak`) are no folders.
pub(super) fn folder_field(
    this: &Operations,
    content: &gtk::Box,
    name: &str,
    caption: &str,
    default: &Location,
) -> gtk::Entry {
    let folders: Vec<String> = this
        .history
        .borrow()
        .iter()
        .filter(|text| {
            let last = text.rsplit(std::path::is_separator).next();
            !last.is_some_and(|last| last.contains(['*', '?']))
        })
        .cloned()
        .collect();
    let field = HistoryEntry::new(&folders);
    let entry = field.entry().clone();
    entry.set_widget_name(name);
    entry.set_tooltip_text(Some(caption));
    crate::a11y::label(&entry, caption);
    entry.set_activates_default(true);
    entry.set_text(&shown_folder(default).unwrap_or_default());
    content.append(&crate::dialogs::dialog_defaults::caption(caption, &entry));
    content.append(field.widget());
    entry
}

/// A folder as the field shows it and as it can be typed back.
fn shown_folder(folder: &Location) -> Option<String> {
    let text = location_text(folder)?;
    Some(crate::plugins::places::shown(&text).unwrap_or(text))
}

/// Puts the folder a job writes into first in the history. The whole path is
/// kept, so that it means the same from every folder.
pub(super) fn remember_folder(this: &Operations, folder: &Location) {
    if let Some(text) = shown_folder(folder) {
        remember(&this.history, &text);
    }
}

/// The folder typed in `entry`: relative to `base`, the active panel's folder,
/// `~` for the home folder, or the address of a server. `suggested` is the
/// folder the field was filled with. A local one is not looked at here: go on
/// with [`when_folder_usable`].
pub(super) fn typed_folder(
    base: &Location,
    suggested: &Location,
    entry: &gtk::Entry,
) -> Result<Location, String> {
    folder_of(base, suggested, &entry.text()).ok_or_else(|| gettext("Enter a folder."))
}

/// [`typed_folder`] of the text of the field.
pub(super) fn folder_of(base: &Location, suggested: &Location, text: &str) -> Option<Location> {
    // Left as it was, it means that folder: not every address that lcmd shows
    // can be typed (`admin:///…`).
    if shown_folder(suggested).as_deref() == Some(text) {
        return Some(suggested.clone());
    }
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if text == "~" || text.starts_with("~/") || (cfg!(windows) && text.starts_with("~\\")) {
        return Some(Location::local(crate::places::navigation::resolve_path(
            text, base,
        )));
    }
    resolve_transfer_target(base, text)
}

/// What is under a local path typed as a folder.
enum Looked {
    Folder,
    /// Nothing yet: the job makes it.
    Missing,
    /// This file, or a link that leads nowhere, is in the way.
    NotFolder(std::path::PathBuf),
    /// Not even its drive is there.
    Nowhere,
}

fn look_for_folder(path: &std::path::Path) -> Looked {
    if path.is_dir() {
        return Looked::Folder;
    }
    match path
        .ancestors()
        .find(|part| part.symlink_metadata().is_ok())
    {
        Some(part) if part.is_dir() => Looked::Missing,
        Some(part) => Looked::NotFolder(part.to_path_buf()),
        None => Looked::Nowhere,
    }
}

/// Goes on with `then` if `folder` can be written into (looked up off the main
/// thread when it is local), else says why in `error`. The flag says that the
/// job has to make the folder; a server is asked by the job.
pub(super) fn when_folder_usable(
    confirmation: &Confirmation,
    folder: Location,
    error: &gtk::Label,
    then: impl FnOnce(Location, bool) + 'static,
) {
    let looked = folder.clone();
    let error = error.clone();
    confirmation.run(
        move || match &looked {
            Location::Local(path) => look_for_folder(path),
            Location::Remote { .. } => Looked::Missing,
            _ => Looked::Folder,
        },
        move |found| {
            let message = match found {
                Looked::Folder => return then(folder, false),
                Looked::Missing => return then(folder, true),
                Looked::NotFolder(path) => gettext("“{name}” exists and is not a folder")
                    .fill(&[("name", &path.display())]),
                Looked::Nowhere => gettext("This folder does not exist."),
            };
            error.set_label(&message);
            error.set_visible(true);
        },
    );
}

pub(super) fn error_label(name: &str) -> gtk::Label {
    let error = gtk::Label::new(None);
    error.set_widget_name(name);
    error.set_wrap(true);
    error.set_xalign(0.0);
    error.add_css_class("error");
    error.set_visible(false);
    error
}

pub(super) fn dim_label(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_wrap(true);
    label.set_xalign(0.0);
    label.add_css_class("dim-label");
    label
}

/// The Cancel and the main button of a form.
pub(super) fn buttons(
    content: &gtk::Box,
    dialog: &adw::Dialog,
    submit_label: &str,
    submit_name: &str,
) -> gtk::Button {
    let row = crate::dialogs::dialog_defaults::button_row();
    let cancel = gtk::Button::with_label(&gettext("Cancel"));
    let submit = gtk::Button::with_label(submit_label);
    submit.add_css_class("suggested-action");
    submit.set_widget_name(submit_name);
    row.append(&cancel);
    row.append(&submit);
    content.append(&row);
    let close = dialog.downgrade();
    cancel.connect_clicked(move |_| {
        if let Some(dialog) = close.upgrade() {
            dialog.close();
        }
    });
    submit
}

/// What a join set looks like on disk: the entries of the files it consists of.
struct Found {
    set: JoinSet,
    locations: BTreeMap<String, Location>,
    bytes: u64,
    /// The name of the original file for the default target name.
    name: String,
}

impl Operations {
    /// Asks where to put the parts and how big they are, then splits the file
    /// under the cursor as a job.
    #[allow(clippy::too_many_lines)]
    pub fn split_file(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        if window.refuse_denied_action("split") {
            return;
        }
        let side = window.active();
        let entries = window.operation_entries(side);
        let [entry] = entries.as_slice() else {
            window.notify(
                crate::window::notice::Notice::new(gettext("Select a single file to split"))
                    .high()
                    .timeout(4),
            );
            return;
        };
        if entry.is_dir_like() {
            window.notify(
                crate::window::notice::Notice::new(gettext("A folder cannot be split"))
                    .high()
                    .timeout(4),
            );
            return;
        }
        let Some(default) = default_folder(&window, side) else {
            window.notify(
                crate::window::notice::Notice::new(gettext(
                    "Neither panel shows a folder the parts can be written to",
                ))
                .high()
                .timeout(4),
            );
            return;
        };
        let here = window.location(side);
        let source = entry.location.clone();
        let file_size = entry.size.unwrap_or(0);
        let key = entry.key();
        let name = entry.name.to_string_lossy().into_owned();

        let title = gettext("Split file");
        let (dialog, content) = dialog(&window, &title);
        content.set_widget_name("split-dialog");
        // Translators: {name} is a file name, {size} its size such as "1.5 GB".
        let summary = gettext("{name} · {size}").fill(&[
            ("name", &name),
            ("size", &crate::appearance::size_format::format(file_size)),
        ]);
        let summary = gtk::Label::new(Some(&summary));
        summary.set_xalign(0.0);
        summary.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        content.append(&summary);

        let folder = folder_field(
            self,
            &content,
            "split-folder",
            &gettext("Folder for the parts"),
            &default,
        );

        let mut labels: Vec<String> = PRESETS.iter().map(|(id, _)| preset_label(id)).collect();
        labels.push(gettext("Custom size"));
        let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        let presets = gtk::DropDown::from_strings(&label_refs);
        presets.set_widget_name("split-size");
        presets.set_tooltip_text(Some(&gettext("Part size")));
        crate::a11y::label(&presets, &gettext("Part size"));
        presets.set_selected(3);
        content.append(&crate::dialogs::dialog_defaults::caption(
            &gettext("Part size"),
            &presets,
        ));
        content.append(&presets);
        let custom = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        custom.set_widget_name("split-custom");
        let amount = gtk::SpinButton::with_range(1.0, 1_000_000.0, 1.0);
        amount.set_value(100.0);
        amount.set_hexpand(true);
        amount.set_widget_name("split-custom-amount");
        amount.set_tooltip_text(Some(&gettext("Size of a part")));
        amount.set_activates_default(true);
        let unit_labels: Vec<&str> = SizeUnit::ALL.iter().map(|unit| unit.label()).collect();
        let units = gtk::DropDown::from_strings(&unit_labels);
        units.set_selected(1);
        units.set_widget_name("split-custom-unit");
        units.set_tooltip_text(Some(&gettext("Unit of the part size")));
        custom.append(&amount);
        custom.append(&units);
        custom.set_visible(false);
        content.append(&custom);

        let checksum = gtk::CheckButton::with_label(&gettext("Create a checksum file"));
        checksum.set_widget_name("split-checksum");
        checksum.set_tooltip_text(Some(&gettext(
            "Also write a SHA-256 file of the original, to verify it after joining",
        )));
        checksum.set_active(true);
        content.append(&checksum);

        let note = dim_label("");
        note.set_widget_name("split-note");
        content.append(&note);
        let error = error_label("split-error");
        content.append(&error);

        let chosen = {
            let presets = presets.clone();
            let amount = amount.clone();
            let units = units.clone();
            move || -> Option<u64> {
                if let Some((_, bytes)) = PRESETS.get(presets.selected() as usize) {
                    return Some(*bytes);
                }
                // The text, not the value: that follows the typing only at
                // Enter or when the field is left.
                let range = amount.adjustment();
                let count = amount
                    .text()
                    .trim()
                    .parse::<f64>()
                    .ok()?
                    .clamp(range.lower(), range.upper());
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let count = count.round() as u64;
                let unit = SizeUnit::ALL.get(units.selected() as usize).copied()?;
                custom_part_size(count, unit)
            }
        };
        let update = {
            let chosen = chosen.clone();
            let note = note.clone();
            let custom = custom.clone();
            let presets = presets.clone();
            move || {
                custom.set_visible(presets.selected() as usize >= PRESETS.len());
                let text = match chosen().map(|bytes| part_count(file_size, bytes)) {
                    Some(Some(count)) => ngettext(
                        "The file is written as 1 part (name.001)",
                        "The file is written as {n} parts (name.001, name.002, …)",
                        count,
                    ),
                    Some(None) => gettext("The parts would be too many; choose a larger size"),
                    None => gettext("Enter a part size."),
                };
                note.set_label(&text);
            }
        };
        let update = crate::dialogs::dialog_defaults::while_open(&dialog, update);
        update();
        {
            let update = update.clone();
            presets.connect_selected_notify(move |_| update());
        }
        {
            let update = update.clone();
            units.connect_selected_notify(move |_| update());
        }
        {
            let update = update.clone();
            amount.connect_changed(move |_| update());
        }
        {
            let error = error.clone();
            folder.connect_changed(move |_| error.set_visible(false));
        }

        let submit = buttons(&content, &dialog, &gettext("Split"), "split-submit");
        let this = self.clone();
        let close = dialog.downgrade();
        let confirmation = Confirmation::new(&dialog, &folder, &[&submit]);
        let proceed = Rc::new({
            let error = error.clone();
            move |target: Location, make: bool| {
                let fail = |message: &str| {
                    error.set_label(message);
                    error.set_visible(true);
                };
                let Some(bytes) = chosen() else {
                    return fail(&gettext("Enter a part size."));
                };
                if part_count(file_size, bytes).is_none() {
                    return fail(&gettext(
                        "The parts would be too many; choose a larger size",
                    ));
                }
                let first = child_in(&target, &lcmd_core::split::part_name(&name, 1));
                this.show_after(first.clone().map(|first| ShowTarget {
                    directory: target.clone(),
                    select: Some(first),
                }));
                remember_folder(&this, &target);
                let operation =
                    SplitFile::new(source.clone(), target.clone(), bytes, checksum.is_active())
                        .making_folder(make);
                let report = operation.report();
                let id = this.submit_with(
                    operation,
                    JobName::same(gettext("Split file")),
                    side,
                    vec![key.clone()],
                    first,
                    false,
                    false,
                );
                this.split_reports
                    .borrow_mut()
                    .insert(id, (name.clone(), target, report));
                if let Some(dialog) = close.upgrade() {
                    dialog.close();
                }
            }
        });
        submit.connect_clicked(move |_| {
            let target = match typed_folder(&here, &default, &folder) {
                Ok(target) => target,
                Err(message) => {
                    error.set_label(&message);
                    error.set_visible(true);
                    return;
                }
            };
            let proceed = Rc::clone(&proceed);
            when_folder_usable(&confirmation, target, &error, move |target, make| {
                proceed(target, make);
            });
        });
        crate::dialogs::dialog_defaults::set_dialog_default(&dialog, &submit);
        self.form.set(Some(&dialog));
        dialog.present(Some(&window));
    }

    /// Finds the parts of the file under the cursor (or the marked parts) in the
    /// panel's folder.
    fn found_parts(window: &LcmdWindow, side: Side, selected: &[Arc<Entry>]) -> Option<Found> {
        let folder = lcmd_core::parent_location(&selected.first()?.location)?;
        let names: Vec<String> = selected
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect();
        let all: Vec<(String, Location, u64)> = window.with_active_tab(side, |tab| {
            tab.listing
                .entries
                .iter()
                .filter(|entry| {
                    !entry.is_dir_like()
                        && lcmd_core::parent_location(&entry.location).as_ref() == Some(&folder)
                })
                .map(|entry| {
                    (
                        entry.name.to_string_lossy().into_owned(),
                        entry.location.clone(),
                        entry.size.unwrap_or(0),
                    )
                })
                .collect()
        });
        let listed: Vec<String> = all.iter().map(|(name, _, _)| name.clone()).collect();
        match find_join_set(&names, &listed) {
            Ok(set) => {
                let locations: BTreeMap<String, Location> = all
                    .iter()
                    .map(|(name, location, _)| (name.clone(), location.clone()))
                    .collect();
                let bytes = set
                    .parts
                    .iter()
                    .filter_map(|part| all.iter().find(|(name, _, _)| name == part))
                    .map(|(_, _, size)| *size)
                    .sum();
                let mut name = set.base.clone();
                // A local `.crc` file names the original; read it here (it is tiny).
                if let Some(Location::Local(path)) =
                    set.crc_file.as_ref().and_then(|file| locations.get(file))
                    && let Ok(file) = std::fs::File::open(path)
                {
                    let mut text = String::new();
                    if file
                        .take(MAX_CRC_FILE_BYTES)
                        .read_to_string(&mut text)
                        .is_ok()
                        && let Ok(info) = parse_crc_file(&text)
                        && let Some(original) = info.file_name
                    {
                        name = original;
                    }
                }
                Some(Found {
                    set,
                    locations,
                    bytes,
                    name,
                })
            }
            Err(error) => {
                window.notify(
                    crate::window::notice::Notice::new(error.describe())
                        .high()
                        .timeout(6),
                );
                None
            }
        }
    }

    /// Finds the other parts of the selected file, asks for the target and joins
    /// them as a job, then compares the result with the `.crc` and `.sha256`
    /// files.
    #[allow(clippy::too_many_lines)]
    pub fn combine_files(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        if window.refuse_denied_action("combine") {
            return;
        }
        let side = window.active();
        let entries: Vec<Arc<Entry>> = window
            .operation_entries(side)
            .into_iter()
            .filter(|entry| !entry.is_dir_like())
            .collect();
        if !entries
            .iter()
            .any(|entry| lcmd_core::split::is_part_or_crc_name(&entry.name.to_string_lossy()))
        {
            window.notify(
                crate::window::notice::Notice::new(gettext(
                    "Select a part of a split file first (name.001, name.002, …) or its .crc file",
                ))
                .high()
                .timeout(4),
            );
            return;
        }
        let Some(found) = Self::found_parts(&window, side, &entries) else {
            return;
        };
        let Some(default) = default_folder(&window, side) else {
            window.notify(
                crate::window::notice::Notice::new(gettext(
                    "Neither panel shows a folder the joined file can be written to",
                ))
                .high()
                .timeout(4),
            );
            return;
        };
        let here = window.location(side);

        let title = gettext("Combine files");
        let (dialog, content) = dialog(&window, &title);
        content.set_widget_name("combine-dialog");
        let parts = found.set.parts.len() as u64;
        // Translators: {size} is a total size such as "1.5 GB".
        let summary = ngettext("1 part · {size}", "{n} parts · {size}", parts)
            .fill(&[("size", &crate::appearance::size_format::format(found.bytes))]);
        let summary = gtk::Label::new(Some(&summary));
        summary.set_xalign(0.0);
        summary.set_wrap(true);
        content.append(&summary);
        let folder = folder_field(
            self,
            &content,
            "combine-folder",
            &gettext("Folder for the joined file"),
            &default,
        );
        let name = gtk::Entry::new();
        name.set_widget_name("combine-name");
        name.set_tooltip_text(Some(&gettext("File name")));
        name.set_activates_default(true);
        name.set_text(&found.name);
        content.append(&crate::dialogs::dialog_defaults::caption(
            &gettext("File name"),
            &name,
        ));
        content.append(&name);

        let mut checks = Vec::new();
        if found.set.crc_file.is_some() {
            checks.push(gettext("the size and CRC-32 from the .crc file"));
        }
        if found.set.sha256_file.is_some() {
            checks.push(gettext("the SHA-256 from the .sha256 file"));
        }
        let note = if checks.is_empty() {
            gettext("There is no .crc or .sha256 file: the result cannot be verified.")
        } else {
            // Translators: {checks} lists what the joined file is compared with.
            gettext("The joined file is compared with {checks}.")
                .fill(&[("checks", &checks.join(&gettext(" and ")))])
        };
        let note = dim_label(&note);
        note.set_widget_name("combine-note");
        content.append(&note);
        let error = error_label("combine-error");
        content.append(&error);
        {
            let error = error.clone();
            folder.connect_changed(move |_| error.set_visible(false));
        }
        {
            let error = error.clone();
            name.connect_changed(move |_| error.set_visible(false));
        }

        let submit = buttons(&content, &dialog, &gettext("Combine"), "combine-submit");
        let this = self.clone();
        let close = dialog.downgrade();
        let key = entries.first().map(|entry| entry.key());
        let confirmation = Confirmation::new(&dialog, &folder, &[&submit]);
        let proceed = Rc::new({
            let error = error.clone();
            move |target_folder: Location, make: bool| {
                let fail = |message: &str| {
                    error.set_label(message);
                    error.set_visible(true);
                };
                let file_name = name.text();
                let file_name = file_name.trim();
                if !is_plain_file_name(file_name) {
                    return fail(&gettext("Enter a file name without folders."));
                }
                let Some(target) = child_in(&target_folder, file_name) else {
                    return fail(&gettext("Enter a folder."));
                };
                let locate = |part: &String| found.locations.get(part).cloned();
                let Some(part_locations) = found
                    .set
                    .parts
                    .iter()
                    .map(locate)
                    .collect::<Option<Vec<Location>>>()
                else {
                    return fail(&gettext("A part is not in this folder."));
                };
                let (operation, report) = JoinFiles::new(
                    part_locations,
                    target.clone(),
                    found.set.crc_file.as_ref().and_then(locate),
                    found.set.sha256_file.as_ref().and_then(locate),
                    found.set.base.clone(),
                );
                let operation = operation.making_folder(make);
                remember_folder(&this, &target_folder);
                this.show_after(Some(ShowTarget {
                    directory: target_folder,
                    select: Some(target.clone()),
                }));
                let id = this.submit_with(
                    operation,
                    JobName::new(gettext("Combine files"), gettext("Combined files")),
                    side,
                    key.clone().into_iter().collect(),
                    Some(target),
                    false,
                    false,
                );
                this.join_reports.borrow_mut().insert(id, report);
                if let Some(dialog) = close.upgrade() {
                    dialog.close();
                }
            }
        });
        submit.connect_clicked(move |_| {
            let target = match typed_folder(&here, &default, &folder) {
                Ok(target) => target,
                Err(message) => {
                    error.set_label(&message);
                    error.set_visible(true);
                    return;
                }
            };
            let proceed = Rc::clone(&proceed);
            when_folder_usable(&confirmation, target, &error, move |target, make| {
                proceed(target, make);
            });
        });
        crate::dialogs::dialog_defaults::set_dialog_default(&dialog, &submit);
        self.form.set(Some(&dialog));
        dialog.present(Some(&window));
    }

    /// Called when job `id` has finished: asks about the parts an earlier,
    /// longer split left behind.
    pub(super) fn split_job_finished(self: &Rc<Self>, id: JobId, outcome: &Outcome) {
        let Some((name, folder, report)) = self.split_reports.borrow_mut().remove(&id) else {
            return;
        };
        let stale = report
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .stale
            .clone();
        let Some(window) = self.window.upgrade() else {
            return;
        };
        if !stale.is_empty() && matches!(outcome, Outcome::Ok | Outcome::Partial { .. }) {
            self.offer_stale_removal(&window, &name, &folder, stale);
        }
    }

    /// One question for all the stale parts; keeping them is the default.
    fn offer_stale_removal(
        self: &Rc<Self>,
        window: &LcmdWindow,
        name: &str,
        folder: &Location,
        stale: Vec<Location>,
    ) {
        let count = stale.len() as u64;
        let file = |location: &Location| {
            let text = location.to_string();
            Path::new(&text)
                .file_name()
                .map_or(text.clone(), |name| name.to_string_lossy().into_owned())
        };
        let mut parts = stale.first().map(file).unwrap_or_default();
        if let Some(last) = stale.last().filter(|_| count > 1) {
            parts = format!("{parts} … {}", file(last));
        }
        let heading = ngettext(
            "An old part is left over",
            "{n} old parts are left over",
            count,
        );
        // Translators: {parts} is a file name such as "a.zip.003", or the first and the last one; {name} is the file that was split.
        let body = ngettext(
            "{parts} is left from an earlier, longer split of {name}. Combining would use it too.",
            "{parts} are left from an earlier, longer split of {name}. Combining would use them too.",
            count,
        )
        .fill(&[("parts", &parts), ("name", &name)]);
        let trash = window.config_snapshot().general.use_trash
            && lcmd_core::policy::check(
                lcmd_core::FsOperation::Trash,
                &lcmd_core::OpContext::at(&window.registry().info(folder)),
            )
            .is_ok();
        let alert =
            crate::dialogs::question_dialog::QuestionDialog::new(Some(&heading), Some(&body));
        alert.set_widget_name("split-stale-parts");
        alert.add_response("keep", &gettext("Keep"));
        alert.add_response(
            "remove",
            &if trash {
                gettext("Move to trash")
            } else {
                gettext("Delete permanently")
            },
        );
        alert.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
        alert.set_default_response(Some("keep"));
        alert.set_close_response("keep");
        let this = self.clone();
        let weak = window.downgrade();
        alert.connect_response(None, move |_, response| {
            if response != "remove" {
                return;
            }
            let Some(window) = weak.upgrade() else {
                return;
            };
            let (operation, names) = if trash {
                (
                    Delete::trash(stale.clone()),
                    JobName::new(gettext("Move to trash"), gettext("Moved to trash")),
                )
            } else {
                (
                    Delete::permanent(stale.clone()),
                    JobName::new(gettext("Delete"), gettext("Deleted")),
                )
            };
            this.submit(operation, names, window.active(), Vec::new(), None, true);
        });
        // Translators: shown in the "Quit lcmd?" question after a job has ended with something to read.
        crate::window::quit::job_unseen(gettext(
            "A finished file operation has results to look at.",
        ));
        alert.present(Some(window));
    }

    /// Called when job `id` has finished: reports what the verification of a
    /// join found. True when it did (the generic completion toast is then not
    /// needed).
    pub(super) fn join_job_finished(self: &Rc<Self>, id: JobId, outcome: &Outcome) -> bool {
        let Some(report) = self.join_reports.borrow_mut().remove(&id) else {
            return false;
        };
        let report = report
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let (Some(target), Some(window)) = (report.target.clone(), self.window.upgrade()) else {
            return false;
        };
        if !matches!(outcome, Outcome::Ok | Outcome::Partial { .. }) {
            return false;
        }
        let name = target.to_string();
        let name = Path::new(&name)
            .file_name()
            .map_or(name.clone(), |name| name.to_string_lossy().into_owned());
        if report.has_mismatch() {
            self.offer_deletion(&window, &target, &name, &report);
            // Translators: shown in the "Quit lcmd?" question after a job has ended with something to read.
            crate::window::quit::job_unseen(gettext(
                "A finished file operation has results to look at.",
            ));
            return true;
        }
        let problems = report.problems();
        let (text, high) = if report.is_verified() {
            let checks = report.passed().join(", ");
            // Translators: {name} is a file name, {checks} the comparisons that matched such as "size, CRC-32".
            (
                gettext("Joined {name} · verified ({checks})")
                    .fill(&[("name", &name), ("checks", &checks)]),
                false,
            )
        } else if problems.is_empty() {
            // Translators: {name} is a file name.
            (
                gettext("Joined {name} · not verified: no .crc or .sha256 file")
                    .fill(&[("name", &name)]),
                false,
            )
        } else {
            // Translators: {name} is a file name, {problems} what could not be checked.
            (
                gettext("Joined {name}, but it could not be verified: {problems}")
                    .fill(&[("name", &name), ("problems", &problems.join("; "))]),
                true,
            )
        };
        let mut notice = crate::window::notice::Notice::new(text).anywhere();
        if high {
            notice = notice.high();
        }
        if let Some(directory) = lcmd_core::parent_location(&target) {
            let select = target.clone();
            notice = notice
                .action(gettext("Show"), move |window| {
                    window.show_result(&directory, Some(select.clone()));
                })
                .reveals_panels();
        }
        window.notify(notice);
        true
    }

    /// The joined file differs from the original: say so and offer to delete it.
    fn offer_deletion(
        self: &Rc<Self>,
        window: &LcmdWindow,
        target: &Location,
        name: &str,
        report: &lcmd_core::split::JoinReport,
    ) {
        // Translators: {name} is a file name.
        let heading = gettext("{name} does not match the original").fill(&[("name", &name)]);
        let mut body = report.problems().join("\n");
        body.push_str("\n\n");
        if let Some(existing) = &report.kept {
            let existing = existing.to_string();
            let existing = Path::new(&existing)
                .file_name()
                .map_or(existing.clone(), |name| name.to_string_lossy().into_owned());
            // Translators: {existing} is the file that was to be replaced, {name} the joined file.
            body.push_str(
                &gettext("{existing} was not replaced. The joined file was kept as {name}.")
                    .fill(&[("existing", &existing), ("name", &name)]),
            );
            body.push(' ');
            body.push_str(&gettext("A part may be damaged or belong to another set."));
        } else {
            body.push_str(&gettext(
                "The joined file was kept. A part may be damaged or belong to another set.",
            ));
        }
        let alert =
            crate::dialogs::question_dialog::QuestionDialog::new(Some(&heading), Some(&body));
        alert.set_widget_name("combine-mismatch");
        alert.add_response("keep", &gettext("Keep the file"));
        alert.add_response("delete", &gettext("Delete the file"));
        alert.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
        alert.set_default_response(Some("keep"));
        alert.set_close_response("keep");
        let this = self.clone();
        let target = target.clone();
        let weak = window.downgrade();
        alert.connect_response(None, move |_, response| {
            if response != "delete" {
                return;
            }
            if let Some(window) = weak.upgrade() {
                this.submit(
                    Delete::permanent(vec![target.clone()]),
                    JobName::new(gettext("Delete"), gettext("Deleted the joined file")),
                    window.active(),
                    Vec::new(),
                    None,
                    true,
                );
            }
        });
        alert.present(Some(window));
    }
}

//! "Encode file…" and "Decode file…": the encode dialog and the start of both
//! jobs. The formats and the jobs are in `lcmd_core::coding`; this file only
//! asks the questions.

use super::JobName;
use lcmd_core::Entry;
use lcmd_core::coding::{DecodeFiles, EncodeConfig, EncodeFiles, Format, SplitUnit, decode_order};

use super::destination::Confirmation;
use super::split_dialog::{
    buttons, child_in, default_folder, dim_label, error_label, folder_field, remember_folder,
    typed_folder, when_folder_usable,
};
#[allow(clippy::wildcard_imports)]
use super::*;

/// The label of a part size unit.
fn unit_label(unit: SplitUnit) -> String {
    match unit {
        // Translators: a unit of the part size of an encoded file: lines of text.
        SplitUnit::Lines => gettext("lines"),
        SplitUnit::KiB => "KiB".to_owned(),
        SplitUnit::MiB => "MiB".to_owned(),
    }
}

/// The widgets of the encode dialog whose values make the options.
#[derive(Clone)]
struct EncodeForm {
    format: gtk::DropDown,
    line_length: gtk::SpinButton,
    wrap: gtk::CheckButton,
    split: gtk::CheckButton,
    amount: gtk::SpinButton,
    unit: gtk::DropDown,
}

impl EncodeForm {
    fn format(&self) -> Format {
        Format::ALL
            .get(self.format.selected() as usize)
            .copied()
            .unwrap_or_default()
    }

    fn config(&self) -> EncodeConfig {
        EncodeConfig {
            format: self.format(),
            line_length: u32::try_from(self.line_length.value_as_int()).unwrap_or(76),
            wrap: self.wrap.is_active(),
            split: self.split.is_active(),
            split_amount: u64::try_from(self.amount.value_as_int()).unwrap_or(1),
            split_unit: SplitUnit::ALL
                .get(self.unit.selected() as usize)
                .copied()
                .unwrap_or_default(),
        }
    }
}

/// "name · size" or "3 files · size": what the dialog works on.
fn summary_label(entries: &[Arc<Entry>], total: u64) -> gtk::Label {
    let total = crate::appearance::size_format::format(total);
    let summary = if let [entry] = entries {
        gettext("{name} · {size}")
            .fill(&[("name", &entry.name.to_string_lossy()), ("size", &total)])
    } else {
        // Translators: {size} is a total size such as "1.5 GB".
        ngettext(
            "1 file · {size}",
            "{n} files · {size}",
            entries.len() as u64,
        )
        .fill(&[("size", &total)])
    };
    let summary = gtk::Label::new(Some(&summary));
    summary.set_xalign(0.0);
    summary.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    summary
}

impl Operations {
    /// Asks how to encode the marked files (or the file under the cursor) and
    /// encodes them as a job into a folder, the other panel's by default.
    #[allow(clippy::too_many_lines)]
    pub fn encode_files(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        if window.refuse_denied_action("encode") {
            return;
        }
        let side = window.active();
        let entries: Vec<Arc<Entry>> = window
            .operation_entries(side)
            .into_iter()
            .filter(|entry| !entry.is_dir_like())
            .collect();
        if entries.is_empty() {
            window.notify(
                crate::window::notice::Notice::new(gettext("Select the files to encode"))
                    .high()
                    .timeout(4),
            );
            return;
        }
        let Some(default) = default_folder(&window, side) else {
            window.notify(
                crate::window::notice::Notice::new(gettext(
                    "Neither panel shows a folder the encoded files can be written to",
                ))
                .high()
                .timeout(4),
            );
            return;
        };
        let here = window.location(side);
        let sources: Vec<Location> = entries.iter().map(|entry| entry.location.clone()).collect();
        let names: Vec<String> = entries
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect();
        let keys: Vec<EntryKey> = entries.iter().map(|entry| entry.key()).collect();
        let total: u64 = entries.iter().filter_map(|entry| entry.size).sum();
        let remembered = window.config_snapshot().encode;

        let title = gettext("Encode files");
        let (dialog, content) = dialog(&window, &title);
        content.set_widget_name("encode-dialog");
        content.append(&summary_label(&entries, total));

        let folder = folder_field(
            self,
            &content,
            "encode-folder",
            &gettext("Folder for the encoded files"),
            &default,
        );

        let labels: Vec<&str> = Format::ALL.iter().map(|format| format.label()).collect();
        let format = gtk::DropDown::from_strings(&labels);
        format.set_widget_name("encode-format");
        format.set_tooltip_text(Some(&gettext("Format")));
        crate::a11y::label(&format, &gettext("Format"));
        format.set_selected(
            Format::ALL
                .iter()
                .position(|candidate| *candidate == remembered.format)
                .and_then(|index| u32::try_from(index).ok())
                .unwrap_or(0),
        );
        content.append(&crate::dialogs::dialog_defaults::caption(
            &gettext("Format"),
            &format,
        ));
        content.append(&format);

        let line_length = gtk::SpinButton::with_range(4.0, 998.0, 1.0);
        line_length.set_value(f64::from(remembered.line_length.clamp(4, 998)));
        line_length.set_widget_name("encode-line-length");
        line_length.set_tooltip_text(Some(&gettext("Characters per line")));
        crate::a11y::label(&line_length, &gettext("Characters per line"));
        line_length.set_activates_default(true);
        content.append(&crate::dialogs::dialog_defaults::caption(
            &gettext("Characters per line"),
            &line_length,
        ));
        content.append(&line_length);
        let wrap = gtk::CheckButton::with_label(&gettext("Break lines"));
        wrap.set_widget_name("encode-wrap");
        wrap.set_tooltip_text(Some(&gettext("Off: the Base64 text is one long line")));
        wrap.set_active(remembered.wrap);
        content.append(&wrap);

        let split = gtk::CheckButton::with_label(&gettext("Split into parts"));
        split.set_widget_name("encode-split");
        split.set_tooltip_text(Some(&gettext(
            "Write the encoded text in parts: name.001, name.002, …",
        )));
        split.set_active(remembered.split);
        content.append(&split);
        let split_size = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        split_size.set_widget_name("encode-split-size");
        let amount = gtk::SpinButton::with_range(1.0, 1_000_000_000.0, 1.0);
        amount.set_value(f64::from(
            u32::try_from(remembered.split_amount.clamp(1, 1_000_000_000)).unwrap_or(1),
        ));
        amount.set_hexpand(true);
        amount.set_widget_name("encode-split-amount");
        amount.set_tooltip_text(Some(&gettext("Size of a part")));
        crate::a11y::label(&amount, &gettext("Size of a part"));
        amount.set_activates_default(true);
        let unit_labels: Vec<String> = SplitUnit::ALL
            .iter()
            .map(|unit| unit_label(*unit))
            .collect();
        let unit_refs: Vec<&str> = unit_labels.iter().map(String::as_str).collect();
        let unit = gtk::DropDown::from_strings(&unit_refs);
        unit.set_widget_name("encode-split-unit");
        unit.set_tooltip_text(Some(&gettext("Unit of the part size")));
        crate::a11y::label(&unit, &gettext("Unit of the part size"));
        unit.set_selected(
            SplitUnit::ALL
                .iter()
                .position(|candidate| *candidate == remembered.split_unit)
                .and_then(|index| u32::try_from(index).ok())
                .unwrap_or(1),
        );
        split_size.append(&amount);
        split_size.append(&unit);
        content.append(&split_size);

        let note = dim_label("");
        note.set_widget_name("encode-note");
        content.append(&note);
        let error = error_label("encode-error");
        content.append(&error);

        let form = EncodeForm {
            format: format.clone(),
            line_length: line_length.clone(),
            wrap: wrap.clone(),
            split: split.clone(),
            amount: amount.clone(),
            unit: unit.clone(),
        };
        let update = {
            let form = form.clone();
            let names = names.clone();
            let note = note.clone();
            move || {
                let config = form.config();
                let format = config.format;
                form.wrap.set_visible(format == Format::Base64);
                form.line_length.set_sensitive(
                    format.has_line_length() && (format != Format::Base64 || config.wrap),
                );
                form.amount.set_sensitive(config.split);
                form.unit.set_sensitive(config.split);
                let outputs = EncodeFiles::output_names(&names, &config.options());
                let text = match outputs.as_slice() {
                    [one] if format == Format::Mime && names.len() > 1 => {
                        // Translators: {name} is the name of the message file written.
                        gettext("The files are written as one message: {name}")
                            .fill(&[("name", one)])
                    }
                    [one] if config.split => {
                        // Translators: {name} is the name of the first part such as "a.zip.b64.001".
                        gettext("The first part is {name}").fill(&[("name", one)])
                    }
                    [one] => {
                        // Translators: {name} is the name of the encoded file.
                        gettext("Writes {name}").fill(&[("name", one)])
                    }
                    _ => ngettext(
                        "Writes 1 encoded file",
                        "Writes {n} encoded files, one for each file",
                        outputs.len() as u64,
                    ),
                };
                note.set_label(&text);
            }
        };
        let update = crate::dialogs::dialog_defaults::while_open(&dialog, update);
        update();
        {
            let update = update.clone();
            format.connect_selected_notify(move |_| update());
        }
        {
            let update = update.clone();
            wrap.connect_toggled(move |_| update());
        }
        {
            let update = update.clone();
            split.connect_toggled(move |_| update());
        }
        {
            let update = update.clone();
            unit.connect_selected_notify(move |_| update());
        }
        {
            let error = error.clone();
            folder.connect_changed(move |_| error.set_visible(false));
        }

        let submit = buttons(&content, &dialog, &gettext("Encode"), "encode-submit");
        let this = self.clone();
        let close = dialog.downgrade();
        let weak_window = window.downgrade();
        let confirmation = Confirmation::new(&dialog, &folder, &[&submit]);
        let proceed = Rc::new(move |target: Location, make: bool| {
            let config = form.config();
            if let Some(window) = weak_window.upgrade()
                && config != window.config_snapshot().encode
            {
                // A failure to write the state file must not stop the job.
                let _ = window.save_config_setting("encode", &config);
            }
            remember_folder(&this, &target);
            let options = config.options();
            let first = EncodeFiles::output_names(&names, &options)
                .first()
                .and_then(|name| child_in(&target, name));
            this.show_after(Some(ShowTarget {
                directory: target.clone(),
                select: first.clone(),
            }));
            this.submit(
                EncodeFiles::new(sources.clone(), target, options).making_folder(make),
                JobName::same(gettext("Encode files")),
                side,
                keys.clone(),
                first,
                false,
            );
            if let Some(dialog) = close.upgrade() {
                dialog.close();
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

    /// Asks for a folder, the other panel's by default (this panel's when the
    /// other one cannot be written), and decodes the marked files (or the file
    /// under the cursor) into it as a job. Marked files are read in name order,
    /// so the parts of a set are joined.
    pub fn decode_files(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        if window.refuse_denied_action("decode") {
            return;
        }
        let side = window.active();
        let entries: Vec<Arc<Entry>> = window
            .operation_entries(side)
            .into_iter()
            .filter(|entry| !entry.is_dir_like())
            .collect();
        if entries.is_empty() {
            window.notify(
                crate::window::notice::Notice::new(gettext("Select the encoded files to decode"))
                    .high()
                    .timeout(4),
            );
            return;
        }
        let Some(default) = default_folder(&window, side) else {
            window.notify(
                crate::window::notice::Notice::new(gettext(
                    "Neither panel shows a folder the decoded files can be written to",
                ))
                .high()
                .timeout(4),
            );
            return;
        };
        let here = window.location(side);
        let mut inputs: Vec<Location> =
            entries.iter().map(|entry| entry.location.clone()).collect();
        decode_order(&mut inputs);
        let keys: Vec<EntryKey> = entries.iter().map(|entry| entry.key()).collect();

        let title = gettext("Decode files");
        let (dialog, content) = dialog(&window, &title);
        content.set_widget_name("decode-dialog");
        let total = entries.iter().filter_map(|entry| entry.size).sum();
        content.append(&summary_label(&entries, total));
        let folder = folder_field(
            self,
            &content,
            "decode-folder",
            &gettext("Folder for the decoded files"),
            &default,
        );
        let error = error_label("decode-error");
        content.append(&error);
        {
            let error = error.clone();
            folder.connect_changed(move |_| error.set_visible(false));
        }

        let submit = buttons(&content, &dialog, &gettext("Decode"), "decode-submit");
        let this = self.clone();
        let close = dialog.downgrade();
        let confirmation = Confirmation::new(&dialog, &folder, &[&submit]);
        let proceed = Rc::new(move |target: Location, make: bool| {
            remember_folder(&this, &target);
            this.show_after(Some(ShowTarget {
                directory: target.clone(),
                select: None,
            }));
            this.submit(
                DecodeFiles::new(inputs.clone(), target).making_folder(make),
                JobName::same(gettext("Decode files")),
                side,
                keys.clone(),
                None,
                false,
            );
            if let Some(dialog) = close.upgrade() {
                dialog.close();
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
}

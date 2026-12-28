//! The Pack dialog: archive path, format, and the options that the chosen
//! format really supports (see `lcmd_core::ops::pack_spec`), the archive types
//! of plugins included. Only options the format and the machine can honour are shown. Passwords are read from the
//! fields when Pack is pressed, handed to the job and never stored or logged.

use super::JobName;
use super::destination::Confirmation;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::dialogs::history_entry::{HistoryEntry, remember};
use crate::i18n::{gettext, pgettext};
use lcmd_core::{
    Encryption, PackConfig, PackFormatPrefs, PackOptions, PackType, PackWriter, Password,
    PluginPack, check_password_fields,
};

#[allow(clippy::wildcard_imports)]
use super::*;

const MIB: u64 = 1024 * 1024;

/// The archive name proposed for `entries`, without the format suffix: one item
/// gives its name (a file without its extension), several items the name of the
/// folder they are in (`folder`), as Total Commander and most file managers do.
fn proposed_archive_stem(entries: &[Arc<lcmd_core::Entry>], folder: Option<&Path>) -> String {
    if let [entry] = entries {
        let name = entry.name.to_string_lossy().into_owned();
        if entry.is_dir_like() {
            return name;
        }
        return Path::new(&name)
            .file_stem()
            .map_or(name.clone(), |stem| stem.to_string_lossy().into_owned());
    }
    folder
        .and_then(Path::file_name)
        .map(|name| name.to_string_lossy().into_owned())
        .or_else(|| {
            entries
                .first()
                .map(|entry| entry.name.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "archive".to_owned())
}

/// A list index as a `GtkDropDown` position.
fn position(index: Option<usize>) -> u32 {
    index
        .and_then(|index| u32::try_from(index).ok())
        .unwrap_or(0)
}

struct Rows {
    level: gtk::Box,
    extreme: gtk::Box,
    encryption: gtk::Box,
    password: gtk::Box,
    confirm: gtk::Box,
    name_note: gtk::Box,
    weak: gtk::Label,
    names: gtk::Box,
    solid: gtk::Box,
    threads: gtk::Box,
    volumes: gtk::Box,
}

struct Form {
    types: Vec<PackType>,
    have_7z: bool,
    /// The index in `types` of the type whose options are shown.
    current: Cell<usize>,
    config: RefCell<PackConfig>,
    /// Set while widgets are updated from code, to ignore their signals.
    syncing: Cell<bool>,
    encryptions: RefCell<Vec<Encryption>>,
    presets: RefCell<Vec<u32>>,
    path: gtk::Entry,
    format: gtk::DropDown,
    /// Says what the file will be called when the typed name does not end as
    /// the format does, and offers to keep the typed one.
    name_note: gtk::Label,
    keep_name: gtk::CheckButton,
    dialog: glib::WeakRef<adw::Dialog>,
    preset: gtk::DropDown,
    level: gtk::SpinButton,
    extreme: gtk::CheckButton,
    encryption: gtk::DropDown,
    password: gtk::PasswordEntry,
    confirm: gtk::PasswordEntry,
    encrypt_names: gtk::CheckButton,
    solid: gtk::CheckButton,
    threads: gtk::CheckButton,
    volume_check: gtk::CheckButton,
    volume_size: gtk::SpinButton,
    error: gtk::Label,
    rows: Rows,
}

fn named<W: IsA<gtk::Widget>>(widget: &W, name: &str, tooltip: &str) -> W {
    widget.set_widget_name(name);
    widget.set_tooltip_text(Some(tooltip));
    widget.clone()
}

fn row(group: &gtk::SizeGroup, name: &str, label: &str, widgets: &[&gtk::Widget]) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    row.set_widget_name(name);
    let text = gtk::Label::new(Some(label));
    text.set_xalign(0.0);
    group.add_widget(&text);
    // A row without a caption holds a checkbox, which has its own label.
    if !label.is_empty() {
        text.set_mnemonic_widget(widgets.first().copied());
    }
    row.append(&text);
    for widget in widgets {
        widget.set_hexpand(true);
        row.append(*widget);
    }
    row
}

impl Form {
    /// The type whose options are shown; there is always ZIP.
    fn current(&self) -> &PackType {
        &self.types[self.current.get()]
    }

    fn selected_encryption(&self) -> Encryption {
        self.encryptions
            .borrow()
            .get(self.encryption.selected() as usize)
            .copied()
            .unwrap_or(Encryption::None)
    }

    /// The widgets' state as stored preferences of the current format.
    fn capture(&self) -> PackFormatPrefs {
        let caps = &self.current().caps;
        PackFormatPrefs {
            level: caps
                .level
                .map(|_| self.level.value_as_int().max(0).cast_unsigned()),
            extreme: caps.extreme && self.extreme.is_active(),
            encryption: self.selected_encryption(),
            encrypt_names: self.encrypt_names.is_active(),
            solid: self.solid.is_active(),
            multithread: self.threads.is_active(),
            volume_mib: if self.volume_check.is_active() {
                self.volume_size.value_as_int().max(1).cast_unsigned()
            } else {
                0
            },
        }
    }

    /// Switches the options area to the type at `index`, filling it from
    /// remembered prefs.
    fn show_type(&self, index: usize) {
        self.syncing.set(true);
        self.current.set(index);
        let PackType { id, caps, .. } = self.current();
        let prefs = self.config.borrow().sanitized_prefs(id, caps);
        self.rows.level.set_visible(caps.level.is_some());
        if let Some(spec) = caps.level {
            let mut names: Vec<String> = spec
                .presets
                .iter()
                .map(|preset| preset.name.to_owned())
                .collect();
            // Translators: the compression preset for a level typed by hand.
            names.push(pgettext("compression preset", "Custom"));
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            self.preset.set_model(Some(&gtk::StringList::new(&names)));
            // Nothing to choose from without names for some levels.
            self.preset.set_visible(!spec.presets.is_empty());
            *self.presets.borrow_mut() = spec.presets.iter().map(|preset| preset.level).collect();
            self.level
                .set_range(f64::from(spec.min), f64::from(spec.max));
            let level = prefs.level.unwrap_or(spec.default);
            self.level.set_value(f64::from(level));
            self.select_preset_for(level);
        }
        self.rows.extreme.set_visible(caps.extreme);
        self.extreme.set_active(prefs.extreme);
        let encryptions: Vec<Encryption> = caps.encryption.to_vec();
        let labels: Vec<String> = encryptions
            .iter()
            .map(|method| gettext(method.label()))
            .collect();
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        self.encryption
            .set_model(Some(&gtk::StringList::new(&labels)));
        self.encryption.set_selected(position(
            encryptions
                .iter()
                .position(|method| *method == prefs.encryption),
        ));
        *self.encryptions.borrow_mut() = encryptions;
        self.rows.encryption.set_visible(caps.encryption.len() > 1);
        self.encrypt_names.set_active(prefs.encrypt_names);
        self.solid.set_active(prefs.solid);
        self.threads.set_active(prefs.multithread);
        self.rows.solid.set_visible(caps.solid);
        self.rows.threads.set_visible(caps.multithread);
        self.rows.volumes.set_visible(caps.volumes);
        self.volume_check.set_active(prefs.volume_mib > 0);
        self.volume_size
            .set_value(f64::from(prefs.volume_mib.max(1)));
        self.syncing.set(false);
        self.update_name_note();
        self.update_dependent();
    }

    fn select_preset_for(&self, level: u32) {
        let presets = self.presets.borrow();
        let index = presets
            .iter()
            .position(|preset| *preset == level)
            .unwrap_or(presets.len());
        self.preset.set_selected(position(Some(index)));
    }

    /// Visibility of rows that depend on the encryption choice.
    fn update_dependent(&self) {
        let caps = &self.current().caps;
        let encryption = self.selected_encryption();
        let encrypted = encryption != Encryption::None;
        self.rows.password.set_visible(encrypted);
        self.rows.confirm.set_visible(encrypted);
        self.rows
            .weak
            .set_visible(encryption == Encryption::ZipCrypto);
        self.rows.names.set_visible(caps.encrypt_names && encrypted);
        self.volume_size
            .set_sensitive(self.volume_check.is_active());
        self.update_password_error();
        self.fit_height();
    }

    /// Lets the dialog take the height of what it shows now: it has been made
    /// taller for the fields of another format, and would stay so.
    fn fit_height(&self) {
        if let Some(dialog) = self.dialog.upgrade() {
            dialog.set_content_height(-1);
        }
    }

    /// The path the archive is written to, without the ending of the format
    /// added: the typed name ends with it, or the user keeps the name.
    fn name_as_typed(&self, path: &str) -> bool {
        let kind = self.current();
        kind.suffix.is_empty()
            || Path::new(path)
                .file_name()
                .is_some_and(|name| kind.ending_of(&name.to_string_lossy()).is_some())
    }

    /// Shows the line about the name when the archive would not be called what
    /// is typed, or would lie about its format.
    fn update_name_note(&self) {
        let text = self.path.text();
        let name = Path::new(text.trim())
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        let shown = name.is_some() && !self.name_as_typed(text.trim());
        self.rows.name_note.set_visible(shown);
        let Some(mut name) = name.filter(|_| shown) else {
            self.keep_name.set_active(false);
            return;
        };
        if !self.keep_name.is_active() {
            name.push_str(&self.current().suffix);
        }
        // Translators: in the Pack dialog, when the typed name does not end with the ending of the chosen format; {name} is the file name the archive gets.
        self.name_note.set_label(
            &gettext("The archive will be created as “{name}”").fill(&[("name", &name)]),
        );
    }

    /// The typed name ends like another format: that one is chosen.
    fn follow_name(&self) {
        if let Some((index, _)) = PackType::named_by(&self.types, self.path.text().trim_end())
            && index != self.current.get()
            // Two types may end alike: the chosen one stays.
            && self.current().ending_of(self.path.text().trim_end()).is_none()
        {
            self.remember_shown();
            self.syncing.set(true);
            self.format.set_selected(position(Some(index)));
            self.error.set_visible(false);
            self.show_type(index);
        } else {
            self.update_name_note();
            self.fit_height();
        }
    }

    /// Keeps the options of the shown type while another one is looked at.
    fn remember_shown(&self) {
        let prefs = self.capture();
        self.config
            .borrow_mut()
            .formats
            .insert(self.current().id.clone(), prefs);
    }

    /// Live hint while typing: only a mismatch, never an empty password.
    fn update_password_error(&self) {
        let confirm = self.confirm.text();
        let password = self.password.text();
        let mismatch = self.selected_encryption() != Encryption::None
            && !confirm.is_empty()
            && password != confirm;
        if mismatch {
            self.error
                .set_label(&gettext("The passwords do not match."));
        }
        self.error.set_visible(mismatch);
    }

    fn fail(&self, message: &str) {
        self.error.set_label(message);
        self.error.set_visible(true);
    }

    /// Replaces the ending of the path text when another format is chosen.
    fn retarget_suffix(&self, new: &PackType) {
        let text = self.path.text().to_string();
        // Also the ending of a format other than the one shown before, and
        // none that the new one has too ("x.tgz").
        if new.ending_of(&text).is_none()
            && let Some((_, length)) = PackType::named_by(&self.types, &text)
        {
            let stem = &text[..text.len() - length];
            self.syncing.set(true);
            self.path.set_text(&format!("{stem}{}", new.suffix));
            self.syncing.set(false);
        }
    }

    fn clear_secrets(&self) {
        self.password.set_text("");
        self.confirm.set_text("");
    }
}

impl Operations {
    #[allow(clippy::too_many_lines)]
    pub fn pack(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let side = window.active();
        let entries = window.operation_entries(side);
        if entries.is_empty() || window.refuse_denied_action("pack") {
            return;
        }
        // Structural: the packer works on native paths (also the fallback while
        // the panel's file-system info is unknown).
        if entries
            .iter()
            .any(|entry| !matches!(entry.location, Location::Local(_)))
        {
            return;
        }
        let sources = entries
            .iter()
            .map(|entry| entry.location.clone())
            .collect::<Vec<_>>();
        let base = match window.location(side.other()) {
            Location::Local(path) => path,
            _ => match window.location(side) {
                Location::Local(path) => path,
                _ => return,
            },
        };
        // The archive is written into the other panel's folder (the active one
        // when that is not local): the policy checks it as the target.
        let destination_side = if matches!(window.location(side.other()), Location::Local(_)) {
            side.other()
        } else {
            side
        };
        if let (Some(source), Some(target)) = (
            window.panel_fs_info(side),
            window.panel_fs_info(destination_side),
        ) && let Err(denial) = lcmd_core::policy::check(
            lcmd_core::FsOperation::Pack,
            &lcmd_core::OpContext::new().source(&source).target(&target),
        ) {
            window.show_denial(&denial);
            return;
        }
        let source_folder = match window.location(side) {
            Location::Local(path) => Some(path),
            _ => None,
        };
        let basename = proposed_archive_stem(&entries, source_folder.as_deref());
        let have_7z =
            lcmd_core::PlatformServices::capabilities(&lcmd_core::BasicPlatform).seven_zip;
        let types = PackType::creatable(have_7z, &window.registry().archives());
        let config = window.config_snapshot().pack;
        let last = config.last_type(&types);

        // In a low window the fields scroll and the buttons stay in view.
        let (dialog, content, footer) = crate::dialogs::dialog_defaults::scrolled_form(
            &gettext("Pack selected items"),
            crate::dialogs::dialog_defaults::FORM_WIDTH,
        );
        content.set_widget_name("pack-dialog");
        let group = gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal);

        let path_field = HistoryEntry::new(&self.pack_history.borrow());
        let path = named(
            path_field.entry(),
            "pack-path",
            &gettext("Where to create the archive; the extension follows the format"),
        );
        path.set_text(
            &base
                .join(format!("{basename}{}", types[last].suffix))
                .to_string_lossy(),
        );
        path.set_placeholder_text(Some(&gettext("Archive path")));
        let labels: Vec<&str> = types.iter().map(|kind| kind.label.as_str()).collect();
        let format = named(
            &gtk::DropDown::from_strings(&labels),
            "pack-format",
            &gettext("Archive format"),
        );
        crate::a11y::label(&format, &gettext("Archive format"));
        format.set_selected(position(Some(last)));

        let preset = named(
            &gtk::DropDown::from_strings(&["Custom"]),
            "pack-level-preset",
            &gettext("Compression preset"),
        );
        crate::a11y::label(&preset, &gettext("Compression preset"));
        let level = named(
            &gtk::SpinButton::with_range(0.0, 9.0, 1.0),
            "pack-level",
            &gettext("Numeric compression level; higher compresses more and is slower"),
        );
        crate::a11y::label(&level, &gettext("Compression level"));
        level.set_width_chars(3);
        let extreme = named(
            &gtk::CheckButton::with_label(&gettext("Extreme (slower, a little smaller)")),
            "pack-extreme",
            &gettext("xz extreme preset modifier"),
        );
        let encryption = named(
            &gtk::DropDown::from_strings(&["None"]),
            "pack-encryption",
            &gettext("Encryption method"),
        );
        crate::a11y::label(&encryption, &gettext("Encryption method"));
        let password = named(
            &gtk::PasswordEntry::builder().show_peek_icon(true).build(),
            "pack-password",
            &gettext("Password; use the icon to show or hide it"),
        );
        let confirm = named(
            &gtk::PasswordEntry::builder().show_peek_icon(true).build(),
            "pack-confirm",
            &gettext("Type the password again"),
        );
        let weak = gtk::Label::new(Some(&gettext(
            "ZipCrypto is weak and can be broken; use AES-256 unless an old unzip tool must open it.",
        )));
        weak.set_widget_name("pack-zipcrypto-warning");
        weak.set_xalign(0.0);
        weak.set_wrap(true);
        weak.add_css_class("warning");
        let encrypt_names = named(
            &gtk::CheckButton::with_label(&gettext("Encrypt file names")),
            "pack-encrypt-names",
            &gettext("Hide the file list without the password (7z only)"),
        );
        let solid = named(
            &gtk::CheckButton::with_label(&gettext(
                "Solid archive (smaller, slower to unpack one file)",
            )),
            "pack-solid",
            &gettext("Compress all files as one block"),
        );
        let threads = named(
            &gtk::CheckButton::with_label(&gettext("Use multiple threads")),
            "pack-threads",
            &gettext("Let 7z use several processor cores"),
        );
        let volume_check = named(
            &gtk::CheckButton::with_label(&gettext("Split into volumes")),
            "pack-volumes",
            &gettext("Write numbered parts such as name.7z.001"),
        );
        let volume_size = named(
            &gtk::SpinButton::with_range(1.0, 1_000_000.0, 1.0),
            "pack-volume-size",
            &gettext("Size of each volume in MiB"),
        );
        // Translators: follows a number input: the size of each volume of a split archive, in mebibytes.
        let volume_unit = gtk::Label::new(Some(&gettext("MiB each")));
        let name_note = gtk::Label::new(None);
        name_note.set_widget_name("pack-name-note");
        name_note.set_xalign(0.0);
        name_note.set_wrap(true);
        name_note.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        // A long name wraps instead of widening the dialog.
        name_note.set_max_width_chars(40);
        name_note.add_css_class("warning");
        let keep_name = named(
            &gtk::CheckButton::with_label(&gettext("Keep the name as typed")),
            "pack-keep-name",
            &gettext("Do not add the ending of the format to the name"),
        );
        let name_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
        name_box.append(&name_note);
        name_box.append(&keep_name);
        let error = gtk::Label::new(None);
        error.set_widget_name("pack-error");
        error.set_xalign(0.0);
        error.set_wrap(true);
        error.add_css_class("error");
        error.set_visible(false);

        // Close together: the row must fit a window 360 px wide.
        let level_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        level_box.append(&preset);
        level_box.append(&level);
        let level_row = row(
            &group,
            "pack-row-level",
            &gettext("Compression"),
            &[level_box.upcast_ref()],
        );
        preset.set_hexpand(true);
        if let Some(caption) = level_row.first_child().and_downcast::<gtk::Label>() {
            caption.set_mnemonic_widget(Some(&preset));
        }
        let volume_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        volume_box.append(&volume_check);
        volume_box.append(&volume_size);
        volume_box.append(&volume_unit);
        let rows = Rows {
            name_note: row(&group, "pack-row-name", "", &[name_box.upcast_ref()]),
            level: level_row,
            extreme: row(&group, "pack-row-extreme", "", &[extreme.upcast_ref()]),
            encryption: row(
                &group,
                "pack-row-encryption",
                &gettext("Encryption"),
                &[encryption.upcast_ref()],
            ),
            password: row(
                &group,
                "pack-row-password",
                &gettext("Password"),
                &[password.upcast_ref()],
            ),
            confirm: row(
                &group,
                "pack-row-confirm",
                // Translators: label of the field where the password is typed a second time.
                &gettext("Confirm"),
                &[confirm.upcast_ref()],
            ),
            weak,
            names: row(&group, "pack-row-names", "", &[encrypt_names.upcast_ref()]),
            solid: row(&group, "pack-row-solid", "", &[solid.upcast_ref()]),
            threads: row(&group, "pack-row-threads", "", &[threads.upcast_ref()]),
            volumes: row(
                &group,
                "pack-row-volumes",
                &gettext("Volumes"),
                &[volume_box.upcast_ref()],
            ),
        };

        let form = Rc::new(Form {
            types,
            have_7z,
            current: Cell::new(last),
            config: RefCell::new(config),
            syncing: Cell::new(false),
            encryptions: RefCell::new(vec![Encryption::None]),
            presets: RefCell::new(Vec::new()),
            path: path.clone(),
            format: format.clone(),
            name_note: name_note.clone(),
            keep_name: keep_name.clone(),
            dialog: dialog.downgrade(),
            preset: preset.clone(),
            level: level.clone(),
            extreme: extreme.clone(),
            encryption: encryption.clone(),
            password: password.clone(),
            confirm: confirm.clone(),
            encrypt_names: encrypt_names.clone(),
            solid: solid.clone(),
            threads: threads.clone(),
            volume_check: volume_check.clone(),
            volume_size: volume_size.clone(),
            error: error.clone(),
            rows,
        });

        for (label, widget) in [
            // Translators: label of the archive file path field in the Pack dialog.
            (
                pgettext("pack dialog", "Archive"),
                path_field.widget().upcast_ref::<gtk::Widget>(),
            ),
            // Translators: label of the archive format choice in the Pack dialog.
            (pgettext("pack dialog", "Format"), format.upcast_ref()),
        ] {
            content.append(&row(&group, "", &label, &[widget]));
        }
        if let Some(caption) = content
            .first_child()
            .and_then(|heading| heading.next_sibling())
            .and_then(|row| row.first_child())
            .and_downcast::<gtk::Label>()
        {
            caption.set_mnemonic_widget(Some(&path));
        }
        content.append(&form.rows.name_note);
        content.append(&form.rows.level);
        content.append(&form.rows.extreme);
        content.append(&form.rows.encryption);
        content.append(&form.rows.password);
        content.append(&form.rows.confirm);
        content.append(&form.rows.weak);
        content.append(&form.rows.names);
        content.append(&form.rows.solid);
        content.append(&form.rows.threads);
        content.append(&form.rows.volumes);
        content.append(&error);
        let buttons = crate::dialogs::dialog_defaults::button_row();
        buttons.set_halign(gtk::Align::End);
        let cancel = named(
            &gtk::Button::with_label(&gettext("Cancel")),
            "pack-cancel",
            &gettext("Close without packing"),
        );
        let submit = named(
            // Translators: button that creates the archive.
            &gtk::Button::with_label(&gettext("Pack")),
            "pack-submit",
            &gettext("Create the archive"),
        );
        submit.add_css_class("suggested-action");
        buttons.append(&cancel);
        buttons.append(&submit);
        footer.append(&buttons);

        form.show_type(last);

        // Signals. The Pack button holds the form; the widgets in the form must
        // not, or none of them would ever be freed.
        {
            let form = Rc::downgrade(&form);
            path.connect_changed(move |_| {
                if let Some(form) = form.upgrade()
                    && !form.syncing.get()
                {
                    form.follow_name();
                }
            });
        }
        {
            let form = Rc::downgrade(&form);
            keep_name.connect_toggled(move |_| {
                if let Some(form) = form.upgrade() {
                    form.update_name_note();
                }
            });
        }
        {
            let form = Rc::downgrade(&form);
            format.connect_selected_notify(move |format| {
                let Some(form) = form.upgrade() else {
                    return;
                };
                let index = format.selected() as usize;
                if form.syncing.get() || index == form.current.get() {
                    return;
                }
                let Some(new) = form.types.get(index) else {
                    return;
                };
                form.remember_shown();
                form.retarget_suffix(new);
                form.error.set_visible(false);
                form.show_type(index);
            });
        }
        {
            let form = Rc::downgrade(&form);
            preset.connect_selected_notify(move |dropdown| {
                let Some(form) = form.upgrade() else {
                    return;
                };
                if form.syncing.get() {
                    return;
                }
                let level = form
                    .presets
                    .borrow()
                    .get(dropdown.selected() as usize)
                    .copied();
                if let Some(level) = level {
                    form.syncing.set(true);
                    form.level.set_value(f64::from(level));
                    form.syncing.set(false);
                }
            });
        }
        {
            let form = Rc::downgrade(&form);
            level.connect_value_changed(move |spin| {
                let Some(form) = form.upgrade() else {
                    return;
                };
                if form.syncing.get() {
                    return;
                }
                form.syncing.set(true);
                form.select_preset_for(spin.value_as_int().max(0).cast_unsigned());
                form.syncing.set(false);
            });
        }
        {
            let form = Rc::downgrade(&form);
            encryption.connect_selected_notify(move |_| {
                let Some(form) = form.upgrade() else {
                    return;
                };
                if !form.syncing.get() {
                    form.update_dependent();
                }
            });
        }
        {
            let form = Rc::downgrade(&form);
            volume_check.connect_toggled(move |_| {
                let Some(form) = form.upgrade() else {
                    return;
                };
                if !form.syncing.get() {
                    form.update_dependent();
                }
            });
        }
        for entry in [&password, &confirm] {
            let form = Rc::downgrade(&form);
            entry.connect_changed(move |_| {
                if let Some(form) = form.upgrade() {
                    form.update_password_error();
                }
            });
        }
        {
            let close = dialog.downgrade();
            cancel.connect_clicked(move |_| {
                if let Some(dialog) = close.upgrade() {
                    dialog.close();
                }
            });
        }
        // Passwords never outlive the dialog, however it is closed.
        {
            let form = form.clone();
            dialog.connect_closed(move |_| form.clear_secrets());
        }

        let this = self.clone();
        let close = dialog.downgrade();
        let selected_keys: Vec<EntryKey> = entries.iter().map(|entry| entry.key()).collect();
        let submit_form = form.clone();
        let confirmation = Confirmation::new(&dialog, &form.path, &[&submit]);
        submit.connect_clicked(move |_| {
            let form = &submit_form;
            let path_text = form.path.text();
            if path_text.trim().is_empty() {
                form.fail(&gettext("Choose an archive path."));
                return;
            }
            let kind = form.current();
            let mut archive = resolve_path(&base, &path_text);
            if !form.name_as_typed(&archive.to_string_lossy()) && !form.keep_name.is_active() {
                archive = PathBuf::from(format!("{}{}", archive.to_string_lossy(), kind.suffix));
            }
            let prefs = form.capture();
            let password_text = form.password.text();
            if let Err(issue) =
                check_password_fields(prefs.encryption, &password_text, &form.confirm.text())
            {
                form.fail(&issue.to_string());
                return;
            }
            let password =
                (prefs.encryption != Encryption::None).then(|| Password::new(&password_text));
            let mut first_output = archive.clone();
            let pack = match &kind.writer {
                PackWriter::Plugin(kind) => {
                    let plugin = PluginPack {
                        kind: kind.clone(),
                        level: prefs.level,
                        password,
                    };
                    lcmd_core::Pack::with_plugin(sources.clone(), &archive, plugin)
                }
                PackWriter::BuiltIn(format) => {
                    let options = PackOptions {
                        format: *format,
                        compression_level: prefs.level.unwrap_or(0),
                        extreme: prefs.extreme,
                        encryption: prefs.encryption,
                        password,
                        encrypt_names: prefs.encrypt_names
                            && prefs.encryption != Encryption::None
                            && kind.caps.encrypt_names,
                        solid: prefs.solid,
                        multithread: prefs.multithread,
                        volume_size: (prefs.volume_mib > 0 && kind.caps.volumes)
                            .then(|| u64::from(prefs.volume_mib) * MIB),
                    };
                    if let Err(error) = options.validate(form.have_7z) {
                        form.fail(&error.to_string());
                        return;
                    }
                    if options.volume_size.is_some() {
                        first_output = PathBuf::from(format!("{}.001", archive.to_string_lossy()));
                    }
                    lcmd_core::Pack::new(sources.clone(), &archive, options)
                }
            };
            // The disk is asked off this thread: the archive may be on a
            // computer that does not answer.
            let outputs = [archive.clone(), first_output.clone()];
            let this = this.clone();
            let form = Rc::clone(&submit_form);
            let close = close.clone();
            let selected_keys = selected_keys.clone();
            let kind = kind.id.clone();
            confirmation.run(
                move || outputs.iter().any(|path| path.exists()),
                move |exists| {
                    if exists {
                        form.fail(&gettext("The archive already exists. Choose another name."));
                        return;
                    }
                    remember(&this.pack_history, &archive.to_string_lossy());
                    form.config.borrow_mut().remember(&kind, prefs);
                    if let Some(window) = this.window.upgrade()
                        && let Err(error) =
                            window.save_config_setting("pack", &*form.config.borrow())
                    {
                        window.show_setting_error(&error);
                    }
                    this.show_after(ShowTarget::item(&first_output));
                    this.submit(
                        pack,
                        JobName::new(gettext("Pack"), gettext("Packed archive")),
                        side,
                        selected_keys.clone(),
                        Some(Location::local(&first_output)),
                        false,
                    );
                    form.clear_secrets();
                    if let Some(dialog) = close.upgrade() {
                        dialog.close();
                    }
                },
            );
        });
        crate::dialogs::dialog_defaults::set_dialog_default(&dialog, &submit);
        self.form.set(Some(&dialog));
        dialog.present(Some(&window));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcmd_core::{Attrs, Entry, EntryKind, Properties};

    fn entry(name: &str, kind: EntryKind) -> Arc<Entry> {
        Arc::new(Entry {
            name: name.into(),
            location: Location::local(format!("/Photos/{name}")),
            kind,
            size: None,
            modified: None,
            created: None,
            attrs: Attrs::default(),
            content_type: None,
            extra: Properties::default(),
        })
    }

    #[test]
    fn the_proposed_archive_name_is_the_item_or_the_folder() {
        let folder = Path::new("/home/me/Photos");
        let file = |name| entry(name, EntryKind::File);
        let one = proposed_archive_stem(&[file("a.txt")], Some(folder));
        assert_eq!(one, "a", "a file without its extension");
        let dir = proposed_archive_stem(&[entry("v1.2", EntryKind::Dir)], Some(folder));
        assert_eq!(dir, "v1.2", "a folder keeps its whole name");
        let dotfile = proposed_archive_stem(&[file(".bashrc")], Some(folder));
        assert_eq!(dotfile, ".bashrc");
        let two = proposed_archive_stem(&[file("a.txt"), file("b.txt")], Some(folder));
        assert_eq!(two, "Photos", "several items: the current folder");
        let root = proposed_archive_stem(&[file("a"), file("b")], Some(Path::new("/")));
        assert_eq!(root, "a", "no folder name: the first item");
    }
}

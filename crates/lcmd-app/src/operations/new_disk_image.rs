//! "New disk image…": the dialog, and creating the empty floppy image in the
//! active panel's folder.
//!
//! The formatting is [`lcmd_core::vfs::archive::fat::format_floppy`], the write
//! [`lcmd_core::ops::new_image::create_with_content`].

use std::cell::Cell;
use std::time::SystemTime;

use lcmd_core::ops::new_image::{create_with_content, floppy_file_name, volume_serial};
use lcmd_core::vfs::archive::fat::{FloppySize, format_floppy, volume_label};
use lcmd_core::{CancelToken, VfsError};

use super::quick_dialogs::{buttons, child_location, field};
use crate::dialogs::name_field::{self, NameContext};

#[allow(clippy::wildcard_imports)]
use super::*;

/// The size the dialog starts with: the common 3½ inch diskette.
const DEFAULT_SIZE: FloppySize = FloppySize::Kb1440;

fn size_name(size: FloppySize) -> String {
    match size {
        // Translators: the capacity of a floppy disk.
        FloppySize::Kb360 => gettext("360 KB"),
        // Translators: the capacity of a floppy disk.
        FloppySize::Kb720 => gettext("720 KB"),
        // Translators: the capacity of a floppy disk.
        FloppySize::Kb1200 => gettext("1.2 MB"),
        // Translators: the capacity of a floppy disk.
        FloppySize::Kb1440 => gettext("1.44 MB"),
        // Translators: the capacity of a floppy disk.
        FloppySize::Kb2880 => gettext("2.88 MB"),
    }
}

/// What the user chose.
struct Request {
    side: Side,
    directory: Location,
    location: Location,
    name: String,
    size: FloppySize,
    label: String,
}

/// The widgets of the open dialog that the write reports to.
struct Form {
    dialog: glib::WeakRef<adw::Dialog>,
    name: gtk::Entry,
    name_error: gtk::Label,
    size: gtk::DropDown,
    label: gtk::Entry,
    label_error: gtk::Label,
    create: gtk::Button,
    failure: gtk::Label,
    /// Whether the name and the label can be taken, and a write is running.
    name_valid: Cell<bool>,
    label_valid: Cell<bool>,
    busy: Cell<bool>,
}

impl Form {
    fn update(&self) {
        self.create
            .set_sensitive(self.name_valid.get() && self.label_valid.get() && !self.busy.get());
    }

    fn set_busy(&self, busy: bool) {
        self.busy.set(busy);
        self.name.set_sensitive(!busy);
        self.size.set_sensitive(!busy);
        self.label.set_sensitive(!busy);
        self.update();
    }
}

/// The name the dialog proposes: "floppy.img", or "floppy (2).img" and so on
/// while the folder lists one of that name.
fn free_name(folder: &NameContext) -> String {
    // Translators: the suggested file name of a new floppy disk image; keep ".img".
    let wanted = gettext("floppy.img");
    let (stem, extension) = wanted.split_at(wanted.rfind('.').unwrap_or(wanted.len()));
    std::iter::once(wanted.clone())
        .chain((2..10_000).map(|number| format!("{stem} ({number}){extension}")))
        .find(|name| !folder.taken(&floppy_file_name(name), None))
        .unwrap_or_else(|| wanted.clone())
}

/// The dialog and its widgets, laid out and not yet connected.
fn build_form(window: &LcmdWindow, proposed: &str) -> (adw::Dialog, Rc<Form>) {
    let (dialog, content) = dialog(window, &gettext("New disk image"));
    content.set_widget_name("new-image-dialog");

    let name = gtk::Entry::new();
    name.set_widget_name("new-image-name");
    name.set_text(proposed);
    name.set_tooltip_text(Some(&gettext("Name of the disk image to create")));
    field(&content, &gettext("File name"), &name);
    let name_error = name_field::error_label("new-image-name-error");
    content.append(&name_error);

    let names: Vec<String> = FloppySize::ALL.into_iter().map(size_name).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let sizes = gtk::DropDown::from_strings(&names);
    sizes.set_widget_name("new-image-size");
    let default = FloppySize::ALL.iter().position(|&s| s == DEFAULT_SIZE);
    sizes.set_selected(default.and_then(|i| u32::try_from(i).ok()).unwrap_or(0));
    field(&content, &gettext("Floppy disk size"), &sizes);

    let label = gtk::Entry::new();
    label.set_widget_name("new-image-label");
    label.set_tooltip_text(Some(&gettext(
        "Name of the volume, up to 11 characters, stored in upper case",
    )));
    field(&content, &gettext("Volume label (optional)"), &label);
    let label_error = name_field::error_label("new-image-label-error");
    content.append(&label_error);

    let failure = name_field::error_label("new-image-error");
    content.append(&failure);
    let create = buttons(&content, &dialog, &gettext("Create"));
    create.set_widget_name("new-image-create");

    let form = Rc::new(Form {
        dialog: dialog.downgrade(),
        name,
        name_error,
        size: sizes,
        label,
        label_error,
        create,
        failure,
        name_valid: Cell::new(false),
        label_valid: Cell::new(true),
        busy: Cell::new(false),
    });
    // The handlers of the fields hold the form weakly.
    crate::dialogs::dialog_defaults::keep_in(&dialog, form.clone());
    (dialog, form)
}

impl Operations {
    /// Asks for a name, a size and a label, and creates the empty floppy image
    /// in the active panel's folder, with the cursor on it.
    #[allow(clippy::too_many_lines)]
    pub fn new_disk_image(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let side = window.active();
        let directory = window.location(side);
        if self.refuse(&window, "new-disk-image", std::slice::from_ref(&directory)) {
            return;
        }
        if !matches!(directory, Location::Local(_) | Location::Remote { .. })
            && !self.changed_inside(side)
        {
            return;
        }
        let folder = NameContext::of(&window, side, Some(&directory));
        let (dialog, form) = build_form(&window, &free_name(&folder));
        let (name, label) = (form.name.clone(), form.label.clone());
        let (name_error, label_error) = (form.name_error.clone(), form.label_error.clone());
        let create = form.create.clone();
        {
            let watched = Rc::downgrade(&form);
            name_field::watch(
                &name,
                &name_error,
                move |text| {
                    let typed = text.trim();
                    // What is typed first, then the name the file gets.
                    lcmd_core::name_problem(typed, folder.info(), false)
                        .or_else(|| folder.problem(&floppy_file_name(typed), None))
                },
                move |valid| {
                    if let Some(form) = watched.upgrade() {
                        form.name_valid.set(valid);
                        form.failure.set_visible(false);
                        form.update();
                    }
                },
            );
            let watched = Rc::downgrade(&form);
            name_field::watch(
                &label,
                &label_error,
                |text| volume_label(text).err().map(|error| error.to_string()),
                move |valid| {
                    if let Some(form) = watched.upgrade() {
                        form.label_valid.set(valid);
                        form.failure.set_visible(false);
                        form.update();
                    }
                },
            );
        }

        let cancel = CancelToken::default();
        {
            // Closing the dialog stops a write that is still running.
            let cancel = cancel.clone();
            dialog.connect_closed(move |_| cancel.cancel());
        }
        let weak = window.downgrade();
        let chosen = Rc::downgrade(&form);
        create.connect_clicked(move |_| {
            let Some(chosen) = chosen.upgrade() else {
                return;
            };
            let text = chosen.name.text();
            let text = text.trim();
            if !chosen.create.is_sensitive() || text.is_empty() {
                return;
            }
            let Some(window) = weak.upgrade() else {
                return;
            };
            let file = floppy_file_name(text);
            let Some(location) = child_location(&directory, &file) else {
                return;
            };
            let capacity = usize::try_from(chosen.size.selected())
                .ok()
                .and_then(|index| FloppySize::ALL.get(index).copied())
                .unwrap_or(DEFAULT_SIZE);
            let request = Request {
                side,
                directory: directory.clone(),
                location,
                name: file,
                size: capacity,
                label: chosen.label.text().to_string(),
            };
            Self::create_disk_image(&window, request, chosen, cancel.clone());
        });
        crate::dialogs::dialog_defaults::set_dialog_default(&dialog, &create);
        // Typing replaces the name and keeps the extension, as for a new file.
        let stem = i32::try_from(lcmd_core::ops::new_file::stem_chars(&name.text())).unwrap_or(0);
        let applied = Cell::new(false);
        let focus = gtk::EventControllerFocus::new();
        let entry = name.downgrade();
        focus.connect_enter(move |_| {
            if !applied.replace(true) {
                let entry = entry.clone();
                glib::timeout_add_local_once(Duration::from_millis(50), move || {
                    if let Some(entry) = entry.upgrade() {
                        entry.select_region(0, stem);
                    }
                });
            }
        });
        name.add_controller(focus);
        self.form.set(Some(&dialog));
        dialog.present(Some(&window));
    }

    /// Formats and writes the image on a worker thread, then puts the cursor on
    /// it. An existing name is never written over.
    fn create_disk_image(
        window: &LcmdWindow,
        request: Request,
        form: Rc<Form>,
        cancel: CancelToken,
    ) {
        form.set_busy(true);
        form.failure.set_visible(false);
        let registry = window.registry();
        let weak = window.downgrade();
        glib::spawn_future_local(async move {
            let Request {
                side,
                directory,
                location,
                name,
                size,
                label,
            } = request;
            let target = location.clone();
            let written = gio::spawn_blocking(move || {
                let bytes = format_floppy(size, &label, volume_serial(SystemTime::now())).map_err(
                    |error| VfsError::Io {
                        location: target.to_string(),
                        source: std::io::Error::other(error),
                    },
                )?;
                create_with_content(&registry, &directory, &target, &bytes, &cancel)?;
                Ok::<_, VfsError>(lcmd_core::undo::created_step(
                    &registry,
                    &CancelToken::default(),
                    &target,
                ))
            })
            .await;
            let Some(window) = weak.upgrade() else {
                return;
            };
            let failed = |message: String| {
                form.set_busy(false);
                // Translators: {error} is the error message.
                let message = gettext("Could not create the disk image: {error}")
                    .fill(&[("error", &message)]);
                form.failure.set_label(&message);
                form.failure.set_visible(true);
            };
            match written {
                Ok(Ok(step)) => {
                    if let Some(dialog) = form.dialog.upgrade() {
                        dialog.close();
                    }
                    window
                        .operations()
                        .record_step(lcmd_core::undo::Action::NewFile, step);
                    window.dispatch(Msg::Refresh);
                    window
                        .operations()
                        .refresh_unwatched_panels(Some(window.active()));
                    window.select_location_when_loaded(side, location);
                }
                // The dialog was closed: nothing was created.
                Ok(Err(VfsError::Cancelled)) => {}
                Ok(Err(error)) if error.is_already_exists() => {
                    form.set_busy(false);
                    form.name_valid.set(false);
                    form.update();
                    name_field::show(
                        &form.name,
                        &form.name_error,
                        lcmd_core::name_problem(&name, None, true).as_deref(),
                    );
                    form.name.grab_focus();
                }
                Ok(Err(error)) => failed(error.to_string()),
                Err(_) => failed(gettext("File creation stopped unexpectedly")),
            }
        });
    }
}

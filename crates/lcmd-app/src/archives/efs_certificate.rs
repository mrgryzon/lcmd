//! The certificate prompt of files encrypted with EFS (Windows' Encrypting
//! File System, on NTFS volumes of disk images).
//!
//! Such a file opens with the certificate of a user it is encrypted for (or
//! of a recovery agent), with its private key: a PKCS #12 file (`.pfx`,
//! `.p12`, as Windows exports it) and its password. The dialog asks for both
//! (a path typed or picked with "Choose…", and the password), loads the
//! certificate on a worker thread into the archive VFS
//! ([`lcmd_core::vfs::ArchiveVfs::load_certificate`]) before it closes, and
//! says so when the password is wrong or the file is no certificate. The
//! viewer asks with it ([`ask`]); jobs ask through
//! [`lcmd_core::JobQuestion::Certificate`] with a "Skip encrypted files"
//! choice ([`ask_or_skip`]).
//!
//! The password goes from the entry into a [`Password`] (wiped when
//! dropped) and the entry is cleared; the certificate's key is kept in
//! memory only, until lcmd closes or the user runs "Forget archive
//! passwords".

use std::cell::{Cell, RefCell};
use std::io::Read;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gtk::prelude::*;
use lcmd_core::vfs::ArchiveVfs;
use lcmd_core::vfs::archive::vdisk::crypt::efs::{CertificateError, MAX_PKCS12_BYTES};
use lcmd_core::{CancelToken, Location, Password};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::dialogs::chooser::TooltipAway;
use crate::i18n::{Fill, gettext, pgettext};

/// How the dialog was answered.
pub(crate) enum Reply {
    /// A certificate was loaded: the file may be read again.
    Loaded,
    /// "Skip encrypted files" (only in a dialog that offers it).
    Skip,
    /// Cancel, Escape or closing the dialog.
    Cancel,
}

type Done = Box<dyn FnOnce(Reply)>;

/// The name shown for `location`: its file name, or the whole location.
fn name_of(location: &Location) -> String {
    lcmd_core::location_name(location).map_or_else(
        || location.to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// Why `path` could not be loaded, or the number of certificates it held.
fn load(
    archives: &ArchiveVfs,
    path: &std::path::Path,
    password: &Password,
    cancel: &CancelToken,
) -> Result<usize, String> {
    let file = std::fs::File::open(path).map_err(|error| error.to_string())?;
    let mut bytes = Vec::new();
    file.take(MAX_PKCS12_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    // The file itself is encrypted with the password: nothing to wipe.
    let password = std::str::from_utf8(password.as_bytes())
        .map_err(|_| CertificateError::WrongPassword.to_string())?;
    archives
        .load_certificate(&bytes, password, cancel)
        .map_err(|error| match error {
            CertificateError::Cancelled => String::new(),
            other => other.to_string(),
        })
}

/// Asks for a certificate for the file `file` (encrypted for `users`) in a
/// dialog on `parent`, and loads it into `archives`. `again`: the last one
/// did not fit the file. `done` runs exactly once.
pub(crate) fn ask(
    parent: &impl IsA<gtk::Widget>,
    archives: Arc<ArchiveVfs>,
    file: &Location,
    users: &[String],
    again: bool,
    done: impl FnOnce(Reply) + 'static,
) -> adw::Dialog {
    build(parent, archives, file, users, again, false, done)
}

/// [`ask`] for a job, which may leave such files out: the dialog also has
/// "Skip encrypted files".
pub(crate) fn ask_or_skip(
    parent: &impl IsA<gtk::Widget>,
    archives: Arc<ArchiveVfs>,
    file: &Location,
    users: &[String],
    again: bool,
    done: impl FnOnce(Reply) + 'static,
) -> adw::Dialog {
    build(parent, archives, file, users, again, true, done)
}

#[allow(clippy::too_many_lines)]
fn build(
    parent: &impl IsA<gtk::Widget>,
    archives: Arc<ArchiveVfs>,
    file: &Location,
    users: &[String],
    again: bool,
    skippable: bool,
    done: impl FnOnce(Reply) + 'static,
) -> adw::Dialog {
    let (dialog, content) = crate::dialogs::dialog_defaults::form(
        &gettext("Certificate required"),
        None,
        crate::dialogs::dialog_defaults::FORM_WIDTH,
    );
    dialog.set_widget_name("efs-certificate-dialog");
    let image = match file {
        Location::Archive { container, .. } => name_of(container),
        _ => String::new(),
    };
    let text = if users.is_empty() {
        // Translators: body of the certificate dialog of a file encrypted
        // with Windows' EFS inside a disk image; {name} is the file's name,
        // {image} the disk image's file name.
        gettext(
            "“{name}” in “{image}” is encrypted with EFS. Choose the certificate it is encrypted for, with its private key (a .pfx or .p12 file), and enter the password of that file.",
        )
        .fill(&[("name", &name_of(file)), ("image", &image)])
    } else {
        // Translators: body of the certificate dialog of a file encrypted
        // with Windows' EFS inside a disk image; {name} is the file's name,
        // {image} the disk image's file name, {users} the Windows users the
        // file is encrypted for (separated by commas).
        gettext(
            "“{name}” in “{image}” is encrypted with EFS for {users}. Choose a certificate of theirs with its private key (a .pfx or .p12 file), and enter the password of that file.",
        )
        .fill(&[
            ("name", &name_of(file)),
            ("image", &image),
            ("users", &users.join(", ")),
        ])
    };
    let body = gtk::Label::new(Some(&text));
    body.set_widget_name("efs-certificate-body");
    body.set_wrap(true);
    body.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    body.set_xalign(0.0);
    content.append(&body);

    let file_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let path = gtk::Entry::new();
    path.set_widget_name("efs-certificate-file");
    path.set_hexpand(true);
    path.set_placeholder_text(Some(&gettext("Certificate file (.pfx, .p12)")));
    content.append(&crate::dialogs::dialog_defaults::caption(
        &gettext("Certificate file"),
        &path,
    ));
    crate::a11y::label(&path, &gettext("Certificate file"));
    let choose = gtk::Button::with_label(&gettext("Choose…"));
    choose.set_widget_name("efs-certificate-choose");
    choose.set_tooltip_text(Some(&gettext("Choose a certificate file")));
    file_row.append(&path);
    file_row.append(&choose);
    content.append(&file_row);

    let password = gtk::PasswordEntry::new();
    password.set_widget_name("efs-certificate-password");
    password.set_show_peek_icon(true);
    content.append(&crate::dialogs::dialog_defaults::caption(
        &gettext("Password of the certificate file"),
        &password,
    ));
    password.update_property(&[gtk::accessible::Property::Label(&gettext(
        "Password of the certificate file",
    ))]);
    content.append(&password);

    let error = gtk::Label::new(None);
    error.set_widget_name("efs-certificate-error");
    error.add_css_class("error");
    error.set_xalign(0.0);
    error.set_wrap(true);
    if again {
        error.set_label(&gettext(
            "The certificate given does not open this file. Choose another one.",
        ));
    }
    error.set_visible(again);
    content.append(&error);

    let loading = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    loading.set_widget_name("efs-certificate-loading");
    loading.append(
        &libadwaita::Spinner::builder()
            .width_request(16)
            .height_request(16)
            .build(),
    );
    loading.append(&gtk::Label::new(Some(&gettext("Opening the certificate…"))));
    loading.set_visible(false);
    content.append(&loading);

    let buttons = crate::dialogs::dialog_defaults::button_row();
    buttons.set_halign(gtk::Align::End);
    let cancel_button = gtk::Button::with_label(&gettext("Cancel"));
    cancel_button.set_widget_name("efs-certificate-cancel");
    // Translators: button of the certificate dialog of files encrypted with
    // EFS: opens the chosen certificate file and reads the file with it.
    let open = gtk::Button::with_label(&pgettext("certificate", "Open"));
    open.set_widget_name("efs-certificate-open");
    open.add_css_class("suggested-action");
    open.set_sensitive(false);
    buttons.append(&cancel_button);
    buttons.append(&open);
    content.append(&buttons);

    let done: Rc<RefCell<Option<Done>>> = Rc::new(RefCell::new(Some(Box::new(done))));
    let finish = {
        let done = done.clone();
        move |reply: Reply| {
            if let Some(done) = done.borrow_mut().take() {
                done(reply);
            }
        }
    };
    if skippable {
        // Translators: button of the certificate dialog during Unpack, Test
        // or Copy: leaves out every file encrypted with EFS.
        let skip = gtk::Button::with_label(&gettext("Skip encrypted files"));
        skip.set_widget_name("efs-certificate-skip");
        skip.set_tooltip_text(Some(&gettext(
            "Leave out the files encrypted with EFS and continue with the rest",
        )));
        let finish = finish.clone();
        let weak = dialog.downgrade();
        skip.connect_clicked(move |_| {
            finish(Reply::Skip);
            if let Some(dialog) = weak.upgrade() {
                dialog.force_close();
            }
        });
        buttons.prepend(&skip);
    }
    let running: Rc<RefCell<Option<CancelToken>>> = Rc::default();
    let busy = Rc::new(Cell::new(false));
    let update = {
        let open = open.clone();
        let path = path.clone();
        let busy = busy.clone();
        move || open.set_sensitive(!busy.get() && !path.text().trim().is_empty())
    };
    let update = crate::dialogs::dialog_defaults::while_open(&dialog, update);
    {
        let update = update.clone();
        path.connect_changed(move |_| update());
    }
    {
        let weak = dialog.downgrade();
        let path = path.clone();
        let password = password.clone();
        choose.connect_clicked(move |button| {
            let Some(dialog) = weak.upgrade() else {
                return;
            };
            let filter = gtk::FileFilter::new();
            filter.set_name(Some(&gettext("Certificates with private keys")));
            for pattern in ["*.pfx", "*.p12", "*.PFX", "*.P12"] {
                filter.add_pattern(pattern);
            }
            let filters = gio::ListStore::new::<gtk::FileFilter>();
            filters.append(&filter);
            let chooser = gtk::FileDialog::builder()
                .title(gettext("Choose a certificate file"))
                .modal(true)
                .filters(&filters)
                .default_filter(&filter)
                .build();
            let parent = dialog.root().and_downcast::<gtk::Window>();
            let path = path.clone();
            let password = password.clone();
            let quiet = TooltipAway::of(button);
            chooser.open(parent.as_ref(), None::<&gio::Cancellable>, move |result| {
                drop(quiet);
                if let Ok(file) = result
                    && let Some(chosen) = file.path()
                {
                    path.set_text(&chosen.display().to_string());
                    password.grab_focus();
                }
            });
        });
    }
    {
        let finish = finish.clone();
        let running = running.clone();
        dialog.connect_closed(move |_| {
            if let Some(token) = running.borrow_mut().take() {
                token.cancel();
            }
            finish(Reply::Cancel);
        });
    }
    {
        let weak = dialog.downgrade();
        cancel_button.connect_clicked(move |_| {
            if let Some(dialog) = weak.upgrade() {
                dialog.force_close();
            }
        });
    }
    let set_busy = {
        let widgets: [gtk::Widget; 3] = [
            path.clone().upcast(),
            password.clone().upcast(),
            choose.clone().upcast(),
        ];
        let loading = loading.clone();
        let busy = busy.clone();
        let update = update.clone();
        move |on: bool| {
            busy.set(on);
            for widget in &widgets {
                widget.set_sensitive(!on);
            }
            loading.set_visible(on);
            update();
        }
    };
    {
        let weak = dialog.downgrade();
        let path = path.clone();
        let password = password.clone();
        let error = error.clone();
        open.connect_clicked(move |_| {
            let chosen = path.text().trim().to_owned();
            if busy.get() || chosen.is_empty() {
                return;
            }
            let secret = Password::new(password.text().as_str());
            password.set_text("");
            error.set_visible(false);
            set_busy(true);
            let token = CancelToken::default();
            *running.borrow_mut() = Some(token.clone());
            let archives = archives.clone();
            let weak = weak.clone();
            let finish = finish.clone();
            let set_busy = set_busy.clone();
            let error = error.clone();
            let password = password.clone();
            let running = running.clone();
            glib::spawn_future_local(async move {
                let chosen = PathBuf::from(chosen);
                let verdict =
                    gio::spawn_blocking(move || load(&archives, &chosen, &secret, &token))
                        .await
                        .unwrap_or_else(|_| Err(String::new()));
                running.borrow_mut().take();
                let Some(dialog) = weak.upgrade() else {
                    return;
                };
                match verdict {
                    Ok(_) => {
                        finish(Reply::Loaded);
                        dialog.force_close();
                    }
                    // Cancelled: the dialog is closing.
                    Err(message) if message.is_empty() => {}
                    Err(message) => {
                        set_busy(false);
                        error.set_label(&message);
                        error.set_visible(true);
                        password.grab_focus();
                    }
                }
            });
        });
    }
    crate::dialogs::dialog_defaults::set_dialog_default(&dialog, &open);
    crate::dialogs::dialog_defaults::initial_focus(&dialog, &path);
    dialog.present(Some(parent));
    dialog
}

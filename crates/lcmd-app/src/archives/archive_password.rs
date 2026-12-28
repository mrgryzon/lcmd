//! The password prompt of encrypted archives.
//!
//! One dialog serves every caller: the panel (an archive whose names are
//! encrypted), the viewer (an encrypted member) and the job queue (copy-out,
//! unpack and test ask through [`lcmd_core::JobQuestion::Password`]). The
//! password is checked on a worker thread before the dialog closes
//! ([`lcmd_core::vfs::ArchiveVfs::check_password`]), so a wrong one shows
//! "Wrong password" and the dialog asks again.
//!
//! The password goes from the entry straight into a [`Password`] (wiped when
//! dropped, redacted in `Debug`); the entry is cleared right after. It is kept
//! in memory only, by the archive VFS, until lcmd closes or the user runs
//! "Forget archive passwords".

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use gtk::prelude::*;
use lcmd_core::{CancelToken, Location, Locked, Password, VfsError};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::i18n::{Fill, gettext};

/// Checks a password on a worker thread: `Ok` when it is right, an error with
/// [`VfsError::password`] when it is wrong, any other error when it cannot tell
/// (the password is then taken, and the operation reports the real problem).
pub(crate) type Check =
    Arc<dyn Fn(&Password, &CancelToken) -> Result<(), VfsError> + Send + Sync + 'static>;

/// What receives the answer of the dialog.
type Done = Box<dyn FnOnce(Reply)>;

/// How the dialog was answered.
pub(crate) enum Reply {
    /// A password (checked, when the dialog has a check).
    Password(Password),
    /// "Skip this volume", "Skip this folder" or "Skip this archive" (only in
    /// a dialog that offers it).
    Skip,
    /// The same with "Apply to all": every locked one is left out.
    SkipAll,
    /// Cancel, Escape or closing the dialog.
    Cancel,
}

/// The checker that tries `password` on `archive` with the archive VFS of
/// `registry` (and remembers it when it is right).
pub(crate) fn archive_check(registry: &Arc<lcmd_core::VfsRegistry>, archive: &Location) -> Check {
    let archives = registry.archives();
    let archive = archive.clone();
    Arc::new(move |password, cancel| archives.check_password(&archive, password, cancel))
}

/// The name shown for `archive`: its file name, or the whole location.
fn archive_name(archive: &Location) -> String {
    lcmd_core::location_name(archive).map_or_else(
        || archive.to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// Asks for the password of `archive` in a dialog on `parent`. `wrong` says the
/// last one was refused. With `check`, a password is accepted only once the
/// check does not call it wrong. `done` gets the password, or `None` when the
/// user cancels; it runs exactly once.
pub(crate) fn ask(
    parent: &impl IsA<gtk::Widget>,
    archive: &Location,
    wrong: bool,
    check: Option<Check>,
    done: impl FnOnce(Option<Password>) + 'static,
) -> adw::Dialog {
    build(
        parent,
        archive,
        wrong,
        check,
        None,
        move |reply| match reply {
            Reply::Password(password) => done(Some(password)),
            Reply::Skip | Reply::SkipAll | Reply::Cancel => done(None),
        },
    )
}

/// [`ask`] for an encrypted volume, disk image or folder (`kind`) that a job
/// may leave out: the dialog also has "Skip this volume" ("Skip this folder").
pub(crate) fn ask_or_skip(
    parent: &impl IsA<gtk::Widget>,
    archive: &Location,
    wrong: bool,
    check: Option<Check>,
    kind: Locked,
    done: impl FnOnce(Reply) + 'static,
) -> adw::Dialog {
    build(
        parent,
        archive,
        wrong,
        check,
        Some(Skippable::Locked(kind)),
        done,
    )
}

/// [`ask`] for one of several archives a job works through: the dialog also
/// has "Skip this archive".
pub(crate) fn ask_or_skip_archive(
    parent: &impl IsA<gtk::Widget>,
    archive: &Location,
    wrong: bool,
    check: Option<Check>,
    done: impl FnOnce(Reply) + 'static,
) -> adw::Dialog {
    build(
        parent,
        archive,
        wrong,
        check,
        Some(Skippable::Archive),
        done,
    )
}

/// What the dialog's skip button leaves out.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Skippable {
    Locked(Locked),
    Archive,
}

#[allow(clippy::too_many_lines)]
fn build(
    parent: &impl IsA<gtk::Widget>,
    archive: &Location,
    wrong: bool,
    check: Option<Check>,
    skippable: Option<Skippable>,
    done: impl FnOnce(Reply) + 'static,
) -> adw::Dialog {
    let (dialog, content) = crate::dialogs::dialog_defaults::form(
        &gettext("Password required"),
        None,
        crate::dialogs::dialog_defaults::FORM_WIDTH,
    );
    dialog.set_widget_name("archive-password-dialog");
    let text = match archive {
        // An encrypted folder of a file system in a disk image.
        Location::Archive { container, .. }
            if skippable == Some(Skippable::Locked(Locked::Folder)) =>
        {
            // Translators: body of the password dialog of an encrypted folder
            // of a disk image (fscrypt on ext4) that Unpack or Test meets;
            // {name} is the folder's name, {image} the file name of the disk
            // image holding it.
            gettext(
                "The folder “{name}” in “{image}” is encrypted. Enter its passphrase to unpack or test it.",
            )
            .fill(&[
                ("name", &archive_name(archive)),
                ("image", &archive_name(container)),
            ])
        }
        // An encrypted partition of a disk image, or an archive in another.
        Location::Archive { container, .. } => {
            // Translators: body of the archive password dialog for something
            // inside another archive or disk image; {name} is its name (an
            // encrypted partition such as "Partition 2 – LUKS2 – 20 GiB"), {image}
            // the file name of the disk image or archive holding it.
            gettext("“{name}” in “{image}” is encrypted. Enter its password to open it.").fill(&[
                ("name", &archive_name(archive)),
                ("image", &archive_name(container)),
            ])
        }
        _ => {
            // Translators: body of the archive password dialog; {archive} is the file name of the archive.
            gettext("“{archive}” is encrypted. Enter its password to open it.")
                .fill(&[("archive", &archive_name(archive))])
        }
    };
    let body = gtk::Label::new(Some(&text));
    body.set_widget_name("archive-password-body");
    body.set_wrap(true);
    body.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    body.set_xalign(0.0);
    content.append(&body);
    // A BitLocker partition (its folder is named after its format) also
    // opens with its recovery key.
    if matches!(archive, Location::Archive { .. }) && archive_name(archive).contains("BitLocker") {
        let hint = gtk::Label::new(Some(&gettext(
            "The 48-digit BitLocker recovery key works too, with or without dashes.",
        )));
        hint.set_widget_name("archive-password-hint");
        hint.add_css_class("dim-label");
        hint.set_wrap(true);
        hint.set_xalign(0.0);
        content.append(&hint);
    }

    let entry = gtk::PasswordEntry::new();
    entry.set_widget_name("archive-password-entry");
    entry.set_show_peek_icon(true);
    entry.update_property(&[gtk::accessible::Property::Label(&gettext("Password"))]);
    content.append(&crate::dialogs::dialog_defaults::caption(
        &gettext("Password"),
        &entry,
    ));
    content.append(&entry);

    let error = gtk::Label::new(Some(&lcmd_core::PasswordError::refused(archive)));
    error.set_wrap(true);
    error.set_widget_name("archive-password-error");
    error.add_css_class("error");
    error.set_xalign(0.0);
    error.set_visible(wrong);
    content.append(&error);

    let checking = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    checking.set_widget_name("archive-password-checking");
    checking.append(
        &libadwaita::Spinner::builder()
            .width_request(16)
            .height_request(16)
            .build(),
    );
    checking.append(&gtk::Label::new(Some(&gettext("Checking the password…"))));
    checking.set_visible(false);
    content.append(&checking);

    let buttons = crate::dialogs::dialog_defaults::button_row();
    buttons.set_halign(gtk::Align::End);
    let cancel_button = gtk::Button::with_label(&gettext("Cancel"));
    cancel_button.set_widget_name("archive-password-cancel");
    let unlock = gtk::Button::with_label(&gettext("Unlock"));
    unlock.set_widget_name("archive-password-unlock");
    unlock.add_css_class("suggested-action");
    unlock.set_sensitive(false);
    buttons.append(&cancel_button);
    buttons.append(&unlock);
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
    if let Some(kind) = skippable {
        let (label, tooltip) = match kind {
            Skippable::Archive => (
                // Translators: button of the password dialog when several
                // archives are unpacked.
                gettext("Skip this archive"),
                gettext("Leave this archive out and continue with the rest"),
            ),
            Skippable::Locked(Locked::Volume) => (
                // Translators: button of the password dialog of an encrypted
                // partition or disk image during Unpack or Test.
                gettext("Skip this volume"),
                gettext("Leave this volume out and continue with the rest"),
            ),
            Skippable::Locked(Locked::Folder) => (
                // Translators: button of the password dialog of an encrypted
                // folder of a disk image during Unpack or Test.
                gettext("Skip this folder"),
                gettext("Leave this folder out and continue with the rest"),
            ),
        };
        let skip = gtk::Button::with_label(&label);
        skip.set_widget_name("archive-password-skip");
        skip.set_tooltip_text(Some(&tooltip));
        let all = gtk::CheckButton::with_label(&gettext("Apply to all"));
        all.set_widget_name("archive-password-skip-all");
        all.set_tooltip_text(Some(&gettext(
            "Skip also leaves out every other locked one, without asking",
        )));
        content.insert_child_after(&all, Some(&checking));
        let finish = finish.clone();
        let weak = dialog.downgrade();
        skip.connect_clicked(move |_| {
            finish(if all.is_active() {
                Reply::SkipAll
            } else {
                Reply::Skip
            });
            if let Some(dialog) = weak.upgrade() {
                dialog.force_close();
            }
        });
        buttons.prepend(&skip);
    }
    // The check running now, cancelled when the dialog closes.
    let running: Rc<RefCell<Option<CancelToken>>> = Rc::default();
    let busy = Rc::new(Cell::new(false));

    {
        let unlock = unlock.clone();
        let busy = busy.clone();
        entry.connect_changed(move |entry| {
            unlock.set_sensitive(!busy.get() && !entry.text().is_empty());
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
        let entry = entry.clone();
        // Weak: its own handler calls this.
        let unlock = unlock.downgrade();
        let checking = checking.clone();
        let busy = busy.clone();
        move |on: bool| {
            busy.set(on);
            entry.set_sensitive(!on);
            if let Some(unlock) = unlock.upgrade() {
                unlock.set_sensitive(!on && !entry.text().is_empty());
            }
            checking.set_visible(on);
        }
    };
    {
        let weak = dialog.downgrade();
        let entry = entry.clone();
        let error = error.clone();
        unlock.connect_clicked(move |_| {
            if busy.get() {
                return;
            }
            let text = entry.text();
            if text.is_empty() {
                return;
            }
            let password = Password::new(text.as_str());
            drop(text);
            entry.set_text("");
            let Some(check) = check.clone() else {
                finish(Reply::Password(password));
                if let Some(dialog) = weak.upgrade() {
                    dialog.force_close();
                }
                return;
            };
            error.set_visible(false);
            set_busy(true);
            let token = CancelToken::default();
            *running.borrow_mut() = Some(token.clone());
            let weak = weak.clone();
            let finish = finish.clone();
            let set_busy = set_busy.clone();
            let error = error.clone();
            let entry = entry.clone();
            let running = running.clone();
            glib::spawn_future_local(async move {
                let (password, verdict) = gio::spawn_blocking(move || {
                    let verdict = check(&password, &token);
                    (password, verdict)
                })
                .await
                .unwrap_or_else(|_| (Password::new(""), Err(VfsError::Cancelled)));
                running.borrow_mut().take();
                let Some(dialog) = weak.upgrade() else {
                    return;
                };
                match verdict {
                    Err(VfsError::Cancelled) => {}
                    Err(problem) if problem.password().is_some() => {
                        set_busy(false);
                        error.set_visible(true);
                        entry.grab_focus();
                    }
                    // Right, or something else is wrong: the operation tells.
                    _ => {
                        finish(Reply::Password(password));
                        dialog.force_close();
                    }
                }
            });
        });
    }
    crate::dialogs::dialog_defaults::set_dialog_default(&dialog, &unlock);
    crate::dialogs::dialog_defaults::initial_focus(&dialog, &entry);
    dialog.present(Some(parent));
    dialog
}

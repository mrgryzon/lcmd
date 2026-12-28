//! Reading a file of an archive, a disk image or a remote place for the
//! viewer: the file is copied through its VFS into a private temporary file
//! (at most `archives.max_preview_bytes`) on a worker thread, and the viewer
//! then opens that copy like a local file. This module asks for the archive
//! password or the EFS certificate when the file needs one, and reads again.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::viewer::SpooledFile;
use lcmd_core::{CancelToken, Location};

use crate::i18n::{Fill, gettext};
use crate::viewer::navigation::NavControls;
use crate::window::LcmdWindow;

pub(super) type CloseFn = Rc<dyn Fn()>;

/// Why a file could not be read.
enum LoadError {
    /// The member is encrypted and its archive's password is missing or wrong.
    Password(lcmd_core::PasswordError),
    /// The member is a file encrypted with EFS and no certificate given fits.
    Certificate(lcmd_core::CertificateNeeded),
    Other(String),
}

impl LoadError {
    fn of_io(error: &std::io::Error) -> Self {
        if let Some(problem) = lcmd_core::PasswordError::of_io(error) {
            Self::Password(problem.clone())
        } else if let Some(needed) = lcmd_core::CertificateNeeded::of_io(error) {
            Self::Certificate(needed.clone())
        } else {
            Self::Other(error.to_string())
        }
    }
}

/// What the viewer's place shows while the file is being read (or when it
/// could not be): the buttons for the previous and next file, a status line,
/// and the keys that close the viewer.
#[derive(Clone)]
pub(super) struct Placeholder {
    root: gtk::Box,
    toolbar: gtk::Box,
    status: gtk::Label,
}

impl Placeholder {
    pub(super) fn new(nav: Option<&NavControls>, close: CloseFn) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.set_hexpand(true);
        root.set_vexpand(true);
        let status = gtk::Label::new(Some(&gettext("Loading…")));
        status.set_hexpand(true);
        status.set_xalign(0.0);
        status.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        toolbar.set_margin_top(3);
        toolbar.set_margin_bottom(3);
        toolbar.set_margin_start(6);
        toolbar.set_margin_end(6);
        if let Some(nav) = nav {
            toolbar.append(nav.widget());
        }
        toolbar.append(&status);
        root.append(&toolbar);
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            if crate::viewer::viewer_widget::is_close_key(key, modifiers)
                || key == gtk::gdk::Key::F3
            {
                close();
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        root.add_controller(keys);
        Self {
            root,
            toolbar,
            status,
        }
    }

    pub(super) fn widget(&self) -> &gtk::Box {
        &self.root
    }

    /// Takes the navigation buttons out, to put them into the viewer's toolbar.
    pub(super) fn release(&self, nav: &NavControls) {
        if nav
            .widget()
            .parent()
            .is_some_and(|parent| parent == self.toolbar)
        {
            self.toolbar.remove(nav.widget());
        }
    }
}

/// Whether a viewer arriving now may take the keyboard focus: always in a
/// viewer window of its own; in the main window (Quick View, inline viewer)
/// only if the focus is already inside `container`.
pub(super) fn takes_focus(window: &LcmdWindow, container: &gtk::Box) -> bool {
    let Some(root) = container.root().and_downcast::<gtk::Window>() else {
        return false;
    };
    if root != *window.upcast_ref::<gtk::Window>() {
        return true;
    }
    gtk::prelude::GtkWindowExt::focus(&root).is_some_and(|focus| {
        focus == *container.upcast_ref::<gtk::Widget>() || focus.is_ancestor(container)
    })
}

/// What the viewer does with the outcome of a read.
pub(super) struct Callbacks {
    /// Closes the viewer, when the user gives up a question.
    pub close: CloseFn,
    /// Runs when the file cannot be shown (a question or an error is).
    pub problem: Box<dyn Fn()>,
    /// Runs on the main thread with the copy once it is complete.
    pub done: Box<dyn Fn(SpooledFile)>,
}

/// A file being read.
struct MemberLoad {
    window: glib::WeakRef<LcmdWindow>,
    /// The place the file will be shown in: the load stops when it is gone.
    holder: glib::WeakRef<gtk::Box>,
    status: gtk::Label,
    location: Location,
    cancel: CancelToken,
    limit: u64,
    callbacks: Callbacks,
    /// Whether a certificate was given for this file already (one asked
    /// for again did not fit).
    certificate_tried: Cell<bool>,
}

/// Starts reading `location` into a temporary copy, as far as
/// `archives.max_preview_bytes` allows, and calls `done` with it. A password
/// or certificate that is missing is asked for on the viewer (`status` is its
/// status line) and the file is read again; `close` runs when the user gives
/// up. `problem` runs when a question or an error replaces the file.
/// `cancel` stops the read; nothing is called then.
pub(super) fn load(
    window: &LcmdWindow,
    location: Location,
    holder: &gtk::Box,
    placeholder: &Placeholder,
    cancel: CancelToken,
    callbacks: Callbacks,
) {
    let load = Rc::new(MemberLoad {
        window: window.downgrade(),
        holder: holder.downgrade(),
        status: placeholder.status.clone(),
        location,
        cancel,
        limit: window.config_snapshot().archives.max_preview_bytes,
        callbacks,
        certificate_tried: Cell::new(false),
    });
    start(&load);
}

/// Reads the file on a worker thread and hands it over; asks for the archive
/// password (and reads again) when the member needs one.
fn start(load: &Rc<MemberLoad>) {
    let Some(window) = load.window.upgrade() else {
        return;
    };
    let registry = window.registry();
    let location = load.location.clone();
    let cancel = load.cancel.clone();
    let limit = load.limit;
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        // An encrypted member is read to its end, so a wrong password that
        // slipped through (ZipCrypto checks only one byte) fails its checksum
        // instead of showing garbage.
        let verify = registry.archives().is_encrypted_member(&location);
        let result = registry
            .resolve(&location)
            .open_read_with_cancel(&location, &cancel)
            .map_err(|error| {
                if let Some(problem) = error.password() {
                    LoadError::Password(problem.clone())
                } else if let Some(needed) = error.certificate() {
                    LoadError::Certificate(needed.clone())
                } else {
                    LoadError::Other(error.to_string())
                }
            })
            .and_then(|mut reader| {
                SpooledFile::copy_from(&mut reader, &cancel, limit, verify)
                    .map_err(|error| LoadError::of_io(&error))
            });
        let _ = sender.send(result);
    });
    let load = load.clone();
    glib::timeout_add_local(Duration::from_millis(40), move || {
        if load.cancel.is_cancelled() || load.holder.upgrade().is_none() {
            return glib::ControlFlow::Break;
        }
        let status = &load.status;
        match receiver.try_recv() {
            Ok(Ok(copy)) => (load.callbacks.done)(copy),
            Ok(Err(LoadError::Password(problem))) => {
                status.set_text(&if problem.wrong {
                    lcmd_core::PasswordError::refused(&problem.archive)
                } else {
                    gettext("Password required")
                });
                (load.callbacks.problem)();
                ask_password(&load, &problem);
            }
            Ok(Err(LoadError::Certificate(needed))) => {
                status.set_text(&gettext("Certificate required"));
                (load.callbacks.problem)();
                ask_certificate(&load, &needed);
            }
            Ok(Err(LoadError::Other(error))) => {
                // Translators: {error} is the reason the file could not be opened.
                status.set_text(&gettext("Cannot open file: {error}").fill(&[("error", &error)]));
                (load.callbacks.problem)();
            }
            Err(mpsc::TryRecvError::Empty) => return glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => {
                status.set_text(&gettext("Cannot open file: worker disconnected"));
                (load.callbacks.problem)();
            }
        }
        glib::ControlFlow::Break
    });
}

/// Asks for the password of the archive holding the file: reads it again with
/// it, or closes the viewer when the user cancels.
fn ask_password(load: &Rc<MemberLoad>, problem: &lcmd_core::PasswordError) {
    let Some(window) = load.window.upgrade() else {
        return;
    };
    let registry = window.registry();
    let check = crate::archives::archive_password::archive_check(&registry, &problem.archive);
    let archive = problem.archive.clone();
    let load = load.clone();
    // On the viewer (its own window or the inline page), so it is in front.
    let parent: gtk::Widget = load.status.clone().upcast();
    crate::archives::archive_password::ask(
        &parent,
        &problem.archive,
        problem.wrong,
        Some(check),
        move |password| {
            if load.cancel.is_cancelled() || load.holder.upgrade().is_none() {
                return;
            }
            match password {
                Some(password) => {
                    registry.archives().remember_password(&archive, password);
                    load.status.set_text(&gettext("Loading…"));
                    start(&load);
                }
                None => (load.callbacks.close)(),
            }
        },
    );
}

/// Asks for a certificate for the file (encrypted with EFS): reads it again
/// once one is loaded (asking again, saying so, when it does not fit), or
/// closes the viewer when the user cancels.
fn ask_certificate(load: &Rc<MemberLoad>, needed: &lcmd_core::CertificateNeeded) {
    let Some(window) = load.window.upgrade() else {
        return;
    };
    let again = load.certificate_tried.replace(true);
    let load = load.clone();
    let parent: gtk::Widget = load.status.clone().upcast();
    crate::archives::efs_certificate::ask(
        &parent,
        window.registry().archives(),
        &load.location,
        &needed.users,
        again,
        {
            let load = load.clone();
            move |reply| {
                if load.cancel.is_cancelled() || load.holder.upgrade().is_none() {
                    return;
                }
                match reply {
                    crate::archives::efs_certificate::Reply::Loaded => {
                        load.status.set_text(&gettext("Loading…"));
                        start(&load);
                    }
                    _ => (load.callbacks.close)(),
                }
            }
        },
    );
}

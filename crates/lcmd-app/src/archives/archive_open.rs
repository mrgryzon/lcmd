//! Opening a file that lives inside an archive or disk image, or on a server
//! whose address no application can read ([`only_through_copy`]).
//!
//! No application can read a member of an archive, so Enter on one extracts
//! that member through the normal copy job (progress, cancel, passwords, the
//! extraction safety checks of `lcmd_core::ops::archive`) into a fresh private
//! folder below a per-process temporary root, and opens the copy like any local
//! file, without any execute permission. Changes made to the copy are not saved
//! back.
//!
//! The archive is untrusted: `lcmd_core::platform::open_safety` says which
//! files open at once (a short list of types whose name and content agree) and
//! which are asked about, before they are unpacked or, when only the content
//! tells, after.
//!
//! The root is `<user cache dir>/lcmd/open/lcmd-open-<pid>` on Unix (private to
//! the user, unlike the shared `/tmp`, and not `$XDG_RUNTIME_DIR`, a small RAM
//! disk), `%TEMP%\\lcmd-open-<pid>` on Windows; in portable mode
//! `lcmd-data/temp/open/lcmd-open-<pid>`, also on a FAT or exFAT stick, where
//! other users may read it (see `lcmd_core::open_temp::FolderCheck`); a file
//! such a stick cannot hold (its name, its size) goes to the user's folder.
//! It is removed when lcmd exits; roots of processes that no longer run are
//! removed at the next start. The naming and staleness rules are in
//! `lcmd_core::open_temp`.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::Outcome;
use lcmd_core::open_temp::{self, FolderCheck, FoundRoot, create_private};
use lcmd_core::platform::open_safety::{
    self, Ask, Content, NameClass, Unasked, after_unpacking, ask_before_unpacking,
};
use lcmd_core::{Entry, LaunchRule, Location, Vfs as _};
use libadwaita as adw;

use crate::dialogs::question_dialog::QuestionDialog;
use crate::i18n::{Fill, gettext, ngettext};
use crate::window::LcmdWindow;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

/// The folder that holds the roots of this user's lcmd processes: the user's
/// cache folder on Unix (private to the user, and inside `~/.var/app/...` in a
/// Flatpak sandbox), the temporary folder on Windows (already per user).
fn base_dir() -> PathBuf {
    #[cfg(test)]
    if let Some(base) = seam::base() {
        return base;
    }
    #[cfg(unix)]
    {
        glib::user_cache_dir().join("lcmd").join("open")
    }
    #[cfg(not(unix))]
    {
        std::env::temp_dir()
    }
}

/// The folder that holds the roots in portable mode.
fn portable_base() -> Option<PathBuf> {
    lcmd_core::portable::subdir("temp/open")
}

/// This process's root in [`base_dir`].
fn root() -> PathBuf {
    base_dir().join(open_temp::root_name(std::process::id()))
}

/// A new, empty folder in this process's root in the data folder, for a file
/// of this name and size; `None` outside portable mode and when the data
/// folder cannot be used or cannot hold the file (`a:b` or 5 GiB on FAT).
fn new_portable_dir(name: &OsStr, size: u64) -> Option<PathBuf> {
    let root = open_temp::portable_root()?;
    if cfg!(unix) {
        let info = lcmd_core::LocalVfs.info(&Location::local(&root));
        lcmd_core::check_file(name, size, &info).ok()?;
    }
    // A crashed run with the same process id (on another computer, say) may
    // have left folders in the root: only a new one is empty.
    for _ in 0..1000 {
        let dir = root.join(next_dir_name());
        match open_temp::create_new(&dir) {
            Ok(()) => return Some(dir),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(_) => return None,
        }
    }
    None
}

fn next_dir_name() -> String {
    open_temp::open_dir_name(NEXT_DIR.fetch_add(1, Ordering::Relaxed))
}

/// A new, empty folder for opening one file of this name and size: in portable
/// mode in the data folder, as long as that can hold it, otherwise a private
/// one of the user's.
fn new_open_dir(name: &OsStr, size: u64) -> io::Result<PathBuf> {
    if let Some(dir) = new_portable_dir(name, size) {
        return Ok(dir);
    }
    let base = base_dir();
    if let Some(parent) = base.parent() {
        std::fs::create_dir_all(parent)?;
    }
    create_private(&base)?;
    let root = root();
    create_private(&root)?;
    let dir = root.join(next_dir_name());
    create_private(&dir)?;
    Ok(dir)
}

/// Removes this process's root (at exit; errors are ignored, a file may still
/// be open on Windows).
pub(crate) fn remove_own_root() {
    let name = open_temp::root_name(std::process::id());
    for base in portable_base().into_iter().chain([base_dir()]) {
        let _ = std::fs::remove_dir_all(base.join(&name));
    }
}

/// Removes the roots that earlier processes left behind (never one of a
/// process that still runs). Runs in a thread at startup.
pub(crate) fn remove_stale_roots() {
    if let Some(base) = portable_base() {
        // On a stick without permissions the roots are not private either.
        let check = FolderCheck::portable(&base).unwrap_or(FolderCheck::STRICT);
        remove_stale_roots_in(&base, check);
    }
    remove_stale_roots_in(&base_dir(), FolderCheck::STRICT);
}

fn remove_stale_roots_in(base: &Path, check: FolderCheck) {
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    let found: Vec<FoundRoot> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            open_temp::parse_root_name(&name)?;
            // Only real folders of ours: never a symlink or another user's.
            if !check.accepts(&entry.path()) {
                return None;
            }
            let metadata = std::fs::symlink_metadata(entry.path()).ok()?;
            let age = metadata
                .modified()
                .ok()
                .and_then(|time| time.elapsed().ok());
            Some(FoundRoot { name, age })
        })
        .collect();
    for name in open_temp::stale_roots(
        &found,
        std::process::id(),
        open_temp::liveness,
        open_temp::STALE_AFTER,
    ) {
        let _ = std::fs::remove_dir_all(base.join(name));
    }
}

/// Why `entry` cannot be opened or viewed when it is a special file, hard
/// link (to something other than an earlier file) or symbolic link inside an
/// archive (Enter follows a link to a folder of the archive before this, and
/// F5 copies a link to a file as that file; opening goes through the
/// target), or when
/// it is a local pipe, device or socket, or a link to one (see
/// [`local_special_refusal`]).
pub(crate) fn refusal(entry: &Entry) -> Option<String> {
    if let Location::Local(path) = &entry.location {
        return local_special_refusal(entry, path);
    }
    if !matches!(entry.location, Location::Archive { .. }) {
        return None;
    }
    match entry.kind {
        lcmd_core::EntryKind::Special => Some(gettext(
            "Special files and hard links inside archives cannot be opened.",
        )),
        lcmd_core::EntryKind::Symlink { .. } => Some(gettext(
            "Links inside archives cannot be opened; open their target instead.",
        )),
        _ => None,
    }
}

/// The kind of a local special file, from `lstat` only (never opened: a FIFO
/// open would block).
#[cfg(unix)]
fn special_kind(metadata: &std::fs::Metadata) -> Option<&'static str> {
    use std::os::unix::fs::FileTypeExt;
    let file_type = metadata.file_type();
    if file_type.is_fifo() {
        Some("pipe")
    } else if file_type.is_socket() {
        Some("socket")
    } else if file_type.is_char_device() || file_type.is_block_device() {
        Some("device")
    } else {
        None
    }
}

#[cfg(not(unix))]
fn special_kind(_metadata: &std::fs::Metadata) -> Option<&'static str> {
    None
}

/// Why a local pipe, device or socket (or a link to one: the target counts)
/// cannot be viewed or opened. Only `stat` is used, never an open.
fn local_special_refusal(entry: &Entry, path: &Path) -> Option<String> {
    let metadata = match entry.kind {
        lcmd_core::EntryKind::Special => std::fs::symlink_metadata(path).ok(),
        lcmd_core::EntryKind::Symlink {
            broken: false,
            to_dir: false,
            ..
        } => std::fs::metadata(path).ok(),
        _ => return None,
    };
    let kind = match &metadata {
        Some(metadata) => special_kind(metadata),
        // The listing could not stat it: still not something to open.
        None if matches!(entry.kind, lcmd_core::EntryKind::Special) => None,
        None => return None,
    };
    if metadata.as_ref().is_some_and(|m| m.is_file() || m.is_dir()) {
        return None;
    }
    let name = entry.name.to_string_lossy();
    Some(match kind {
        // Translators: {name} is a file name.
        Some("pipe") => gettext("{name} is a pipe (FIFO) and cannot be opened or viewed.")
            .fill(&[("name", &name)]),
        // Translators: {name} is a file name.
        Some("socket") => {
            gettext("{name} is a socket and cannot be opened or viewed.").fill(&[("name", &name)])
        }
        // Translators: {name} is a file name.
        Some("device") => gettext("{name} is a device file and cannot be opened or viewed.")
            .fill(&[("name", &name)]),
        // Translators: {name} is a file name.
        _ => gettext(
            "{name} is a special file (a pipe, device or socket) and cannot be opened or viewed.",
        )
        .fill(&[("name", &name)]),
    })
}

/// Tells the user why `entry` cannot be opened or viewed (see [`refusal`]);
/// returns whether it did, so the caller stops.
pub(crate) fn refuse_special(window: &LcmdWindow, entry: &Entry) -> bool {
    let Some(text) = refusal(entry) else {
        return false;
    };
    window.notify(crate::window::notice::Notice::new(text));
    true
}

/// Whether an application can get the file at `location` only as a temporary
/// copy: a place of a plugin, cloud storage, or a server that a built-in client
/// serves, whose address no program of the system reads with lcmd's login.
pub(crate) fn only_through_copy(location: &Location) -> bool {
    crate::plugins::places::is_place(location)
        || matches!(location, Location::Remote { uri }
            if crate::network::builtin::handles(uri) || lcmd_core::network::is_cloud_uri(uri))
}

/// What opens a temporary copy.
#[derive(Clone, Default)]
pub(crate) enum Opener {
    /// The default application of the copy.
    #[default]
    Default,
    /// The application of a launch rule.
    Rule(LaunchRule),
    /// What the user chose under "Open with".
    Chosen(Chosen),
}

/// Opens the copies at the paths it is given.
pub(crate) type Chosen = Rc<dyn Fn(&LcmdWindow, &[PathBuf])>;

/// Enter on a file inside an archive: extracts it and opens it, asking first
/// unless it is safe (see [`open_safety`]).
pub(crate) fn open(window: &LcmdWindow, entry: &Entry) {
    ask_or_extract(window, entry, Opener::Default);
}

/// [`open`] for a member that an "Open with" launch rule matches.
pub(crate) fn open_with_rule(window: &LcmdWindow, entry: &Entry, rule: &LaunchRule) {
    ask_or_extract(window, entry, Opener::Rule(rule.clone()));
}

/// [`open`] with what the user chose under "Open with". Several files are asked
/// about once, copied by one job and opened together.
pub(crate) fn open_chosen(window: &LcmdWindow, entries: Vec<Entry>, chosen: Chosen) {
    match entries.as_slice() {
        [] => {}
        [entry] => ask_or_extract(window, entry, Opener::Chosen(chosen)),
        _ => ask_or_copy_several(window, entries, chosen),
    }
}

fn ask_or_copy_several(window: &LcmdWindow, entries: Vec<Entry>, chosen: Chosen) {
    let confirm = window.config_snapshot().archives.confirm_open;
    // The strictest of the files decides what is asked: a program first.
    let strictest = entries
        .iter()
        .filter_map(|entry| {
            let class = name_class(&entry.name);
            ask_before_unpacking(class, confirm, false).map(|ask| (entry, class, ask))
        })
        .min_by_key(|(_, _, ask)| ask.may_stop);
    let Some((entry, class, ask)) = strictest else {
        copy_and_open_several(window, &entries, chosen, false);
        return;
    };
    let weak = window.downgrade();
    let count = entries.len();
    let name = entry.name.clone();
    question_several(window, count, &name, class, ask, false, move |yes| {
        if yes && let Some(window) = weak.upgrade() {
            copy_and_open_several(&window, &entries, chosen.clone(), true);
        }
    });
}

/// `asked`: the user already said yes to these files.
fn copy_and_open_several(window: &LcmdWindow, entries: &[Entry], chosen: Chosen, asked: bool) {
    let size = entries.iter().fold(0_u64, |size, entry| {
        size.saturating_add(entry.size.unwrap_or(0))
    });
    let Some(first) = entries.first() else {
        return;
    };
    let Some(dir) = open_dir_or_notice(window, &first.name, size) else {
        return;
    };
    window.operations().copy_several_for_open(
        window.active(),
        Several {
            entries: entries.to_vec(),
            dir,
            chosen,
            asked,
        },
    );
}

/// The extensions that Windows runs.
fn path_extensions() -> String {
    if cfg!(windows) {
        std::env::var("PATHEXT").unwrap_or_default()
    } else {
        String::new()
    }
}

fn name_class(name: &OsStr) -> NameClass {
    open_safety::classify_name(name, &path_extensions())
}

fn ask_or_extract(window: &LcmdWindow, entry: &Entry, opener: Opener) {
    let class = name_class(&entry.name);
    let confirm = window.config_snapshot().archives.confirm_open;
    let in_archive = matches!(entry.location, Location::Archive { .. });
    let Some(ask) = ask_before_unpacking(class, confirm, in_archive) else {
        extract_and_open(window, entry, opener, false);
        return;
    };
    let weak = window.downgrade();
    let file = entry.clone();
    question(
        window,
        entry,
        matches!(opener, Opener::Rule(_)),
        class,
        ask,
        false,
        move |yes| {
            if yes && let Some(window) = weak.upgrade() {
                extract_and_open(&window, &file, opener.clone(), true);
            }
        },
    );
}

/// "Open …?"; `done` gets whether the user wants it. `unpacked` when the
/// question comes after the file was unpacked: it then appears by itself, so
/// that Cancel is the default, as for a program.
fn question(
    window: &LcmdWindow,
    entry: &Entry,
    by_rule: bool,
    class: NameClass,
    ask: Ask,
    unpacked: bool,
    done: impl Fn(bool) + 'static,
) {
    let name = entry.name.to_string_lossy();
    // A file of a server or of a place of a plugin is opened from a copy too.
    let from_server = matches!(entry.location, Location::Remote { .. });
    let mut explanation = if from_server {
        gettext(
            "The file is copied to a temporary folder and opened from there. Changes \
             made to the copy are not sent back.",
        )
    } else if by_rule {
        gettext(
            "The file is unpacked to a temporary folder and opened with the application \
             of its launch rule. Changes made to the unpacked copy are not saved back \
             into the archive.",
        )
    } else {
        gettext(
            "The file is unpacked to a temporary folder and opened with its default \
             application. Changes made to the unpacked copy are not saved back into \
             the archive.",
        )
    };
    if !ask.may_stop {
        explanation.push_str("\n\n");
        explanation.push_str(&if class == NameClass::Program {
            gettext(
                "By its name this is a program, a script or a shortcut, or the name \
                 hides what it is. Opening it may run it.",
            )
        } else {
            gettext(
                "By its content this is a program, a script or a shortcut. Opening it \
                 may run it.",
            )
        });
    }
    ask_to_open(
        window,
        // Translators: {name} is a file name.
        &gettext("Open “{name}”?").fill(&[("name", &name)]),
        &explanation,
        &if from_server {
            gettext("Copy and open")
        } else {
            gettext("Unpack and open")
        },
        ask,
        unpacked,
        done,
    );
}

/// [`question`] for `count` files of servers, one of which is `name`, the one
/// that decides what is asked.
fn question_several(
    window: &LcmdWindow,
    count: usize,
    name: &OsStr,
    class: NameClass,
    ask: Ask,
    unpacked: bool,
    done: impl Fn(bool) + 'static,
) {
    let count = count as u64;
    let mut explanation = ngettext(
        "{n} file is copied to a temporary folder and opened from there. Changes made \
         to the copy are not sent back.",
        "{n} files are copied to a temporary folder and opened from there. Changes made \
         to the copies are not sent back.",
        count,
    );
    if !ask.may_stop {
        let name = name.to_string_lossy();
        explanation.push_str("\n\n");
        explanation.push_str(
            &if class == NameClass::Program {
                // Translators: {name} is a file name, one of several to be opened.
                gettext(
                    "By its name “{name}” is a program, a script or a shortcut, or the \
                     name hides what it is. Opening it may run it.",
                )
            } else {
                // Translators: {name} is a file name, one of several to be opened.
                gettext(
                    "By its content “{name}” is a program, a script or a shortcut. \
                     Opening it may run it.",
                )
            }
            .fill(&[("name", &name)]),
        );
    }
    ask_to_open(
        window,
        // Translators: {n} is the number of files to be opened together.
        &ngettext("Open {n} file?", "Open {n} files?", count),
        &explanation,
        &gettext("Copy and open"),
        ask,
        unpacked,
        done,
    );
}

/// The dialog of [`question`]: a program, or a copy that is already there, has
/// Cancel as its default, and only a question that may be turned off offers it.
fn ask_to_open(
    window: &LcmdWindow,
    heading: &str,
    explanation: &str,
    open: &str,
    ask: Ask,
    unpacked: bool,
    done: impl Fn(bool) + 'static,
) {
    let dialog = QuestionDialog::new(Some(heading), Some(explanation));
    dialog.add_responses(&[("cancel", &gettext("Cancel")), ("open", open)]);
    dialog.set_response_appearance("open", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some(if !ask.may_stop || unpacked {
        "cancel"
    } else {
        "open"
    }));
    dialog.set_close_response("cancel");
    let remember = ask.may_stop.then(|| {
        let check = gtk::CheckButton::with_label(&gettext("Do not ask again"));
        check.set_tooltip_text(Some(&gettext(
            "Turn this question off. Preferences, Archives, brings it back.",
        )));
        dialog.set_extra_child(Some(&check));
        check
    });
    let weak = window.downgrade();
    dialog.connect_response(None, move |_, response| {
        if response == "open"
            && remember.as_ref().is_some_and(gtk::CheckButton::is_active)
            && let Some(window) = weak.upgrade()
            && let Err(error) = window.save_config_setting("archives.confirm_open", &false)
        {
            window.show_setting_error(&error);
        }
        done(response == "open");
    });
    #[cfg(test)]
    seam::dialog_shown(&dialog);
    dialog.present(Some(window));
}

/// `asked`: the user already said yes to this file.
fn extract_and_open(window: &LcmdWindow, entry: &Entry, opener: Opener, asked: bool) {
    let Some(dir) = open_dir_or_notice(window, &entry.name, entry.size.unwrap_or(0)) else {
        return;
    };
    window
        .operations()
        .extract_for_open(entry, &dir, window.active(), opener, asked);
}

/// A [`new_open_dir`], or `None` after saying why there is none.
fn open_dir_or_notice(window: &LcmdWindow, name: &OsStr, size: u64) -> Option<PathBuf> {
    new_open_dir(name, size)
        .map_err(|error| {
            window.notify(crate::window::notice::Notice::new(
                gettext("Could not create a temporary folder: {error}").fill(&[("error", &error)]),
            ));
        })
        .ok()
}

/// Takes every execute permission from the unpacked copy, whatever the
/// archive says.
#[cfg(unix)]
fn drop_execute_permission(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = std::fs::symlink_metadata(path)?.permissions().mode();
    if mode & 0o111 == 0 {
        return Ok(());
    }
    let changed = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode & !0o111));
    // A file system without permissions makes the bits up: lcmd runs nothing
    // from it, and nothing can change them.
    match changed {
        Err(error) if lcmd_core::LocalVfs::keeps_unix_modes(path) => Err(error),
        _ => Ok(()),
    }
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)]
fn drop_execute_permission(_path: &Path) -> io::Result<()> {
    Ok(())
}

/// What the content of the unpacked copy says; a file that cannot be read is
/// not what its name says.
fn content_of(class: NameClass, path: &Path) -> Content {
    std::fs::File::open(path)
        .and_then(|file| open_safety::check_content(class, file))
        .unwrap_or(Content::Differs)
}

/// The extraction of `pending` left the file `path`: opens it, asking first
/// when its content calls for it.
fn unpacked(window: &LcmdWindow, pending: &Pending, path: &Path) {
    let Pending {
        entry,
        dir,
        opener,
        asked,
    } = pending;
    if let Err(error) = drop_execute_permission(path) {
        window.notify(crate::window::notice::Notice::new(
            gettext("Could not open file: {error}").fill(&[("error", &error)]),
        ));
        return;
    }
    if *asked {
        open_extracted(window, entry, path, opener);
        return;
    }
    // A copy under another name than the archive's is not judged by either.
    let class = match path.file_name() {
        Some(name) if name == entry.name => name_class(name),
        _ => NameClass::Other,
    };
    let confirm = window.config_snapshot().archives.confirm_open;
    let in_archive = matches!(entry.location, Location::Archive { .. });
    match after_unpacking(class, content_of(class, path), confirm, in_archive) {
        Unasked::OpenSafe => {
            open_extracted(window, entry, path, opener);
            window.notify(crate::window::notice::Notice::new(gettext(
                "Opened a copy. Changes are not saved back to the archive.",
            )));
        }
        Unasked::Open => open_extracted(window, entry, path, opener),
        Unasked::Ask(ask) => {
            let weak = window.downgrade();
            let file = entry.clone();
            let (path, dir, opener) = (path.to_path_buf(), dir.clone(), opener.clone());
            question(
                window,
                entry,
                matches!(opener, Opener::Rule(_)),
                class,
                ask,
                true,
                move |yes| match weak.upgrade() {
                    Some(window) if yes => {
                        open_extracted(&window, &file, &path, &opener);
                    }
                    _ => {
                        let _ = std::fs::remove_dir_all(&dir);
                    }
                },
            );
        }
    }
}

/// Opens the extracted copy `path` of `entry` with `opener`.
fn open_extracted(window: &LcmdWindow, entry: &Entry, path: &Path, opener: &Opener) {
    let mut local = entry.clone();
    local.location = Location::local(path);
    match opener {
        Opener::Default => {
            #[cfg(test)]
            if seam::record_open(path) {
                return;
            }
            window.interactions().open_default(&local);
        }
        // An application of a test is a fake one and really starts.
        Opener::Rule(rule) => crate::launch::open_rule::open(window, &local, rule),
        Opener::Chosen(chosen) => chosen(window, &[path.to_path_buf()]),
    }
}

/// The one file the extraction left in `dir`.
pub(crate) fn extracted_file(dir: &Path) -> Option<PathBuf> {
    let mut files = std::fs::read_dir(dir).ok()?.flatten();
    let first = files.next()?;
    if files.next().is_some() || !first.file_type().ok()?.is_file() {
        return None;
    }
    Some(first.path())
}

/// What an extraction in progress will open.
pub(crate) struct Pending {
    pub entry: Entry,
    pub dir: PathBuf,
    pub opener: Opener,
    /// The user already said yes.
    pub asked: bool,
}

impl Pending {
    /// Opens the extracted copy at `path`.
    pub(crate) fn open(&self, window: &LcmdWindow, path: &Path) {
        unpacked(window, self, path);
    }
}

/// Several files of servers being copied, to be opened together.
pub(crate) struct Several {
    pub entries: Vec<Entry>,
    pub dir: PathBuf,
    pub chosen: Chosen,
    /// The user already said yes.
    pub asked: bool,
}

/// What a job that copies files to open them leads to.
pub(crate) enum AfterCopy {
    One(Box<Pending>),
    Several(Several),
}

impl AfterCopy {
    /// Opens what the job that ended with `outcome` has copied; a folder with
    /// nothing to open is removed.
    pub(crate) fn finished(self, window: &LcmdWindow, outcome: &Outcome) {
        match self {
            Self::One(pending) => {
                if let Some(path) = outcome
                    .is_success()
                    .then(|| extracted_file(&pending.dir))
                    .flatten()
                {
                    pending.open(window, &path);
                } else {
                    let _ = std::fs::remove_dir_all(&pending.dir);
                }
            }
            Self::Several(several) => several.finished(window, outcome),
        }
    }
}

impl Several {
    /// Opens the files that arrived: a file that failed is left out, as the
    /// job's report says. A cancelled job opens nothing.
    fn finished(self, window: &LcmdWindow, outcome: &Outcome) {
        let paths = if matches!(outcome, Outcome::Ok | Outcome::Partial { .. }) {
            self.arrived(window)
        } else {
            Vec::new()
        };
        if paths.is_empty() {
            let _ = std::fs::remove_dir_all(&self.dir);
            return;
        }
        // As for one file: what was not asked about may be a program inside.
        let confirm = window.config_snapshot().archives.confirm_open;
        let program = (!self.asked)
            .then(|| {
                paths.iter().find_map(|path| {
                    let name = path.file_name()?;
                    let class = name_class(name);
                    match after_unpacking(class, content_of(class, path), confirm, false) {
                        Unasked::Ask(ask) => Some((name.to_owned(), class, ask)),
                        Unasked::Open | Unasked::OpenSafe => None,
                    }
                })
            })
            .flatten();
        let Some((name, class, ask)) = program else {
            (self.chosen)(window, &paths);
            return;
        };
        let weak = window.downgrade();
        let (dir, chosen) = (self.dir, self.chosen);
        let count = paths.len();
        question_several(
            window,
            count,
            &name,
            class,
            ask,
            true,
            move |yes| match weak.upgrade() {
                Some(window) if yes => chosen(&window, &paths),
                _ => {
                    let _ = std::fs::remove_dir_all(&dir);
                }
            },
        );
    }

    /// The copies, in the order of the entries, without execute permissions.
    fn arrived(&self, window: &LcmdWindow) -> Vec<PathBuf> {
        let Ok(found) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut paths: Vec<PathBuf> = found
            .flatten()
            .filter(|found| found.file_type().is_ok_and(|kind| kind.is_file()))
            .map(|found| found.path())
            .collect();
        paths.sort_by_cached_key(|path| {
            let place = self
                .entries
                .iter()
                .position(|entry| path.file_name() == Some(entry.name.as_os_str()));
            (place.unwrap_or(usize::MAX), path.clone())
        });
        paths.retain(|path| match drop_execute_permission(path) {
            Ok(()) => true,
            Err(error) => {
                window.notify(crate::window::notice::Notice::new(
                    gettext("Could not open file: {error}").fill(&[("error", &error)]),
                ));
                false
            }
        });
        paths
    }
}

#[cfg(test)]
pub(crate) mod seam {
    use super::QuestionDialog;
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    thread_local! {
        static BASE: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
        static DIALOG: RefCell<Option<QuestionDialog>> = const { RefCell::new(None) };
        static OPENED: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) fn base() -> Option<PathBuf> {
        BASE.with(|base| base.borrow().clone())
    }

    /// Puts the temporary roots below `base` instead of the system's folder.
    pub(crate) fn set_base(path: &Path) {
        BASE.with(|base| *base.borrow_mut() = Some(path.to_path_buf()));
    }

    pub(super) fn dialog_shown(dialog: &QuestionDialog) {
        DIALOG.with(|slot| *slot.borrow_mut() = Some(dialog.clone()));
    }

    /// The question shown last (once).
    pub(crate) fn take_dialog() -> Option<QuestionDialog> {
        DIALOG.with(|slot| slot.borrow_mut().take())
    }

    /// Records the open instead of launching an application.
    pub(super) fn record_open(path: &Path) -> bool {
        OPENED.with(|opened| opened.borrow_mut().push(path.to_path_buf()));
        true
    }

    /// The files opened so far, without clearing them.
    pub(crate) fn peek_opened() -> Vec<PathBuf> {
        OPENED.with(|opened| opened.borrow().clone())
    }

    /// The files that would have been opened since the last call.
    pub(crate) fn take_opened() -> Vec<PathBuf> {
        OPENED.with(|opened| std::mem::take(&mut *opened.borrow_mut()))
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn open_dirs_are_private_and_stale_roots_go_but_running_ones_stay() {
        let base =
            std::env::temp_dir().join(format!("lcmd-archive-open-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).unwrap();
        seam::set_base(&base);

        let first = new_open_dir(OsStr::new("a.txt"), 1).unwrap();
        let second = new_open_dir(OsStr::new("a.txt"), 1).unwrap();
        assert_ne!(first, second);
        for dir in [&root(), &first, &second] {
            let mode = std::fs::metadata(dir).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "{dir:?} is {mode:o}");
        }
        std::fs::write(first.join("a.txt"), "a").unwrap();
        assert_eq!(extracted_file(&first), Some(first.join("a.txt")));
        assert_eq!(extracted_file(&second), None);

        // A pre-existing root that others can enter is refused, not adopted.
        let loose = base.join("loose");
        std::fs::create_dir(&loose).unwrap();
        std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(create_private(&loose).is_err());
        let link = base.join("link");
        std::os::unix::fs::symlink(&first, &link).unwrap();
        assert!(create_private(&link).is_err(), "a symlink is not a root");

        let dead = base.join(open_temp::root_name(u32::MAX));
        let running = base.join(open_temp::root_name(1));
        let foreign = base.join("unrelated");
        for dir in [&dead, &running, &foreign] {
            std::fs::create_dir_all(dir.join("000000")).unwrap();
            // Private, as lcmd makes its roots: a folder others can enter is
            // never taken for one of ours.
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        // A stale-looking root that others can enter is not ours: it stays.
        let loose_root = base.join(open_temp::root_name(u32::MAX - 1));
        std::fs::create_dir(&loose_root).unwrap();
        std::fs::set_permissions(&loose_root, std::fs::Permissions::from_mode(0o755)).unwrap();
        remove_stale_roots();
        assert!(!dead.exists(), "the root of a process that ended goes");
        assert!(loose_root.exists(), "a root others can enter is not ours");
        assert!(running.exists(), "the root of a running process stays");
        assert!(
            foreign.exists() && root().exists(),
            "other folders and our own stay"
        );
        remove_own_root();
        assert!(!root().exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// The folders a crashed run leaves on a FAT stick: none is private.
    #[test]
    fn stale_roots_on_a_stick_without_modes_go_but_links_and_foreign_ones_stay() {
        use lcmd_core::open_temp::{DirFacts, FreshFacts, current_uid};

        let stick =
            std::env::temp_dir().join(format!("lcmd-archive-open-stick-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&stick);
        let base = stick.join("open");
        let outside = stick.join("outside");
        let make = |path: &Path, mode| {
            std::fs::create_dir_all(path.join("000000")).unwrap();
            std::fs::write(path.join("000000/a.txt"), "a").unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        make(&outside, 0o755);
        let root = |pid| base.join(open_temp::root_name(pid));
        let (dead, running, own) = (root(u32::MAX), root(1), root(std::process::id()));
        let writable = root(u32::MAX - 1);
        let foreign = base.join("unrelated");
        for dir in [&dead, &running, &own, &foreign] {
            make(dir, 0o755);
        }
        make(&writable, 0o775);
        let link = root(u32::MAX - 2);
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        std::os::unix::fs::symlink(&outside, dead.join("link")).unwrap();

        // Where modes are kept, a root that others can enter is not ours.
        remove_stale_roots_in(&base, FolderCheck::STRICT);
        assert!(dead.exists());

        let loose = DirFacts {
            real_dir: true,
            owner: current_uid(),
            mode: Some(0o755),
        };
        let check = FolderCheck::decide(loose, current_uid(), || {
            Some(FreshFacts {
                dir: loose,
                file_mode: Some(0o755),
            })
        })
        .unwrap();
        remove_stale_roots_in(&base, check);
        assert!(!dead.exists(), "the root of a run that crashed goes");
        for dir in [&running, &own, &foreign, &writable, &link] {
            assert!(dir.exists(), "{dir:?} stays");
        }
        assert!(outside.join("000000/a.txt").exists(), "no link is followed");
        let _ = std::fs::remove_dir_all(&stick);
    }

    #[test]
    #[ignore = "switches portable mode on for the whole process"]
    fn portable_open_dirs_are_in_the_data_folder_and_cleaned_there() {
        use lcmd_core::portable::{Mode, set_for_tests};

        let root_dir =
            std::env::temp_dir().join(format!("lcmd-archive-open-portable-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root_dir);
        let data = root_dir.join("lcmd-data");
        let host = root_dir.join("host");
        std::fs::create_dir_all(&data).unwrap();
        seam::set_base(&host);
        set_for_tests(
            Mode::On {
                program_dir: root_dir.clone(),
                data_dir: data.clone(),
            },
            false,
        );
        let portable = data.join("temp/open");

        let dir = new_open_dir(OsStr::new("a.txt"), 1).unwrap();
        assert!(dir.starts_with(&portable), "{dir:?}");
        assert!(!host.exists(), "nothing on the host");

        // A crash of an earlier run left its root behind.
        let dead = portable.join(open_temp::root_name(u32::MAX));
        create_private(&dead).unwrap();
        remove_stale_roots();
        assert!(!dead.exists() && dir.exists());

        // Folders a crashed run with this process id left are not used again.
        let next = NEXT_DIR.load(Ordering::Relaxed);
        let left = portable
            .join(open_temp::root_name(std::process::id()))
            .join(open_temp::open_dir_name(next));
        std::fs::create_dir(&left).unwrap();
        let fresh = new_open_dir(OsStr::new("a.txt"), 1).unwrap();
        assert!(fresh.starts_with(&portable) && fresh != left, "{fresh:?}");

        // The data folder is open to others though its file system keeps
        // modes: the host's folder, as without portable mode, and it is
        // cleaned at exit too.
        std::fs::set_permissions(&portable, std::fs::Permissions::from_mode(0o755)).unwrap();
        let fallback = new_open_dir(OsStr::new("a.txt"), 1).unwrap();
        assert!(fallback.starts_with(&host), "{fallback:?}");
        remove_own_root();
        assert!(!fallback.exists() && !dir.exists());
        set_for_tests(Mode::Off, false);
        let _ = std::fs::remove_dir_all(&root_dir);
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    /// A process that has ended. The handle in the child keeps its number from
    /// being used again.
    fn ended() -> std::process::Child {
        let mut child = std::process::Command::new("cmd")
            .args(["/c", "exit"])
            .spawn()
            .unwrap();
        child.wait().unwrap();
        child
    }

    #[test]
    fn the_root_of_a_run_that_is_over_goes_at_once_and_no_link_is_followed() {
        let temp =
            std::env::temp_dir().join(format!("lcmd-archive-open-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp);
        let (base, outside) = (temp.join("base"), temp.join("outside"));
        let junction = |link: &Path| {
            let status = std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .arg(link)
                .arg(&outside)
                .status()
                .unwrap();
            assert!(status.success());
        };
        let (over, linked) = (ended(), ended());
        let mut waiting = std::process::Command::new("cmd")
            .args(["/c", "pause"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let root = |pid| base.join(open_temp::root_name(pid));
        let (dead, link) = (root(over.id()), root(linked.id()));
        let running = root(waiting.id());
        let own = root(std::process::id());
        let foreign = base.join("unrelated");
        for dir in [&dead, &running, &own, &foreign, &outside] {
            std::fs::create_dir_all(dir.join("000000")).unwrap();
            std::fs::write(dir.join("000000/a.txt"), "a").unwrap();
        }
        junction(&link);
        junction(&dead.join("link"));

        remove_stale_roots_in(&base, FolderCheck::STRICT);
        assert!(!dead.exists());
        for dir in [&running, &own, &foreign, &link] {
            assert!(dir.symlink_metadata().is_ok(), "{dir:?} stays");
        }
        assert!(outside.join("000000/a.txt").exists(), "no link is followed");

        // Its end is noticed by the next start.
        waiting.kill().unwrap();
        waiting.wait().unwrap();
        remove_stale_roots_in(&base, FolderCheck::STRICT);
        assert!(!running.exists() && own.exists());
        std::fs::remove_dir(&link).unwrap();
        std::fs::remove_dir_all(&temp).unwrap();
    }
}

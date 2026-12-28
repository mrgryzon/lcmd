//! Applying a change to native paths: the walk shared by the backends.
//!
//! On Linux (`linux.rs`) what is changed is opened (`openat` with `O_PATH` and
//! `O_NOFOLLOW`) from the descriptor of its folder, and looked at and changed through
//! its own, so what is put in its place while the job runs is neither followed nor
//! changed. Elsewhere (`portable.rs`)
//! the same walk uses paths and `symlink_metadata`.

use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::i18n::{Fill, gettext, ngettext};
use crate::jobs::{JobError, PauseControl};
use crate::{CancelToken, Location, VfsError};

use super::change::{PermissionChange, Recursion};
use super::mode;
use crate::platform::elevate::helper::HelperError;

#[cfg(target_os = "linux")]
pub(super) mod linux;
#[cfg(any(not(target_os = "linux"), test))]
pub(super) mod portable;

#[cfg(target_os = "linux")]
pub(super) use linux::apply_tree;
#[cfg(target_os = "linux")]
pub(crate) use linux::{Guard, set_open_entry};
#[cfg(not(target_os = "linux"))]
pub(super) use portable::apply_tree;

/// Sets the permission bits of `path` unless it is a symbolic link, which is
/// left alone and never followed (elsewhere than on Linux as far as a check
/// right before can tell).
#[cfg(target_os = "linux")]
pub(crate) fn chmod_no_follow(path: &Path, mode: u32) -> io::Result<()> {
    linux::chmod_no_follow(rustix::fs::CWD, path.as_os_str(), mode)
}

#[cfg(all(unix, not(target_os = "linux")))]
pub(crate) fn chmod_no_follow(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if std::fs::symlink_metadata(path)?.file_type().is_symlink() {
        return Ok(());
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

/// Sets the modification time of `path` itself: a symbolic link put in its
/// place is never followed. The access time stays.
#[cfg(target_os = "linux")]
pub(crate) fn set_modified_no_follow(path: &Path, modified: SystemTime) -> io::Result<()> {
    linux::set_modified_no_follow(rustix::fs::CWD, path.as_os_str(), modified)
}

/// [`set_modified_no_follow`] for `name` in the open folder `directory`.
#[cfg(target_os = "linux")]
pub(crate) fn set_modified_no_follow_at(
    directory: std::os::fd::BorrowedFd<'_>,
    name: &std::ffi::OsStr,
    modified: SystemTime,
) -> io::Result<()> {
    linux::set_modified_no_follow(directory, name, modified)
}

#[cfg(all(unix, not(target_os = "linux")))]
pub(crate) fn set_modified_no_follow(path: &Path, modified: SystemTime) -> io::Result<()> {
    let accessed = std::fs::symlink_metadata(path)?.accessed()?;
    filetime::set_symlink_file_times(
        path,
        filetime::FileTime::from_system_time(accessed),
        filetime::FileTime::from_system_time(modified),
    )
}

#[cfg(windows)]
pub(crate) fn set_modified_no_follow(path: &Path, modified: SystemTime) -> io::Result<()> {
    set_file_modified(&open_entry_for_attributes(path)?, modified)
}

/// Sets the modification time of the open `file`. Windows refuses a time before
/// 1980 on FAT and exFAT: such a file gets the lowest time they store (midnight
/// of 1980-01-01, local time), as it does under Linux.
pub(crate) fn set_file_modified(file: &std::fs::File, modified: SystemTime) -> io::Result<()> {
    let set = |time| file.set_times(std::fs::FileTimes::new().set_modified(time));
    let result = set(modified);
    #[cfg(windows)]
    if let Err(error) = &result {
        use std::time::{Duration, UNIX_EPOCH};
        const INVALID_PARAMETER: i32 = 87;
        const FAT_EPOCH: u64 = 315_532_800;
        const QUARTER: u64 = 15 * 60;
        if error.raw_os_error() == Some(INVALID_PARAMETER)
            && modified < UNIX_EPOCH + Duration::from_secs(FAT_EPOCH + 12 * 3600)
        {
            // Local midnight in any time zone (UTC-12 to UTC+14): the first one
            // that is taken.
            let first = FAT_EPOCH - 14 * 3600;
            let taken = (0..=26 * 4)
                .map(|at| UNIX_EPOCH + Duration::from_secs(first + at * QUARTER))
                .any(|time| set(time).is_ok());
            if taken {
                return Ok(());
            }
        }
    }
    result
}

/// Opens the file or folder `path` itself to set its attributes and times,
/// refusing a symbolic link or junction.
#[cfg(windows)]
pub(crate) fn open_entry_for_attributes(path: &Path) -> io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
    // Folders are opened only with backup semantics.
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    let file = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    if file.metadata()?.file_type().is_symlink() {
        return Err(io::Error::other(gettext("the entry is a link")));
    }
    Ok(file)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NodeKind {
    /// Regular and special files.
    File,
    Dir,
    Symlink,
}

/// The step of a change that failed, for the message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Step {
    Inspect,
    Owner,
    Group,
    Mode,
    Times,
    Attributes,
    List,
    TooDeep,
    /// In the helper: a link of another user's is in the way; the error is its
    /// path ([`HelperError::ForeignLink`]).
    ForeignLink,
    /// In the helper: this may be another user's name for a file that is not
    /// theirs ([`HelperError::ForeignHardLink`]).
    ForeignHardLink,
}

pub(super) struct Walker<'a> {
    pub files: &'a PermissionChange,
    pub folders: &'a PermissionChange,
    pub recursion: Recursion,
    pub cancel: &'a CancelToken,
    pub pause: &'a PauseControl,
    /// Called once per entry when it is done (changed, unchanged or failed).
    pub progress: &'a mut dyn FnMut(&Path),
    pub failures: Vec<AttributeFailure>,
}

impl Walker<'_> {
    /// The change for an entry of `kind`; `top` for a selected entry.
    pub fn change_for(&self, kind: NodeKind, top: bool) -> Option<&PermissionChange> {
        let change = match kind {
            NodeKind::Dir => self.folders,
            NodeKind::File | NodeKind::Symlink => self.files,
        };
        let applies = top
            || match self.recursion {
                Recursion::None => false,
                Recursion::All => true,
                Recursion::FilesOnly => kind != NodeKind::Dir,
                Recursion::FoldersOnly => kind == NodeKind::Dir,
            };
        (applies && !change.is_empty()).then_some(change)
    }

    /// Whether to walk into a folder.
    pub fn descends(&self, top: bool) -> bool {
        !top || self.recursion != Recursion::None
    }

    /// Waits while paused; `false` when cancelled.
    pub fn proceed(&self) -> bool {
        self.pause.wait();
        !self.cancel.is_cancelled()
    }

    pub fn fail(&mut self, path: &Path, step: Step, error: io::Error) {
        self.failures.push(AttributeFailure {
            path: path.to_path_buf(),
            step,
            error,
        });
    }

    pub fn done(&mut self, path: &Path) {
        (self.progress)(path);
    }
}

/// A change that failed on one entry: the step and the system's error. The
/// message is built where it is shown ([`AttributeFailure::message`]), so a
/// change applied by the elevation helper is reported in the user's language.
#[derive(Debug)]
pub struct AttributeFailure {
    pub path: PathBuf,
    pub step: Step,
    pub error: io::Error,
}

impl AttributeFailure {
    /// The user-facing message (sentence case, translated).
    #[must_use]
    pub fn message(&self) -> String {
        message(self.step, &self.error)
    }

    /// The failure as a job error of the entry's local location.
    #[must_use]
    pub fn into_job_error(self) -> JobError {
        JobError {
            message: self.message().into(),
            location: Location::Local(self.path),
        }
    }
}

/// The new permission bits for an entry whose mode is `current`, `None` when they
/// stay (links are never changed).
pub(super) fn new_mode(change: &PermissionChange, kind: NodeKind, current: u32) -> Option<u32> {
    if kind == NodeKind::Symlink || change.mode.is_empty() {
        return None;
    }
    let current = current & mode::PERMISSION_BITS;
    let wanted = change.mode.apply(current) & mode::PERMISSION_BITS;
    (wanted != current).then_some(wanted)
}

/// Whether a folder's change must wait until its contents are done: it takes away
/// read or search permission the folder has now.
pub(super) fn after_contents(change: &PermissionChange, current: u32) -> bool {
    let access = mode::USER_READ
        | mode::USER_EXEC
        | mode::GROUP_READ
        | mode::GROUP_EXEC
        | mode::OTHER_READ
        | mode::OTHER_EXEC;
    let wanted = change.mode.apply(current);
    current & access & !wanted != 0
}

pub(super) fn message(step: Step, error: &io::Error) -> String {
    let denied = error.kind() == io::ErrorKind::PermissionDenied;
    match (step, denied) {
        (Step::ForeignLink, _) => HelperError::ForeignLink(error.to_string()).to_string(),
        (Step::ForeignHardLink, _) => HelperError::ForeignHardLink(error.to_string()).to_string(),
        (Step::Owner, true) => gettext("Only an administrator can change the owner"),
        (Step::Group, true) => {
            gettext("Only the owner can change the group, and only to a group they belong to")
        }
        (Step::Mode, true) => gettext("Only the owner or an administrator can change permissions"),
        (Step::Times, true) => gettext("You do not have permission to change the times"),
        (Step::Attributes, true) => gettext("You do not have permission to change the attributes"),
        (Step::List, true) => gettext("You do not have permission to open this folder"),
        (Step::TooDeep, _) => ngettext(
            "Folders nested deeper than one level were not changed",
            "Folders nested deeper than {n} levels were not changed",
            super::change::MAX_DEPTH as u64,
        ),
        (step, _) => {
            // Translators: {action} is a failed action such as "Changing the owner failed";
            // {reason} is the system's explanation.
            let pattern = gettext("{action}: {reason}");
            let action = match step {
                Step::Inspect => gettext("Reading the attributes failed"),
                Step::Owner => gettext("Changing the owner failed"),
                Step::Group => gettext("Changing the group failed"),
                Step::Mode => gettext("Changing permissions failed"),
                Step::Times => gettext("Changing the times failed"),
                Step::Attributes => gettext("Changing the attributes failed"),
                Step::List | Step::TooDeep | Step::ForeignLink | Step::ForeignHardLink => {
                    gettext("Opening the folder failed")
                }
            };
            pattern.fill(&[("action", &action), ("reason", &describe(error))])
        }
    }
}

/// An I/O error without the "(os error N)" suffix.
fn describe(error: &io::Error) -> String {
    let text = error.to_string();
    match text.rfind(" (os error ") {
        Some(index) => text[..index].to_owned(),
        None => text,
    }
}

/// Entries the job will visit (for progress): the targets and, when recursing, what is
/// inside them, without following links. Unreadable folders count as one.
#[cfg(target_os = "linux")]
pub(super) fn count(
    paths: &[PathBuf],
    recursion: Recursion,
    cancel: &CancelToken,
) -> Result<u64, VfsError> {
    linux::count(paths, recursion, cancel, &linux::Unguarded)
}

/// Entries the job will visit (for progress): the targets and, when recursing, what is
/// inside them, without following links. Unreadable folders count as one.
#[cfg(not(target_os = "linux"))]
pub(super) fn count(
    paths: &[PathBuf],
    recursion: Recursion,
    cancel: &CancelToken,
) -> Result<u64, VfsError> {
    let mut total = 0u64;
    let mut pending: Vec<(PathBuf, usize)> = Vec::new();
    for path in paths {
        total += 1;
        if recursion != Recursion::None
            && std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
        {
            pending.push((path.clone(), 0));
        }
    }
    while let Some((directory, depth)) = pending.pop() {
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            total += 1;
            if depth < super::change::MAX_DEPTH && entry.file_type().is_ok_and(|kind| kind.is_dir())
            {
                pending.push((entry.path(), depth + 1));
            }
        }
    }
    Ok(total)
}

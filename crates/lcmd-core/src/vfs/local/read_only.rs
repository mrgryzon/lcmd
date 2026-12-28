//! The user's own read-only folders (Linux): removing a tree that contains them,
//! and moving one to another folder.
//!
//! [`std::fs::remove_dir_all`] fails with "permission denied" as soon as the tree
//! holds a read-only folder (a Go module cache, an extracted archive, a
//! `chmod -R a-w` copy): the entries of a folder can only be removed while the folder
//! itself is writable. File managers such as Dolphin make such folders writable
//! first. [`remove_tree`] does too when asked to (the trash purge always, a delete
//! job after the user agreed, see [`find_read_only_folder`]); otherwise it removes
//! what it can and reports the rest.
//!
//! How, and what it never does:
//!
//! - Every entry is reached relative to an open descriptor of its parent folder
//!   (`openat`/`statat`/`unlinkat`), and folders are opened with `O_NOFOLLOW` and
//!   checked against the device and inode seen before. A symbolic link is removed as
//!   a link; its target is never opened, listed or changed, and a folder replaced by
//!   a link while the walk runs is not followed.
//! - Only the item and folders below it are made writable (`u+rwx` added to their
//!   mode with `fchmod` on the open folder), and only folders owned by the current
//!   user. A folder of another user is reported, not changed. Files need no change:
//!   removing a file depends on its folder, not on the file's own mode. The folder
//!   the item is in is never changed.
//! - The walk stays on the item's file system: a folder on another device (a mount
//!   point inside the item) is reported, not entered.
//! - What cannot be removed (another user's folder, an immutable file, a folder
//!   nested deeper than [`MAX_DEPTH`]) is reported with its path and a reason; the
//!   rest of the item is still removed.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, Stat};
use rustix::io::Errno;

use crate::i18n::gettext;
use crate::{CancelToken, VfsError};

/// How deep folders are followed below the removed item; deeper ones are reported.
/// Bounds the descriptors open at once (one per level).
pub(crate) const MAX_DEPTH: usize = 256;

/// The effective user ID: whose read-only folders may be made writable.
pub(crate) fn current_user() -> u32 {
    nix::unistd::geteuid().as_raw()
}

/// Why an entry was left.
enum Reason {
    /// A folder of another user that is not writable for us.
    OtherUser,
    /// `EPERM`: an immutable or append-only entry, or a policy that forbids it.
    NotPermitted,
    OtherFileSystem,
    TooDeep,
    /// The folder changed into something else between looking and opening.
    Replaced,
    Io(io::Error),
}

impl Reason {
    fn message(&self) -> String {
        match self {
            Self::OtherUser => gettext("The folder belongs to another user and is not writable"),
            Self::NotPermitted => gettext(
                "The system does not allow removing it (it may be immutable or append-only)",
            ),
            Self::OtherFileSystem => {
                gettext("It is on another file system (a mount point inside the item)")
            }
            Self::TooDeep => gettext("The folders are nested too deeply"),
            Self::Replaced => gettext("It was replaced while it was being deleted"),
            Self::Io(error) => error.to_string(),
        }
    }

    fn kind(&self) -> io::ErrorKind {
        match self {
            Self::OtherUser | Self::NotPermitted => io::ErrorKind::PermissionDenied,
            Self::Io(error) => error.kind(),
            Self::OtherFileSystem | Self::TooDeep | Self::Replaced => io::ErrorKind::Other,
        }
    }
}

struct Walk<'a> {
    owner: u32,
    /// Whether the owner's read-only folders are made writable.
    make_writable: bool,
    device: u64,
    /// The first entry left behind.
    first: Option<(PathBuf, Reason)>,
    /// Checked for every entry; each entry removed is reported to it
    /// ([`CancelToken::add_progress`]).
    cancel: &'a CancelToken,
    /// The token was cancelled: the walk stops without reporting anything left.
    cancelled: bool,
}

/// The folder `path` is in, open (`O_PATH`: it need not be readable), its name in
/// it and what it is (not following a link); `None` when it does not exist.
fn open_item(path: &Path) -> Result<Option<(OwnedFd, &OsStr, Stat)>, VfsError> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(VfsError::Unsupported);
    };
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let directory = rustix::fs::open(
        parent,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|error| VfsError::from_io(&parent.display(), error.into()))?;
    match rustix::fs::statat(&directory, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => Ok(Some((directory, name, stat))),
        Err(Errno::NOENT) => Ok(None),
        Err(error) => Err(VfsError::from_io(&path.display(), error.into())),
    }
}

/// Removes `path` and, for a folder, everything in it; see the module
/// documentation. `make_writable`: folders of `owner` that lack `u+rwx` get it
/// (else they are reported as they fail). A missing `path` is no error.
///
/// # Errors
///
/// The first entry that could not be removed, with the reason; the rest is removed.
/// [`VfsError::Cancelled`] when `cancel` stopped the walk (checked for every
/// entry; what is removed stays removed).
pub(crate) fn remove_tree(
    path: &Path,
    owner: u32,
    make_writable: bool,
    cancel: &CancelToken,
) -> Result<(), VfsError> {
    let Some((directory, name, stat)) = open_item(path)? else {
        return Ok(());
    };
    let mut walk = Walk {
        owner,
        make_writable,
        device: stat.st_dev,
        first: None,
        cancel,
        cancelled: false,
    };
    walk.remove(directory.as_fd(), name, path, &stat, 0, false);
    if walk.cancelled {
        return Err(VfsError::Cancelled);
    }
    match walk.first {
        None => Ok(()),
        Some((path, reason)) => Err(VfsError::Io {
            location: path.display().to_string(),
            source: io::Error::new(reason.kind(), reason.message()),
        }),
    }
}

fn is_dir(stat: &Stat) -> bool {
    FileType::from_raw_mode(stat.st_mode) == FileType::Directory
}

fn same(a: &Stat, b: &Stat) -> bool {
    a.st_dev == b.st_dev && a.st_ino == b.st_ino
}

impl Walk<'_> {
    /// Whether the walk must stop; remembered, so every level unwinds at once.
    fn stop(&mut self) -> bool {
        self.cancelled = self.cancelled || self.cancel.is_cancelled();
        self.cancelled
    }

    fn leave(&mut self, path: &Path, reason: Reason) {
        if self.first.is_none() {
            self.first = Some((path.to_path_buf(), reason));
        }
    }

    /// The reason for an error removing or opening an entry of a folder that
    /// `foreign_parent` says is another user's.
    fn reason(error: Errno, foreign_parent: bool) -> Reason {
        match error {
            Errno::ACCESS if foreign_parent => Reason::OtherUser,
            Errno::PERM => Reason::NotPermitted,
            Errno::XDEV | Errno::BUSY => Reason::OtherFileSystem,
            other => Reason::Io(other.into()),
        }
    }

    /// Removes `name` (`stat`, at `path`) from `parent`; whether it is gone.
    /// `foreign_parent`: `parent` is another user's folder.
    fn remove(
        &mut self,
        parent: BorrowedFd<'_>,
        name: &OsStr,
        path: &Path,
        stat: &Stat,
        depth: usize,
        foreign_parent: bool,
    ) -> bool {
        if self.stop() {
            return false;
        }
        if is_dir(stat) {
            if stat.st_dev != self.device {
                self.leave(path, Reason::OtherFileSystem);
                return false;
            }
            if depth > MAX_DEPTH {
                self.leave(path, Reason::TooDeep);
                return false;
            }
            let Some(folder) = self.open_folder(parent, name, path, stat) else {
                return false;
            };
            let foreign = stat.st_uid != self.owner;
            if !self.remove_contents(folder, path, depth, foreign) {
                return false;
            }
        }
        let flags = if is_dir(stat) {
            AtFlags::REMOVEDIR
        } else {
            AtFlags::empty()
        };
        match rustix::fs::unlinkat(parent, name, flags) {
            Ok(()) | Err(Errno::NOENT) => {
                self.cancel.add_progress(1);
                true
            }
            Err(error) => {
                let reason = Self::reason(error, foreign_parent);
                // Another user's folder is the one to name, not the entry in it.
                let at = match reason {
                    Reason::OtherUser => path.parent().unwrap_or(path),
                    _ => path,
                };
                self.leave(at, reason);
                false
            }
        }
    }

    /// Opens the folder `name` of `parent` for listing and removing its entries,
    /// first adding `u+rwx` if it is ours and lacks them. `None` (reported) when
    /// that is not possible or it is no longer the folder `stat` describes.
    fn open_folder(
        &mut self,
        parent: BorrowedFd<'_>,
        name: &OsStr,
        path: &Path,
        stat: &Stat,
    ) -> Option<Dir> {
        let ours = stat.st_uid == self.owner;
        let writable = ours && self.make_writable;
        let open = |flags: OFlags| {
            rustix::fs::openat(
                parent,
                name,
                flags | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
        };
        let checked = |fd: OwnedFd| -> Result<(OwnedFd, Stat), Errno> {
            let opened = rustix::fs::fstat(&fd)?;
            if same(&opened, stat) && is_dir(&opened) {
                Ok((fd, opened))
            } else {
                Err(Errno::STALE)
            }
        };
        let fail = |walk: &mut Self, error: Errno| {
            let reason = match error {
                Errno::STALE | Errno::LOOP | Errno::NOTDIR => Reason::Replaced,
                Errno::ACCESS if !ours => Reason::OtherUser,
                other => Self::reason(other, false),
            };
            walk.leave(path, reason);
            None
        };
        let opened = match open(OFlags::RDONLY).and_then(checked) {
            Ok(opened) => opened,
            // Not even readable (mode 0o000, 0o300): make it so through a descriptor
            // that does not need read access, then open it again.
            Err(Errno::ACCESS) if writable => {
                match open(OFlags::PATH)
                    .and_then(checked)
                    .and_then(|(fd, opened)| add_owner_rights(&fd, &opened))
                    .and_then(|()| open(OFlags::RDONLY))
                    .and_then(checked)
                {
                    Ok(opened) => opened,
                    Err(error) => return fail(self, error),
                }
            }
            Err(error) => return fail(self, error),
        };
        let (fd, opened) = opened;
        if writable
            && opened.st_mode & 0o700 != 0o700
            && let Err(error) = rustix::fs::fchmod(&fd, mode_with_owner_rights(&opened))
        {
            return fail(self, error);
        }
        match Dir::new(fd) {
            Ok(folder) => Some(folder),
            Err(error) => fail(self, error),
        }
    }

    /// Removes everything in `folder`; whether it is empty now.
    fn remove_contents(
        &mut self,
        mut folder: Dir,
        path: &Path,
        depth: usize,
        foreign: bool,
    ) -> bool {
        // The names first: entries are removed while the folder is listed otherwise.
        let mut names: Vec<OsString> = Vec::new();
        while let Some(entry) = folder.read() {
            if self.stop() {
                return false;
            }
            match entry {
                Ok(entry) => {
                    let bytes = entry.file_name().to_bytes();
                    if bytes != b"." && bytes != b".." {
                        names.push(OsStr::from_bytes(bytes).to_owned());
                    }
                }
                Err(error) => {
                    self.leave(path, Reason::Io(error.into()));
                    return false;
                }
            }
        }
        let fd = match folder.fd() {
            Ok(fd) => fd,
            Err(error) => {
                self.leave(path, Reason::Io(error.into()));
                return false;
            }
        };
        let mut empty = true;
        for name in names {
            if self.stop() {
                return false;
            }
            let child = path.join(&name);
            let stat = match rustix::fs::statat(fd, name.as_os_str(), AtFlags::SYMLINK_NOFOLLOW) {
                Ok(stat) => stat,
                Err(Errno::NOENT) => continue,
                Err(error) => {
                    self.leave(&child, Self::reason(error, foreign));
                    empty = false;
                    continue;
                }
            };
            empty &= self.remove(fd, &name, &child, &stat, depth + 1, foreign);
        }
        empty
    }
}

fn mode_with_owner_rights(stat: &Stat) -> Mode {
    Mode::from_raw_mode((stat.st_mode & 0o7777) | 0o700)
}

/// Adds `u+rwx` to the folder open as `fd` (an `O_PATH` descriptor, which `fchmod`
/// refuses): through `/proc/self/fd`, whose entry is the open folder itself, never
/// a path that could be swapped for a link.
fn add_owner_rights(fd: &OwnedFd, stat: &Stat) -> Result<(), Errno> {
    rustix::fs::chmod(proc_fd_path(fd).as_str(), mode_with_owner_rights(stat))
}

/// The first folder of `owner` in the tree `path` (`path` itself included) that
/// lacks `u+rwx`, so that removing the tree needs it made writable; `None` when
/// there is none (or `path` is not a folder). Looks only: nothing is changed. Like
/// [`remove_tree`] it never follows a link, stays on the item's file system and stops
/// at [`MAX_DEPTH`]; folders it cannot read are left to [`remove_tree`] to report.
/// Cheap: only folders are inspected (files are told apart by their directory
/// entry), and the walk ends at the first find. `cancel` is checked for every entry
/// and told about each one met ([`CancelToken::add_progress`]).
///
/// # Errors
///
/// When the folder `path` is in cannot be opened or `path` cannot be inspected;
/// [`VfsError::Cancelled`] when `cancel` stopped the walk.
pub(crate) fn find_read_only_folder(
    path: &Path,
    owner: u32,
    cancel: &CancelToken,
) -> Result<Option<PathBuf>, VfsError> {
    let Some((directory, name, stat)) = open_item(path)? else {
        return Ok(None);
    };
    let found = find_in(
        directory.as_fd(),
        name,
        path,
        &stat,
        &Finder {
            owner,
            device: stat.st_dev,
            cancel,
        },
        0,
    );
    if cancel.is_cancelled() {
        return Err(VfsError::Cancelled);
    }
    Ok(found)
}

/// What a [`find_read_only_folder`] walk keeps the same at every level.
struct Finder<'a> {
    owner: u32,
    device: u64,
    cancel: &'a CancelToken,
}

fn find_in(
    parent: BorrowedFd<'_>,
    name: &OsStr,
    path: &Path,
    stat: &Stat,
    finder: &Finder<'_>,
    depth: usize,
) -> Option<PathBuf> {
    let Finder {
        owner,
        device,
        cancel,
    } = *finder;
    if !is_dir(stat) || stat.st_dev != device || depth > MAX_DEPTH || cancel.is_cancelled() {
        return None;
    }
    if stat.st_uid == owner && stat.st_mode & 0o700 != 0o700 {
        return Some(path.to_path_buf());
    }
    let fd = rustix::fs::openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .ok()?;
    if !rustix::fs::fstat(&fd).is_ok_and(|opened| same(&opened, stat)) {
        return None;
    }
    let mut folder = Dir::new(fd).ok()?;
    let mut folders: Vec<OsString> = Vec::new();
    while let Some(Ok(entry)) = folder.read() {
        if cancel.is_cancelled() {
            return None;
        }
        let bytes = entry.file_name().to_bytes();
        if bytes != b"."
            && bytes != b".."
            && matches!(entry.file_type(), FileType::Directory | FileType::Unknown)
        {
            folders.push(OsStr::from_bytes(bytes).to_owned());
        }
    }
    let fd = folder.fd().ok()?;
    folders.into_iter().find_map(|child| {
        let stat = rustix::fs::statat(fd, child.as_os_str(), AtFlags::SYMLINK_NOFOLLOW).ok()?;
        find_in(fd, &child, &path.join(&child), &stat, finder, depth + 1)
    })
}

/// A folder of the user made movable by [`make_movable`]: gives the folder its mode
/// back when dropped.
pub(crate) struct MovableFolder {
    fd: OwnedFd,
    mode: Mode,
}

impl Drop for MovableFolder {
    fn drop(&mut self) {
        // Best effort: a folder left with u+w is only more open to its own owner.
        let _ = rustix::fs::chmod(proc_fd_path(&self.fd).as_str(), self.mode);
    }
}

/// Adds `u+w` to `path` when it is a folder of `owner` that lacks it, until the
/// returned guard is dropped: Linux needs write access to a folder to move it to
/// another parent (its `..` entry changes), so without this a read-only folder
/// cannot be moved to the trash or restored from it. Hold the guard over the rename.
///
/// The mode is changed and restored through one `O_PATH` descriptor opened without
/// following links, so it is always the same folder; a rename keeps it, so the
/// folder gets its mode back wherever it is then. Anything else (a file, a link,
/// another user's folder, a folder that is writable) is left alone: `None`.
pub(crate) fn make_movable(path: &Path, owner: u32) -> Option<MovableFolder> {
    let fd = rustix::fs::open(
        path,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .ok()?;
    let stat = rustix::fs::fstat(&fd).ok()?;
    if !is_dir(&stat) || stat.st_uid != owner || stat.st_mode & 0o200 != 0 {
        return None;
    }
    let mode = Mode::from_raw_mode(stat.st_mode & 0o7777);
    rustix::fs::chmod(
        proc_fd_path(&fd).as_str(),
        Mode::from_raw_mode((stat.st_mode & 0o7777) | 0o200),
    )
    .ok()?;
    Some(MovableFolder { fd, mode })
}

/// The `/proc/self/fd` entry of `fd`: the open file itself, never a path that could
/// be swapped for a link (`fchmod` refuses `O_PATH` descriptors).
fn proc_fd_path(fd: &OwnedFd) -> String {
    format!("/proc/self/fd/{}", fd.as_raw_fd())
}

#[cfg(test)]
#[path = "read_only_tests.rs"]
mod tests;

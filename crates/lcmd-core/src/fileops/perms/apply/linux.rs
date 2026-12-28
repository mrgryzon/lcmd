//! Linux: what is changed is opened from the descriptor of its folder, never through
//! a symbolic link, and looked at and changed through its own descriptor.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use rustix::fs::{
    AtFlags, CWD, Dir, FileType, Gid, Mode, OFlags, Stat, Timespec, Timestamps, UTIME_OMIT, Uid,
};
use rustix::io::Errno;

use super::{NodeKind, Step, Walker, after_contents, new_mode};
use crate::perms::change::{MAX_DEPTH, PermissionChange, Recursion};
use crate::{CancelToken, VfsError};

/// How the paths of a change are found and what is left alone.
pub(crate) trait Guard {
    /// The open folder of `path` and the name in it.
    fn start(&self, path: &Path) -> Result<(Rc<File>, OsString), (Step, io::Error)>;

    /// Whether to leave alone an entry with `names` names that belongs to the user
    /// `uid`, because of how it may have come into `folder`.
    fn refuses(&self, folder: BorrowedFd<'_>, uid: u32, names: u64) -> io::Result<bool>;
}

/// Paths as they are, with the user's own rights.
pub(super) struct Unguarded;

impl Guard for Unguarded {
    fn start(&self, path: &Path) -> Result<(Rc<File>, OsString), (Step, io::Error)> {
        let (parent, name): (&Path, OsString) = match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) => (
                if parent.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    parent
                },
                name.to_owned(),
            ),
            // `/`, or a path ending in `..`: the folder itself.
            _ => (path, OsString::from(".")),
        };
        let flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC;
        match rustix::fs::open(parent, flags, Mode::empty()) {
            Ok(folder) => Ok((Rc::new(File::from(folder)), name)),
            Err(error) => Err((Step::Inspect, error.into())),
        }
    }

    fn refuses(&self, _: BorrowedFd<'_>, _: u32, _: u64) -> io::Result<bool> {
        Ok(false)
    }
}

/// Applies the walker's changes to `root` and, as it says, to its contents.
pub(in crate::fileops::perms) fn apply_tree(walker: &mut Walker<'_>, root: &Path) {
    apply_tree_guarded(walker, root, &Unguarded);
}

pub(in crate::fileops::perms) fn apply_tree_guarded(
    walker: &mut Walker<'_>,
    root: &Path,
    guard: &dyn Guard,
) {
    match guard.start(root) {
        Ok((folder, name)) => {
            let folder = Folder {
                fd: folder.as_fd(),
                guard,
            };
            visit(walker, folder, &name, root, true, 0);
        }
        Err((step, error)) => {
            walker.fail(root, step, error);
            walker.done(root);
        }
    }
}

/// The open folder that entries are visited from.
#[derive(Clone, Copy)]
struct Folder<'a> {
    fd: BorrowedFd<'a>,
    guard: &'a dyn Guard,
}

fn kind_of(stat: &Stat) -> NodeKind {
    match FileType::from_raw_mode(stat.st_mode) {
        FileType::Directory => NodeKind::Dir,
        FileType::Symlink => NodeKind::Symlink,
        _ => NodeKind::File,
    }
}

fn visit(
    walker: &mut Walker<'_>,
    folder: Folder<'_>,
    name: &OsStr,
    path: &Path,
    top: bool,
    depth: usize,
) {
    if !walker.proceed() {
        return;
    }
    let found = rustix::fs::statat(folder.fd, name, AtFlags::SYMLINK_NOFOLLOW);
    let kind = found.as_ref().map(kind_of);
    if let (Ok(stat), Ok(kind)) = (&found, kind)
        && (kind != NodeKind::Dir || !walker.descends(top))
    {
        // Most items often are as wanted already: only what is to be changed is
        // opened, and looked at again through its descriptor.
        let change = walker.change_for(kind, top);
        if change.is_some_and(|change| alters(change, kind, stat)) {
            change_entry(walker, folder, name, path, top);
        }
        walker.done(path);
        return;
    }
    let (entry, stat) = match found.and_then(|_| open_entry(folder.fd, name)) {
        Ok(opened) => opened,
        Err(error) => {
            walker.fail(path, Step::Inspect, error.into());
            walker.done(path);
            return;
        }
    };
    let kind = kind_of(&stat);
    if kind != NodeKind::Dir {
        walker.fail(path, Step::Inspect, replaced());
        walker.done(path);
        return;
    }
    let change = walker.change_for(kind, top).copied();
    let later = change.filter(|change| after_contents(change, stat.st_mode));
    if let Some(change) = change.filter(|_| later.is_none()) {
        apply_one(walker, entry.as_fd(), path, &stat, kind, &change);
    }
    // One descriptor per level is enough: that of the contents, if they open.
    let mut entry = Some(entry);
    let mut contents = None;
    if depth >= MAX_DEPTH {
        walker.fail(
            path,
            Step::TooDeep,
            io::Error::other(crate::i18n::gettext("too deep")),
        );
    } else {
        match open_contents(folder.fd, name, &stat) {
            Ok(opened) => {
                entry = None;
                walk_contents(walker, contents.insert(opened), folder.guard, path, depth);
            }
            Err(error) => walker.fail(path, Step::List, error.into()),
        }
    }
    if let Some(change) = later {
        let held = match (&entry, &contents) {
            (Some(entry), _) => Ok(entry.as_fd()),
            (None, Some(contents)) => contents.fd(),
            (None, None) => Err(Errno::BADF),
        };
        // The contents did not change the folder's own metadata, but re-read it so
        // the comparison uses the current mode. What has the name now only tells
        // whether to report that the folder is gone from there.
        let current = held.and_then(|held| {
            let named = rustix::fs::statat(folder.fd, name, AtFlags::SYMLINK_NOFOLLOW)?;
            Ok((held, named, rustix::fs::fstat(held)?))
        });
        match current {
            Ok((held, named, current)) if is_same(&named, &current) => {
                apply_one(walker, held, path, &current, kind, &change);
            }
            Ok(_) => walker.fail(path, Step::Inspect, replaced()),
            Err(error) => walker.fail(path, Step::Inspect, error.into()),
        }
    }
    walker.done(path);
}

fn replaced() -> io::Error {
    io::Error::other(crate::i18n::gettext(
        "the folder was replaced while it was changed",
    ))
}

/// Opens the entry `name` in `folder` itself, with no right to read or write it.
fn open_entry(folder: BorrowedFd<'_>, name: &OsStr) -> rustix::io::Result<(OwnedFd, Stat)> {
    let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let entry = rustix::fs::openat(folder, name, flags, Mode::empty())?;
    let stat = rustix::fs::fstat(&entry)?;
    Ok((entry, stat))
}

/// Whether `change` does anything to an entry with the metadata `stat`.
fn alters(change: &PermissionChange, kind: NodeKind, stat: &Stat) -> bool {
    !change.attributes.is_empty()
        || change.owner.is_some_and(|owner| owner != stat.st_uid)
        || change.group.is_some_and(|group| group != stat.st_gid)
        || new_mode(change, kind, stat.st_mode).is_some()
        || change.modified.is_some()
        || change.accessed.is_some()
}

/// Changes an entry whose contents are not visited.
fn change_entry(walker: &mut Walker<'_>, folder: Folder<'_>, name: &OsStr, path: &Path, top: bool) {
    let (entry, stat) = match open_entry(folder.fd, name) {
        Ok(opened) => opened,
        Err(error) => {
            walker.fail(path, Step::Inspect, error.into());
            return;
        }
    };
    let kind = kind_of(&stat);
    let Some(change) = walker.change_for(kind, top).copied() else {
        return;
    };
    // The type of the count depends on the architecture.
    #[allow(clippy::useless_conversion)]
    let names = u64::from(stat.st_nlink);
    match (kind != NodeKind::Dir)
        .then(|| folder.guard.refuses(folder.fd, stat.st_uid, names))
        .transpose()
    {
        Ok(Some(true)) => walker.fail(
            path,
            Step::ForeignHardLink,
            io::Error::other(path.display().to_string()),
        ),
        Ok(_) => apply_one(walker, entry.as_fd(), path, &stat, kind, &change),
        Err(error) => walker.fail(path, Step::Inspect, error),
    }
}

fn is_same(one: &Stat, other: &Stat) -> bool {
    one.st_ino == other.st_ino && one.st_dev == other.st_dev
}

/// Opens the folder `name` in `folder` to list it.
fn open_folder(folder: BorrowedFd<'_>, name: &OsStr) -> rustix::io::Result<OwnedFd> {
    rustix::fs::openat(
        folder,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
}

/// [`open_folder`], if it is still the one with the metadata `stat`.
fn open_contents(folder: BorrowedFd<'_>, name: &OsStr, stat: &Stat) -> rustix::io::Result<Dir> {
    let opened = open_folder(folder, name)?;
    if !is_same(&rustix::fs::fstat(&opened)?, stat) {
        return Err(Errno::NOENT);
    }
    Dir::new(opened)
}

fn walk_contents(
    walker: &mut Walker<'_>,
    contents: &mut Dir,
    guard: &dyn Guard,
    path: &Path,
    depth: usize,
) {
    // Read the names first so the walk below does not hold the iterator across
    // modifications; `Dir` keeps the descriptor the children are opened from.
    let mut names: Vec<OsString> = Vec::new();
    while let Some(entry) = contents.read() {
        match entry {
            Ok(entry) => {
                let bytes = entry.file_name().to_bytes();
                if bytes != b"." && bytes != b".." {
                    names.push(OsStr::from_bytes(bytes).to_owned());
                }
            }
            Err(error) => {
                walker.fail(path, Step::List, error.into());
                break;
            }
        }
    }
    let Ok(fd) = contents.fd() else {
        return;
    };
    for child in names {
        if walker.cancel.is_cancelled() {
            return;
        }
        let child_path = path.join(&child);
        visit(
            walker,
            Folder { fd, guard },
            &child,
            &child_path,
            false,
            depth + 1,
        );
    }
}

/// See [`super::count`].
pub(in crate::fileops::perms) fn count(
    paths: &[PathBuf],
    recursion: Recursion,
    cancel: &CancelToken,
    guard: &dyn Guard,
) -> Result<u64, VfsError> {
    let mut total = 0u64;
    for path in paths {
        total += 1;
        if recursion == Recursion::None {
            continue;
        }
        if let Ok((folder, name)) = guard.start(path) {
            total += count_contents(folder.as_fd(), &name, 0, cancel)?;
        }
    }
    Ok(total)
}

/// The number of entries in the folder `name` in `folder`, at any depth; 0 if it
/// is no folder.
fn count_contents(
    folder: BorrowedFd<'_>,
    name: &OsStr,
    depth: usize,
    cancel: &CancelToken,
) -> Result<u64, VfsError> {
    if cancel.is_cancelled() {
        return Err(VfsError::Cancelled);
    }
    let Ok(mut contents) = open_folder(folder, name).and_then(Dir::new) else {
        return Ok(0);
    };
    let mut total = 0u64;
    let mut unknown = Vec::new();
    let mut folders = Vec::new();
    while let Some(Ok(entry)) = contents.read() {
        let name = entry.file_name().to_bytes();
        if name == b"." || name == b".." {
            continue;
        }
        total += 1;
        if depth < MAX_DEPTH {
            match entry.file_type() {
                FileType::Directory => folders.push(OsStr::from_bytes(name).to_owned()),
                // Not every file system says; opening it as a folder tells.
                FileType::Unknown => unknown.push(OsStr::from_bytes(name).to_owned()),
                _ => {}
            }
        }
    }
    if let Ok(fd) = contents.fd() {
        for folder in folders.iter().chain(&unknown) {
            total += count_contents(fd, folder, depth + 1, cancel)?;
        }
    }
    Ok(total)
}

fn timespec(time: Option<SystemTime>) -> Timespec {
    let Some(time) = time else {
        return Timespec {
            tv_sec: 0,
            tv_nsec: UTIME_OMIT,
        };
    };
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => Timespec {
            tv_sec: i64::try_from(after.as_secs()).unwrap_or(i64::MAX),
            tv_nsec: i64::from(after.subsec_nanos()),
        },
        Err(before) => {
            let before = before.duration();
            let mut seconds = -i64::try_from(before.as_secs()).unwrap_or(i64::MAX);
            let mut nanos = i64::from(before.subsec_nanos());
            if nanos > 0 {
                seconds -= 1;
                nanos = 1_000_000_000 - nanos;
            }
            Timespec {
                tv_sec: seconds,
                tv_nsec: nanos,
            }
        }
    }
}

/// Changes the entry open as `entry` (also with `O_PATH`), whose metadata is `stat`.
fn apply_one(
    walker: &mut Walker<'_>,
    entry: BorrowedFd<'_>,
    path: &Path,
    stat: &Stat,
    kind: NodeKind,
    change: &PermissionChange,
) {
    if !change.attributes.is_empty() {
        // Windows attributes; the job's plan refuses them on Linux file systems.
        walker.fail(path, Step::Attributes, io::ErrorKind::Unsupported.into());
        return;
    }
    let owner = change.owner.filter(|&owner| owner != stat.st_uid);
    let group = change.group.filter(|&group| group != stat.st_gid);
    let mut mode = stat.st_mode;
    if owner.is_some() || group.is_some() {
        let result = rustix::fs::chownat(
            entry,
            "",
            owner.map(Uid::from_raw),
            group.map(Gid::from_raw),
            AtFlags::EMPTY_PATH,
        );
        if let Err(error) = result {
            let step = if owner.is_some() {
                Step::Owner
            } else {
                Step::Group
            };
            walker.fail(path, step, error.into());
            return;
        }
        // chown clears setuid and setgid on executables: start from what is left.
        if kind != NodeKind::Symlink {
            match rustix::fs::fstat(entry) {
                Ok(current) => mode = current.st_mode,
                Err(error) => {
                    walker.fail(path, Step::Inspect, error.into());
                    return;
                }
            }
        }
    }
    if let Some(wanted) = new_mode(change, kind, mode)
        && let Err(error) = crate::fileops::fault::hit(crate::fileops::fault::Point::Chmod, path)
            .and_then(|()| Ok(chmod_open(entry, wanted)?))
    {
        walker.fail(path, Step::Mode, error);
        return;
    }
    if (change.modified.is_some() || change.accessed.is_some())
        && let Err(error) = set_times_open(entry, change.accessed, change.modified)
    {
        walker.fail(path, Step::Times, error.into());
    }
}

/// `/proc/self/fd/N`, which leads to what is open as `entry` and nowhere else.
fn descriptor_path(entry: BorrowedFd<'_>) -> String {
    format!("/proc/self/fd/{}", entry.as_raw_fd())
}

/// Sets the permission bits of what is open as `entry` (also with `O_PATH`, which
/// `fchmod` refuses), not a symbolic link.
fn chmod_open(entry: BorrowedFd<'_>, mode: u32) -> rustix::io::Result<()> {
    rustix::fs::chmod(descriptor_path(entry), Mode::from_raw_mode(mode))
}

/// Sets the given times of what is open as `entry`, a symbolic link too.
fn set_times_open(
    entry: BorrowedFd<'_>,
    accessed: Option<SystemTime>,
    modified: Option<SystemTime>,
) -> rustix::io::Result<()> {
    let times = Timestamps {
        last_access: timespec(accessed),
        last_modification: timespec(modified),
    };
    match rustix::fs::utimensat(entry, "", &times, AtFlags::EMPTY_PATH) {
        // Before Linux 5.8.
        Err(Errno::INVAL) => {
            rustix::fs::utimensat(CWD, descriptor_path(entry), &times, AtFlags::empty())
        }
        result => result,
    }
}

/// Sets the permission bits and the modification time (each when given) of what is
/// open as `entry` (also with `O_PATH`), not a symbolic link.
pub(crate) fn set_open_entry(
    entry: &File,
    mode: Option<u32>,
    modified: Option<SystemTime>,
) -> io::Result<()> {
    if let Some(mode) = mode {
        chmod_open(entry.as_fd(), mode)?;
    }
    if modified.is_some() {
        set_times_open(entry.as_fd(), None, modified)?;
    }
    Ok(())
}

/// Sets the modification time of `name` in `directory`, or of the link that is
/// there.
pub(super) fn set_modified_no_follow(
    directory: BorrowedFd<'_>,
    name: &OsStr,
    modified: SystemTime,
) -> io::Result<()> {
    let times = Timestamps {
        last_access: timespec(None),
        last_modification: timespec(Some(modified)),
    };
    rustix::fs::utimensat(directory, name, &times, AtFlags::SYMLINK_NOFOLLOW)?;
    Ok(())
}

/// Sets the permission bits of `name` in `directory` unless it is a symbolic link.
///
/// Linux has no `lchmod`: the entry is opened with `O_PATH | O_NOFOLLOW` (which
/// opens a link itself, not its target), checked, and changed through its
/// `/proc/self/fd` entry, so a link put in its place meanwhile is not followed.
/// Without `/proc` it falls back to `fchmodat` right after the check.
pub(super) fn chmod_no_follow(
    directory: BorrowedFd<'_>,
    name: &OsStr,
    mode: u32,
) -> io::Result<()> {
    let fd: OwnedFd = rustix::fs::openat(
        directory,
        name,
        OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let stat = rustix::fs::fstat(&fd)?;
    if FileType::from_raw_mode(stat.st_mode) == FileType::Symlink {
        return Ok(());
    }
    match chmod_open(fd.as_fd(), mode) {
        Err(Errno::NOENT) if !Path::new("/proc/self/fd").is_dir() => {
            let mode = Mode::from_raw_mode(mode);
            rustix::fs::chmodat(directory, name, mode, AtFlags::empty())?;
            Ok(())
        }
        result => Ok(result?),
    }
}

//! A move by renaming, on one file system. An item that cannot be renamed
//! because it is in use, or for lack of rights, is never copied instead: the
//! copy would succeed where removing the original fails, and leave the item
//! under both names, a folder split between them. Every other failure (another
//! device above all) is left to the copy.

use std::io;
use std::path::Path;
use std::time::Duration;

use super::replacing;
use crate::fileops::fault::{self, Point};
use crate::jobs::FailureText;
use crate::jobs::{ErrorAction, ItemErrors, JobCtx, VfsErrorCompat};
use crate::{Location, VfsError};

/// What became of a rename.
pub(super) enum InPlace {
    Renamed,
    /// The rename cannot do this, for this reason: copy, then remove the
    /// original.
    CopyInstead(VfsError),
    /// Left as it was, with the reason.
    Skipped(FailureText),
    Cancelled,
    /// Something is there, where nothing was to be.
    Taken,
}

/// How often a refused rename is tried again before asking: a handle that a
/// watcher or a scanner holds is closed within moments.
const ATTEMPTS: u32 = if cfg!(windows) { 10 } else { 1 };
const PAUSE: Duration = Duration::from_millis(30);

/// Renames `src` (a folder when `folder`) with `attempt`, asking what to do
/// when it must not be copied instead.
pub(super) fn rename(
    ctx: &JobCtx,
    src: &Location,
    folder: bool,
    attempt: impl FnMut() -> Result<(), VfsError>,
) -> InPlace {
    rename_over_target(ctx, src, folder, None, false, attempt)
}

/// [`rename`] to `dst`, through a backend that may replace what is there: where
/// nothing is to be (`free`), it is looked at right before. Not on a server,
/// which would be asked once more for every item.
pub(super) fn rename_through(
    ctx: &JobCtx,
    src: &Location,
    folder: bool,
    vfs: &dyn crate::Vfs,
    dst: &Location,
    free: bool,
) -> InPlace {
    let free = free && matches!(dst, Location::Local(_));
    rename_over_target(ctx, src, folder, None, free, || {
        if free && vfs.stat(dst).is_ok() {
            return Err(super::late::taken(dst));
        }
        vfs.rename(src, dst)
    })
}

/// [`rename`] onto `target`, a local path that may be a file to replace;
/// `free`: nothing is to be there.
fn rename_over_target(
    ctx: &JobCtx,
    src: &Location,
    folder: bool,
    target: Option<&Path>,
    free: bool,
    mut attempt: impl FnMut() -> Result<(), VfsError>,
) -> InPlace {
    let mut item = ItemErrors::default();
    let mut tried = 0;
    loop {
        let Err(error) = attempt() else {
            return InPlace::Renamed;
        };
        if free && error.is_already_exists() {
            return InPlace::Taken;
        }
        let Some(refused) = refusal(&error, src, folder) else {
            return InPlace::CopyInstead(error);
        };
        let refused = match target {
            Some(target) => refused.or_target(target),
            None => refused,
        };
        tried += 1;
        if tried < ATTEMPTS {
            std::thread::sleep(PAUSE);
            continue;
        }
        if let Some(end) = ask(ctx, src, &refused, &mut item) {
            return end;
        }
        tried = 0;
    }
}

/// Asks what to do about `error`: `None` to try again.
fn ask(
    ctx: &JobCtx,
    src: &Location,
    error: &VfsErrorCompat,
    item: &mut ItemErrors,
) -> Option<InPlace> {
    match ctx.resolve_error(src.clone(), error, item) {
        ErrorAction::Retry => None,
        ErrorAction::Skip => Some(InPlace::Skipped(ctx.error_text(error))),
        ErrorAction::Abort => Some(InPlace::Cancelled),
    }
}

/// The question about a rename that failed with `error` and must not turn into
/// a copy; `None` when copying is the way.
fn refusal(error: &VfsError, src: &Location, folder: bool) -> Option<VfsErrorCompat> {
    // Windows answers "access denied" for a folder with something open below.
    let held = |denied: bool| denied && cfg!(windows) && folder;
    match error {
        VfsError::PermissionDenied(_) if held(true) => Some(VfsErrorCompat::in_use(src)),
        VfsError::PermissionDenied(_) => Some(VfsErrorCompat::of(error, src)),
        VfsError::Io { source, .. } if is_busy(source) => Some(VfsErrorCompat::in_use(src)),
        VfsError::Io { source, .. } if source.kind() == io::ErrorKind::PermissionDenied => {
            Some(if held(true) {
                VfsErrorCompat::in_use(src)
            } else {
                VfsErrorCompat::of(error, src)
            })
        }
        _ => None,
    }
}

fn is_busy(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::ResourceBusy || crate::error::is_in_use(error)
}

/// [`rename`] of the local item `from` to `to`. A file that is replaced is not
/// given up for one that is not on the disk: a flush that fails is an error of
/// the item, not a reason to copy it instead. `free`: nothing is to be at `to`.
pub(super) fn rename_local(
    ctx: &JobCtx,
    src: &Location,
    folder: bool,
    from: &Path,
    to: &Path,
    free: bool,
) -> InPlace {
    if free {
        return rename_over_target(ctx, src, folder, None, true, || local(from, to, true));
    }
    let mut item = ItemErrors::default();
    // What is moved may have been written a moment ago.
    let held = loop {
        let error = match replacing::prepare(ctx, from, to) {
            Ok(held) => break held,
            Err(VfsError::Cancelled) => return InPlace::Cancelled,
            Err(error) => error,
        };
        let failed = VfsErrorCompat::of(&error, src);
        if let Some(end) = ask(ctx, src, &failed, &mut item) {
            return end;
        }
    };
    let renamed = rename_over_target(ctx, src, folder, Some(to), false, || local(from, to, false));
    if matches!(renamed, InPlace::Renamed) {
        held.done();
    }
    renamed
}

/// [`std::fs::rename`] of a local item.
fn local(from: &Path, to: &Path, free: bool) -> Result<(), VfsError> {
    let renamed = fault::hit(Point::Rename, from).and_then(|()| {
        if free {
            rename_new(from, to)
        } else {
            rename_over(from, to)
        }
    });
    renamed.map_err(|source| VfsError::Io {
        location: from.display().to_string(),
        source,
    })
}

/// Renames `from` to `to`, which fails with "already exists" when anything is
/// there. Where the system or the file system has no such rename, `to` is
/// looked at right before.
pub(crate) fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    let renamed = fault::hit(Point::NoReplace, to).and_then(|()| never_replace(from, to));
    match renamed {
        // "Already exists" too: what was there may be gone again.
        Err(error) if is_unknown(&error) || error.kind() == io::ErrorKind::AlreadyExists => {
            if std::fs::symlink_metadata(to).is_ok() {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            std::fs::rename(from, to)
        }
        renamed => renamed,
    }
}

/// Whether `error` may say that a rename that replaces nothing is not known.
/// `EINVAL` also means other things, which the plain rename then says again.
fn is_unknown(error: &io::Error) -> bool {
    #[cfg(target_os = "linux")]
    if let Some(errno) = rustix::io::Errno::from_io_error(error) {
        use rustix::io::Errno;
        return matches!(errno, Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP);
    }
    error.kind() == io::ErrorKind::Unsupported
}

#[cfg(target_os = "linux")]
fn never_replace(from: &Path, to: &Path) -> io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};

    Ok(renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE)?)
}

/// The call of the standard library always replaces. This one takes neither
/// long paths nor names that are not Unicode.
#[cfg(windows)]
fn never_replace(from: &Path, to: &Path) -> io::Result<()> {
    const LONGEST: usize = 240;
    let plain = |path: &Path| {
        path.to_str()
            .filter(|path| path.encode_utf16().count() < LONGEST && !path.contains('\0'))
            .map(str::to_owned)
    };
    let (Some(from), Some(to)) = (plain(from), plain(to)) else {
        return Err(io::ErrorKind::Unsupported.into());
    };
    // No flag: nothing is replaced, and nothing copied to another drive.
    winsafe::MoveFileEx(&from, Some(&to), winsafe::co::MOVEFILE::default())
        .map_err(|error| io::Error::from_raw_os_error(error.raw().cast_signed()))
}

#[cfg(not(any(windows, target_os = "linux")))]
fn never_replace(_from: &Path, _to: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(not(windows))]
pub(super) fn rename_over(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::rename(from, to)
}

/// Windows does not replace a read-only file: the attribute of the file to be
/// replaced is taken off for the rename, and put back when that still fails.
#[cfg(windows)]
pub(super) fn rename_over(from: &Path, to: &Path) -> io::Result<()> {
    let Err(error) = std::fs::rename(from, to) else {
        return Ok(());
    };
    let read_only = std::fs::symlink_metadata(to)
        .ok()
        .filter(|target| target.is_file() && target.permissions().readonly());
    let Some(target) = read_only else {
        return Err(error);
    };
    let mut writable = target.permissions();
    // Only the Windows attribute: there is no file mode to open up.
    #[allow(clippy::permissions_set_readonly_false)]
    writable.set_readonly(false);
    std::fs::set_permissions(to, writable)?;
    std::fs::rename(from, to).inspect_err(|_| {
        let _ = std::fs::set_permissions(to, target.permissions());
    })
}

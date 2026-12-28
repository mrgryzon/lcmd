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
    rename_over_target(ctx, src, folder, None, attempt)
}

/// [`rename`] onto `target`, a local path that may be a file to replace.
fn rename_over_target(
    ctx: &JobCtx,
    src: &Location,
    folder: bool,
    target: Option<&Path>,
    mut attempt: impl FnMut() -> Result<(), VfsError>,
) -> InPlace {
    let mut item = ItemErrors::default();
    let mut tried = 0;
    loop {
        let Err(error) = attempt() else {
            return InPlace::Renamed;
        };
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
/// the item, not a reason to copy it instead.
pub(super) fn rename_local(
    ctx: &JobCtx,
    src: &Location,
    folder: bool,
    from: &Path,
    to: &Path,
) -> InPlace {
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
    let renamed = rename_over_target(ctx, src, folder, Some(to), || local(from, to));
    if matches!(renamed, InPlace::Renamed) {
        held.done();
    }
    renamed
}

/// [`std::fs::rename`] of a local item.
fn local(from: &Path, to: &Path) -> Result<(), VfsError> {
    let renamed = fault::hit(Point::Rename, from).and_then(|()| rename_over(from, to));
    renamed.map_err(|source| VfsError::Io {
        location: from.display().to_string(),
        source,
    })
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

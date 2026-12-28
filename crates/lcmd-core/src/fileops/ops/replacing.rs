//! What is made sure of before a finished file takes the name of one that is
//! there: a power cut or a pulled stick must not leave the name with neither.
//!
//! A rename says nothing about when the data of the new file reaches the disk.
//! Where the file system puts it there before the rename by itself, nothing is
//! done. Elsewhere the new file is flushed first. A new file that replaces
//! nothing is left to the system.
//!
//! Where there is no journal the rename itself is several writes, in any order:
//! the space of the old file could be marked free on the disk while the name
//! still leads to it. There the old file is held open across the rename, which
//! keeps its space, until the new entry is written; and the file system is
//! synced as a whole once at the end of the job.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use super::durable;
use crate::fileops::fault::{self, Point};
use crate::i18n::{Fill, gettext};
use crate::jobs::FailureText;
use crate::jobs::{JobCtx, JobError, JobPhase};
use crate::{CancelToken, Location, VfsError};

/// What a file system promises about a file renamed over another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
// Windows tells no file system from another.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
enum Guarantee {
    /// The new data is on the disk before the rename is, or nothing is kept
    /// across a power cut anyway.
    Ordered,
    /// The rename is journaled, the data has to be flushed.
    Journaled,
    /// No journal, or nothing is known: flush, and sync at the end.
    Unknown,
}

#[cfg(target_os = "linux")]
fn guarantee(folder: &Path) -> Guarantee {
    // The tests run on whatever holds their folders: they take the longest way.
    if cfg!(test) {
        return Guarantee::Unknown;
    }
    let Ok(stat) = rustix::fs::statfs(folder) else {
        return Guarantee::Unknown;
    };
    #[allow(clippy::cast_sign_loss, clippy::unnecessary_cast)]
    let magic = (stat.f_type as u64) & 0xFFFF_FFFF;
    let ext = || ext_options(folder);
    classify(magic, ext)
}

/// The mount options of the ext file system that holds `folder`, all of them
/// (the mount table leaves out what is the default of the volume).
#[cfg(target_os = "linux")]
fn ext_options(folder: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;

    let device = fs::metadata(folder).ok()?.dev();
    let (major, minor) = (rustix::fs::major(device), rustix::fs::minor(device));
    let link = fs::read_link(format!("/sys/dev/block/{major}:{minor}")).ok()?;
    let name = link.file_name()?.to_str()?;
    fs::read_to_string(format!("/proc/fs/ext4/{name}/options")).ok()
}

/// [`Guarantee`] by the `statfs` type and, for ext2 to ext4, which share one,
/// by the mount options.
///
/// Only two count as ordered:
///
/// * tmpfs and ramfs, which keep nothing across a power cut.
/// * ext3 and ext4 with `data=ordered` (or `data=journal`) and
///   `auto_da_alloc`, both the default: Documentation/admin-guide/ext4.rst of
///   the kernel says that the data blocks of a file renamed over another "are
///   forced to disk before the `rename()` operation is committed" then
///   (`ext4_rename` calls `ext4_alloc_da_blocks`). Without a journal no data
///   mode is set, so none is listed.
///
/// btrfs is flushed although `btrfs_rename` starts writing the new file
/// (`filemap_flush`): it does not wait for it, and the description of its
/// `flushoncommit` option says that buffered writes "may last more than one
/// transaction commit". XFS journals the rename, not the data.
#[cfg(target_os = "linux")]
fn classify(magic: u64, ext_options: impl FnOnce() -> Option<String>) -> Guarantee {
    const TMPFS: u64 = 0x0102_1994;
    const RAMFS: u64 = 0x8584_58F6;
    const XFS: u64 = 0x5846_5342;
    const BTRFS: u64 = 0x9123_683E;
    const EXT: u64 = 0xEF53;
    match magic {
        TMPFS | RAMFS => Guarantee::Ordered,
        XFS | BTRFS => Guarantee::Journaled,
        EXT => {
            let Some(options) = ext_options() else {
                return Guarantee::Unknown;
            };
            let has = |wanted: &str| options.lines().any(|line| line == wanted);
            if has("data=writeback") || (has("noauto_da_alloc") && has("data=ordered")) {
                Guarantee::Journaled
            } else if has("data=ordered") || has("data=journal") {
                Guarantee::Ordered
            } else {
                // ext2, or ext4 made without a journal.
                Guarantee::Unknown
            }
        }
        _ => Guarantee::Unknown,
    }
}

/// Windows promises no order for any of its file systems.
#[cfg(windows)]
fn guarantee(_folder: &Path) -> Guarantee {
    // There is no call that syncs a volume without administrator rights:
    // the flush of each file is what there is.
    Guarantee::Journaled
}

#[cfg(not(any(windows, target_os = "linux")))]
fn guarantee(_folder: &Path) -> Guarantee {
    Guarantee::Unknown
}

/// What has to be done before `new` takes the name `target`: `None` when
/// nothing is replaced or the file system sees to it.
fn needed(target: &Path) -> Option<(Guarantee, &Path)> {
    fs::symlink_metadata(target)
        .is_ok_and(|metadata| metadata.is_file())
        .then_some(())?;
    let folder = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    match guarantee(folder) {
        Guarantee::Ordered => None,
        other => Some((other, folder)),
    }
}

/// Whether there is data of `new` to flush: a link has none.
fn has_data(new: &Path) -> bool {
    fs::symlink_metadata(new).is_ok_and(|metadata| metadata.is_file())
}

/// Puts the data of the file `new` on its disk.
pub(super) fn flush(new: &Path) -> io::Result<()> {
    fault::hit(Point::Flush, new)?;
    flush_file(new)
}

#[cfg(not(windows))]
fn flush_file(path: &Path) -> io::Result<()> {
    let opened = fs::File::open(path).or_else(|error| {
        if error.kind() != io::ErrorKind::PermissionDenied {
            return Err(error);
        }
        fs::OpenOptions::new().write(true).open(path)
    });
    match opened {
        Ok(file) => file.sync_all(),
        // Closed to its owner: its file system is synced instead.
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            let folder = path.parent().unwrap_or(Path::new("."));
            durable::sync_file_system(folder, &mut HashSet::new())
        }
        Err(error) => Err(error),
    }
}

/// Windows flushes only through a handle that may write, which a read-only
/// file does not give: the attribute is taken off meanwhile.
#[cfg(windows)]
fn flush_file(path: &Path) -> io::Result<()> {
    let permissions = fs::metadata(path)?.permissions();
    let read_only = permissions.readonly();
    if read_only {
        let mut writable = permissions.clone();
        // Only the Windows attribute: there is no file mode to open up.
        #[allow(clippy::permissions_set_readonly_false)]
        writable.set_readonly(false);
        fs::set_permissions(path, writable)?;
    }
    let flushed = fs::OpenOptions::new()
        .write(true)
        .open(path)
        .and_then(|file| unless_unknown(file.sync_all()));
    if read_only {
        fs::set_permissions(path, permissions)?;
    }
    flushed
}

/// The result of a flush on Windows. Some network drives and drivers know none:
/// there is nothing to wait for then. Every other error says that the data may not
/// be on the disk.
#[cfg(any(windows, all(test, target_os = "linux")))]
fn unless_unknown(flushed: io::Result<()>) -> io::Result<()> {
    const ERROR_INVALID_FUNCTION: i32 = 1;
    const ERROR_NOT_SUPPORTED: i32 = 50;
    flushed.or_else(|error| match error.raw_os_error() {
        Some(ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED) => Ok(()),
        _ => Err(error),
    })
}

/// Runs `work`, which may block for minutes and cannot be interrupted, so that
/// Cancel still ends the wait: `None` then, and the work goes on by itself. A
/// cancelled job still waits for `grace` from now, for what is soon done.
pub(super) fn unless_cancelled<T: Send + 'static>(
    cancel: &CancelToken,
    grace: Duration,
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> Option<io::Result<T>> {
    let started = Instant::now();
    let (done, waiting) = channel();
    let spawned = std::thread::Builder::new()
        .name("lcmd-sync".to_owned())
        .spawn(move || {
            let _ = done.send(work());
        });
    if let Err(error) = spawned {
        return Some(Err(error));
    }
    loop {
        match waiting.recv_timeout(Duration::from_millis(50)) {
            Ok(result) => return Some(result),
            Err(RecvTimeoutError::Timeout)
                if cancel.is_cancelled() && started.elapsed() >= grace =>
            {
                return None;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                return Some(Err(io::ErrorKind::Other.into()));
            }
        }
    }
}

/// The file being replaced, held until the name of the new one is on the disk.
/// Call [`Replacing::done`] after the rename; dropped without it (the rename
/// failed) it lets the file go.
#[must_use]
pub(crate) struct Replacing(Option<Held>);

struct Held {
    /// Open, so that the file system keeps its space.
    old: fs::File,
    target: PathBuf,
}

impl Replacing {
    const NOTHING: Self = Self(None);

    /// Holds the file at `target`, which is on a file system without a journal
    /// or an unknown one.
    fn hold(target: &Path) -> Self {
        Self(open_to_hold(target).map(|old| Held {
            old,
            target: target.to_path_buf(),
        }))
    }

    /// Writes the new file's entry and its folder to the disk, and only then
    /// lets the old file's space be freed. What fails here is reported by the
    /// sync at the end of the job.
    pub(crate) fn done(self) {
        let Some(Held { old, target }) = self.0 else {
            return;
        };
        if fault::hit(Point::Named, &target).is_ok() {
            // On FAT the size and start of a file are in its entry, which is
            // written when the file is flushed, the names when the folder is.
            let _ = flush_file(&target);
            if let Some(folder) = target.parent() {
                let _ = fs::File::open(folder).and_then(|folder| folder.sync_all());
            }
        }
        drop(old);
    }
}

#[cfg(target_os = "linux")]
fn open_to_hold(target: &Path) -> Option<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;

    // A handle to the file that reads nothing: it needs no right to read.
    let flags = rustix::fs::OFlags::PATH | rustix::fs::OFlags::NOFOLLOW;
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags.bits().cast_signed())
        .open(target)
        .ok()
}

/// Windows would not rename over a file that is open.
#[cfg(not(target_os = "linux"))]
fn open_to_hold(_target: &Path) -> Option<fs::File> {
    None
}

/// Call before the finished file (or link) `new` is renamed to `target` in a
/// job. On an error nothing may be renamed.
pub(super) fn prepare(ctx: &JobCtx, new: &Path, target: &Path) -> Result<Replacing, VfsError> {
    let Some((guarantee, folder)) = needed(target) else {
        return Ok(Replacing::NOTHING);
    };
    if has_data(new) {
        let _phase = ctx.enter_phase(JobPhase::Finishing, &Location::local(target));
        let path = new.to_path_buf();
        unless_cancelled(&ctx.cancel, Duration::ZERO, move || flush(&path))
            .ok_or(VfsError::Cancelled)?
            .map_err(|error| VfsError::from_io(&target.display().to_string(), error))?;
    }
    if guarantee != Guarantee::Unknown {
        return Ok(Replacing::NOTHING);
    }
    ctx.sync_at_end(folder);
    Ok(Replacing::hold(target))
}

/// [`prepare`] where there is no job to sync at the end of: flushes only.
pub(crate) fn flush_before_replacing(new: &Path, target: &Path) -> io::Result<Replacing> {
    let Some((guarantee, _)) = needed(target) else {
        return Ok(Replacing::NOTHING);
    };
    if has_data(new) {
        flush(new)?;
    }
    Ok(if guarantee == Guarantee::Unknown {
        Replacing::hold(target)
    } else {
        Replacing::NOTHING
    })
}

/// Notes that `target` is about to be replaced by something that was flushed
/// already (or has no data).
pub(super) fn note_replacing(ctx: &JobCtx, target: &Path) -> Replacing {
    let Some((Guarantee::Unknown, folder)) = needed(target) else {
        return Replacing::NOTHING;
    };
    ctx.sync_at_end(folder);
    Replacing::hold(target)
}

/// Syncs, once each, the file systems a job replaced files on that have no
/// journal. The report when that fails.
pub(crate) fn settle(ctx: &JobCtx) -> Option<JobError> {
    let folders = ctx.take_sync_at_end();
    let first = folders.first()?.clone();
    let _phase = ctx.enter_phase(JobPhase::Finishing, &Location::local(&first));
    let synced = unless_cancelled(&ctx.cancel, Duration::ZERO, move || {
        let mut done = HashSet::new();
        for folder in &folders {
            fault::hit(Point::Settle, folder)?;
            // A folder that was moved meanwhile: what holds it now.
            let there: PathBuf = folder
                .ancestors()
                .find(|path| path.is_dir())
                .unwrap_or(folder)
                .into();
            durable::sync_file_system(&there, &mut done)?;
        }
        Ok(())
    })?;
    synced.err().map(|error| JobError {
        location: Location::local(first),
        message: FailureText::of_io(&error).map(|error| {
            // Translators: {error} is an error message.
            gettext("The replaced files may not be on the disk yet: {error}")
                .fill(&[("error", &error)])
        }),
    })
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::{Guarantee, classify, io, unless_unknown};

    fn ext(options: &str) -> Guarantee {
        classify(0xEF53, || Some(options.to_owned()))
    }

    /// By the number alone: the kind of error is the same for others.
    #[test]
    fn a_flush_that_the_drive_does_not_know_is_no_error() {
        for code in [1, 50] {
            assert!(unless_unknown(Err(io::Error::from_raw_os_error(code))).is_ok());
        }
        // Access denied, not ready, write fault, device error, disk full.
        for code in [5, 21, 29, 1117, 112] {
            let error = unless_unknown(Err(io::Error::from_raw_os_error(code))).unwrap_err();
            assert_eq!(error.raw_os_error(), Some(code));
        }
        assert!(unless_unknown(Err(io::ErrorKind::Unsupported.into())).is_err());
        assert!(unless_unknown(Ok(())).is_ok());
    }

    #[test]
    fn only_file_systems_that_order_a_rename_are_left_alone() {
        assert_eq!(ext("rw\ndata=ordered\n"), Guarantee::Ordered);
        assert_eq!(ext("rw\ndata=journal\n"), Guarantee::Ordered);
        assert_eq!(ext("rw\ndata=writeback\n"), Guarantee::Journaled);
        assert_eq!(ext("data=ordered\nnoauto_da_alloc\n"), Guarantee::Journaled);
        // No journal, so no data mode.
        assert_eq!(ext("rw\nbarrier\n"), Guarantee::Unknown);
        assert_eq!(classify(0xEF53, || None), Guarantee::Unknown);
        let other = |magic| classify(magic, || None);
        assert_eq!(other(0x0102_1994), Guarantee::Ordered);
        assert_eq!(other(0x5846_5342), Guarantee::Journaled);
        assert_eq!(other(0x9123_683E), Guarantee::Journaled);
        // FAT, exFAT, NTFS, FUSE, overlayfs.
        for magic in [0x4d44, 0x2011_BAB0, 0x7366_746e, 0x6573_5546, 0x794c_7630] {
            assert_eq!(other(magic), Guarantee::Unknown, "{magic:#x}");
        }
    }
}

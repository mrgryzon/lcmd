//! What a move makes sure of before it removes a source it has copied: the
//! copy is on the disk, not only in memory, and the source holds nothing that
//! the copy does not.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use super::replacing;
use crate::fileops::fault::{self, Point};
use crate::i18n::{Fill, gettext};
use crate::jobs::FailureText;
use crate::jobs::{JobCtx, JobError};
use crate::platform::elevate::helper::HelperVfs;
use crate::{CancelToken, Entry, EntryKind, Location, Vfs, VfsError};

/// Making copies durable costs about the same for one source as for many, so
/// sources wait for each other: up to so many, so much, or so long.
const WAITING_SOURCES: usize = 1000;
const WAITING_BYTES: u64 = 256 * 1024 * 1024;
const WAITING_TIME: Duration = Duration::from_secs(5);

/// Whether the sources waiting to be removed have waited enough: `count` of
/// them with `bytes` copied, the first since `first`.
pub(super) fn due(count: usize, bytes: u64, first: Option<Instant>) -> bool {
    count >= WAITING_SOURCES
        || bytes >= WAITING_BYTES
        || first.is_some_and(|since| since.elapsed() >= WAITING_TIME)
}

/// Whether writing `dst` replaces a copy that still waits (`copies`), as of two
/// sources of one name. The source of that copy is removed first: later its copy
/// would not be there as it was written.
pub(super) fn replaces_waiting<'a>(
    ctx: &JobCtx,
    dst: &Location,
    mut copies: impl Iterator<Item = &'a Location>,
) -> bool {
    // Few targets exist: only those are looked for. What the helper wrote may be
    // where this process cannot look.
    matches!(dst, Location::Local(path)
        if ctx.registry.is_elevated() || fs::symlink_metadata(path).is_ok())
        && copies.any(|copy| copy == dst)
}

/// Whether each copied file is flushed on its own: where no call syncs a whole
/// file system (Windows has one for administrators only). The tests do both.
const FLUSHES_FILES: bool = cfg!(any(test, not(target_os = "linux")));

/// How many files are flushed at the same time. A flush mostly waits for the disk,
/// which serves several of them together.
const FLUSHING: usize = 16;

/// What a file looked like when its copy began.
type Stamp = (u64, Option<SystemTime>);

fn stamp(metadata: &fs::Metadata) -> Option<Stamp> {
    metadata
        .is_file()
        .then(|| (metadata.len(), metadata.modified().ok()))
}

/// What was noted of one entry a copy took.
#[derive(Debug)]
struct Noted {
    before: Option<Stamp>,
    /// Where it was copied to, when that is a local path.
    copy: Option<PathBuf>,
}

/// What was noted of one entry that is asked about a copy took: of a server, or
/// a local one in administrator mode.
#[derive(Debug)]
struct Remote {
    /// A folder itself, not a link to one.
    folder: bool,
    /// Size and time of a file, each where the server tells it.
    before: Option<(Option<u64>, Option<SystemTime>)>,
    /// Where it was copied to, when that is a local path.
    copy: Option<PathBuf>,
}

/// The entries a copy took, local ones and those of servers, each with what it
/// looked like before.
#[derive(Debug, Default)]
pub(super) struct Taken {
    local: HashMap<PathBuf, Noted>,
    remote: HashMap<Location, Remote>,
    /// Local entries go through the elevation helper: this process may not see
    /// them, so they are asked about as those of a server are.
    elevated: bool,
    /// The local copies, where each file is flushed ([`FLUSHES_FILES`]).
    copies: Vec<PathBuf>,
}

impl Taken {
    pub(super) fn new(elevated: bool) -> Self {
        Self {
            elevated,
            ..Self::default()
        }
    }

    /// Whether `location` is asked about through its file system.
    pub(super) fn asks(&self, location: &Location) -> bool {
        match location {
            Location::Local(_) => self.elevated,
            Location::Remote { .. } => true,
            _ => false,
        }
    }

    /// The path of `copy` where this process can look at it.
    pub(super) fn seen<'a>(&self, copy: &'a Location) -> Option<&'a Path> {
        match copy {
            Location::Local(path) if !self.elevated => Some(path),
            _ => None,
        }
    }

    /// The state of `path` now, to be noted once it is copied.
    pub(super) fn look(path: &Path) -> Option<Stamp> {
        fs::symlink_metadata(path).ok().as_ref().and_then(stamp)
    }

    pub(super) fn note(&mut self, path: &Path, before: Option<Stamp>, copy: Option<&Path>) {
        let copy = copy.map(Path::to_path_buf);
        self.local
            .insert(path.to_path_buf(), Noted { before, copy });
    }

    /// Notes that `copy` was made, of whatever.
    pub(super) fn note_copy(&mut self, copy: &Location) {
        if FLUSHES_FILES && let Some(path) = self.seen(copy) {
            self.copies.push(path.to_path_buf());
        }
    }

    /// Notes `entry`, which is asked about, as it is before its copy to `copy`.
    pub(super) fn note_remote(&mut self, src: &Location, entry: &Entry, copy: Option<&Path>) {
        let noted = Remote {
            folder: entry.kind == EntryKind::Dir,
            before: (entry.kind == EntryKind::File).then_some((entry.size, entry.modified)),
            copy: copy.map(Path::to_path_buf),
        };
        self.remote.insert(src.clone(), noted);
    }

    /// Removes the copies of `source` that were not finished: only what the copy
    /// wrote, and only while what it was made of is there as it was. Whether all
    /// of it is gone. Sources of servers are not asked about: their copies stay.
    pub(super) fn remove_copies(&self, source: &Location) -> bool {
        let Location::Local(source) = source else {
            return false;
        };
        let mut made: Vec<(&PathBuf, &Noted, &PathBuf)> = self
            .local
            .iter()
            .filter(|(path, _)| path.starts_with(source))
            .filter_map(|(path, noted)| Some((path, noted, noted.copy.as_ref()?)))
            .collect();
        // What is inside first.
        made.sort_by_key(|(.., copy)| std::cmp::Reverse(copy.components().count()));
        let mut all = !made.is_empty();
        for (path, noted, copy) in made {
            all &= remove_copy(path, noted.before, copy);
        }
        all
    }

    /// Why `source` itself, on the file system `vfs`, has to stay.
    pub(super) fn why_kept(
        &self,
        source: &Location,
        vfs: &dyn Vfs,
        cancel: &CancelToken,
    ) -> Option<JobError> {
        match source {
            asked if self.asks(asked) => self.why_remote_kept(asked, vfs, cancel),
            Location::Local(path) => self.why_local_kept(path),
            _ => None,
        }
    }

    /// The reports of the entries of `source` (itself included) that have to
    /// stay. A folder that cannot be listed is one of them. Links are not
    /// followed.
    pub(super) fn kept_in(
        &self,
        source: &Location,
        vfs: &dyn Vfs,
        cancel: &CancelToken,
    ) -> Vec<JobError> {
        let mut kept = match source {
            asked if self.asks(asked) => self.remote_kept_in(asked, vfs, cancel),
            Location::Local(path) => self.local_kept_in(path),
            _ => Vec::new(),
        };
        kept.sort_by_cached_key(|report| report.location.to_string());
        kept
    }

    /// A file of a server is asked about again: it must still have the size and
    /// the time it had. What the server tells neither time is not compared.
    fn why_remote_kept(
        &self,
        source: &Location,
        vfs: &dyn Vfs,
        cancel: &CancelToken,
    ) -> Option<JobError> {
        let Some(entry) = self.remote.get(source) else {
            return Some(kept_changed(source));
        };
        let (size, modified) = entry.before?;
        let now = match vfs.stat_fresh(source, cancel) {
            Ok(now) => now,
            Err(error) if error.is_not_found() => return None,
            Err(error) => return Some(kept_unchecked(source, &error)),
        };
        let size_differs = size.zip(now.size).is_some_and(|(was, is)| was != is);
        let time_differs = modified
            .zip(now.modified)
            .is_some_and(|(was, is)| was != is);
        if now.kind != EntryKind::File || size_differs || time_differs {
            return Some(kept_changed(source));
        }
        let gone = entry.copy.as_ref().is_some_and(|copy| {
            fs::symlink_metadata(copy).map_or(true, |copy| {
                copy.is_file() && size.is_some_and(|len| copy.len() != len)
            })
        });
        gone.then(|| kept_without_copy(source))
    }

    /// Lists the folders again, so that what has come since is seen.
    fn remote_kept_in(
        &self,
        source: &Location,
        vfs: &dyn Vfs,
        cancel: &CancelToken,
    ) -> Vec<JobError> {
        let mut kept = Vec::new();
        let mut open = vec![source.clone()];
        while let Some(location) = open.pop() {
            if !self.remote.get(&location).is_some_and(|entry| entry.folder) {
                kept.extend(self.why_remote_kept(&location, vfs, cancel));
                continue;
            }
            let listed = vfs.read_dir(&location, cancel, &mut |entries| {
                open.extend(entries.into_iter().map(|entry| entry.location));
            });
            match listed {
                Err(error) if !error.is_not_found() => {
                    kept.push(kept_unchecked(&location, &error));
                }
                _ => {}
            }
        }
        kept
    }

    /// Why `path` itself has to stay: it is not as it was copied, or its copy
    /// is not there any more. `None` when it can go (or is gone: then there is
    /// nothing to lose).
    fn why_local_kept(&self, path: &Path) -> Option<JobError> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
            Err(_) => return Some(kept_changed(&Location::local(path))),
        };
        let Some(entry) = self.local.get(path) else {
            return Some(kept_changed(&Location::local(path)));
        };
        if metadata.is_file() && entry.before != stamp(&metadata) {
            return Some(kept_changed(&Location::local(path)));
        }
        let gone = entry.copy.as_ref().is_some_and(|copy| {
            fs::symlink_metadata(copy).map_or(true, |copy| {
                copy.is_file()
                    && metadata.is_file()
                    && entry.before.is_some_and(|(len, _)| copy.len() != len)
            })
        });
        gone.then(|| kept_without_copy(&Location::local(path)))
    }

    fn local_kept_in(&self, source: &Path) -> Vec<JobError> {
        let mut kept = Vec::new();
        let mut open = vec![source.to_path_buf()];
        while let Some(path) = open.pop() {
            if let Some(report) = self.why_local_kept(&path) {
                kept.push(report);
                continue;
            }
            if !fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_dir()) {
                continue;
            }
            let listed = fs::read_dir(&path).and_then(|entries| {
                for entry in entries {
                    open.push(entry?.path());
                }
                Ok(())
            });
            if listed.is_err() {
                kept.push(kept_changed(&Location::local(&path)));
            }
        }
        kept
    }
}

/// Removes `copy` of `source`, unless that is not as `before` or the two are one
/// file. Whether there is nothing left.
fn remove_copy(source: &Path, before: Option<Stamp>, copy: &Path) -> bool {
    let Ok(original) = fs::symlink_metadata(source) else {
        return false;
    };
    let made = match fs::symlink_metadata(copy) {
        Ok(made) => made,
        Err(error) => return error.kind() == io::ErrorKind::NotFound,
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        if (made.dev(), made.ino()) == (original.dev(), original.ino()) {
            return false;
        }
    }
    if made.is_dir() {
        // Only when empty: what someone else put there stays.
        return original.is_dir() && fs::remove_dir(copy).is_ok();
    }
    let same_kind = if made.is_file() {
        original.is_file() && made.len() == original.len()
    } else {
        original.is_symlink()
    };
    if !same_kind || stamp(&original) != before {
        return false;
    }
    if made.is_file() {
        empty(copy, &made);
    }
    fs::remove_file(copy).is_ok()
}

/// Empties the file `copy` before it is removed: removing a file that is being
/// written to a slow drive waits until all of it is there, and an empty one has
/// nothing left to write. A file with another name keeps what it holds.
#[cfg(unix)]
fn empty(copy: &Path, made: &fs::Metadata) {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

    if made.nlink() != 1 {
        return;
    }
    if made.permissions().readonly() {
        let _ = fs::set_permissions(copy, fs::Permissions::from_mode(0o600));
    }
    let no_follow = rustix::fs::OFlags::NOFOLLOW.bits().cast_signed();
    let _ = fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .custom_flags(no_follow)
        .open(copy);
}

#[cfg(not(unix))]
fn empty(_copy: &Path, _made: &fs::Metadata) {}

/// The report of a copy that was not finished when the job was cancelled and
/// is still there.
pub(super) fn unfinished_copy(copy: &Location) -> JobError {
    JobError {
        location: copy.clone(),
        message: gettext(
            "Cancelled before this was written to the disk, so the source was kept. This copy may be incomplete",
        ).into(),
    }
}

/// The report of a source entry that is kept because it is not as it was
/// copied.
fn kept_changed(source: &Location) -> JobError {
    JobError {
        location: source.clone(),
        message: gettext(
            "This changed while it was moved, so the source was kept. The copy may be incomplete",
        )
        .into(),
    }
}

/// The report of a source entry that is kept because its copy is gone.
fn kept_without_copy(source: &Location) -> JobError {
    JobError {
        location: source.clone(),
        message: gettext("The copy is no longer there as it was written, so the source was kept")
            .into(),
    }
}

/// The report of a source of a server that could not be looked at again.
fn kept_unchecked(source: &Location, error: &VfsError) -> JobError {
    let message = FailureText::of(error).map(|error| {
        // Translators: {error} is an error message.
        gettext("The source could not be checked again ({error}), so it was kept")
            .fill(&[("error", &error)])
    });
    JobError {
        location: source.clone(),
        message,
    }
}

/// The report of a source that is kept because its copy could not be written.
pub(super) fn kept_unwritten(source: &Location, error: &io::Error) -> JobError {
    // Translators: {error} is an error message.
    let message = FailureText::of_io(error).map(|error| {
        gettext("The copy could not be written to the disk ({error}), so the source was kept")
            .fill(&[("error", &error)])
    });
    JobError {
        location: source.clone(),
        message,
    }
}

/// Writes what is at (and beside) the local `copies` to their disks: each file
/// system once.
///
/// # Errors
/// The file system could not store something that was written to it.
pub(super) fn make_durable<'a>(copies: impl Iterator<Item = &'a Path>) -> io::Result<()> {
    let mut done = HashSet::new();
    let mut folders = HashSet::new();
    for copy in copies {
        for folder in folders_of(copy) {
            if folders.insert(folder.to_path_buf()) {
                fault::hit(Point::Sync, folder)?;
                sync_file_system(folder, &mut done)?;
            }
        }
    }
    Ok(())
}

/// What tells the file systems `copy` is on: itself, if a folder, and the folder
/// it is in.
fn folders_of(copy: &Path) -> impl Iterator<Item = &Path> {
    fs::symlink_metadata(copy)
        .is_ok_and(|metadata| metadata.is_dir())
        .then_some(copy)
        .into_iter()
        .chain(copy.parent())
}

/// [`make_durable`] of one copy in the elevation helper, which reaches it as `path`
/// and lcmd knows as `shown`; `done` are the file systems written so far.
pub(crate) fn make_durable_in_helper(
    path: &Path,
    shown: &Path,
    done: &mut HashSet<u64>,
) -> io::Result<()> {
    fault::hit(Point::Sync, shown)?;
    for folder in folders_of(path) {
        sync_file_system(folder, done)?;
    }
    Ok(())
}

/// Flushes the files among `copies`, each with the number of the source it belongs
/// to, until `stop` is set. The first error of each source that has one. A copy that
/// is gone is none: its source is looked at before it is removed.
fn flush_files(copies: &[(usize, PathBuf)], stop: &AtomicBool) -> Unwritten {
    let failed = Mutex::new(Unwritten::new());
    let next = AtomicUsize::new(0);
    let work = || {
        while !stop.load(Ordering::Relaxed)
            && let Some((source, copy)) = copies.get(next.fetch_add(1, Ordering::Relaxed))
        {
            if !fs::symlink_metadata(copy).is_ok_and(|metadata| metadata.is_file()) {
                continue;
            }
            match replacing::flush(copy) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    let mut failed = failed.lock().unwrap_or_else(PoisonError::into_inner);
                    failed.entry(*source).or_insert(error);
                }
                _ => {}
            }
        }
    };
    std::thread::scope(|scope| {
        for _ in 1..FLUSHING.min(copies.len()) {
            // Without another thread this one does it all.
            let _ = std::thread::Builder::new().spawn_scoped(scope, work);
        }
        work();
    });
    failed.into_inner().unwrap_or_else(PoisonError::into_inner)
}

/// The sources, by their number in the batch, with a copy that could not be written.
pub(super) type Unwritten = HashMap<usize, io::Error>;

/// Why the copy of the source with this `number` is not on the disk.
pub(super) fn why_unwritten(written: &io::Result<Unwritten>, number: usize) -> Option<&io::Error> {
    match written {
        Ok(unwritten) => unwritten.get(&number),
        Err(error) => Some(error),
    }
}

/// How long a job that was cancelled before the flush began still waits for it:
/// on a fast disk the sources copied before the Cancel are then moved.
const GRACE: Duration = Duration::from_millis(700);

/// [`make_durable`] of the copy of each source and what was noted of it, and the
/// flush of its files where that is needed, that a Cancel ends: `None` then, and the copies may not be
/// on their disks. So also when the Cancel came while it ran, although it
/// finished: no source is removed after it. In administrator mode the helper does
/// it: only that may open every folder.
pub(super) fn make_durable_unless_cancelled<'a>(
    ctx: &JobCtx,
    sources: impl Iterator<Item = (&'a Location, Option<&'a Taken>)>,
) -> Option<io::Result<Unwritten>> {
    let cancel = &ctx.cancel;
    let mut copies = Vec::new();
    let mut files = Vec::new();
    for (number, (copy, taken)) in sources.enumerate() {
        if let Location::Local(path) = copy {
            copies.push(path.clone());
            let noted = taken.into_iter().flat_map(|taken| &taken.copies);
            files.extend(noted.map(|copy| (number, copy.clone())));
        }
    }
    let helper: Option<Arc<HelperVfs>> = ctx.registry.elevation();
    if copies.is_empty() {
        return Some(Ok(Unwritten::new()));
    }
    let before = cancel.is_cancelled();
    let grace = if before { GRACE } else { Duration::ZERO };
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = Arc::clone(&stop);
    let done = replacing::unless_cancelled(cancel, grace, move || {
        match helper {
            Some(helper) => helper.make_durable(&copies)?,
            None => make_durable(copies.iter().map(PathBuf::as_path))?,
        }
        Ok(flush_files(&files, &stopped))
    });
    // Nobody waits for the rest of the files.
    stop.store(true, Ordering::Relaxed);
    let done = done?;
    (before || !cancel.is_cancelled()).then_some(done)
}

#[cfg(target_os = "linux")]
pub(super) fn sync_file_system(folder: &Path, done: &mut HashSet<u64>) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    let device = fs::metadata(folder)?.dev();
    if done.contains(&device) {
        return Ok(());
    }
    match fs::File::open(folder) {
        Ok(folder) => rustix::fs::syncfs(folder)?,
        // A folder that may be written but not read: one above it on the same file
        // system does as well. Without any, everything is synced, which tells no
        // errors.
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            let above = folder
                .ancestors()
                .skip(1)
                .take_while(|above| fs::metadata(above).is_ok_and(|above| above.dev() == device))
                .find_map(|above| fs::File::open(above).ok());
            match above {
                Some(above) => rustix::fs::syncfs(above)?,
                None => rustix::fs::sync(),
            }
        }
        Err(error) => return Err(error),
    }
    done.insert(device);
    Ok(())
}

/// Elsewhere there is no one call for it: see [`FLUSHES_FILES`].
#[cfg(not(target_os = "linux"))]
#[allow(clippy::unnecessary_wraps)]
pub(super) fn sync_file_system(_folder: &Path, _done: &mut HashSet<u64>) -> io::Result<()> {
    Ok(())
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt as _;

    #[test]
    fn a_file_that_cannot_be_flushed_is_told_by_its_source_and_read_only_ones_stay_so() {
        let dir = tempfile::tempdir().unwrap();
        let copies: Vec<_> = ["free", "locked", "read-only", "gone"]
            .iter()
            .map(|name| dir.path().join(name))
            .enumerate()
            .collect();
        for (_, copy) in &copies[..3] {
            fs::write(copy, "copy").unwrap();
        }
        let mut permissions = fs::metadata(&copies[2].1).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&copies[2].1, permissions).unwrap();
        // Another program that lets nobody write.
        let _open = fs::File::options()
            .read(true)
            .share_mode(1)
            .open(&copies[1].1)
            .unwrap();
        let unwritten = flush_files(&copies, &AtomicBool::new(false));
        assert_eq!(unwritten.keys().collect::<Vec<_>>(), [&1], "{unwritten:?}");
        let read_only = fs::metadata(&copies[2].1).unwrap().permissions();
        assert!(read_only.readonly());
    }
}

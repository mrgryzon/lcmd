//! Recursive folder sizing for the panels ("Space on a folder"), and the
//! bounded background pool that runs it.
//!
//! Semantics: the sum of the apparent sizes of every non-directory entry below
//! the folder, exactly as `calculate_directory_size` (the Properties dialog)
//! counts them. Symbolic links are listed by the VFS as links and are never
//! followed, so a link to a directory contributes only its own size. The walk
//! goes through the [`Vfs`] it is given, so it works inside archives and on
//! remote locations; it does not stop at file-system boundaries and does not
//! deduplicate hard links, because [`Entry`](crate::Entry) carries neither a
//! device nor an inode. A subfolder that cannot be listed does not fail the
//! walk: it is skipped and the result is flagged [`FolderSize::incomplete`].

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::SystemTime;

use crate::{CancelToken, Location, Vfs, VfsError};

/// Total of a folder (or the partial total while it is being walked).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FolderSize {
    pub bytes: u64,
    pub files: u64,
    pub directories: u64,
    /// Some subfolder could not be listed, so `bytes` is a lower bound.
    pub incomplete: bool,
}

/// Whether a size computed for a folder is still valid when the listing shows
/// the folder with another modification time than the walk started with.
///
/// A folder's own time moves when an entry is added, removed or renamed in it,
/// and such a change happens after the walk started. NTFS also lets the time a
/// parent lists for a folder catch up late with a change made *before* the
/// walk, so a time that moved to a moment not after `walk_started` is that
/// catch-up and the size stays. `local` says that the times come from this
/// machine's clock and file system; for anything else (a server with its own
/// clock, an archive) any move drops the size.
#[must_use]
pub fn size_survives_listing(
    measured_modified: Option<SystemTime>,
    listed_modified: Option<SystemTime>,
    walk_started: SystemTime,
    local: bool,
) -> bool {
    if measured_modified == listed_modified {
        return true;
    }
    local && listed_modified.is_some_and(|listed| listed <= walk_started)
}

/// Walks `root` and returns its total. `progress` sees the running total after
/// every batch of entries. A failure to list `root` itself is an error; one to
/// list a nested folder only marks the result incomplete. `Cancelled` is
/// returned as soon as `cancel` fires (checked per directory and per batch).
pub fn measure_folder(
    vfs: &dyn Vfs,
    root: &Location,
    cancel: &CancelToken,
    progress: &mut dyn FnMut(&FolderSize),
) -> Result<FolderSize, VfsError> {
    let mut total = FolderSize::default();
    let mut pending = vec![root.clone()];
    let mut first = true;
    while let Some(directory) = pending.pop() {
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        let result = vfs.read_dir(&directory, cancel, &mut |entries| {
            for entry in entries {
                if entry.is_dir() {
                    total.directories = total.directories.saturating_add(1);
                    pending.push(entry.location);
                } else {
                    total.files = total.files.saturating_add(1);
                    total.bytes = total.bytes.saturating_add(entry.size.unwrap_or_default());
                }
            }
            progress(&total);
        });
        match result {
            Ok(()) => {}
            Err(VfsError::Cancelled) => return Err(VfsError::Cancelled),
            Err(error) if first => return Err(error),
            Err(_) => total.incomplete = true,
        }
        first = false;
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
    }
    progress(&total);
    Ok(total)
}

/// What a worker reports for one submitted job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SizeUpdate {
    Progress(FolderSize),
    Done(Result<FolderSize, String>),
}

struct Job {
    ticket: u64,
    epoch: u64,
    vfs: Arc<dyn Vfs>,
    root: Location,
    cancel: CancelToken,
}

#[derive(Default)]
struct PoolState {
    queue: VecDeque<Job>,
    updates: Vec<(u64, SizeUpdate)>,
    workers: usize,
    /// Jobs submitted and not yet finished (queued or running).
    unfinished: usize,
    epoch: u64,
    next_ticket: u64,
}

struct Shared {
    state: Mutex<PoolState>,
    idle: Condvar,
}

fn lock(shared: &Shared) -> MutexGuard<'_, PoolState> {
    shared.state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A bounded pool of background workers that measure folders. Never blocks the
/// caller; results are collected with [`drain`](Self::drain). Dropping the pool
/// (or [`cancel_all`](Self::cancel_all)) cancels queued and running jobs.
pub struct FolderSizePool {
    shared: Arc<Shared>,
    cancel: CancelToken,
    max_workers: usize,
}

impl FolderSizePool {
    pub fn new(max_workers: usize) -> Self {
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(PoolState::default()),
                idle: Condvar::new(),
            }),
            cancel: CancelToken::default(),
            max_workers: max_workers.max(1),
        }
    }

    /// Queues a job and returns its ticket.
    ///
    /// # Panics
    /// Panics if a worker thread cannot be spawned.
    pub fn submit(&self, vfs: Arc<dyn Vfs>, root: Location) -> u64 {
        let mut state = lock(&self.shared);
        let ticket = state.next_ticket;
        state.next_ticket += 1;
        state.unfinished += 1;
        let epoch = state.epoch;
        state.queue.push_back(Job {
            ticket,
            epoch,
            vfs,
            root,
            cancel: self.cancel.child(),
        });
        if state.workers < self.max_workers {
            state.workers += 1;
            let shared = self.shared.clone();
            thread::Builder::new()
                .name("folder-size".into())
                .spawn(move || worker(&shared))
                .expect("spawn folder-size worker");
        }
        ticket
    }

    /// Takes the updates reported since the last call, in order.
    pub fn drain(&self) -> Vec<(u64, SizeUpdate)> {
        std::mem::take(&mut lock(&self.shared).updates)
    }

    /// Cancels every queued and running job; their updates are discarded.
    /// The pool stays usable for new jobs.
    pub fn cancel_all(&mut self) {
        self.cancel.cancel();
        self.cancel = CancelToken::default();
        let mut state = lock(&self.shared);
        state.epoch += 1;
        let dropped = state.queue.len();
        state.queue.clear();
        state.unfinished -= dropped;
        state.updates.clear();
    }

    /// Jobs submitted and not yet finished (queued, running, or winding down
    /// after a cancellation).
    pub fn unfinished(&self) -> usize {
        lock(&self.shared).unfinished
    }

    /// Whether every job is over and every update has been taken: a poller can
    /// stop. Both are read at once, so a job that finishes after a
    /// [`drain`](Self::drain) is not missed.
    pub fn is_drained(&self) -> bool {
        let state = lock(&self.shared);
        state.unfinished == 0 && state.updates.is_empty()
    }

    /// Worker threads that are still alive.
    pub fn workers(&self) -> usize {
        lock(&self.shared).workers
    }

    /// Blocks until no job is unfinished; for tests and shutdown paths.
    pub fn wait_idle(&self, timeout: std::time::Duration) -> bool {
        let state = lock(&self.shared);
        let (state, _) = self
            .shared
            .idle
            .wait_timeout_while(state, timeout, |state| {
                state.unfinished > 0 || state.workers > 0
            })
            .unwrap_or_else(PoisonError::into_inner);
        state.unfinished == 0 && state.workers == 0
    }
}

impl Drop for FolderSizePool {
    fn drop(&mut self) {
        self.cancel_all();
    }
}

fn worker(shared: &Arc<Shared>) {
    loop {
        let job = {
            let mut state = lock(shared);
            let Some(job) = state.queue.pop_front() else {
                state.workers -= 1;
                shared.idle.notify_all();
                return;
            };
            job
        };
        let mut last = std::time::Instant::now();
        let result = measure_folder(job.vfs.as_ref(), &job.root, &job.cancel, &mut |size| {
            // Throttle: the UI polls a few times a second.
            if last.elapsed() >= std::time::Duration::from_millis(40) {
                last = std::time::Instant::now();
                let mut state = lock(shared);
                if state.epoch == job.epoch {
                    state
                        .updates
                        .push((job.ticket, SizeUpdate::Progress(*size)));
                }
            }
        });
        let mut state = lock(shared);
        state.unfinished -= 1;
        if state.epoch == job.epoch && !matches!(result, Err(VfsError::Cancelled)) {
            let done = result.map_err(|error| error.to_string());
            state.updates.push((job.ticket, SizeUpdate::Done(done)));
        }
        shared.idle.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{Duration, Instant};

    fn local() -> Arc<dyn Vfs> {
        Arc::new(crate::LocalVfs)
    }

    fn fixture() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("a/b/c")).unwrap();
        fs::write(root.path().join("top"), vec![0; 10]).unwrap();
        fs::write(root.path().join("a/one"), vec![0; 100]).unwrap();
        fs::write(root.path().join("a/b/two"), vec![0; 1000]).unwrap();
        fs::write(root.path().join("a/b/c/three"), vec![0; 10_000]).unwrap();
        root
    }

    fn measure(path: &std::path::Path) -> Result<FolderSize, VfsError> {
        measure_folder(
            &crate::LocalVfs,
            &Location::local(path),
            &CancelToken::default(),
            &mut |_| {},
        )
    }

    #[test]
    fn sums_nested_files() {
        let root = fixture();
        let size = measure(root.path()).unwrap();
        assert_eq!(size.bytes, 11_110);
        assert_eq!(size.files, 4);
        assert_eq!(size.directories, 3);
        assert!(!size.incomplete);
        assert_eq!(measure(&root.path().join("a/b")).unwrap().bytes, 11_000);
        assert_eq!(measure(&root.path().join("a/b/c")).unwrap().bytes, 10_000);
    }

    #[test]
    fn matches_the_properties_calculation() {
        let root = fixture();
        let location = Location::local(root.path());
        let properties =
            crate::calculate_directory_size(&crate::LocalVfs, &location, &CancelToken::default())
                .unwrap();
        let size = measure(root.path()).unwrap();
        assert_eq!(
            (size.bytes, size.files, size.directories + 1), // Properties counts the root too
            (properties.bytes, properties.files, properties.directories)
        );
    }

    #[cfg(unix)]
    #[test]
    fn symbolic_links_are_not_followed() {
        let root = fixture();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("big"), vec![0; 1_000_000]).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("a/link-dir")).unwrap();
        std::os::unix::fs::symlink(root.path(), root.path().join("a/b/loop")).unwrap();
        std::os::unix::fs::symlink("top", root.path().join("link-file")).unwrap();
        let size = measure(root.path()).unwrap();
        // The links count with their own (tiny) size, never with the target's.
        assert!(
            (11_110..11_110 + 1000).contains(&size.bytes),
            "{}",
            size.bytes
        );
        assert_eq!(size.directories, 3);
        assert!(!size.incomplete);
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_subfolder_gives_a_partial_total_marked_incomplete() {
        use std::os::unix::fs::PermissionsExt;
        let root = fixture();
        let locked = root.path().join("a/b/c");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let readable = fs::read_dir(&locked).is_ok(); // running as root
        let size = measure(root.path());
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        let size = size.unwrap();
        if readable {
            assert_eq!(size.bytes, 11_110);
            assert!(!size.incomplete);
        } else {
            assert_eq!(size.bytes, 1_110);
            assert!(size.incomplete);
        }
    }

    #[test]
    fn a_missing_root_is_an_error() {
        let root = tempfile::tempdir().unwrap();
        assert!(measure(&root.path().join("nope")).is_err());
    }

    /// A VFS with an endless tree whose listings are slow.
    struct EndlessVfs {
        listings: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl Vfs for EndlessVfs {
        fn capabilities(&self) -> crate::VfsCaps {
            crate::VfsCaps::READ
        }
        fn read_dir(
            &self,
            location: &Location,
            cancel: &CancelToken,
            sink: &mut dyn FnMut(Vec<crate::Entry>),
        ) -> Result<(), VfsError> {
            self.listings
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            for _ in 0..5 {
                if cancel.is_cancelled() {
                    return Err(VfsError::Cancelled);
                }
                thread::sleep(Duration::from_millis(10));
            }
            let Location::Local(path) = location else {
                return Err(VfsError::Unsupported);
            };
            let entry = |name: &str, kind: crate::EntryKind, size| crate::Entry {
                name: name.into(),
                location: Location::local(path.join(name)),
                kind,
                size: Some(size),
                modified: None,
                created: None,
                attrs: crate::Attrs::default(),
                content_type: None,
                extra: crate::Properties::default(),
            };
            sink(vec![
                entry("d", crate::EntryKind::Dir, 0),
                entry("f", crate::EntryKind::File, 1),
            ]);
            Ok(())
        }
        fn stat(&self, _: &Location) -> Result<crate::Entry, VfsError> {
            Err(VfsError::Unsupported)
        }
        fn open_read(&self, _: &Location) -> Result<Box<dyn crate::ReadSeek + Send>, VfsError> {
            Err(VfsError::Unsupported)
        }
        fn open_write(
            &self,
            _: &Location,
            _: crate::WriteOpts,
        ) -> Result<Box<dyn std::io::Write + Send>, VfsError> {
            Err(VfsError::Unsupported)
        }
        fn create_dir(&self, _: &Location) -> Result<(), VfsError> {
            Err(VfsError::Unsupported)
        }
        fn remove(&self, _: &Location, _: bool) -> Result<(), VfsError> {
            Err(VfsError::Unsupported)
        }
        fn rename(&self, _: &Location, _: &Location) -> Result<(), VfsError> {
            Err(VfsError::Unsupported)
        }
    }

    #[test]
    fn cancellation_stops_an_endless_walk_promptly() {
        let listings = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut pool = FolderSizePool::new(2);
        for _ in 0..5 {
            pool.submit(
                Arc::new(EndlessVfs {
                    listings: listings.clone(),
                }),
                Location::local("/endless"),
            );
        }
        thread::sleep(Duration::from_millis(150));
        assert_eq!(pool.workers(), 2, "concurrency is bounded");
        assert_eq!(pool.unfinished(), 5);
        let started = Instant::now();
        pool.cancel_all();
        assert!(pool.wait_idle(Duration::from_secs(60)));
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "{:?}",
            started.elapsed()
        );
        let seen = listings.load(std::sync::atomic::Ordering::SeqCst);
        thread::sleep(Duration::from_millis(200));
        assert_eq!(
            listings.load(std::sync::atomic::Ordering::SeqCst),
            seen,
            "no listing starts after cancellation"
        );
        assert!(pool.drain().is_empty(), "cancelled work reports nothing");
        assert_eq!((pool.unfinished(), pool.workers()), (0, 0));
    }

    #[test]
    fn dropping_the_pool_cancels_running_work() {
        let listings = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let pool = FolderSizePool::new(1);
        pool.submit(
            Arc::new(EndlessVfs {
                listings: listings.clone(),
            }),
            Location::local("/endless"),
        );
        thread::sleep(Duration::from_millis(80));
        let shared = pool.shared.clone();
        drop(pool);
        let deadline = Instant::now() + Duration::from_secs(60);
        while lock(&shared).workers > 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(lock(&shared).workers, 0);
    }

    #[test]
    fn a_size_survives_a_time_that_caught_up_but_not_a_later_change() {
        use std::time::Duration;
        let started = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
        let at = |seconds| Some(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds));
        // Unchanged.
        assert!(size_survives_listing(at(900), at(900), started, true));
        assert!(size_survives_listing(None, None, started, false));
        // NTFS: the listed time caught up with a change made before the walk.
        assert!(size_survives_listing(at(900), at(990), started, true));
        assert!(size_survives_listing(at(900), at(1000), started, true));
        // A change after the walk started drops the size.
        assert!(!size_survives_listing(at(900), at(1001), started, true));
        // So does a time that disappeared, and any move on a foreign clock.
        assert!(!size_survives_listing(at(900), None, started, true));
        assert!(!size_survives_listing(at(900), at(990), started, false));
    }

    #[test]
    fn the_pool_is_not_drained_while_a_result_waits_to_be_taken() {
        let root = fixture();
        let pool = FolderSizePool::new(1);
        assert!(pool.is_drained());
        pool.submit(local(), Location::local(root.path()));
        assert!(pool.wait_idle(Duration::from_secs(60)));
        // The job is over and its worker gone, but nobody has its result yet.
        assert!(!pool.is_drained());
        assert!(matches!(
            pool.drain().last(),
            Some((_, SizeUpdate::Done(Ok(_))))
        ));
        assert!(pool.is_drained());
    }

    #[test]
    fn pool_reports_totals_for_many_folders() {
        let root = fixture();
        let pool = FolderSizePool::new(3);
        let tickets: Vec<_> = ["", "a", "a/b", "a/b/c"]
            .iter()
            .map(|sub| pool.submit(local(), Location::local(root.path().join(sub))))
            .collect();
        assert!(pool.wait_idle(Duration::from_secs(60)));
        let done: std::collections::HashMap<_, _> = pool
            .drain()
            .into_iter()
            .filter_map(|(ticket, update)| match update {
                SizeUpdate::Done(Ok(size)) => Some((ticket, size.bytes)),
                _ => None,
            })
            .collect();
        let bytes: Vec<_> = tickets.iter().map(|t| done[t]).collect();
        assert_eq!(bytes, [11_110, 11_100, 11_000, 10_000]);
    }
}

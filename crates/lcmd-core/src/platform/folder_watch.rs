//! What has to be watched besides a shown folder, so that the folder being
//! renamed, moved or removed is noticed.
//!
//! A watcher of the folder itself does not say everything. On Linux inotify
//! reports the folder being renamed, but nothing when a folder above it is:
//! each of those is watched for being moved ([`ancestors`]). On Windows
//! `ReadDirectoryChangesW` says nothing when the watched folder itself is
//! renamed: its parent is watched for the folder's name ([`names_folder`]).
//!
//! On Windows a watched folder also holds every folder above it: none of them
//! can be renamed while the watcher is open. The application [`register`]s its
//! watchers, and a job that renames, moves or removes a folder closes those at
//! and below it for its duration ([`release_below`]). A folder shown through a
//! junction or a symbolic link holds the folders above its real place.

use std::any::Any;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use crate::Location;

/// How long [`release_below`] gives the system to close what was let go.
const CLOSING: Duration = Duration::from_millis(100);

/// The first wait before a folder whose watch ended is watched again.
const FIRST_RETRY: Duration = Duration::from_secs(1);
/// The longest wait between two tries.
const LONGEST_RETRY: Duration = Duration::from_secs(60);
/// A watch that lasted this long after a retry was a good one: the next end
/// starts the waits over.
const STEADY: Duration = Duration::from_secs(120);

static WATCHES: Mutex<Vec<Weak<Watch>>> = Mutex::new(Vec::new());
static ENDED: Mutex<Vec<Ended>> = Mutex::new(Vec::new());

/// A folder whose watch ended not long ago.
struct Ended {
    folder: PathBuf,
    waited: Duration,
    at: Instant,
}

/// How long to wait before watching `folder` again, its watch having ended with
/// an error (or a try having failed) at `now`. The waits double up to a minute,
/// so a folder that cannot be watched is never tried in a tight loop.
#[must_use]
pub fn retry_delay(folder: &Path, now: Instant) -> Duration {
    let mut ended = locked(&ENDED);
    ended.retain(|other| now.saturating_duration_since(other.at) < other.waited + STEADY);
    if let Some(known) = ended.iter_mut().find(|other| other.folder == folder) {
        known.waited = (known.waited * 2).min(LONGEST_RETRY);
        known.at = now;
        return known.waited;
    }
    ended.push(Ended {
        folder: folder.to_path_buf(),
        waited: FIRST_RETRY,
        at: now,
    });
    FIRST_RETRY
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A registered watcher of a shown folder; dropping it closes the watcher.
pub struct Watch {
    folder: PathBuf,
    /// `folder` with its links resolved.
    real: Option<PathBuf>,
    state: Mutex<State>,
    restore: Box<dyn Fn() + Send + Sync>,
}

struct State {
    watcher: Option<Box<dyn Any + Send>>,
    /// The jobs that have it closed.
    releases: usize,
}

/// Registers `watcher` of `folder`. `restore` watches the folder again, or
/// looks at what became of it, once a job that closed the watcher has ended.
/// Reads the disk, so not for the main thread.
pub fn register(
    folder: PathBuf,
    handle: Box<dyn Any + Send>,
    restore: impl Fn() + Send + Sync + 'static,
) -> Arc<Watch> {
    let registered = Arc::new(Watch {
        real: std::fs::canonicalize(&folder).ok(),
        folder,
        state: Mutex::new(State {
            watcher: Some(handle),
            releases: 0,
        }),
        restore: Box::new(restore),
    });
    let mut watches = locked(&WATCHES);
    watches.retain(|other| other.strong_count() > 0);
    watches.push(Arc::downgrade(&registered));
    registered
}

/// The watchers closed by [`release_below`]; dropping this restores them.
#[must_use]
pub struct Released(Vec<Arc<Watch>>);

/// Closes the registered watchers of folders at or below any of `paths`, on
/// the calling thread (a job's: closing one may wait for a slow disk).
pub fn release_below(paths: &[PathBuf]) -> Released {
    let mut affected: Vec<Arc<Watch>> = locked(&WATCHES).iter().filter_map(Weak::upgrade).collect();
    // Without watches, as on Linux, the disk is not read.
    if !affected.is_empty() {
        let real: Vec<PathBuf> = paths
            .iter()
            .filter_map(|path| std::fs::canonicalize(path).ok())
            .collect();
        let below = |folder: &Path, paths: &[PathBuf]| {
            paths
                .iter()
                .any(|path| at_or_below(folder, path, cfg!(windows)))
        };
        affected.retain(|watch| {
            below(&watch.folder, paths)
                || watch
                    .real
                    .as_deref()
                    .is_some_and(|folder| below(folder, &real))
        });
    }
    let mut closed = false;
    for watch in &affected {
        let watcher = {
            let mut state = locked(&watch.state);
            state.releases += 1;
            state.watcher.take()
        };
        closed |= watcher.is_some();
        drop(watcher);
    }
    if closed {
        std::thread::sleep(CLOSING);
    }
    Released(affected)
}

/// [`release_below`] for the local ones of `locations`.
pub fn release_locations<'a>(locations: impl IntoIterator<Item = &'a Location>) -> Released {
    let paths: Vec<PathBuf> = locations
        .into_iter()
        .filter_map(|location| match location {
            Location::Local(path) => Some(path.clone()),
            _ => None,
        })
        .collect();
    release_below(&paths)
}

impl Drop for Released {
    fn drop(&mut self) {
        for watch in &self.0 {
            let last = {
                let mut state = locked(&watch.state);
                state.releases -= 1;
                state.releases == 0
            };
            if last {
                (watch.restore)();
            }
        }
    }
}

/// Whether `folder` is `path` or lies inside it.
pub(crate) fn at_or_below(folder: &Path, path: &Path, ignores_case: bool) -> bool {
    if !ignores_case {
        return folder.starts_with(path);
    }
    let mut inside = folder.components();
    path.components().all(|part| {
        inside.next().is_some_and(|other| {
            other.as_os_str().to_string_lossy().to_lowercase()
                == part.as_os_str().to_string_lossy().to_lowercase()
        })
    })
}

/// The folders above `folder`, nearest first, without the file system root
/// (which cannot be renamed).
#[must_use]
pub fn ancestors(folder: &Path) -> Vec<&Path> {
    folder
        .ancestors()
        .skip(1)
        .filter(|above| above.parent().is_some())
        .collect()
}

/// Whether the changes `paths`, reported by a watcher of the parent of
/// `folder`, are about `folder` itself. An empty report (events were lost)
/// may be. `ignores_case` compares names as Windows does; a wrong "yes" only
/// costs a look at the folder.
#[must_use]
pub fn names_folder(folder: &Path, paths: &[PathBuf], ignores_case: bool) -> bool {
    let Some(name) = folder.file_name() else {
        return false;
    };
    paths.is_empty()
        || paths
            .iter()
            .filter_map(|path| path.file_name())
            .any(|other| {
                other == name
                    || (ignores_case
                        && other.to_string_lossy().to_lowercase()
                            == name.to_string_lossy().to_lowercase())
            })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_watcher_is_closed_for_a_folder_above_it_and_restored_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct Closes(Arc<AtomicUsize>);
        impl Drop for Closes {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        let (closed, restored) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let count = restored.clone();
        let watch = register(
            PathBuf::from("/released-test/a/deep"),
            Box::new(Closes(closed.clone())),
            move || {
                count.fetch_add(1, Ordering::SeqCst);
            },
        );
        drop(release_below(&[PathBuf::from("/released-test/a/dee")]));
        assert_eq!(closed.load(Ordering::SeqCst), 0);
        let first = release_below(&[PathBuf::from("/released-test/a")]);
        let second = release_below(&[PathBuf::from("/released-test")]);
        assert_eq!(closed.load(Ordering::SeqCst), 1);
        drop(first);
        assert_eq!(restored.load(Ordering::SeqCst), 0);
        drop(second);
        assert_eq!(restored.load(Ordering::SeqCst), 1);
        drop(watch);
        drop(release_below(&[PathBuf::from("/released-test")]));
        assert_eq!(restored.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn the_waits_for_a_watch_that_keeps_ending_grow_to_a_minute() {
        let folder = Path::new("/retry-test/folder");
        let mut now = Instant::now();
        let mut waits = Vec::new();
        for _ in 0..8 {
            let wait = retry_delay(folder, now);
            waits.push(wait.as_secs());
            now += wait;
        }
        assert_eq!(waits, [1, 2, 4, 8, 16, 32, 60, 60]);
        // Each folder has its own.
        assert_eq!(
            retry_delay(Path::new("/retry-test/other"), now),
            FIRST_RETRY
        );
        // A watch that held for a while starts over.
        now += LONGEST_RETRY + STEADY;
        assert_eq!(retry_delay(folder, now), FIRST_RETRY);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_shown_through_a_link_is_released_with_the_one_it_is_in() {
        let root = std::env::temp_dir().join(format!("lcmd-release-link-{}", std::process::id()));
        std::fs::create_dir_all(root.join("outer/deep")).unwrap();
        std::os::unix::fs::symlink(root.join("outer"), root.join("link")).unwrap();
        let watch = register(root.join("link/deep"), Box::new(()), || {});
        let released = release_below(&[root.join("outer")]);
        assert!(locked(&watch.state).watcher.is_none());
        drop(released);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn case_is_ignored_where_names_are() {
        let (folder, path) = (Path::new("/Data/Photos/x"), Path::new("/data/photos"));
        assert!(at_or_below(folder, path, true));
        assert!(!at_or_below(folder, path, false));
        assert!(!at_or_below(path, folder, true));
    }

    #[test]
    fn every_folder_above_but_the_root_can_be_moved_away() {
        assert_eq!(
            ancestors(Path::new("/home/anna/work/project")),
            [
                Path::new("/home/anna/work"),
                Path::new("/home/anna"),
                Path::new("/home")
            ]
        );
        assert_eq!(ancestors(Path::new("/home")), Vec::<&Path>::new());
        assert_eq!(ancestors(Path::new("/")), Vec::<&Path>::new());
    }

    #[test]
    fn only_events_about_the_folder_itself_count() {
        let folder = Path::new("/data/Photos");
        let named = |paths: &[&str], ignores_case| {
            let paths: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
            names_folder(folder, &paths, ignores_case)
        };
        assert!(named(&["/data/Photos"], false));
        assert!(named(&["/data/other", "/data/Photos"], false));
        assert!(!named(&["/data/other", "/data/Photos.old"], false));
        assert!(!named(&["/data/photos"], false));
        assert!(named(&["/data/photos"], true));
        // Lost events: it may have been one of them.
        assert!(named(&[], false));
        assert!(!names_folder(Path::new("/"), &[], false));
    }
}

//! A connection that drops while a file is written: the job takes its partial
//! file away once the server answers again, or names it at the end.

use std::fs;
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use tempfile::tempdir;

use super::Copy;
use super::tests::RemoteTestVfs;
use crate::jobs::{JobEvent, JobManager, JobQuestion, JobState, Outcome};
use crate::{
    Answer, BasicPlatform, CancelToken, Entry, Location, ReadSeek, Vfs, VfsCaps, VfsError,
    VfsRegistry, WriteOpts,
};

/// A server whose connection drops in the middle of the first upload, and
/// stays away until `down` is cleared.
struct Dropping {
    server: RemoteTestVfs,
    down: Arc<AtomicBool>,
    drop_next: AtomicBool,
    /// Whether [`Vfs::reconnect`] gets the server back, as a mount with a
    /// saved login does.
    mounts_again: bool,
    reconnects: Arc<AtomicUsize>,
}

impl Dropping {
    fn connected<T>(&self, call: impl FnOnce() -> Result<T, VfsError>) -> Result<T, VfsError> {
        if self.down.load(Ordering::SeqCst) {
            return Err(VfsError::from_io(
                &"test://host",
                std::io::ErrorKind::NotConnected.into(),
            ));
        }
        call()
    }
}

struct DroppingWriter {
    file: Box<dyn Write + Send>,
    down: Arc<AtomicBool>,
}

impl Write for DroppingWriter {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        self.file.write_all(&buffer[..1])?;
        self.down.store(true, Ordering::SeqCst);
        Err(std::io::ErrorKind::ConnectionReset.into())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

impl Vfs for Dropping {
    fn capabilities(&self) -> VfsCaps {
        self.server.capabilities()
    }
    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        self.connected(|| self.server.read_dir(location, cancel, sink))
    }
    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        self.connected(|| self.server.stat(location))
    }
    fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        self.connected(|| self.server.open_read(location))
    }
    fn open_write(
        &self,
        location: &Location,
        opts: WriteOpts,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        self.connected(|| {
            let file = self.server.open_write(location, opts)?;
            Ok(if self.drop_next.swap(false, Ordering::SeqCst) {
                Box::new(DroppingWriter {
                    file,
                    down: self.down.clone(),
                })
            } else {
                file
            })
        })
    }
    fn create_dir(&self, location: &Location) -> Result<(), VfsError> {
        self.connected(|| self.server.create_dir(location))
    }
    fn remove(&self, location: &Location, recursive: bool) -> Result<(), VfsError> {
        self.connected(|| self.server.remove(location, recursive))
    }
    fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        self.connected(|| self.server.rename(from, to))
    }
    fn reconnect(&self, _: &Location) -> bool {
        self.reconnects.fetch_add(1, Ordering::SeqCst);
        if self.mounts_again {
            self.down.store(false, Ordering::SeqCst);
        }
        self.mounts_again
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Then {
    Retry,
    Skip,
    Abort,
    Cancel,
}

/// Copies `a` and `b` to the server, the connection dropping during `a`.
/// `back`: it is there again when the question is answered. Returns the
/// outcome and the names on the server.
fn run(then: Then, back: bool) -> (Outcome, Vec<String>) {
    run_with(then, back, false, &Arc::default())
}

/// [`run`], with a server that a new connection can reach if `mounts_again`,
/// counting in `reconnects` how often one is tried.
fn run_with(
    then: Then,
    back: bool,
    mounts_again: bool,
    reconnects: &Arc<AtomicUsize>,
) -> (Outcome, Vec<String>) {
    let root = tempdir().unwrap();
    let source = root.path().join("source");
    let server = root.path().join("server");
    fs::create_dir_all(&source).unwrap();
    fs::create_dir_all(server.join("in")).unwrap();
    for name in ["a", "b"] {
        fs::write(source.join(name), b"data").unwrap();
    }
    // Not this job's: stays.
    fs::write(server.join("in/.a.lcmd-part-1-1-0"), b"other").unwrap();
    let down = Arc::new(AtomicBool::new(false));
    let target = Location::Remote {
        uri: "test://host/in".to_owned(),
    };
    let registry = Arc::new(VfsRegistry::default());
    registry.register_scheme(
        "test",
        Arc::new(Dropping {
            server: RemoteTestVfs {
                root: server.clone(),
                slow_writes: false,
                slow_close: false,
                fail_writes: false,
                corrupt_reads: false,
            },
            down: down.clone(),
            drop_next: AtomicBool::new(true),
            mounts_again,
            reconnects: reconnects.clone(),
        }),
    );
    let manager = JobManager::with_services(1, registry, Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(Copy::new(
        vec![
            Location::local(source.join("a")),
            Location::local(source.join("b")),
        ],
        target,
    ));
    let outcome = loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::Question {
                question, reply, ..
            } => {
                assert!(
                    matches!(question, JobQuestion::Error { .. }),
                    "{question:?}"
                );
                if back {
                    down.store(false, Ordering::SeqCst);
                }
                let answer = match then {
                    Then::Retry => Answer::Retry,
                    Then::Skip => Answer::Skip,
                    Then::Abort => Answer::Abort,
                    Then::Cancel => {
                        manager.cancel(id);
                        continue;
                    }
                };
                let _ = reply.send(answer);
            }
            JobEvent::State {
                state: JobState::Finished(outcome),
                ..
            } => break outcome,
            _ => {}
        }
    };
    let mut names: Vec<String> = fs::read_dir(server.join("in"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    (outcome, names)
}

const OTHER: &str = ".a.lcmd-part-1-1-0";

#[test]
fn a_partial_file_goes_once_the_connection_is_back() {
    assert_eq!(
        run(Then::Retry, true),
        (Outcome::Ok, vec![OTHER.into(), "a".into(), "b".into()])
    );
    for then in [Then::Skip, Then::Abort, Then::Cancel] {
        let (outcome, names) = run(then, true);
        assert!(
            names.iter().all(|name| name == OTHER || name == "b"),
            "{then:?}: {names:?}, {outcome:?}"
        );
    }
}

#[test]
fn a_partial_file_that_cannot_be_removed_is_named_once_at_the_end() {
    for then in [Then::Skip, Then::Abort, Then::Cancel] {
        let (outcome, names) = run(then, false);
        let left = names
            .iter()
            .find(|name| *name != OTHER)
            .expect("the partial file");
        let Outcome::Partial { errors, .. } = &outcome else {
            panic!("{then:?}: {outcome:?}");
        };
        let mentions = errors
            .iter()
            .filter(|error| {
                error.location.to_string().contains(left) || error.message.contains(left)
            })
            .count();
        assert_eq!(mentions, 1, "{then:?}: {outcome:?}");
    }
}

#[test]
fn a_partial_file_goes_when_the_server_can_be_connected_again() {
    for then in [Then::Abort, Then::Cancel] {
        let reconnects = Arc::default();
        let (outcome, names) = run_with(then, false, true, &reconnects);
        assert_eq!(names, [OTHER], "{then:?}: {outcome:?}");
        assert_eq!(reconnects.load(Ordering::SeqCst), 1, "{then:?}");
        if let Outcome::Partial { errors, .. } = &outcome {
            assert!(!errors.iter().any(crate::is_leftover), "{errors:?}");
        }
    }
}

#[test]
fn a_partial_file_that_stays_is_told_apart_from_other_errors() {
    let reconnects = Arc::default();
    let (outcome, names) = run_with(Then::Abort, false, false, &reconnects);
    let Outcome::Partial { errors, .. } = &outcome else {
        panic!("{outcome:?}");
    };
    let left: Vec<_> = errors.iter().filter(|e| crate::is_leftover(e)).collect();
    assert_eq!(left.len(), 1, "{errors:?}");
    let place = left[0].location.to_string();
    let name = place.rsplit('/').next().unwrap();
    assert!(names.iter().any(|n| n == name), "{names:?}: {name}");
    assert_eq!(reconnects.load(Ordering::SeqCst), 1);
}

/// How a [`Broken`] server fails.
#[derive(Clone, Copy, PartialEq)]
enum Fault {
    /// Each upload drops after the first byte; removing finds no connection.
    Writes,
    /// Nothing can be created: there is no connection.
    Creation,
}

struct Broken {
    server: RemoteTestVfs,
    fault: Fault,
    removes: Arc<AtomicUsize>,
    /// Removing does not answer any more.
    silent: Arc<AtomicBool>,
}

fn no_connection() -> VfsError {
    VfsError::from_io(&"test://host", std::io::ErrorKind::NotConnected.into())
}

impl Vfs for Broken {
    fn capabilities(&self) -> VfsCaps {
        self.server.capabilities()
    }
    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        self.server.read_dir(location, cancel, sink)
    }
    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        self.server.stat(location)
    }
    fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        self.server.open_read(location)
    }
    fn open_write(
        &self,
        location: &Location,
        opts: WriteOpts,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        if self.fault == Fault::Creation {
            return Err(no_connection());
        }
        Ok(Box::new(DroppingWriter {
            file: self.server.open_write(location, opts)?,
            down: Arc::default(),
        }))
    }
    fn create_dir(&self, location: &Location) -> Result<(), VfsError> {
        self.server.create_dir(location)
    }
    fn remove(&self, _: &Location, _: bool) -> Result<(), VfsError> {
        self.removes.fetch_add(1, Ordering::SeqCst);
        if self.silent.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_secs(120));
        }
        Err(no_connection())
    }
    fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        self.server.rename(from, to)
    }
}

/// Copies six files to a [`Broken`] server, skipping all that fail, or
/// cancelling at the first question with the server gone silent. Returns the
/// outcome and how often a removal was tried.
fn to_broken(fault: Fault, cancel: bool) -> (Outcome, usize) {
    let root = tempdir().unwrap();
    let source = root.path().join("source");
    fs::create_dir_all(&source).unwrap();
    fs::create_dir_all(root.path().join("server/in")).unwrap();
    let sources = (0..6)
        .map(|number| {
            let path = source.join(number.to_string());
            fs::write(&path, b"data").unwrap();
            Location::local(path)
        })
        .collect();
    let removes = Arc::new(AtomicUsize::new(0));
    let silent = Arc::new(AtomicBool::new(false));
    let registry = Arc::new(VfsRegistry::default());
    registry.register_scheme(
        "test",
        Arc::new(Broken {
            server: RemoteTestVfs {
                root: root.path().join("server"),
                slow_writes: false,
                slow_close: false,
                fail_writes: false,
                corrupt_reads: false,
            },
            fault,
            removes: removes.clone(),
            silent: silent.clone(),
        }),
    );
    let manager = JobManager::with_services(1, registry, Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(Copy::new(
        sources,
        Location::Remote {
            uri: "test://host/in".to_owned(),
        },
    ));
    loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::Question { reply, .. } => {
                if cancel {
                    silent.store(true, Ordering::SeqCst);
                    manager.cancel(id);
                } else {
                    let _ = reply.send(Answer::ApplyToAll(Box::new(Answer::Skip)));
                }
            }
            JobEvent::State {
                state: JobState::Finished(outcome),
                ..
            } => return (outcome, removes.load(Ordering::SeqCst)),
            _ => {}
        }
    }
}

#[test]
fn a_dead_server_is_asked_once_and_its_partial_files_are_one_line() {
    let (outcome, removes) = to_broken(Fault::Writes, false);
    // One try after each failed upload, and one at the end.
    assert_eq!(removes, 7, "{outcome:?}");
    let Outcome::Partial { errors, .. } = &outcome else {
        panic!("{outcome:?}");
    };
    let named: Vec<_> = errors
        .iter()
        .filter(|error| error.message.contains("temporary file"))
        .collect();
    assert_eq!(named.len(), 1, "{outcome:?}");
    let message = &named[0].message;
    assert!(
        message.starts_with("6 temporary files may still be on test://host\n"),
        "{message}"
    );
    assert_eq!(message.matches(".lcmd-part-").count(), 6, "{message}");
}

#[test]
fn a_file_that_was_never_made_is_not_reported() {
    let (outcome, removes) = to_broken(Fault::Creation, false);
    assert_eq!(removes, 0, "{outcome:?}");
    assert!(
        !format!("{outcome:?}").contains("temporary file"),
        "{outcome:?}"
    );
}

#[test]
fn cancel_ends_the_job_although_the_server_is_silent() {
    let start = Instant::now();
    let (outcome, _) = to_broken(Fault::Writes, true);
    assert!(start.elapsed() < Duration::from_secs(30), "{outcome:?}");
    assert!(
        format!("{outcome:?}").contains(".lcmd-part-"),
        "{outcome:?}"
    );
}

#[test]
fn not_found_without_the_folder_does_not_mean_the_partial_file_is_gone() {
    let root = tempdir().unwrap();
    let not_found = VfsError::NotFound("x".into());
    let gone = |folder: std::path::PathBuf| {
        crate::jobs::is_gone(
            &crate::LocalVfs,
            &Location::local(folder.join("a.lcmd-part-1-1")),
            &not_found,
        )
    };
    assert!(gone(root.path().to_owned()));
    // As of a share of Windows that went away.
    assert!(!gone(root.path().join("share")));
}

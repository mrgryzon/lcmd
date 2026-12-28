//! A server that goes away between the steps that give a new file its name,
//! or ends a download early without saying so: no old file disappears unnamed,
//! and no part of a file passes for the whole.

use std::fs;
use std::io::{Cursor, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tempfile::{TempDir, tempdir};

use super::tests::RemoteTestVfs;
use super::{Copy, Move};
use crate::jobs::{JobEvent, JobManager, JobState, Operation, Outcome};
use crate::{
    Answer, BasicPlatform, CancelToken, ConflictPolicy, CopyOptions, Entry, Location, ReadSeek,
    Vfs, VfsCaps, VfsError, VfsRegistry, WriteOpts,
};

#[derive(Clone, Copy, Default, PartialEq)]
enum Fault {
    #[default]
    None,
    /// The connection is lost once the old file has been set aside.
    LostAfterSetAside,
    /// Downloads end after three bytes, and say that is all.
    ShortRead,
}

struct Faulty {
    server: RemoteTestVfs,
    fault: Fault,
    /// Renames onto a name that is taken, as SFTP does without the extension
    /// of OpenSSH.
    refuses_overwrite: bool,
    lost: Arc<AtomicBool>,
    /// Renames of the target away from its name.
    set_aside: Arc<AtomicBool>,
}

impl Faulty {
    fn connected<T>(&self, call: impl FnOnce() -> Result<T, VfsError>) -> Result<T, VfsError> {
        if self.lost.load(Ordering::SeqCst) {
            return Err(VfsError::from_io(
                &"test://host",
                std::io::ErrorKind::NotConnected.into(),
            ));
        }
        call()
    }
}

impl Vfs for Faulty {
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
        self.connected(|| {
            let mut file = self.server.open_read(location)?;
            if self.fault != Fault::ShortRead {
                return Ok(file);
            }
            let mut data = Vec::new();
            std::io::Read::read_to_end(&mut file, &mut data)
                .map_err(|error| VfsError::from_io(location, error))?;
            data.truncate(3);
            Ok(Box::new(Cursor::new(data)) as Box<dyn ReadSeek + Send>)
        })
    }
    fn open_write(
        &self,
        location: &Location,
        opts: WriteOpts,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        self.connected(|| self.server.open_write(location, opts))
    }
    fn create_dir(&self, location: &Location) -> Result<(), VfsError> {
        self.connected(|| self.server.create_dir(location))
    }
    fn remove(&self, location: &Location, recursive: bool) -> Result<(), VfsError> {
        self.connected(|| self.server.remove(location, recursive))
    }
    fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        self.connected(|| {
            if self.refuses_overwrite && self.server.stat(to).is_ok() {
                return Err(VfsError::already_exists(to));
            }
            let old = from.to_string().ends_with("/in/a");
            self.server.rename(from, to)?;
            if old {
                self.set_aside.store(true, Ordering::SeqCst);
                if self.fault == Fault::LostAfterSetAside {
                    self.lost.store(true, Ordering::SeqCst);
                }
            }
            Ok(())
        })
    }
}

struct Place {
    _root: TempDir,
    local: PathBuf,
    server: PathBuf,
    registry: Arc<VfsRegistry>,
    set_aside: Arc<AtomicBool>,
}

fn place(fault: Fault, refuses_overwrite: bool) -> Place {
    let root = tempdir().unwrap();
    let local = root.path().join("local");
    let server = root.path().join("server");
    fs::create_dir_all(&local).unwrap();
    fs::create_dir_all(server.join("in")).unwrap();
    let set_aside = Arc::new(AtomicBool::new(false));
    let registry = Arc::new(VfsRegistry::default());
    registry.register_scheme(
        "test",
        Arc::new(Faulty {
            server: RemoteTestVfs {
                root: server.clone(),
                slow_writes: false,
                slow_close: false,
                fail_writes: false,
                corrupt_reads: false,
            },
            fault,
            refuses_overwrite,
            lost: Arc::default(),
            set_aside: set_aside.clone(),
        }),
    );
    Place {
        _root: root,
        local,
        server,
        registry,
        set_aside,
    }
}

fn remote(path: &str) -> Location {
    Location::Remote {
        uri: format!("test://host/{path}"),
    }
}

fn overwrite() -> CopyOptions {
    CopyOptions {
        conflict_policy: ConflictPolicy::Overwrite,
        ..CopyOptions::default()
    }
}

/// Runs `operation`, answering every question with `answer`; after one
/// Retry, with Skip.
fn run(place: &Place, operation: impl Operation + 'static, answer: &Answer) -> Outcome {
    let manager = JobManager::with_services(1, place.registry.clone(), Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(operation);
    let mut answer = answer.clone();
    loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::Question { reply, .. } => {
                let _ = reply.send(answer.clone());
                if answer == Answer::Retry {
                    answer = Answer::Skip;
                }
            }
            JobEvent::State {
                id: finished,
                state: JobState::Finished(outcome),
            } if finished == id => return outcome,
            _ => {}
        }
    }
}

fn names(folder: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn upload(place: &Place) -> Copy {
    fs::write(place.local.join("a"), b"new data").unwrap();
    fs::write(place.server.join("in/a"), b"old data").unwrap();
    Copy::with_options(
        vec![Location::local(place.local.join("a"))],
        remote("in"),
        overwrite(),
    )
}

#[test]
fn a_server_that_renames_over_a_file_keeps_the_old_one_under_its_name() {
    let place = place(Fault::LostAfterSetAside, false);
    let copy = upload(&place);
    assert_eq!(run(&place, copy, &Answer::Abort), Outcome::Ok);
    assert!(!place.set_aside.load(Ordering::SeqCst));
    assert_eq!(names(&place.server.join("in")), ["a"]);
    assert_eq!(fs::read(place.server.join("in/a")).unwrap(), b"new data");
}

#[test]
fn an_old_file_that_cannot_be_put_back_is_named() {
    for answer in [Answer::Skip, Answer::Abort, Answer::Retry] {
        let place = place(Fault::LostAfterSetAside, true);
        let copy = upload(&place);
        let outcome = run(&place, copy, &answer);
        let kept = names(&place.server.join("in"))
            .into_iter()
            .find(|name| fs::read(place.server.join("in").join(name)).unwrap() == b"old data")
            .expect("the old file is still there");
        let Outcome::Partial { errors, .. } = &outcome else {
            panic!("{answer:?}: {outcome:?}");
        };
        assert!(
            errors.iter().any(|error| error.message.contains(&kept)),
            "{answer:?}: {kept} is not named: {outcome:?}"
        );
    }
}

#[test]
fn a_download_that_ends_early_does_not_replace_or_remove_anything() {
    for moving in [false, true] {
        let place = place(Fault::ShortRead, false);
        fs::write(place.server.join("in/a"), b"whole file").unwrap();
        fs::write(place.local.join("a"), b"old").unwrap();
        let sources = vec![remote("in/a")];
        let target = Location::local(&place.local);
        let outcome = if moving {
            let mut operation = Move::new(sources, target);
            operation.options.copy_options = overwrite();
            run(&place, operation, &Answer::Skip)
        } else {
            let operation = Copy::with_options(sources, target, overwrite());
            run(&place, operation, &Answer::Skip)
        };
        assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
        assert_eq!(fs::read(place.local.join("a")).unwrap(), b"old");
        assert_eq!(names(&place.local), ["a"]);
        assert_eq!(fs::read(place.server.join("in/a")).unwrap(), b"whole file");
    }
}

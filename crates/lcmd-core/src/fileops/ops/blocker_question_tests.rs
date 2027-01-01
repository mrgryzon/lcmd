//! A failed item that is "in use by another process" gets a sentence naming
//! the processes in the error question, looked up again for every retry.

use super::Delete;
use crate::jobs::{JobEvent, JobManager, JobQuestion, JobState};
use crate::platform::blockers::{Blocker, set_fake_blockers};
use crate::{
    Answer, Attrs, CancelToken, Entry, EntryKind, Location, ReadSeek, Vfs, VfsCaps, VfsError,
    VfsRegistry, WriteOpts,
};
use std::sync::Arc;
use std::time::Duration;

use crate::platform::blockers::TEST_SERIAL as SERIAL;

/// A file system whose `remove` fails like a busy mount point.
struct BusyVfs;

impl Vfs for BusyVfs {
    fn capabilities(&self) -> VfsCaps {
        VfsCaps::READ | VfsCaps::WRITE | VfsCaps::REMOVE
    }
    fn read_dir(
        &self,
        _location: &Location,
        _cancel: &CancelToken,
        _sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        Ok(())
    }
    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        Ok(Entry {
            name: std::ffi::OsString::from("mount"),
            location: location.clone(),
            kind: EntryKind::File,
            size: Some(0),
            modified: None,
            created: None,
            attrs: Attrs::default(),
            content_type: None,
            extra: crate::Properties::default(),
        })
    }
    fn open_read(&self, _location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        Err(VfsError::Unsupported)
    }
    fn open_write(
        &self,
        _location: &Location,
        _opts: WriteOpts,
    ) -> Result<Box<dyn std::io::Write + Send>, VfsError> {
        Err(VfsError::Unsupported)
    }
    fn create_dir(&self, _location: &Location) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }
    fn remove(&self, _location: &Location, _recursive: bool) -> Result<(), VfsError> {
        Err(VfsError::Io {
            location: "/mnt/stick".to_owned(),
            source: std::io::Error::from_raw_os_error(16),
        })
    }
    fn rename(&self, _from: &Location, _to: &Location) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }
}

#[test]
fn the_error_question_names_the_blocking_process_on_every_retry() {
    let _turn = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let location = Location::Remote {
        uri: "memory://busy/mount".to_owned(),
    };
    let registry = Arc::new(VfsRegistry::default());
    registry.register(location.clone(), Arc::new(BusyVfs));
    let manager = JobManager::with_services(1, registry, Arc::new(crate::BasicPlatform));
    let events = manager.subscribe();
    set_fake_blockers(Some(vec![Blocker {
        pid: 4242,
        name: "bash".to_owned(),
        path: None,
    }]));
    let id = manager.submit(Delete::permanent(vec![location]));
    let mut answers = [Answer::Retry, Answer::Skip].into_iter();
    let mut questions = Vec::new();
    let outcome = loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::Question {
                id: event_id,
                question: JobQuestion::Error { err, .. },
                reply,
            } if event_id == id => {
                questions.push(err);
                // Another program holds it the second time.
                set_fake_blockers(Some(vec![Blocker {
                    pid: 77,
                    name: "vim".to_owned(),
                    path: None,
                }]));
                reply.send(answers.next().unwrap_or(Answer::Abort)).unwrap();
            }
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => break outcome,
            _ => {}
        }
    };
    set_fake_blockers(None);
    assert_eq!(questions.len(), 2, "{questions:?}");
    assert!(
        questions[0].ends_with("\nIt is in use by bash (process 4242)."),
        "{}",
        questions[0]
    );
    assert!(
        questions[1].ends_with("\nIt is in use by vim (process 77)."),
        "{}",
        questions[1]
    );
    // The skipped item keeps the sentence in the job's error list.
    let crate::jobs::Outcome::Partial { errors, .. } = outcome else {
        panic!("expected a partial outcome, got {outcome:?}");
    };
    assert!(
        errors[0]
            .message
            .ends_with("\nIt is in use by vim (process 77)."),
        "{}",
        errors[0].message
    );
}

/// Fifty busy items skipped with "apply to all": only the first items of the
/// budget are looked up (each lookup takes 100 ms here); the rest keep the
/// plain message and cost nothing.
#[test]
fn lookups_stop_when_the_jobs_budget_is_used_up() {
    use crate::jobs::BlockerBudget;
    let _turn = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let registry = Arc::new(VfsRegistry::default());
    let sources: Vec<Location> = (0..50)
        .map(|index| Location::Remote {
            uri: format!("memory://busybudget/m{index}"),
        })
        .collect();
    for location in &sources {
        registry.register(location.clone(), Arc::new(BusyVfs));
    }
    let mut manager = JobManager::with_services(1, registry, Arc::new(crate::BasicPlatform));
    manager.set_blocker_budget(BlockerBudget {
        time: Duration::from_secs(60),
        items: 5,
    });
    let events = manager.subscribe();
    set_fake_blockers(Some(vec![Blocker {
        pid: 9,
        name: "db".to_owned(),
        path: None,
    }]));
    crate::platform::blockers::set_fake_delay(Duration::from_millis(100));
    let started = std::time::Instant::now();
    let id = manager.submit(Delete::permanent(sources));
    let outcome = loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::Question {
                id: event_id,
                question: JobQuestion::Error { .. },
                reply,
            } if event_id == id => {
                reply
                    .send(Answer::ApplyToAll(Box::new(Answer::Skip)))
                    .unwrap();
            }
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => break outcome,
            _ => {}
        }
    };
    let elapsed = started.elapsed();
    crate::platform::blockers::set_fake_delay(Duration::ZERO);
    set_fake_blockers(None);
    let crate::jobs::Outcome::Partial { errors, .. } = outcome else {
        panic!("expected a partial outcome, got {outcome:?}");
    };
    assert_eq!(errors.len(), 50);
    let named = |index: usize| errors[index].message.contains("It is in use by db");
    assert!((0..5).all(named), "the first five carry the sentence");
    assert!((5..50).all(|index| !named(index)), "the rest do not");
    assert!(
        elapsed < Duration::from_millis(2000),
        "50 lookups would take 5 s, took {elapsed:?}"
    );
}

/// Windows says "access denied" also for what is open: with somebody found to
/// use it that is the reason, with nobody it stays a missing permission. The
/// file to be replaced is named, as the question is about the other one.
#[test]
fn a_denied_item_that_somebody_uses_is_in_use() {
    use crate::jobs::VfsErrorCompat;
    use std::path::{Path, PathBuf};
    let folder = tempfile::tempdir().unwrap();
    let target = folder.path().join("b.txt");
    std::fs::write(&target, b"x").unwrap();
    let location = Location::local("/a/b.txt");
    let users = |held: &'static str| {
        move |paths: &[PathBuf]| {
            let hit = paths.iter().any(|path| path == Path::new(held));
            hit.then(|| "It is in use by Word (process 42).".to_owned())
        }
    };
    let here = "The file or folder is in use or locked.\nIt is in use by Word (process 42).";
    let in_use = VfsErrorCompat::in_use(&location).or_target(&target);
    assert_eq!(in_use.text_with(users("/a/b.txt")), here);
    assert_eq!(
        in_use.text_with(|_| None),
        "The file or folder is in use or locked."
    );
    let of_target = |paths: &[PathBuf]| (paths == [target.clone()]).then(|| "Word.".to_owned());
    assert_eq!(
        in_use.text_with(of_target),
        format!("“{}” is in use or locked.\nWord.", target.display())
    );

    let mut denied = VfsErrorCompat::of(&VfsError::PermissionDenied("/a/b.txt".into()), &location);
    assert_eq!(denied.text_with(|_| None), "permission denied: /a/b.txt");
    // As on Windows, where "access denied" is looked up.
    denied.look_up(PathBuf::from("/a/b.txt"));
    assert_eq!(denied.text_with(users("/a/b.txt")), here);
    denied.look_up(PathBuf::from("/out/b.txt"));
    assert_eq!(
        denied.text_with(users("/out/b.txt")),
        "“/out/b.txt” is in use or locked.\nIt is in use by Word (process 42)."
    );
}

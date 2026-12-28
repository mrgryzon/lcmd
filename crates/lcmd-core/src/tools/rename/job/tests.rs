use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::super::RenameItem;
use super::*;
use crate::code_page::CodePage;
use crate::comments::{DescriptIon, FILE_NAME, xattr};
use crate::jobs::{JobEvent, JobManager, JobState};
use crate::undo::{Action, Journal};
use crate::{
    CancelToken, CommentStorage, Entry, LocalVfs, ReadSeek, Vfs, VfsCaps, VfsRegistry, WriteOpts,
};

const HANG: Duration = Duration::from_secs(120);

/// The local files; each rename says that it begins and waits until it may.
struct Gate {
    begun: Mutex<Sender<()>>,
    go: Mutex<Receiver<()>>,
}

impl Vfs for Gate {
    fn capabilities(&self) -> VfsCaps {
        LocalVfs.capabilities()
    }
    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        LocalVfs.read_dir(location, cancel, sink)
    }
    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        LocalVfs.stat(location)
    }
    fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        LocalVfs.open_read(location)
    }
    fn open_write(
        &self,
        location: &Location,
        opts: WriteOpts,
    ) -> Result<Box<dyn std::io::Write + Send>, VfsError> {
        LocalVfs.open_write(location, opts)
    }
    fn create_dir(&self, location: &Location) -> Result<(), VfsError> {
        LocalVfs.create_dir(location)
    }
    fn remove(&self, location: &Location, recursive: bool) -> Result<(), VfsError> {
        LocalVfs.remove(location, recursive)
    }
    fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        let _ = self.begun.lock().unwrap().send(());
        // The test has ended: nobody holds the renames back.
        let _ = self.go.lock().unwrap().recv_timeout(HANG);
        LocalVfs.rename(from, to)
    }
}

fn plan(root: &Path, pairs: &[(&str, &str)]) -> RenamePlan {
    RenamePlan {
        items: pairs
            .iter()
            .map(|(from, to)| RenameItem {
                from: root.join(from),
                to: root.join(to),
                error: None,
                skipped: None,
            })
            .collect(),
    }
}

fn fixture(names: &[&str]) -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    for name in names {
        fs::write(temp.path().join(name), name).unwrap();
    }
    temp
}

fn assert_original(root: &Path, names: &[&str]) {
    for name in names {
        assert_eq!(fs::read_to_string(root.join(name)).unwrap(), *name);
    }
    assert_eq!(fs::read_dir(root).unwrap().count(), names.len());
}

fn outcome(events: &Receiver<JobEvent>) -> Outcome {
    loop {
        if let JobEvent::State {
            state: JobState::Finished(outcome),
            ..
        } = events.recv_timeout(HANG).unwrap()
        {
            return outcome;
        }
    }
}

fn run(operation: impl Operation + 'static) -> Outcome {
    let manager = JobManager::new(1);
    let events = manager.subscribe();
    manager.submit(operation);
    outcome(&events)
}

fn files(record: &RenameRecord) -> Vec<(PathBuf, PathBuf)> {
    record.changes.clone()
}

/// A manager whose renames in `folder` begin with a message and wait for one.
fn gated(folder: &Path) -> (JobManager, Receiver<()>, Sender<()>) {
    let (begun, begins) = channel();
    let (go, gate) = channel();
    let registry = Arc::new(VfsRegistry::default());
    registry.register(
        Location::local(folder),
        Arc::new(Gate {
            begun: Mutex::new(begun),
            go: Mutex::new(gate),
        }),
    );
    let manager = JobManager::with_services(1, registry, Arc::new(crate::BasicPlatform));
    (manager, begins, go)
}

#[test]
fn a_multi_rename_cancelled_half_way_is_undone_completely() {
    let names = ["a", "b", "c", "d"];
    let temp = fixture(&names);
    let (manager, begins, go) = gated(temp.path());
    let events = manager.subscribe();
    let pairs = [("a", "a1"), ("b", "b1"), ("c", "c1"), ("d", "d1")];
    let (mut job, results) = MultiRename::new(plan(temp.path(), &pairs));
    let recorder = UndoRecorder::new();
    job.set_undo(recorder.clone());
    let id = manager.submit(job);
    begins.recv_timeout(HANG).unwrap();
    go.send(()).unwrap();
    // Cancelled during the second one, which still ends.
    begins.recv_timeout(HANG).unwrap();
    manager.cancel(id);
    go.send(()).unwrap();
    assert_eq!(outcome(&events), Outcome::Cancelled);
    let result = results.get().unwrap();
    assert!(!result.complete);
    let record = result.record.unwrap();
    assert_eq!(record.changes.len(), 2);
    assert!(temp.path().join("b1").exists() && temp.path().join("c").exists());

    // The undo history has the same two.
    let (action, steps) = recorder.take().unwrap();
    assert_eq!((action, steps.len()), (Action::MultiRename, 2));
    let mut journal = Journal::new();
    journal.push(action, steps);
    let mut log = RenameLog::default();
    log.push(record.clone());

    // The undo is cancelled after its first item.
    let (undo, results) = UndoMultiRename::new(record.clone());
    let id = manager.submit(undo);
    begins.recv_timeout(HANG).unwrap();
    manager.cancel(id);
    go.send(()).unwrap();
    assert_eq!(outcome(&events), Outcome::Cancelled);
    let left = results.get().unwrap().record.unwrap();
    assert_eq!(files(&left), record.changes[1..]);
    journal.settle_multi_rename(&record.changes, &left.changes);
    log.settle(&record, Some(left.clone()));
    assert_eq!(log.last_record(), Some(&left));
    assert_eq!(journal.last().unwrap().items(), 1);

    let (undo, results) = UndoMultiRename::new(left.clone());
    manager.submit(undo);
    go.send(()).unwrap();
    assert_eq!(outcome(&events), Outcome::Ok);
    let result = results.get().unwrap();
    assert!(result.complete);
    journal.settle_multi_rename(&left.changes, &[]);
    log.settle(&left, result.record);
    assert!(journal.is_empty() && !log.can_undo());
    assert_original(temp.path(), &names);
}

#[test]
fn cycles_and_chains_are_renamed_and_undone_as_jobs() {
    let names = ["a", "b", "c", "x", "y"];
    let temp = fixture(&names);
    let pairs = [("a", "b"), ("b", "c"), ("c", "a"), ("x", "y"), ("y", "n/z")];
    let (job, results) = MultiRename::new(plan(temp.path(), &pairs));
    assert_eq!(job.route().unwrap().items, 5);
    assert_eq!(run(job), Outcome::Ok);
    for (from, to) in pairs {
        assert_eq!(fs::read_to_string(temp.path().join(to)).unwrap(), from);
    }
    let record = results.get().unwrap().record.unwrap();
    assert_eq!(record.created_dirs, [temp.path().join("n")]);
    let (undo, results) = UndoMultiRename::new(record);
    assert_eq!(run(undo), Outcome::Ok);
    assert_eq!(results.get().unwrap().record, None);
    assert_original(temp.path(), &names);
}

#[test]
fn a_batch_that_fails_is_taken_back_and_says_why() {
    let temp = fixture(&["a", "b"]);
    let (job, results) = MultiRename::new(plan(temp.path(), &[("a", "a1"), ("gone", "g1")]));
    let Outcome::Failed(error) = run(job) else {
        panic!("the batch must fail");
    };
    assert!(error.contains("could not rename"), "{error}");
    let result = results.get().unwrap();
    assert_eq!((result.record, result.complete), (None, false));
    assert_original(temp.path(), &["a", "b"]);
}

#[test]
fn a_second_batch_in_the_folder_waits_and_cancelled_there_changes_nothing() {
    let temp = fixture(&["a", "b"]);
    let (manager, begins, go) = gated(temp.path());
    manager.set_parallelism(2);
    let events = manager.subscribe();
    let (first, _) = MultiRename::new(plan(temp.path(), &[("a", "a1")]));
    manager.submit(first);
    begins.recv_timeout(HANG).unwrap();
    let (second, results) = MultiRename::new(plan(temp.path(), &[("b", "b1")]));
    let id = manager.submit(second);
    manager.cancel(id);
    assert_eq!(outcome(&events), Outcome::Cancelled);
    assert!(begins.try_recv().is_err(), "the second batch began");
    assert_eq!(results.get(), None);
    go.send(()).unwrap();
    assert_eq!(outcome(&events), Outcome::Ok);
    assert!(temp.path().join("a1").exists() && temp.path().join("b").exists());
}

/// Comments follow the files of a swap, wherever they are kept.
#[test]
fn comments_follow_a_swap_and_its_undo() {
    let temp = fixture(&["a", "b"]);
    let root = temp.path();
    let comments = || -> Vec<(String, String)> {
        let mut found: Vec<_> =
            DescriptIon::parse(&fs::read(root.join(FILE_NAME)).unwrap(), CodePage::Cp1252)
                .comments()
                .into_iter()
                .map(|(name, comment)| (name.to_owned(), comment.to_owned()))
                .collect();
        found.sort();
        found
    };
    let expect = |a: &str, b: &str| vec![("a".into(), a.into()), ("b".into(), b.into())];
    fs::write(root.join(FILE_NAME), "a about a\r\nb about b\r\n").unwrap();
    let attributes = xattr::supported() && xattr::write(&root.join("a"), Some("of a")).is_ok();
    if attributes {
        xattr::write(&root.join("b"), Some("of b")).unwrap();
    }
    let attribute = |name: &str| xattr::read(&root.join(name)).unwrap().unwrap();
    for storage in [CommentStorage::DescriptIon, CommentStorage::Xattr] {
        if storage == CommentStorage::Xattr && !attributes {
            continue;
        }
        let sync = CommentSync::new(storage, CodePage::Cp1252);
        let (mut job, results) = MultiRename::new(plan(root, &[("a", "b"), ("b", "a")]));
        job.set_comment_sync(sync);
        assert_eq!(run(job), Outcome::Ok);
        if storage == CommentStorage::DescriptIon {
            assert_eq!(comments(), expect("about b", "about a"));
        } else {
            assert_eq!(attribute("a"), "of b");
            assert_eq!(attribute("b"), "of a");
        }
        let (mut undo, _) = UndoMultiRename::new(results.get().unwrap().record.unwrap());
        undo.set_comment_sync(sync);
        assert_eq!(run(undo), Outcome::Ok);
        if storage == CommentStorage::DescriptIon {
            assert_eq!(comments(), expect("about a", "about b"));
        } else {
            assert_eq!(attribute("a"), "of a");
        }
    }
}

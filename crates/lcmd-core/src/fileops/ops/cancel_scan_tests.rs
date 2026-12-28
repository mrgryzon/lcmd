//! Cancelling a job in its first stage (checking, counting and walking a big
//! tree): the job must end as cancelled at once, not when the walk is done.

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::{Copy, Delete};
use crate::jobs::{JobEvent, JobManager, JobState, Operation, Outcome};
use crate::{Location, VfsRegistry};

/// How long a cancelled job may take to end.
const CANCEL_BOUND: Duration = Duration::from_millis(500);
const FOLDERS: usize = 100;
const FILES_PER_FOLDER: usize = 500;

/// `FOLDERS` folders with `FILES_PER_FOLDER` small files each, two levels deep.
fn big_tree(root: &Path) -> usize {
    for folder in 0..FOLDERS {
        let dir = root
            .join(format!("d{}", folder % 10))
            .join(format!("e{folder}"));
        fs::create_dir_all(&dir).unwrap();
        for file in 0..FILES_PER_FOLDER {
            fs::write(dir.join(format!("f{file}")), b"x").unwrap();
        }
    }
    FOLDERS * FILES_PER_FOLDER
}

fn count_files(root: &Path) -> usize {
    let Ok(entries) = fs::read_dir(root) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| {
            let path = entry.path();
            if path.is_dir() { count_files(&path) } else { 1 }
        })
        .sum()
}

/// Runs `operation`, cancels it `after` later and returns how it ended and how
/// long the cancel took to take effect.
fn cancelled(operation: impl Operation + 'static, after: Duration) -> (Outcome, Duration) {
    run(operation, Some(after))
}

/// Runs `operation` (cancelled after `cancel_after`, when given); how it ended
/// and the time from the cancel (or from the start) to its end.
fn run(operation: impl Operation + 'static, cancel_after: Option<Duration>) -> (Outcome, Duration) {
    let manager = JobManager::with_services(
        1,
        Arc::new(VfsRegistry::default()),
        Arc::new(crate::BasicPlatform),
    );
    let events = manager.subscribe();
    let id = manager.submit(operation);
    let asked = Instant::now();
    if let Some(after) = cancel_after {
        std::thread::sleep(after);
        let asked = Instant::now();
        manager.cancel(id);
        return finish(&events, id, asked);
    }
    finish(&events, id, asked)
}

fn finish(
    events: &std::sync::mpsc::Receiver<JobEvent>,
    id: crate::jobs::JobId,
    asked: Instant,
) -> (Outcome, Duration) {
    loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => return (outcome, asked.elapsed()),
            _ => {}
        }
    }
}

#[test]
fn a_permanent_delete_of_a_big_tree_stops_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("tree");
    let total = big_tree(&root);
    let (outcome, took) = cancelled(
        Delete::permanent(vec![Location::local(&root)]),
        Duration::from_millis(20),
    );
    let left = count_files(&root);
    eprintln!("delete cancel: {outcome:?} after {took:?}, {left} of {total} files left");
    assert_eq!(outcome, Outcome::Cancelled);
    assert!(took < CANCEL_BOUND, "cancel took {took:?}");
    assert!(left > 0, "everything was deleted before the cancel");
}

#[test]
fn a_copy_of_a_big_tree_stops_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("tree");
    big_tree(&root);
    let target = dir.path().join("target");
    fs::create_dir(&target).unwrap();
    let (outcome, took) = cancelled(
        Copy::new(vec![Location::local(&root)], Location::local(&target)),
        Duration::from_millis(20),
    );
    eprintln!("copy cancel: {outcome:?} after {took:?}");
    assert_eq!(outcome, Outcome::Cancelled);
    assert!(took < CANCEL_BOUND, "cancel took {took:?}");
    assert!(root.exists());
}

#[test]
fn deleting_a_big_tree_without_a_cancel_takes_its_time() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("tree");
    big_tree(&root);
    let (outcome, took) = run(Delete::permanent(vec![Location::local(&root)]), None);
    eprintln!("delete of the whole tree: {outcome:?} in {took:?}");
    assert_eq!(outcome, Outcome::Ok);
    assert!(!root.exists());
}

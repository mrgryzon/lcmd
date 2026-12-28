//! A file that replaces another is on the disk before it takes the name (see
//! [`super::replacing`]). The tests take their file system for an unknown one.

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use tempfile::{TempDir, tempdir};

use super::CopyOptions;
use super::copy::Copy;
use super::move_op::Move;
use crate::Location;
use crate::fileops::fault::{Action, Point, arm, hits};
use crate::jobs::{ConflictPolicy, JobEvent, JobManager, JobState, Operation, Outcome};
use crate::vfs::{LocalVfs, Vfs as _};

const EIO: i32 = 5;

/// A folder with `source/a` and `source/b` of new content and `target` empty.
fn folders() -> (TempDir, Location, Location) {
    let dir = tempdir().unwrap();
    let source = dir.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::create_dir(dir.path().join("target")).unwrap();
    fs::write(source.join("a"), "new a").unwrap();
    fs::write(source.join("b"), "new b").unwrap();
    let source = Location::local(&source);
    let target = Location::local(dir.path().join("target"));
    (dir, source, target)
}

fn overwriting(sources: &[&str], dir: &Path) -> Copy {
    let options = CopyOptions {
        conflict_policy: ConflictPolicy::Overwrite,
        ..CopyOptions::default()
    };
    Copy::with_options(
        sources
            .iter()
            .map(|name| Location::local(dir.join("source").join(name)))
            .collect(),
        Location::local(dir.join("target")),
        options,
    )
}

fn run(operation: impl Operation + 'static) -> Outcome {
    let manager = JobManager::new(1);
    let events = manager.subscribe();
    manager.submit(operation);
    loop {
        if let JobEvent::State {
            state: JobState::Finished(outcome),
            ..
        } = events.recv_timeout(Duration::from_secs(60)).unwrap()
        {
            return outcome;
        }
    }
}

fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

#[test]
fn a_replacing_file_is_flushed_before_it_takes_the_name() {
    let (dir, ..) = folders();
    let target = dir.path().join("target");
    fs::write(target.join("a"), "old a").unwrap();
    let (seen, looked) = channel();
    let old = target.join("a");
    let _flush = arm(
        &target,
        Point::Flush,
        1,
        Action::Call(Arc::new(move |new: &Path| {
            seen.send((read(new), read(&old))).unwrap();
        })),
    );
    let rename = arm(&target, Point::Rename, 1, Action::Fail(EIO));
    let flush_again = arm(&target, Point::Flush, 2, Action::Fail(EIO));
    let outcome = run(overwriting(&["a"], dir.path()));
    // The whole new file was flushed while the old one had the name still,
    // and the rename came after.
    assert_eq!(
        looked.try_recv().unwrap(),
        ("new a".to_owned(), "old a".to_owned())
    );
    assert_eq!(hits(&rename), 1);
    assert_eq!(hits(&flush_again), 1);
    assert_ne!(outcome, Outcome::Ok);
    assert_eq!(read(&target.join("a")), "old a");
}

#[test]
fn a_flush_that_fails_keeps_the_old_file() {
    let (dir, ..) = folders();
    let target = dir.path().join("target");
    fs::write(target.join("a"), "old a").unwrap();
    let flush = arm(&target, Point::Flush, 1, Action::Fail(EIO));
    // Counts only: never reached a second time.
    let rename = arm(&target, Point::Rename, 2, Action::Fail(EIO));
    let outcome = run(overwriting(&["b", "a"], dir.path()));
    assert_eq!(hits(&flush), 1);
    // Only the new file was renamed to its name.
    assert_eq!(hits(&rename), 1);
    assert_eq!(read(&target.join("b")), "new b");
    assert_ne!(outcome, Outcome::Ok);
    assert_eq!(read(&target.join("a")), "old a");
    assert!(names(&target).iter().all(|name| !name.contains("part")));
}

#[test]
fn a_file_that_replaces_nothing_is_not_flushed() {
    let (dir, ..) = folders();
    let target = dir.path().join("target");
    let flush = arm(&target, Point::Flush, 1, Action::Fail(EIO));
    let settle = arm(&target, Point::Settle, 1, Action::Fail(EIO));
    assert_eq!(run(overwriting(&["a", "b"], dir.path())), Outcome::Ok);
    assert_eq!((hits(&flush), hits(&settle)), (0, 0));
}

#[test]
fn what_was_replaced_is_synced_once_before_the_job_succeeds() {
    let (dir, ..) = folders();
    let target = dir.path().join("target");
    fs::write(target.join("a"), "old a").unwrap();
    fs::write(target.join("b"), "old b").unwrap();
    let settle = arm(&target, Point::Settle, 1, Action::Fail(EIO));
    let outcome = run(overwriting(&["a", "b"], dir.path()));
    assert_eq!(hits(&settle), 1);
    assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
    assert_eq!(read(&target.join("a")), "new a");
}

#[test]
fn a_move_over_a_file_flushes_what_it_moves() {
    let (dir, source, target) = folders();
    let (source_folder, target_folder) = (dir.path().join("source"), dir.path().join("target"));
    fs::write(target_folder.join("a"), "old a").unwrap();
    let flush = arm(&source_folder, Point::Flush, 1, Action::Fail(EIO));
    let options = CopyOptions {
        conflict_policy: ConflictPolicy::Overwrite,
        ..CopyOptions::default()
    };
    let mut operation = Move::new(
        vec![Location::local(source_folder.join("a"))],
        target.clone(),
    );
    operation.options.copy_options = options;
    let outcome = run(operation);
    assert_eq!(hits(&flush), 1);
    assert_ne!(outcome, Outcome::Ok);
    assert_eq!(read(&source_folder.join("a")), "new a");
    assert_eq!(read(&target_folder.join("a")), "old a");
    drop((flush, source));

    // Through the file system interface, as other tools rename.
    let flush = arm(&source_folder, Point::Flush, 1, Action::Fail(EIO));
    let renamed = LocalVfs.rename(
        &Location::local(source_folder.join("a")),
        &Location::local(target_folder.join("a")),
    );
    assert!(renamed.is_err());
    assert_eq!(hits(&flush), 1);
    assert_eq!(read(&target_folder.join("a")), "old a");
}

#[test]
fn cancel_ends_the_wait_for_a_flush() {
    let (dir, ..) = folders();
    let target = dir.path().join("target");
    fs::write(target.join("a"), "old a").unwrap();
    let (reached, flushing) = channel();
    let _flush = arm(
        &target,
        Point::Flush,
        1,
        Action::Call(Arc::new(move |_: &Path| {
            reached.send(()).unwrap();
            std::thread::sleep(Duration::from_secs(5));
        })),
    );
    let manager = JobManager::new(1);
    let events = manager.subscribe();
    let job = manager.submit(overwriting(&["a"], dir.path()));
    flushing.recv_timeout(Duration::from_secs(60)).unwrap();
    let cancelled = Instant::now();
    manager.cancel(job);
    loop {
        if let JobEvent::State {
            state: JobState::Finished(outcome),
            ..
        } = events.recv_timeout(Duration::from_secs(60)).unwrap()
        {
            assert_eq!(outcome, Outcome::Cancelled);
            break;
        }
    }
    assert!(cancelled.elapsed() < Duration::from_secs(4));
    assert_eq!(read(&target.join("a")), "old a");
}

/// Where the rename is several writes, the old file keeps its space until the
/// new entry is written: it is held open meanwhile.
#[test]
fn the_old_file_is_held_until_the_new_name_is_written() {
    let (dir, ..) = folders();
    let target = dir.path().join("target");
    fs::write(target.join("a"), "old a").unwrap();
    let old = fs::canonicalize(&target).unwrap().join("a");
    let (seen, looked) = channel();
    let _named = arm(
        &target,
        Point::Named,
        1,
        Action::Call(Arc::new(move |new: &Path| {
            let gone = format!("{} (deleted)", old.display());
            let held = fs::read_dir("/proc/self/fd")
                .unwrap()
                .filter_map(|fd| fs::read_link(fd.ok()?.path()).ok())
                .any(|link| link.as_os_str() == gone.as_str());
            seen.send((read(new), held)).unwrap();
        })),
    );
    assert_eq!(run(overwriting(&["a"], dir.path())), Outcome::Ok);
    assert_eq!(looked.try_recv().unwrap(), ("new a".to_owned(), true));
}

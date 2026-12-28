//! New folder and new file on a full disk, without permission and with a disk
//! error: all of what was asked for or nothing, what did not work is said, and
//! Undo takes away just what was made.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::sync::Arc;

use nix::libc::{EACCES, EIO, ENOSPC};
use tempfile::tempdir;

use super::Mkdir;
use super::fault_tests::{Reply, run, tree};
use crate::fileops::fault::{Action, Point, arm, hits};
use crate::jobs::{Operation, Outcome};
use crate::undo::{Step, UndoRecorder};
use crate::{LocalVfs, Location, Vfs};

fn mkdir(folder: &Path, name: &str) -> (Outcome, Vec<Step>) {
    let mut operation = Mkdir::new(Location::local(folder.join(name)));
    let recorder = UndoRecorder::new();
    operation.set_undo(recorder.clone());
    let outcome = run(operation, Reply::Abort);
    (
        outcome,
        recorder.take().map_or_else(Vec::new, |(_, steps)| steps),
    )
}

fn made(steps: &[Step]) -> Vec<&Location> {
    steps
        .iter()
        .map(|step| match step {
            Step::Created { location, .. } => location,
            other => panic!("{other:?}"),
        })
        .collect()
}

#[test]
fn a_folder_that_cannot_be_made_leaves_nothing_and_offers_no_undo() {
    for name in ["new", "a/b/c"] {
        for errno in [ENOSPC, EACCES, EIO] {
            let dir = tempdir().unwrap();
            let fault = arm(dir.path(), Point::Create, 1, Action::Fail(errno));
            let (outcome, steps) = mkdir(dir.path(), name);
            assert_eq!(hits(&fault), 1);
            assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
            assert!(tree(dir.path()).is_empty(), "{name}, error {errno}");
            assert!(steps.is_empty(), "{steps:?}");
        }
    }
}

/// The last level is refused by the system once the first ones are there.
#[test]
fn folders_made_on_the_way_to_one_that_fails_go_again() {
    let long = "x".repeat(300);
    for name in [format!("a/{long}/c"), format!("kept/b/{long}/c")] {
        let dir = tempdir().unwrap();
        fs::create_dir(dir.path().join("kept")).unwrap();
        let before = tree(dir.path());
        let (outcome, steps) = mkdir(dir.path(), &name);
        assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
        assert_eq!(tree(dir.path()), before);
        assert!(steps.is_empty(), "{steps:?}");
    }
}

/// Another program puts a file or a link where the first level was to be: the
/// job fails on it and must not remove it.
#[test]
fn what_appears_under_a_level_of_a_new_folder_is_not_removed() {
    for link in [false, true] {
        let dir = tempdir().unwrap();
        let theirs = dir.path().join("a");
        let appears = theirs.clone();
        let _other = arm(
            dir.path(),
            Point::Create,
            1,
            Action::Call(Arc::new(move |_| {
                if link {
                    symlink("nowhere", &appears).unwrap();
                } else {
                    fs::write(&appears, "theirs").unwrap();
                }
            })),
        );
        let (outcome, steps) = mkdir(dir.path(), "a/b/c");
        assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
        assert!(steps.is_empty(), "{steps:?}");
        if link {
            assert_eq!(fs::read_link(&theirs).unwrap(), Path::new("nowhere"));
        } else {
            assert_eq!(fs::read_to_string(&theirs).unwrap(), "theirs");
        }
    }
}

#[test]
fn undo_of_several_new_levels_takes_away_those_that_were_made() {
    let dir = tempdir().unwrap();
    let (outcome, steps) = mkdir(dir.path(), "a/b/c");
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(made(&steps), [&Location::local(dir.path().join("a"))]);
    let (outcome, steps) = mkdir(dir.path(), "a/d/e");
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(made(&steps), [&Location::local(dir.path().join("a/d"))]);
}

/// Another program made the folder meanwhile: it is not the job's to remove.
#[test]
fn a_folder_that_was_there_already_is_not_offered_to_undo() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("theirs")).unwrap();
    let (outcome, steps) = mkdir(dir.path(), "theirs");
    assert_eq!(outcome, Outcome::Ok);
    assert!(steps.is_empty(), "{steps:?}");
}

#[test]
fn a_new_folder_or_file_that_is_refused_creates_nothing() {
    for errno in [ENOSPC, EACCES, EIO] {
        let dir = tempdir().unwrap();
        let _fault = arm(dir.path(), Point::Create, 1, Action::Fail(errno));
        assert!(
            LocalVfs
                .create_file(&Location::local(dir.path().join("new")))
                .is_err()
        );
        assert!(tree(dir.path()).is_empty(), "error {errno}");
    }
    let dir = tempdir().unwrap();
    let chmod = |mode| fs::set_permissions(dir.path(), fs::Permissions::from_mode(mode)).unwrap();
    chmod(0o500);
    let file = LocalVfs.create_file(&Location::local(dir.path().join("new")));
    let (outcome, steps) = mkdir(dir.path(), "a/b");
    chmod(0o700);
    assert!(file.is_err());
    assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
    assert!(steps.is_empty() && tree(dir.path()).is_empty(), "{steps:?}");
}

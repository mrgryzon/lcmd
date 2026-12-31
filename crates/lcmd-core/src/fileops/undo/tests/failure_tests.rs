//! Undo on a full disk, without permission, with a read or write error: what
//! is not taken back stays whole where it is, is said and can be undone again,
//! and nothing another program made is replaced.

use std::fs;
use std::sync::Arc;

use super::*;
use crate::fileops::fault::{Action as Fault, Point, arm, hits};

const EIO: i32 = 5;
const ENOSPC: i32 = 28;
const EXDEV: i32 = 18;
const EACCES: i32 = 13;

const NAMES: [&str; 3] = ["one", "two", "three"];

/// The files moved into `dir`, and the journal of that move.
fn moved() -> (Fixture, Journal) {
    let f = Fixture::new();
    fs::create_dir(f.path("dir")).unwrap();
    for name in NAMES {
        f.file(name, name);
    }
    let mut journal = Journal::new();
    let sources = NAMES.iter().map(|name| f.loc(name)).collect();
    let outcome = f.record(&mut journal, Move::new(sources, f.loc("dir")), no_question);
    assert_eq!(outcome, Outcome::Ok);
    (f, journal)
}

/// Skips what failed.
fn skip(_: &JobQuestion) -> Answer {
    Answer::Skip
}

/// Every file is whole at its old place or where it was moved to, and nothing
/// temporary is left.
fn all_there(f: &Fixture, what: &str) {
    for name in NAMES {
        let places = [name.to_owned(), format!("dir/{name}")];
        let found: Vec<_> = places.iter().filter(|place| f.exists(place)).collect();
        assert!(!found.is_empty(), "{what}: {name} lost");
        for place in found {
            assert_eq!(f.read(place), name, "{what}: {place}");
        }
    }
    for folder in [f.path(""), f.path("dir")] {
        for entry in fs::read_dir(folder).into_iter().flatten() {
            let name = entry.unwrap().file_name();
            assert!(
                !name.to_string_lossy().contains(".lcmd"),
                "{what}: {name:?} left"
            );
        }
    }
}

/// An undo of a move that has to copy, because the items are on another drive
/// by now, with each step failing in turn.
#[test]
fn an_undo_of_a_move_that_fails_half_way_says_what_stays() {
    let mut failures = 0;
    for point in [
        Point::Create,
        Point::Read,
        Point::Write,
        Point::Close,
        Point::Rename,
        Point::Sync,
        Point::Unlink,
    ] {
        for errno in [ENOSPC, EACCES, EIO] {
            for nth in 1.. {
                let (f, mut journal) = moved();
                let dir = f.path("dir");
                let root = f.path("");
                // Moving each of the three back cannot be done by a rename.
                let other_drive: Vec<_> = (1..=3)
                    .map(|n| arm(&dir, Point::Rename, n, Fault::Fail(EXDEV)))
                    .collect();
                // What is removed is where the items are now.
                let below = if point == Point::Unlink { &dir } else { &root };
                // The renames of the copies come after those three.
                let skipped = if point == Point::Rename { 3 } else { 0 };
                let fault = arm(below, point, skipped + nth, Fault::Fail(errno));
                let (outcome, states) = f.undo(&mut journal, skip);
                let hit = hits(&fault) >= skipped + nth;
                drop((other_drive, fault));
                if !hit {
                    break;
                }
                let what = format!("{point:?} {nth}, error {errno}: {outcome:?}");
                all_there(&f, &what);
                for (name, state) in NAMES.iter().zip(&states) {
                    if *state == StepState::Done {
                        assert!(f.exists(name), "{what}: {name} not back");
                    }
                }
                if outcome == Outcome::Ok {
                    assert_eq!(states, [StepState::Done; 3], "{what}");
                    assert!(journal.is_empty(), "{what}: a step stayed");
                    continue;
                }
                failures += 1;
                assert!(
                    NAMES.iter().any(|name| f.exists(&format!("dir/{name}"))),
                    "{what}"
                );
                // What is not done stays in the history, and only that.
                let left = states
                    .iter()
                    .filter(|state| **state != StepState::Done)
                    .count();
                assert!(left > 0, "{what}: the failed step is gone");
                // The disk works again. A file that was copied back and then
                // kept where it was too (the copy not made durable, or the
                // source not removed) is at both places: that is asked.
                let (outcome, states) = f.undo(&mut journal, |question| {
                    assert!(
                        matches!(point, Point::Sync | Point::Unlink),
                        "{what}: {question:?}"
                    );
                    Answer::Overwrite
                });
                assert_eq!(outcome, Outcome::Ok, "{what}");
                assert_eq!(states, vec![StepState::Done; left], "{what}");
                assert!(journal.is_empty(), "{what}");
                for name in NAMES {
                    assert_eq!(f.read(name), name, "{what}");
                    assert!(!f.exists(&format!("dir/{name}")), "{what}: {name}");
                }
            }
        }
    }
    assert!(failures > 10, "only {failures} failures");
}

/// The user stops at the error: what was not tried stays in the journal and is
/// undone the next time.
#[test]
fn an_undo_that_is_stopped_at_an_error_can_be_taken_up_again() {
    let (f, mut journal) = moved();
    let dir = f.path("dir");
    let other_drive: Vec<_> = (1..=3)
        .map(|n| arm(&dir, Point::Rename, n, Fault::Fail(EXDEV)))
        .collect();
    // The second file to go back. (Not the second write below the folder: how
    // many a file needs depends on the file system.)
    let full = arm(&f.path("two"), Point::Write, 1, Fault::Fail(ENOSPC));
    let (outcome, states) = f.undo(&mut journal, |_| Answer::Abort);
    assert_eq!(outcome, Outcome::Cancelled);
    all_there(&f, "stopped");
    assert_eq!(
        states,
        [StepState::Pending, StepState::Pending, StepState::Done]
    );
    drop((other_drive, full));
    let (outcome, states) = f.undo(&mut journal, no_question);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(states, [StepState::Done; 2]);
    for name in NAMES {
        assert_eq!(f.read(name), name);
        assert!(!f.exists(&format!("dir/{name}")));
    }
}

/// Another program makes a file under the old name as the item goes back.
#[test]
fn an_undo_never_replaces_what_appears_under_the_old_name() {
    let (f, mut journal) = moved();
    let target = f.path("two");
    let appears = target.clone();
    let _other = arm(
        &target,
        Point::NoReplace,
        1,
        Fault::Call(Arc::new(move |_| fs::write(&appears, "theirs").unwrap())),
    );
    let (outcome, _) = f.undo(&mut journal, skip);
    assert_eq!(f.read("two"), "theirs", "{outcome:?}");
    assert_eq!(f.read("dir/two"), "two");
    assert_eq!(f.read("one"), "one");
    assert_eq!(f.read("three"), "three");
}

/// Restoring from the trash into a folder that refuses it: the step stays.
#[cfg(unix)]
#[test]
fn a_restore_from_the_trash_that_fails_can_be_tried_again() {
    use std::os::unix::fs::PermissionsExt;

    let f = Fixture::new();
    let mut journal = Journal::new();
    f.file("a", "a");
    f.file("sub/b", "b");
    let delete = Delete::trash(vec![f.loc("a"), f.loc("sub/b")]);
    assert_eq!(f.record(&mut journal, delete, no_question), Outcome::Ok);
    let mode = |mode| {
        fs::set_permissions(f.path("sub"), fs::Permissions::from_mode(mode)).unwrap();
    };
    mode(0o555);
    let (outcome, states) = f.undo(&mut journal, skip);
    mode(0o755);
    assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
    assert_eq!(states, [StepState::Done, StepState::Failed], "{outcome:?}");
    assert!(!f.exists("sub/b"));
    let (outcome, states) = f.undo(&mut journal, no_question);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(states, [StepState::Done]);
    assert!(journal.is_empty());
    assert_eq!(f.read("a"), "a");
    assert_eq!(f.read("sub/b"), "b");
}

/// A new folder and then a move, of which the second file cannot go back.
fn moved_after_a_folder() -> (Fixture, Journal) {
    let f = Fixture::new();
    for name in NAMES {
        f.file(name, name);
    }
    let mut journal = Journal::new();
    let folder = Mkdir::new(f.loc("dir"));
    assert_eq!(f.record(&mut journal, folder, no_question), Outcome::Ok);
    let sources = NAMES.iter().map(|name| f.loc(name)).collect();
    let moving = Move::new(sources, f.loc("dir"));
    assert_eq!(f.record(&mut journal, moving, no_question), Outcome::Ok);
    (f, journal)
}

/// `dir/two` cannot go back: it is on another drive by now, and the disk is full.
fn two_cannot_go_back(f: &Fixture) -> [crate::fileops::fault::Armed; 2] {
    [
        arm(&f.path("dir/two"), Point::Rename, 1, Fault::Fail(EXDEV)),
        arm(&f.path("two"), Point::Write, 1, Fault::Fail(ENOSPC)),
    ]
}

/// One step of an entry fails each time: it leaves the history after the second
/// failure, and the older entry can be undone.
#[test]
fn a_step_that_fails_twice_leaves_the_history() {
    let (f, mut journal) = moved_after_a_folder();
    let fault = two_cannot_go_back(&f);
    let (outcome, states) = f.undo(&mut journal, skip);
    drop(fault);
    assert_eq!(
        states,
        [StepState::Done, StepState::Failed, StepState::Done],
        "{outcome:?}"
    );
    assert_eq!(journal.len(), 2);

    let fault = two_cannot_go_back(&f);
    let (outcome, states) = f.undo(&mut journal, skip);
    drop(fault);
    assert_eq!(states, [StepState::Failed], "{outcome:?}");
    assert_eq!(journal.len(), 1, "the step stayed");
    assert_eq!(f.read("dir/two"), "two");

    // The older entry is next; its folder still holds the file, so it is kept.
    fs::rename(f.path("dir/two"), f.path("two")).unwrap();
    let (outcome, states) = f.undo(&mut journal, no_question);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(states, [StepState::Done]);
    assert!(journal.is_empty());
    assert!(!f.exists("dir"));
}

/// Cancel at the error is not a failure of the step.
#[test]
fn a_step_that_was_stopped_is_not_counted_as_failed() {
    let (f, mut journal) = moved_after_a_folder();
    for _ in 0..3 {
        let fault = two_cannot_go_back(&f);
        let (outcome, _) = f.undo(&mut journal, |_| Answer::Abort);
        drop(fault);
        assert_ne!(outcome, Outcome::Ok);
    }
    assert_eq!(journal.len(), 2);
}

/// What left the history undone is told apart from what only left it.
#[test]
fn the_journal_knows_what_was_undone() {
    let (f, mut journal) = moved_after_a_folder();
    let moving = journal.last().unwrap().id;
    for _ in 0..2 {
        let fault = two_cannot_go_back(&f);
        f.undo(&mut journal, skip);
        drop(fault);
    }
    assert!(journal.entry(moving).is_none());
    assert!(!journal.was_undone(moving), "it failed twice");

    fs::rename(f.path("dir/two"), f.path("two")).unwrap();
    let making = journal.last().unwrap().id;
    assert!(!journal.was_undone(making));
    assert_eq!(f.undo(&mut journal, no_question).0, Outcome::Ok);
    assert!(journal.was_undone(making));

    let (f, mut journal) = moved();
    let moving = journal.last().unwrap().id;
    journal.forget_replaced(&[f.loc("dir/one")]);
    assert_eq!(f.undo(&mut journal, no_question).0, Outcome::Ok);
    assert!(!journal.was_undone(moving), "one step was replaced");
}

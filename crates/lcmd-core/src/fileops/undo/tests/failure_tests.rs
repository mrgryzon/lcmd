//! Undo on a full disk, without permission, with a read or write error: what
//! is not taken back stays whole where it is and is said, the rest can still
//! be undone, and nothing another program made is replaced.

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
                let _other_drive: Vec<_> = (1..=3)
                    .map(|n| arm(&dir, Point::Rename, n, Fault::Fail(EXDEV)))
                    .collect();
                // What is removed is where the items are now.
                let below = if point == Point::Unlink { &dir } else { &root };
                // The renames of the copies come after those three.
                let skipped = if point == Point::Rename { 3 } else { 0 };
                let fault = arm(below, point, skipped + nth, Fault::Fail(errno));
                let (outcome, states) = f.undo(&mut journal, skip);
                let what = format!("{point:?} {nth}, error {errno}: {outcome:?}");
                all_there(&f, &what);
                if hits(&fault) < skipped + nth {
                    break;
                }
                for (name, state) in NAMES.iter().zip(&states) {
                    if *state == StepState::Done {
                        assert!(f.exists(name), "{what}: {name} not back");
                    }
                }
                if outcome == Outcome::Ok {
                    assert_eq!(states, [StepState::Done; 3], "{what}");
                } else {
                    failures += 1;
                    assert!(
                        NAMES.iter().any(|name| f.exists(&format!("dir/{name}"))),
                        "{what}"
                    );
                }
                assert!(journal.is_empty(), "{what}: a step stayed");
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

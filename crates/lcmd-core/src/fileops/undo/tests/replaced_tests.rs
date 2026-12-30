//! What a later job replaces can no longer be taken away by an older step.

use super::*;
use crate::Rename;

fn overwrite(_: &JobQuestion) -> Answer {
    Answer::Overwrite
}

fn copy(f: &Fixture, from: &str, to: &str) -> Copy {
    Copy::new(vec![f.loc(from)], f.loc(to))
}

fn moving(f: &Fixture, from: &str, to: &str) -> Move {
    Move::new(vec![f.loc(from)], f.loc(to))
}

fn fixture() -> Fixture {
    let f = Fixture::new();
    f.file("a.txt", "alpha");
    fs::create_dir_all(f.path("other")).unwrap();
    f
}

/// The older copy and the original that was moved onto it look the same.
#[test]
fn a_move_onto_an_older_copy_leaves_nothing_to_take_away() {
    let f = fixture();
    let mut journal = Journal::new();
    f.record(&mut journal, copy(&f, "a.txt", "other"), no_question);
    let outcome = f.record(&mut journal, moving(&f, "a.txt", "other"), overwrite);
    assert_eq!(outcome, Outcome::Ok);
    assert!(journal.is_empty(), "{:?}", journal.last());
    assert_eq!(f.read("other/a.txt"), "alpha");
}

#[test]
fn a_copy_onto_an_older_copy_drops_it() {
    let f = fixture();
    let mut journal = Journal::new();
    f.record(&mut journal, copy(&f, "a.txt", "other"), no_question);
    let outcome = f.record(&mut journal, copy(&f, "a.txt", "other"), overwrite);
    assert_eq!(outcome, Outcome::Ok);
    assert!(journal.is_empty(), "{:?}", journal.last());
}

#[test]
fn a_move_onto_an_older_move_keeps_the_other_items_of_it() {
    let f = fixture();
    f.file("b.txt", "beta");
    let mut journal = Journal::new();
    let both = Move::new(vec![f.loc("a.txt"), f.loc("b.txt")], f.loc("other"));
    f.record(&mut journal, both, no_question);
    f.file("a.txt", "newer");
    let outcome = f.record(&mut journal, moving(&f, "a.txt", "other"), overwrite);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(journal.len(), 1);
    f.undo(&mut journal, no_question);
    assert_eq!(f.read("b.txt"), "beta");
    assert_eq!(f.read("other/a.txt"), "newer");
    assert!(!f.exists("a.txt"));
}

#[test]
fn a_rename_is_forgotten_when_its_new_name_is_replaced() {
    let f = fixture();
    let mut journal = Journal::new();
    let rename = Rename::new(f.loc("a.txt"), f.loc("other/b.txt"));
    f.record(&mut journal, rename, no_question);
    f.file("b.txt", "beta");
    f.record(&mut journal, copy(&f, "b.txt", "other"), overwrite);
    assert!(journal.is_empty(), "{:?}", journal.last());
}

#[test]
fn a_new_folder_with_a_replaced_file_inside_is_not_taken_away() {
    let f = Fixture::new();
    f.file("src/a.txt", "alpha");
    fs::create_dir_all(f.path("other")).unwrap();
    let mut journal = Journal::new();
    f.record(&mut journal, copy(&f, "src", "other"), no_question);
    let inside = Move::new(vec![f.loc("src/a.txt")], f.loc("other/src"));
    let outcome = f.record(&mut journal, inside, overwrite);
    assert_eq!(outcome, Outcome::Ok);
    assert!(journal.is_empty(), "{:?}", journal.last());
}

/// Merged folders are not replaced, the files written over in them are.
#[test]
fn a_merge_that_writes_over_a_file_forgets_the_folder_that_held_it() {
    let f = Fixture::new();
    f.file("src/a.txt", "alpha");
    fs::create_dir_all(f.path("other")).unwrap();
    let mut journal = Journal::new();
    f.record(&mut journal, copy(&f, "src", "other"), no_question);
    f.record(&mut journal, moving(&f, "src", "other"), overwrite);
    assert!(journal.is_empty(), "{:?}", journal.last());
    assert_eq!(f.read("other/src/a.txt"), "alpha");
}

/// The control: what only adds to a new folder leaves its step, which is
/// undone once the addition is.
#[test]
fn a_new_file_in_a_new_folder_leaves_the_older_step() {
    let f = fixture();
    let mut journal = Journal::new();
    f.record(&mut journal, Mkdir::new(f.loc("other/new")), no_question);
    f.record(&mut journal, copy(&f, "a.txt", "other/new"), no_question);
    assert_eq!(journal.len(), 2);
    f.undo(&mut journal, no_question);
    let (outcome, _) = f.undo(&mut journal, no_question);
    assert_eq!(outcome, Outcome::Ok);
    assert!(!f.exists("other/new"));
}

#[test]
fn a_skipped_conflict_replaces_nothing() {
    let f = fixture();
    let mut journal = Journal::new();
    f.record(&mut journal, copy(&f, "a.txt", "other"), no_question);
    f.record(&mut journal, moving(&f, "a.txt", "other"), |_| Answer::Skip);
    assert_eq!(journal.len(), 1);
    let (outcome, _) = f.undo(&mut journal, no_question);
    assert_eq!(outcome, Outcome::Ok);
    assert!(!f.exists("other/a.txt"));
    assert_eq!(f.read("a.txt"), "alpha");
}

/// What was replaced before the Cancel counts.
#[test]
fn a_cancelled_job_forgets_what_it_had_replaced() {
    let f = fixture();
    f.file("b.txt", "beta");
    let mut journal = Journal::new();
    let both = |f: &Fixture| Copy::new(vec![f.loc("a.txt"), f.loc("b.txt")], f.loc("other"));
    f.record(&mut journal, both(&f), no_question);
    let mut asked = 0;
    let outcome = f.record(&mut journal, both(&f), |_| {
        asked += 1;
        if asked == 1 {
            Answer::Overwrite
        } else {
            Answer::Abort
        }
    });
    assert_eq!(outcome, Outcome::Cancelled);
    assert_eq!(journal.len(), 1);
    assert_eq!(journal.last().unwrap().items(), 1);
    f.undo(&mut journal, no_question);
    assert!(f.exists("other/a.txt") && !f.exists("other/b.txt"));
}

//! Copy and move with a name mask (`rename_mask`): the names of the top-level
//! sources change, the files inside copied folders keep theirs.

use std::fs;
use std::path::Path;
use std::time::Duration;

use tempfile::tempdir;

use super::CopyOptions;
use super::copy::Copy;
use super::move_op::Move;
use crate::Location;
use crate::jobs::{Answer, JobEvent, JobManager, JobQuestion, JobState, Operation, Outcome};

fn run(
    operation: impl Operation + 'static,
    mut answer: impl FnMut(&JobQuestion) -> Answer,
) -> Outcome {
    let manager = JobManager::new(1);
    let events = manager.subscribe();
    let id = manager.submit(operation);
    loop {
        match events.recv_timeout(Duration::from_secs(10)).unwrap() {
            JobEvent::State {
                id: event,
                state: JobState::Finished(outcome),
            } if event == id => return outcome,
            JobEvent::Question {
                question, reply, ..
            } => {
                let _ = reply.send(answer(&question));
            }
            _ => {}
        }
    }
}

fn masked(mask: &str) -> CopyOptions {
    CopyOptions {
        rename_mask: Some(mask.to_owned()),
        ..CopyOptions::default()
    }
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn no_question(question: &JobQuestion) -> Answer {
    panic!("unexpected question {question:?}");
}

#[test]
fn copying_two_files_applies_the_mask_to_each() {
    let root = tempdir().unwrap();
    let (src, dst) = (root.path().join("src"), root.path().join("dst"));
    write(&src.join("a.txt"), "A");
    write(&src.join("b.txt"), "B");
    fs::create_dir_all(&dst).unwrap();
    let outcome = run(
        Copy::with_options(
            vec![
                Location::local(src.join("a.txt")),
                Location::local(src.join("b.txt")),
            ],
            Location::local(&dst),
            masked("*_old.*"),
        ),
        no_question,
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(names(&dst), ["a_old.txt", "b_old.txt"]);
    assert_eq!(fs::read_to_string(dst.join("b_old.txt")).unwrap(), "B");
    assert_eq!(names(&src), ["a.txt", "b.txt"]);
}

#[test]
fn a_copied_folder_gets_the_masked_name_and_its_files_keep_theirs() {
    let root = tempdir().unwrap();
    let (src, dst) = (root.path().join("src"), root.path().join("dst"));
    write(&src.join("proj.d/inner.txt"), "in");
    write(&src.join("proj.d/deep/more.rs"), "more");
    fs::create_dir_all(&dst).unwrap();
    let outcome = run(
        Copy::with_options(
            vec![Location::local(src.join("proj.d"))],
            Location::local(&dst),
            masked("*.bak"),
        ),
        no_question,
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(names(&dst), ["proj.bak"]);
    assert_eq!(
        fs::read_to_string(dst.join("proj.bak/inner.txt")).unwrap(),
        "in"
    );
    assert_eq!(
        fs::read_to_string(dst.join("proj.bak/deep/more.rs")).unwrap(),
        "more"
    );
}

#[test]
fn two_sources_with_one_name_ask_the_already_exists_question_once() {
    let root = tempdir().unwrap();
    let (src, dst) = (root.path().join("src"), root.path().join("dst"));
    write(&src.join("a.txt"), "first");
    write(&src.join("a.log"), "second");
    fs::create_dir_all(&dst).unwrap();
    let mut questions = 0;
    let outcome = run(
        Copy::with_options(
            vec![
                Location::local(src.join("a.txt")),
                Location::local(src.join("a.log")),
            ],
            Location::local(&dst),
            masked("*.bak"),
        ),
        |question| {
            assert!(matches!(question, JobQuestion::Conflict { .. }));
            questions += 1;
            Answer::Skip
        },
    );
    assert_eq!(questions, 1);
    assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
    assert_eq!(names(&dst), ["a.bak"]);
    assert_eq!(fs::read_to_string(dst.join("a.bak")).unwrap(), "first");
}

#[test]
fn a_missing_folder_is_an_error_and_nothing_is_created() {
    let root = tempdir().unwrap();
    let src = root.path().join("src");
    write(&src.join("a.txt"), "A");
    let missing = root.path().join("missing");
    let outcome = run(
        Copy::with_options(
            vec![Location::local(src.join("a.txt"))],
            Location::local(&missing),
            masked("*.bak"),
        ),
        no_question,
    );
    assert!(!matches!(outcome, Outcome::Ok), "{outcome:?}");
    assert!(!missing.exists());
}

#[test]
fn moving_renames_within_one_file_system() {
    let root = tempdir().unwrap();
    let (src, dst) = (root.path().join("src"), root.path().join("dst"));
    write(&src.join("a.txt"), "A");
    write(&src.join("dir/inner.txt"), "in");
    fs::create_dir_all(&dst).unwrap();
    let mut op = Move::new(
        vec![
            Location::local(src.join("a.txt")),
            Location::local(src.join("dir")),
        ],
        Location::local(&dst),
    );
    op.options.copy_options = masked("new_*");
    assert_eq!(run(op, no_question), Outcome::Ok);
    assert_eq!(names(&dst), ["new_a.txt", "new_dir"]);
    assert_eq!(
        fs::read_to_string(dst.join("new_dir/inner.txt")).unwrap(),
        "in"
    );
    assert_eq!(names(&src), Vec::<String>::new());
}

#[test]
fn a_masked_copy_that_also_filters_renames_the_top_level_only() {
    let root = tempdir().unwrap();
    let (src, dst) = (root.path().join("src"), root.path().join("dst"));
    write(&src.join("tree/keep.txt"), "k");
    write(&src.join("tree/skip.bin"), "s");
    fs::create_dir_all(&dst).unwrap();
    let mut options = masked("*.bak");
    options.mask = Some(crate::Mask::parse("*.txt").unwrap());
    let outcome = run(
        Copy::with_options(
            vec![Location::local(src.join("tree"))],
            Location::local(&dst),
            options,
        ),
        no_question,
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(names(&dst.join("tree.bak")), ["keep.txt"]);
}

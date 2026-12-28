//! Copy with `duplicate_in_place`: what is copied into its own folder gets a
//! free name, without a question.

use std::fs;
use std::time::Duration;

use tempfile::tempdir;

use super::CopyOptions;
use super::copy::Copy;
use crate::Location;
use crate::jobs::{JobEvent, JobManager, JobState, Outcome};

fn run(sources: Vec<Location>, target: Location) -> Outcome {
    let options = CopyOptions {
        duplicate_in_place: true,
        ..CopyOptions::default()
    };
    let manager = JobManager::new(1);
    let events = manager.subscribe();
    let id = manager.submit(Copy::with_options(sources, target, options));
    loop {
        match events.recv_timeout(Duration::from_secs(10)).unwrap() {
            JobEvent::State {
                id: event,
                state: JobState::Finished(outcome),
            } if event == id => return outcome,
            JobEvent::Question { question, .. } => panic!("unexpected question {question:?}"),
            _ => {}
        }
    }
}

#[test]
fn files_and_folders_of_the_target_get_free_names() {
    let root = tempdir().unwrap();
    let (here, elsewhere) = (root.path().join("here"), root.path().join("elsewhere"));
    fs::create_dir_all(here.join("v1.2/sub")).unwrap();
    fs::create_dir_all(&elsewhere).unwrap();
    fs::write(here.join("a.txt"), "A").unwrap();
    fs::write(here.join("a (1).txt"), "taken").unwrap();
    fs::write(here.join("v1.2/sub/in.txt"), "in").unwrap();
    fs::write(elsewhere.join("b.txt"), "B").unwrap();
    let sources = vec![
        Location::local(here.join("a.txt")),
        Location::local(here.join("v1.2")),
        Location::local(elsewhere.join("b.txt")),
    ];
    let outcome = run(sources, Location::local(&here));
    assert!(matches!(outcome, Outcome::Ok), "{outcome:?}");
    let mut names: Vec<_> = fs::read_dir(&here)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "a (1).txt",
            "a (2).txt",
            "a.txt",
            "b.txt",
            "v1.2",
            "v1.2 (1)"
        ]
    );
    assert_eq!(fs::read_to_string(here.join("a (2).txt")).unwrap(), "A");
    assert_eq!(fs::read_to_string(here.join("a.txt")).unwrap(), "A");
    assert_eq!(
        fs::read_to_string(here.join("v1.2 (1)/sub/in.txt")).unwrap(),
        "in"
    );
}

#[test]
fn a_folder_copied_into_itself_is_still_refused() {
    let root = tempdir().unwrap();
    let folder = root.path().join("folder");
    fs::create_dir_all(&folder).unwrap();
    let outcome = run(vec![Location::local(&folder)], Location::local(&folder));
    assert!(!matches!(outcome, Outcome::Ok), "{outcome:?}");
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
}

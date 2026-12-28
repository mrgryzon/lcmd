use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tempfile::tempdir;

use crate::jobs::{Answer, JobEvent, JobManager, JobQuestion, JobState, Outcome};
use crate::ops::Delete;
use crate::platform::cannot_recycle::CannotRecycle;
use crate::platform::{BasicPlatform, Capabilities, FreeSpace, PlatformServices, UserDirs, Volume};
use crate::{Location, VfsError, VfsRegistry};

/// The Recycle Bin of Windows: takes what it can of a call and reports the first
/// failure. Names say what happens: `share*` has no bin, `big*` is too large,
/// `mounted*` has a disk mounted inside, `used*` is in use and `denied*` needs a right the user has not got.
#[derive(Default)]
struct Bin(Mutex<HashSet<String>>);

fn name(location: &Location) -> String {
    let Location::Local(path) = location else {
        panic!("{location}")
    };
    path.file_name().unwrap().to_str().unwrap().to_owned()
}

impl PlatformServices for Bin {
    fn volumes(&self) -> Result<Vec<Volume>, VfsError> {
        Ok(Vec::new())
    }
    fn user_dirs(&self) -> UserDirs {
        UserDirs::default()
    }
    fn free_space(&self, loc: &Location) -> Result<FreeSpace, VfsError> {
        BasicPlatform.free_space(loc)
    }
    fn open_default(&self, _loc: &Location) -> Result<(), VfsError> {
        Ok(())
    }
    fn trash(&self, locs: &[Location]) -> Result<(), VfsError> {
        let mut first = None;
        for location in locs {
            let name = name(location);
            let refusal = if name.starts_with("share") {
                std::io::Error::other(CannotRecycle::NoBin)
            } else if name.starts_with("big") {
                std::io::Error::other(CannotRecycle::TooLarge)
            } else if name.starts_with("mounted") {
                std::io::Error::other(CannotRecycle::Mounted)
            } else if name.starts_with("used") {
                std::io::Error::other("in use")
            } else if name.starts_with("denied") {
                std::io::ErrorKind::PermissionDenied.into()
            } else {
                let Location::Local(path) = location else {
                    panic!("{location}")
                };
                fs::remove_file(path).unwrap();
                self.0.lock().unwrap().insert(name);
                continue;
            };
            first.get_or_insert(VfsError::from_io(location, refusal));
        }
        first.map_or(Ok(()), Err)
    }
    fn reveal(&self, _loc: &Location) -> Result<(), VfsError> {
        Ok(())
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            trash: true,
            ..Capabilities::default()
        }
    }
}

struct Run {
    outcome: Outcome,
    asked: Vec<(CannotRecycle, usize, usize)>,
    recycled: usize,
    /// How many the last progress says were deleted for good.
    erased: u64,
}

/// Deletes new files with `names` in `root` to the bin and answers each question.
fn delete(root: &Path, names: &[String], answer: impl Fn(CannotRecycle) -> Answer) -> Run {
    let sources = names
        .iter()
        .map(|name| {
            fs::write(root.join(name), b"x").unwrap();
            Location::local(root.join(name))
        })
        .collect();
    let bin = Arc::new(Bin::default());
    let manager = JobManager::with_services(1, Arc::new(VfsRegistry::default()), bin.clone());
    let events = manager.subscribe();
    let id = manager.submit(Delete::trash(sources));
    let mut asked = Vec::new();
    let mut erased = 0;
    let outcome = loop {
        match events.recv_timeout(Duration::from_secs(20)).unwrap() {
            JobEvent::Question {
                question:
                    JobQuestion::NotRecyclable {
                        files,
                        count,
                        reason,
                    },
                reply,
                ..
            } => {
                asked.push((reason, files.len(), count));
                reply.send(answer(reason)).unwrap();
            }
            JobEvent::Progress { progress, .. } => erased = progress.erased,
            JobEvent::Question { question, .. } => panic!("{question:?}"),
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => break outcome,
            JobEvent::State { .. } => {}
        }
    };
    let recycled = bin.0.lock().unwrap().len();
    Run {
        outcome,
        asked,
        recycled,
        erased,
    }
}

fn left(root: &Path) -> usize {
    fs::read_dir(root).unwrap().count()
}

/// More than one part, with refused ones in each of them.
fn mixed() -> Vec<String> {
    let mut names: Vec<String> = (0..240)
        .map(|n| match n % 40 {
            7 => format!("share{n}"),
            _ => format!("file{n}"),
        })
        .collect();
    names.push("big.iso".to_owned());
    names
}

#[test]
fn each_reason_is_asked_about_once_after_the_others_are_in_the_bin() {
    let root = tempdir().unwrap();
    let run = delete(root.path(), &mixed(), |reason| match reason {
        CannotRecycle::NoBin => Answer::Delete,
        _ => Answer::Skip,
    });
    assert_eq!(
        run.asked,
        [
            (CannotRecycle::NoBin, 5, 6),
            (CannotRecycle::TooLarge, 1, 1)
        ]
    );
    assert_eq!(run.recycled, 234);
    assert_eq!(run.erased, 6);
    // The answer "Delete" removed its six files, "Skip" kept the other one.
    assert_eq!(left(root.path()), 1);
    let Outcome::Partial {
        errors, skipped, ..
    } = run.outcome
    else {
        panic!("{:?}", run.outcome)
    };
    assert_eq!(errors, []);
    assert_eq!(skipped, [Location::local(root.path().join("big.iso"))]);
}

#[test]
fn nothing_is_deleted_for_good_when_the_question_is_aborted() {
    let root = tempdir().unwrap();
    let run = delete(root.path(), &mixed(), |_| Answer::Abort);
    assert_eq!(run.outcome, Outcome::Cancelled);
    assert_eq!(run.asked.len(), 1);
    assert_eq!(run.erased, 0);
    assert_eq!(left(root.path()), 7);
}

#[test]
fn a_file_in_use_is_an_error_and_no_question() {
    let root = tempdir().unwrap();
    let names = ["share", "used", "file"].map(str::to_owned);
    let run = delete(root.path(), &names, |_| Answer::Delete);
    assert_eq!(run.asked, [(CannotRecycle::NoBin, 1, 1)]);
    let Outcome::Partial { errors, .. } = run.outcome else {
        panic!("{:?}", run.outcome)
    };
    assert_eq!(errors.len(), 1);
    assert_eq!(
        errors[0].location,
        Location::local(root.path().join("used"))
    );
    assert_eq!(left(root.path()), 1);
}

/// No question says it, so the job itself has to say it in plain words.
#[test]
fn a_refusal_without_a_question_is_told_with_its_sentence() {
    let root = tempdir().unwrap();
    let run = delete(root.path(), &["denied".to_owned()], |_| Answer::Skip);
    assert_eq!(run.asked, []);
    let Outcome::Partial { errors, .. } = run.outcome else {
        panic!("{:?}", run.outcome)
    };
    let message = &errors[0].message;
    assert_eq!(message.plain(), "You do not have permission to do this.");
    assert!(message.technical().unwrap().contains("denied"), "{message}");
}

/// Deleting for good would refuse it as well, so that is not offered.
#[test]
fn a_folder_with_a_disk_mounted_inside_is_an_error_and_no_question() {
    let root = tempdir().unwrap();
    let names = ["mounted", "file"].map(str::to_owned);
    let run = delete(root.path(), &names, |_| Answer::Delete);
    assert_eq!(run.asked, []);
    assert_eq!(run.recycled, 1);
    let Outcome::Partial { errors, .. } = run.outcome else {
        panic!("{:?}", run.outcome)
    };
    assert_eq!(errors.len(), 1);
    assert_eq!(
        errors[0].location,
        Location::local(root.path().join("mounted"))
    );
    assert_eq!(errors[0].message, "Another disk is mounted inside.");
    assert_eq!(left(root.path()), 1);
}

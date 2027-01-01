//! Deleting folders that hold read-only folders of the user: the delete job asks
//! once (`JobQuestion::ReadOnlyFolders`), and "Apply to all" answers it for the rest
//! of the job. Every tree is a temporary directory.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use super::Delete;
use crate::jobs::{JobEvent, JobManager, JobQuestion, JobState, Outcome};
use crate::{Answer, Location, VfsRegistry};

struct Tree {
    dir: tempfile::TempDir,
}

impl Tree {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// `name/` with a 0555 folder, a 0500 folder and a 0000 folder inside, each
    /// holding a file and a read-only subfolder.
    fn read_only(&self, name: &str) -> PathBuf {
        let root = self.path(name);
        for (folder, mode) in [("ro", 0o555), ("private", 0o500), ("locked", 0o000)] {
            fs::create_dir_all(root.join(folder).join("inner")).unwrap();
            fs::write(root.join(folder).join("inner/f.txt"), "f").unwrap();
            fs::write(root.join(folder).join("g.txt"), "g").unwrap();
            chmod(&root.join(folder).join("inner"), 0o555);
            chmod(&root.join(folder), mode);
        }
        fs::write(root.join("top.txt"), "t").unwrap();
        root
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        make_writable(self.dir.path());
    }
}

fn make_writable(path: &Path) {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return;
    };
    if metadata.is_dir() {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
        for entry in fs::read_dir(path).into_iter().flatten().flatten() {
            make_writable(&entry.path());
        }
    }
}

fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// What a delete job asked and how it ended.
struct Run {
    /// The folders the read-only question was asked about, in order.
    read_only: Vec<Location>,
    /// The texts of error questions.
    errors: Vec<String>,
    outcome: Outcome,
}

/// Deletes `paths` permanently, answering the read-only question with `answers`
/// (then Abort) and every error question with Skip.
fn delete(paths: &[&Path], answers: &[Answer]) -> Run {
    let manager = JobManager::with_services(
        1,
        Arc::new(VfsRegistry::default()),
        Arc::new(crate::BasicPlatform),
    );
    let events = manager.subscribe();
    let id = manager.submit(Delete::permanent(
        paths.iter().map(|path| Location::local(*path)).collect(),
    ));
    let mut answers = answers.iter();
    let mut run = Run {
        read_only: Vec::new(),
        errors: Vec::new(),
        outcome: Outcome::Ok,
    };
    loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::Question {
                id: event_id,
                question,
                reply,
            } if event_id == id => {
                let answer = match question {
                    JobQuestion::ReadOnlyFolders { loc } => {
                        run.read_only.push(loc);
                        answers.next().cloned().unwrap_or(Answer::Abort)
                    }
                    JobQuestion::Error { err, .. } => {
                        run.errors.push(err);
                        Answer::Skip
                    }
                    other => panic!("unexpected question {other:?}"),
                };
                reply.send(answer).unwrap();
            }
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => {
                run.outcome = outcome;
                return run;
            }
            _ => {}
        }
    }
}

fn all(answer: Answer) -> Answer {
    Answer::ApplyToAll(Box::new(answer))
}

#[test]
fn delete_and_apply_to_all_deletes_every_item_after_one_question() {
    let tree = Tree::new();
    let first = tree.read_only("first");
    let second = tree.read_only("second");
    let run = delete(&[&first, &second], &[all(Answer::Delete)]);
    assert_eq!(run.read_only, vec![Location::local(&first)], "asked once");
    assert!(run.errors.is_empty(), "{:?}", run.errors);
    assert_eq!(run.outcome, Outcome::Ok);
    assert!(!exists(&first));
    assert!(!exists(&second));
}

#[test]
fn delete_without_apply_to_all_asks_again_for_the_next_item() {
    let tree = Tree::new();
    let first = tree.read_only("first");
    let second = tree.read_only("second");
    let run = delete(&[&first, &second], &[Answer::Delete, Answer::Delete]);
    assert_eq!(run.read_only.len(), 2);
    assert_eq!(run.outcome, Outcome::Ok);
    assert!(!exists(&first));
    assert!(!exists(&second));
}

#[test]
fn skip_leaves_the_item_untouched_and_reports_it_and_the_job_goes_on() {
    let tree = Tree::new();
    let kept = tree.read_only("kept");
    let plain = tree.path("plain");
    fs::create_dir_all(plain.join("sub")).unwrap();
    let run = delete(&[&kept, &plain], &[Answer::Skip]);
    assert_eq!(run.read_only, vec![Location::local(&kept)]);
    assert_eq!(
        run.outcome,
        Outcome::Partial {
            errors: Vec::new(),
            skipped: vec![Location::local(&kept)],
            links: crate::jobs::LeftOutLinks::default(),
        }
    );
    // Nothing of the skipped item was removed, not even its writable parts.
    assert!(exists(&kept.join("top.txt")));
    assert!(exists(&kept.join("ro/g.txt")));
    assert!(!exists(&plain));
}

#[test]
fn skip_with_apply_to_all_skips_later_items_without_asking() {
    let tree = Tree::new();
    let first = tree.read_only("first");
    let second = tree.read_only("second");
    let run = delete(&[&first, &second], &[all(Answer::Skip)]);
    assert_eq!(run.read_only.len(), 1);
    assert!(
        matches!(&run.outcome, Outcome::Partial { skipped, .. } if skipped.len() == 2),
        "{:?}",
        run.outcome
    );
    assert!(exists(&first) && exists(&second));
}

#[test]
fn abort_stops_the_job() {
    let tree = Tree::new();
    let first = tree.read_only("first");
    let second = tree.read_only("second");
    let run = delete(&[&first, &second], &[Answer::Abort]);
    assert_eq!(run.read_only.len(), 1);
    assert_eq!(run.outcome, Outcome::Cancelled);
    assert!(exists(&first.join("top.txt")) && exists(&second.join("top.txt")));
}

#[test]
fn writable_trees_are_deleted_without_a_question() {
    let tree = Tree::new();
    let root = tree.path("plain");
    fs::create_dir_all(root.join("a/b")).unwrap();
    fs::write(root.join("a/b/c.txt"), "c").unwrap();
    let run = delete(&[&root], &[]);
    assert_eq!(run.read_only, Vec::<Location>::new());
    assert_eq!(run.outcome, Outcome::Ok);
    assert!(!exists(&root));
}

#[test]
fn a_link_to_a_read_only_folder_outside_is_removed_as_a_link() {
    let tree = Tree::new();
    let outside = tree.path("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("precious.txt"), "precious").unwrap();
    chmod(&outside, 0o555);
    let root = tree.read_only("root");
    symlink(&outside, root.join("link-out")).unwrap();

    let run = delete(&[&root], &[Answer::Delete]);

    assert_eq!(run.outcome, Outcome::Ok);
    assert!(!exists(&root));
    let mode = fs::metadata(&outside).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode, 0o555, "the link target is not made writable");
    assert_eq!(
        fs::read_to_string(outside.join("precious.txt")).unwrap(),
        "precious"
    );
}

#[test]
fn a_folder_that_cannot_be_removed_anyway_goes_to_the_error_question() {
    // The folder the item is in is read-only: never changed, so the item stays.
    let tree = Tree::new();
    let parent = tree.path("parent");
    let root = parent.join("root");
    fs::create_dir_all(root.join("ro")).unwrap();
    chmod(&root.join("ro"), 0o555);
    chmod(&parent, 0o555);
    let run = delete(&[&root], &[Answer::Delete]);
    assert_eq!(run.read_only.len(), 1);
    assert_eq!(run.errors.len(), 1, "{:?}", run.errors);
    assert!(exists(&root));
    let mode = fs::metadata(&parent).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode, 0o555);
}

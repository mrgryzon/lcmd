//! A destination that is the source reached another way: nothing of the
//! source is written over, and a move never removes the only copy.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::time::{Duration, SystemTime};

use tempfile::{TempDir, tempdir};

use super::CopyOptions;
use super::copy::Copy;
use super::move_op::Move;
use crate::jobs::{Answer, ConflictPolicy, JobEvent, JobManager, JobState, Operation, Outcome};
use crate::{Location, Mask};

pub(super) const POLICIES: [ConflictPolicy; 5] = [
    ConflictPolicy::Overwrite,
    ConflictPolicy::OverwriteOlder,
    ConflictPolicy::OverwriteSmaller,
    ConflictPolicy::OverwriteLarger,
    ConflictPolicy::RenameExisting,
];

fn run(operation: impl Operation + 'static) -> Outcome {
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
                eprintln!("unexpected question {question:?}");
                let _ = reply.send(Answer::Abort);
            }
            _ => {}
        }
    }
}

pub(super) fn file(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn older(path: &Path) {
    fs::File::open(path)
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH + Duration::new(1_500_000_000, 0))
        .unwrap();
}

/// `src/m` with two files in the folders `d` and `other`, and an empty
/// `dst/m`.
pub(super) fn fixture() -> TempDir {
    let root = tempdir().unwrap();
    file(&root.path().join("src/m/d/f"), "content of d");
    file(&root.path().join("src/m/other/f"), "content of other");
    file(&root.path().join("src/m/top"), "content of top");
    fs::create_dir_all(root.path().join("dst/m")).unwrap();
    root
}

/// Every content of the fixture's source is still in some real file.
pub(super) fn assert_nothing_lost(root: &Path, contents: &[&str], case: &str) {
    fn walk(folder: &Path, found: &mut Vec<String>) {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let kind = fs::symlink_metadata(&path).unwrap();
            if kind.is_dir() {
                walk(&path, found);
            } else if kind.is_file() {
                found.push(fs::read_to_string(&path).unwrap());
            }
        }
    }
    let mut found = Vec::new();
    walk(root, &mut found);
    for content in contents {
        assert!(
            found.iter().any(|there| there == content),
            "{case}: {content:?} is gone; left: {found:?}"
        );
    }
}

pub(super) const CONTENTS: [&str; 3] = ["content of d", "content of other", "content of top"];

#[derive(Clone, Copy, Debug)]
pub(super) enum Layout {
    /// `dst/m/d` -> `src/m/d`.
    FolderLinkToItself,
    /// `dst/m/d` -> `src/m/other`.
    FolderLinkToAnotherFolder,
    /// `dst/m/d` -> `src/m`, the folder above.
    FolderLinkToTheSource,
    /// `dst/m/d/f` -> `src/m/d/f`.
    FileLinkToItself,
    /// `dst/m/d/f` -> `src/m/other/f`.
    FileLinkToAnotherFile,
    /// `dst/m/d/f` is a hard link of `src/m/d/f`.
    HardLink,
    /// `dst/m/d/f` is a hard link of `src/m/other/f`.
    HardLinkOfAnotherFile,
    /// `dst/m` -> `src/m` itself.
    TopLink,
    /// `dst/m` -> `src/m/other`.
    TopLinkInside,
}

pub(super) const LAYOUTS: [Layout; 9] = [
    Layout::FolderLinkToItself,
    Layout::FolderLinkToAnotherFolder,
    Layout::FolderLinkToTheSource,
    Layout::FileLinkToItself,
    Layout::FileLinkToAnotherFile,
    Layout::HardLink,
    Layout::HardLinkOfAnotherFile,
    Layout::TopLink,
    Layout::TopLinkInside,
];

pub(super) fn lay(root: &Path, layout: Layout) {
    let (src, dst) = (root.join("src/m"), root.join("dst/m"));
    let in_folder = || fs::create_dir_all(dst.join("d")).unwrap();
    match layout {
        Layout::FolderLinkToItself => symlink(src.join("d"), dst.join("d")).unwrap(),
        Layout::FolderLinkToAnotherFolder => symlink(src.join("other"), dst.join("d")).unwrap(),
        Layout::FolderLinkToTheSource => symlink(&src, dst.join("d")).unwrap(),
        Layout::FileLinkToItself => {
            in_folder();
            symlink(src.join("d/f"), dst.join("d/f")).unwrap();
        }
        Layout::FileLinkToAnotherFile => {
            in_folder();
            symlink(src.join("other/f"), dst.join("d/f")).unwrap();
        }
        Layout::HardLink => {
            in_folder();
            fs::hard_link(src.join("d/f"), dst.join("d/f")).unwrap();
        }
        Layout::HardLinkOfAnotherFile => {
            in_folder();
            fs::hard_link(src.join("other/f"), dst.join("d/f")).unwrap();
        }
        Layout::TopLink => {
            fs::remove_dir(&dst).unwrap();
            symlink(&src, &dst).unwrap();
        }
        Layout::TopLinkInside => {
            fs::remove_dir(&dst).unwrap();
            symlink(src.join("other"), &dst).unwrap();
        }
    }
    // The source is the newer and the larger side of nothing in particular:
    // what is at the destination is older, so that "if newer" would write.
    if matches!(layout, Layout::FileLinkToAnotherFile) {
        older(&src.join("other/f"));
    }
}

fn operation(root: &Path, moving: bool, options: CopyOptions) -> Outcome {
    let sources = vec![Location::local(root.join("src/m"))];
    let target = Location::local(root.join("dst"));
    if moving {
        let mut operation = Move::new(sources, target);
        operation.options.copy_options = options;
        run(operation)
    } else {
        run(Copy::with_options(sources, target, options))
    }
}

#[test]
fn the_source_reached_through_the_destination_is_never_lost() {
    for layout in LAYOUTS {
        for policy in POLICIES {
            for moving in [false, true] {
                for masked in [false, true] {
                    let case = format!("{layout:?} {policy:?} move {moving} masked {masked}");
                    let root = fixture();
                    lay(root.path(), layout);
                    let options = CopyOptions {
                        conflict_policy: policy,
                        mask: masked.then(|| Mask::parse("*").unwrap()),
                        ..CopyOptions::default()
                    };
                    let outcome = operation(root.path(), moving, options);
                    assert_nothing_lost(root.path(), &CONTENTS, &case);
                    if !moving {
                        for (name, content) in [("d/f", 0), ("other/f", 1), ("top", 2)] {
                            assert_eq!(
                                fs::read_to_string(root.path().join("src/m").join(name)).unwrap(),
                                CONTENTS[content],
                                "{case}: {name}, {outcome:?}"
                            );
                        }
                    }
                }
            }
        }
    }
}

/// Under plain "Overwrite": the item is reported and stays, the rest moves.
#[test]
fn a_move_takes_the_rest_and_reports_what_is_the_same() {
    let root = fixture();
    lay(root.path(), Layout::FolderLinkToItself);
    let outcome = operation(
        root.path(),
        true,
        CopyOptions {
            conflict_policy: ConflictPolicy::Overwrite,
            ..CopyOptions::default()
        },
    );
    let Outcome::Partial {
        errors, skipped, ..
    } = outcome
    else {
        panic!("{outcome:?}");
    };
    assert!(skipped.is_empty(), "{skipped:?}");
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(
        errors[0].location,
        Location::local(root.path().join("src/m/d"))
    );
    assert_eq!(errors[0].message, "source and destination are the same");
    assert!(root.path().join("src/m/d/f").is_file());
    assert!(!root.path().join("src/m/top").exists());
    assert!(!root.path().join("src/m/other").exists());
    assert_eq!(
        fs::read_to_string(root.path().join("dst/m/top")).unwrap(),
        "content of top"
    );
}

/// A file named by the job, onto a link to it or a hard link of it.
#[test]
fn a_named_file_that_is_there_already_is_left_alone() {
    for hard in [false, true] {
        for policy in POLICIES {
            for moving in [false, true] {
                let case = format!("hard {hard} {policy:?} move {moving}");
                let root = tempdir().unwrap();
                let (src, dst) = (root.path().join("src/a"), root.path().join("dst/a"));
                file(&src, "only copy");
                fs::create_dir_all(root.path().join("dst")).unwrap();
                if hard {
                    fs::hard_link(&src, &dst).unwrap();
                } else {
                    symlink(&src, &dst).unwrap();
                }
                let options = CopyOptions {
                    conflict_policy: policy,
                    ..CopyOptions::default()
                };
                let sources = vec![Location::local(&src)];
                let target = Location::local(root.path().join("dst"));
                if moving {
                    let mut operation = Move::new(sources, target);
                    operation.options.copy_options = options;
                    run(operation);
                } else {
                    run(Copy::with_options(sources, target, options));
                }
                assert_nothing_lost(root.path(), &["only copy"], &case);
                // Renaming a link away is harmless; anything else stays.
                if hard || policy != ConflictPolicy::RenameExisting {
                    assert_eq!(fs::read_to_string(&src).unwrap(), "only copy", "{case}");
                }
            }
        }
    }
}

/// A link of the source about to replace the file it points to.
#[test]
fn a_link_does_not_replace_the_file_it_points_to() {
    for moving in [false, true] {
        let root = tempdir().unwrap();
        file(&root.path().join("dst/m/f"), "pointed at");
        fs::create_dir_all(root.path().join("src/m")).unwrap();
        symlink(root.path().join("dst/m/f"), root.path().join("src/m/f")).unwrap();
        let options = CopyOptions {
            conflict_policy: ConflictPolicy::Overwrite,
            ..CopyOptions::default()
        };
        operation(root.path(), moving, options);
        assert_eq!(
            fs::read_to_string(root.path().join("dst/m/f")).unwrap(),
            "pointed at"
        );
    }
}

/// Two sources: a link at the destination leads into the other one.
#[test]
fn another_source_is_not_written_into() {
    for moving in [false, true] {
        let root = tempdir().unwrap();
        file(&root.path().join("src/a/d/f"), "from a");
        file(&root.path().join("src/b/f"), "from b");
        fs::create_dir_all(root.path().join("dst/a")).unwrap();
        symlink(root.path().join("src/b"), root.path().join("dst/a/d")).unwrap();
        let sources = vec![
            Location::local(root.path().join("src/a")),
            Location::local(root.path().join("src/b")),
        ];
        let target = Location::local(root.path().join("dst"));
        let options = CopyOptions {
            conflict_policy: ConflictPolicy::Overwrite,
            ..CopyOptions::default()
        };
        if moving {
            let mut operation = Move::new(sources, target);
            operation.options.copy_options = options;
            run(operation);
        } else {
            run(Copy::with_options(sources, target, options));
        }
        assert_nothing_lost(
            root.path(),
            &["from a", "from b"],
            &format!("move {moving}"),
        );
    }
}

/// A followed link of the source leads to the target folder, so that the copy
/// meets itself.
#[test]
fn a_followed_link_to_the_destination_ends() {
    let root = tempdir().unwrap();
    file(&root.path().join("src/m/top"), "content of top");
    fs::create_dir_all(root.path().join("dst")).unwrap();
    symlink(root.path().join("dst"), root.path().join("src/m/link")).unwrap();
    let options = CopyOptions {
        follow_symlinks: true,
        conflict_policy: ConflictPolicy::Overwrite,
        ..CopyOptions::default()
    };
    let outcome = operation(root.path(), false, options);
    assert!(
        matches!(outcome, Outcome::Partial { .. } | Outcome::Failed(_)),
        "{outcome:?}"
    );
    assert!(!root.path().join("dst/m/link/m/link/m").exists());
}

/// Copying a tree again over its earlier copy: equal links that point into the
/// source are replaced by equal links, without a report.
#[test]
fn an_equal_link_is_replaced_without_a_report() {
    let root = tempdir().unwrap();
    file(&root.path().join("src/m/f"), "content");
    symlink(root.path().join("src/m/f"), root.path().join("src/m/l")).unwrap();
    fs::create_dir_all(root.path().join("dst/m")).unwrap();
    symlink(root.path().join("src/m/f"), root.path().join("dst/m/l")).unwrap();
    let options = CopyOptions {
        conflict_policy: ConflictPolicy::Overwrite,
        ..CopyOptions::default()
    };
    assert_eq!(operation(root.path(), false, options), Outcome::Ok);
    assert_nothing_lost(root.path(), &["content"], "equal links");
}

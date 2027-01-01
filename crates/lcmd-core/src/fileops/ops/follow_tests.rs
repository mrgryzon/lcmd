//! Symbolic links in copies and moves: copied as links or as what they point
//! to (file links, folder links, dangling links, loops, relative and absolute
//! links), and the question about destinations that hold no links.

use std::fs;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tempfile::tempdir;

use super::tests::{RulesVfs, fat_rules};
use super::{Copy, CopyOptions, Move};
use crate::code_page::CodePage;
use crate::comments::CommentSync;
use crate::config::CommentStorage;
use crate::jobs::{
    Answer, ConflictPolicy, JobEvent, JobManager, JobQuestion, JobState, Operation, Outcome,
};
use crate::{Location, Mask, MoveOptions, VfsRegistry};

/// What a job asked and how it ended.
struct Run {
    /// The links the destination cannot hold that the job asked about.
    link_questions: Vec<String>,
    /// The error questions (their texts).
    errors: Vec<String>,
    outcome: Outcome,
    /// The largest byte total the job announced for its progress.
    total_bytes: u64,
}

/// Runs `operation`; the n-th question about links is answered with
/// `links[n]` (the last answer repeats), every error question with Skip.
fn run<T: Operation + 'static>(registry: Arc<VfsRegistry>, operation: T, links: &[Answer]) -> Run {
    let manager = JobManager::with_services(1, registry, Arc::new(crate::BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(operation);
    let mut result = Run {
        link_questions: Vec::new(),
        errors: Vec::new(),
        outcome: Outcome::Cancelled,
        total_bytes: 0,
    };
    loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::Question {
                id: event_id,
                question,
                reply,
            } if event_id == id => {
                let answer = match question {
                    JobQuestion::LinksNotStored { link } => {
                        let index = result.link_questions.len().min(links.len() - 1);
                        result.link_questions.push(link.to_string());
                        links[index].clone()
                    }
                    JobQuestion::Error { err, .. } => {
                        result.errors.push(err);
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
                result.outcome = outcome;
                return result;
            }
            JobEvent::Progress {
                id: event_id,
                progress,
            } if event_id == id => {
                result.total_bytes = result.total_bytes.max(progress.bytes_total);
            }
            _ => {}
        }
    }
}

fn options(follow: bool) -> CopyOptions {
    CopyOptions {
        follow_symlinks: follow,
        ..CopyOptions::default()
    }
}

fn copy(source: &Path, target: &Path, follow: bool) -> Copy {
    Copy::with_options(
        vec![Location::local(source)],
        Location::local(target),
        options(follow),
    )
}

/// `source/` with a file, a folder with a file, and the links used by the tests:
/// relative and absolute links to the file, a link to the folder, a link to a
/// file that does not exist.
fn fixture(root: &Path) -> std::path::PathBuf {
    let source = root.join("source");
    fs::create_dir_all(source.join("folder")).unwrap();
    fs::write(source.join("file.txt"), b"file").unwrap();
    fs::write(source.join("folder/inner.txt"), b"inner").unwrap();
    symlink("file.txt", source.join("relative")).unwrap();
    symlink(source.join("file.txt"), source.join("absolute")).unwrap();
    symlink("folder", source.join("folder_link")).unwrap();
    symlink("missing", source.join("dangling")).unwrap();
    source
}

fn is_link(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

fn is_real_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file())
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

#[test]
fn links_stay_links_by_default() {
    let root = tempdir().unwrap();
    let source = fixture(root.path());
    let target = root.path().join("target");
    fs::create_dir(&target).unwrap();
    let run = run(
        Arc::new(VfsRegistry::default()),
        copy(&source, &target, false),
        &[Answer::Skip],
    );
    assert_eq!(run.outcome, Outcome::Ok);
    assert!(run.link_questions.is_empty() && run.errors.is_empty());
    let copied = target.join("source");
    assert_eq!(
        fs::read_link(copied.join("relative")).unwrap(),
        Path::new("file.txt")
    );
    assert_eq!(
        fs::read_link(copied.join("absolute")).unwrap(),
        source.join("file.txt")
    );
    assert_eq!(
        fs::read_link(copied.join("folder_link")).unwrap(),
        Path::new("folder")
    );
    // A dangling link is copied as the link it is.
    assert_eq!(
        fs::read_link(copied.join("dangling")).unwrap(),
        Path::new("missing")
    );
}

#[test]
fn following_copies_what_file_and_folder_links_point_to() {
    let root = tempdir().unwrap();
    let source = fixture(root.path());
    fs::remove_file(source.join("dangling")).unwrap();
    let target = root.path().join("target");
    fs::create_dir(&target).unwrap();
    let run = run(
        Arc::new(VfsRegistry::default()),
        copy(&source, &target, true),
        &[Answer::Skip],
    );
    assert_eq!(run.outcome, Outcome::Ok);
    let copied = target.join("source");
    for name in ["relative", "absolute"] {
        assert!(is_real_file(&copied.join(name)), "{name}");
        assert_eq!(fs::read(copied.join(name)).unwrap(), b"file");
    }
    assert!(is_real_dir(&copied.join("folder_link")));
    assert_eq!(
        fs::read(copied.join("folder_link/inner.txt")).unwrap(),
        b"inner"
    );
    assert!(is_real_file(&copied.join("folder_link/inner.txt")));
    // The links themselves are untouched.
    assert!(is_link(&source.join("relative")));
}

#[test]
fn following_a_dangling_link_is_reported_like_a_read_error() {
    let root = tempdir().unwrap();
    let source = fixture(root.path());
    let target = root.path().join("target");
    fs::create_dir(&target).unwrap();
    let run = run(
        Arc::new(VfsRegistry::default()),
        copy(&source, &target, true),
        &[Answer::Skip],
    );
    assert_eq!(run.errors.len(), 1, "{:?}", run.errors);
    assert!(run.errors[0].contains("dangling") && run.errors[0].contains("does not exist"));
    let Outcome::Partial { errors, .. } = &run.outcome else {
        panic!("expected a partial outcome, got {:?}", run.outcome);
    };
    assert_eq!(errors.len(), 1);
    // The rest of the folder was copied.
    let copied = target.join("source");
    assert_eq!(fs::read(copied.join("file.txt")).unwrap(), b"file");
    assert!(is_real_file(&copied.join("relative")));
    assert!(!copied.join("dangling").exists() && !is_link(&copied.join("dangling")));
}

#[test]
fn a_link_to_a_folder_above_it_is_skipped_with_an_error() {
    let root = tempdir().unwrap();
    let source = root.path().join("source");
    fs::create_dir_all(source.join("sub")).unwrap();
    fs::write(source.join("sub/file.txt"), b"x").unwrap();
    symlink("..", source.join("sub/up")).unwrap();
    symlink(".", source.join("here")).unwrap();
    let target = root.path().join("target");
    fs::create_dir(&target).unwrap();
    let run = run(
        Arc::new(VfsRegistry::default()),
        copy(&source, &target, true),
        &[Answer::Skip],
    );
    let Outcome::Partial { errors, .. } = &run.outcome else {
        panic!("expected a partial outcome, got {:?}", run.outcome);
    };
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert!(errors.iter().all(|error| error.message.contains("loop")));
    let copied = target.join("source");
    assert_eq!(fs::read(copied.join("sub/file.txt")).unwrap(), b"x");
    assert!(!copied.join("sub/up").exists() && !is_link(&copied.join("sub/up")));
    assert!(!copied.join("here").exists());
}

#[test]
fn links_between_two_folders_end_after_one_round() {
    let root = tempdir().unwrap();
    let source = root.path().join("source");
    fs::create_dir_all(source.join("a")).unwrap();
    fs::create_dir_all(source.join("b")).unwrap();
    fs::write(source.join("a/one.txt"), b"1").unwrap();
    symlink("../b", source.join("a/to_b")).unwrap();
    symlink("../a", source.join("b/to_a")).unwrap();
    let target = root.path().join("target");
    fs::create_dir(&target).unwrap();
    let run = run(
        Arc::new(VfsRegistry::default()),
        copy(&source, &target, true),
        &[Answer::Skip],
    );
    // Each link is followed once (the folder it leads to is not open yet); the
    // link inside that copy leads back to an open folder and is skipped.
    assert!(matches!(run.outcome, Outcome::Partial { .. }));
    let copied = target.join("source");
    assert!(is_real_dir(&copied.join("a/to_b")));
    assert!(is_real_dir(&copied.join("b")));
    assert!(!copied.join("a/to_b/to_a").exists());
    assert!(is_real_dir(&copied.join("b/to_a")));
    assert!(!copied.join("b/to_a/to_b").exists());
}

#[test]
fn a_link_that_is_the_item_itself_is_followed_and_cannot_hold_itself() {
    let root = tempdir().unwrap();
    let source = fixture(root.path());
    let target = root.path().join("target");
    fs::create_dir(&target).unwrap();
    // Copying the link to a folder copies the folder.
    let run = run(
        Arc::new(VfsRegistry::default()),
        copy(&source.join("folder_link"), &target, true),
        &[Answer::Skip],
    );
    assert_eq!(run.outcome, Outcome::Ok);
    assert_eq!(
        fs::read(target.join("folder_link/inner.txt")).unwrap(),
        b"inner"
    );
    assert!(is_real_dir(&target.join("folder_link")));
    // Copying it into the folder it points to is copying a folder into itself.
    let run = run_failure(copy(
        &source.join("folder_link"),
        &source.join("folder"),
        true,
    ));
    assert!(run.contains("into itself"), "{run}");
}

fn run_failure<T: Operation + 'static>(operation: T) -> String {
    match run(Arc::new(VfsRegistry::default()), operation, &[Answer::Skip]).outcome {
        Outcome::Failed(message) => message.to_string(),
        other => panic!("expected a failure, got {other:?}"),
    }
}

/// A target that holds no links (FAT), registered for `folder`.
fn registry_without_links(folder: &Path) -> Arc<VfsRegistry> {
    let registry = Arc::new(VfsRegistry::default());
    RulesVfs::register(&registry, folder, fat_rules(u64::MAX));
    registry
}

fn links_fixture(root: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let source = root.join("source");
    fs::create_dir_all(source.join("folder")).unwrap();
    fs::write(source.join("file.txt"), b"file").unwrap();
    fs::write(source.join("folder/inner.txt"), b"inner").unwrap();
    symlink("file.txt", source.join("one")).unwrap();
    symlink("folder", source.join("two")).unwrap();
    let target = root.join("fat");
    fs::create_dir(&target).unwrap();
    (source, target)
}

#[test]
fn a_destination_without_links_asks_once_and_copies_the_targets() {
    let root = tempdir().unwrap();
    let (source, target) = links_fixture(root.path());
    let run = run(
        registry_without_links(&target),
        copy(&source, &target, false),
        &[Answer::ApplyToAll(Box::new(Answer::CopyTargets))],
    );
    assert_eq!(run.outcome, Outcome::Ok);
    assert_eq!(run.link_questions.len(), 1, "{:?}", run.link_questions);
    assert_eq!(run.errors.len(), 0);
    let copied = target.join("source");
    assert!(is_real_file(&copied.join("one")));
    assert_eq!(fs::read(copied.join("one")).unwrap(), b"file");
    assert!(is_real_dir(&copied.join("two")));
    assert_eq!(fs::read(copied.join("two/inner.txt")).unwrap(), b"inner");
}

#[test]
fn a_destination_without_links_can_skip_the_links() {
    let root = tempdir().unwrap();
    let (source, target) = links_fixture(root.path());
    let run = run(
        registry_without_links(&target),
        copy(&source, &target, false),
        &[Answer::ApplyToAll(Box::new(Answer::Skip))],
    );
    assert_eq!(run.link_questions.len(), 1);
    let Outcome::Partial { errors, .. } = &run.outcome else {
        panic!("expected a partial outcome, got {:?}", run.outcome);
    };
    assert_eq!(errors.len(), 2, "both links are reported as not copied");
    let copied = target.join("source");
    assert_eq!(fs::read(copied.join("file.txt")).unwrap(), b"file");
    assert!(!copied.join("one").exists() && !copied.join("two").exists());
}

#[test]
fn without_apply_to_all_every_link_is_asked_about() {
    let root = tempdir().unwrap();
    let (source, target) = links_fixture(root.path());
    let run = run(
        registry_without_links(&target),
        copy(&source, &target, false),
        &[Answer::CopyTargets, Answer::Skip],
    );
    assert_eq!(run.link_questions.len(), 2);
    let copied = target.join("source");
    let copied_names: Vec<_> = ["one", "two"]
        .into_iter()
        .filter(|name| copied.join(name).exists())
        .collect();
    assert_eq!(copied_names.len(), 1, "one copied, one skipped");
}

#[test]
fn abort_on_the_link_question_cancels_the_job() {
    let root = tempdir().unwrap();
    let (source, target) = links_fixture(root.path());
    let run = run(
        registry_without_links(&target),
        copy(&source, &target, false),
        &[Answer::Abort],
    );
    assert_eq!(run.outcome, Outcome::Cancelled);
}

#[test]
fn the_follow_option_needs_no_question_on_a_destination_without_links() {
    let root = tempdir().unwrap();
    let (source, target) = links_fixture(root.path());
    let run = run(
        registry_without_links(&target),
        copy(&source, &target, true),
        &[Answer::Skip],
    );
    assert_eq!(run.outcome, Outcome::Ok);
    assert_eq!(run.link_questions.len(), 0);
    assert!(is_real_file(&target.join("source/one")));
}

#[test]
fn a_move_within_one_file_system_renames_the_link_itself() {
    for follow in [false, true] {
        let root = tempdir().unwrap();
        let source = root.path().join("source");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("file.txt"), b"file").unwrap();
        symlink("file.txt", source.join("link")).unwrap();
        symlink("folder", source.join("dangling")).unwrap();
        let target = root.path().join("target");
        fs::create_dir(&target).unwrap();
        let mut operation = Move::new(
            vec![
                Location::local(source.join("link")),
                Location::local(source.join("dangling")),
            ],
            Location::local(&target),
        );
        operation.options = MoveOptions {
            copy_options: options(follow),
        };
        let run = run(Arc::new(VfsRegistry::default()), operation, &[Answer::Skip]);
        assert_eq!(run.outcome, Outcome::Ok, "follow={follow}");
        assert_eq!(
            fs::read_link(target.join("link")).unwrap(),
            Path::new("file.txt")
        );
        assert!(is_link(&target.join("dangling")));
        assert!(!is_link(&source.join("link")));
    }
}

#[test]
fn the_plan_counts_what_the_links_point_to_when_following() {
    let root = tempdir().unwrap();
    let source = root.path().join("source");
    fs::create_dir_all(source.join("folder")).unwrap();
    fs::write(source.join("file.txt"), b"1234").unwrap();
    fs::write(source.join("folder/inner.txt"), b"12345").unwrap();
    symlink("file.txt", source.join("file_link")).unwrap();
    symlink("folder", source.join("folder_link")).unwrap();
    symlink("..", source.join("folder/up")).unwrap();
    let target = root.path().join("target");
    fs::create_dir(&target).unwrap();
    let run = run(
        Arc::new(VfsRegistry::default()),
        copy(&source, &target, true),
        &[Answer::Skip],
    );
    // The file, the folder's file, and the two links as what they lead to; the
    // link to the folder above it adds nothing.
    assert_eq!(run.total_bytes, 4 + 5 + 4 + 5);
}

// A name mask together with following links.

fn mask_options(follow: bool) -> CopyOptions {
    CopyOptions {
        mask: Some(Mask::parse("*.txt").unwrap()),
        ..options(follow)
    }
}

fn masked(sources: &[&Path], target: &Path, moving: bool, options: CopyOptions) -> Run {
    let sources = sources.iter().map(Location::local).collect();
    let registry = Arc::new(VfsRegistry::default());
    if moving {
        let mut operation = Move::new(sources, Location::local(target));
        operation.options = MoveOptions {
            copy_options: options,
        };
        run(registry, operation, &[Answer::Skip])
    } else {
        run(
            registry,
            Copy::with_options(sources, Location::local(target), options),
            &[Answer::Skip],
        )
    }
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// Every entry below `folder`, sorted: folders end in `/`, links in `@`.
fn tree(folder: &Path) -> Vec<String> {
    fn walk(folder: &Path, prefix: &str, found: &mut Vec<String>) {
        for entry in fs::read_dir(folder).unwrap() {
            let entry = entry.unwrap();
            let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
            let kind = entry.file_type().unwrap();
            if kind.is_symlink() {
                found.push(format!("{name}@"));
            } else if kind.is_dir() {
                found.push(format!("{name}/"));
                walk(&entry.path(), &format!("{name}/"), found);
            } else {
                found.push(name);
            }
        }
    }
    let mut found = Vec::new();
    walk(folder, "", &mut found);
    found.sort();
    found
}

/// `outside/` (what the links lead to), and `source/` holding only links to it.
fn linked_fixture(root: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let outside = root.join("outside");
    write(&outside.join("a.txt"), "aaaa");
    write(&outside.join("b.bin"), "b");
    write(&outside.join("sub/c.txt"), "cc");
    write(&outside.join("other/d.bin"), "d");
    fs::create_dir(outside.join("empty")).unwrap();
    let source = root.join("source");
    fs::create_dir(&source).unwrap();
    // A link's own name does not have to match, just like a folder's.
    symlink("../outside", source.join("folder_link")).unwrap();
    let target = root.join("target");
    fs::create_dir(&target).unwrap();
    (outside, source, target)
}

const OUTSIDE: [&str; 8] = [
    "a.txt",
    "b.bin",
    "empty/",
    "other/",
    "other/d.bin",
    "sub/",
    "sub/c.txt",
    "zz.txt",
];

#[test]
fn a_mask_applies_inside_a_linked_folder() {
    for itself in [false, true] {
        let root = tempdir().unwrap();
        let (outside, source, target) = linked_fixture(root.path());
        write(&outside.join("zz.txt"), "z");
        let item = if itself {
            source.join("folder_link")
        } else {
            source.clone()
        };
        let run = masked(&[&item], &target, false, mask_options(true));
        assert_eq!(run.outcome, Outcome::Ok, "itself={itself}");
        let copied = if itself {
            target.join("folder_link")
        } else {
            target.join("source/folder_link")
        };
        assert_eq!(
            tree(&copied),
            ["a.txt", "sub/", "sub/c.txt", "zz.txt"],
            "itself={itself}"
        );
        assert_eq!(run.total_bytes, 4 + 2 + 1);
        assert_eq!(tree(&outside), OUTSIDE);
    }
}

#[test]
fn a_masked_move_keeps_a_link_that_stands_for_more_than_it_takes() {
    for itself in [false, true] {
        let root = tempdir().unwrap();
        let (outside, source, target) = linked_fixture(root.path());
        write(&outside.join("zz.txt"), "z");
        let item = if itself {
            source.join("folder_link")
        } else {
            source.clone()
        };
        let run = masked(&[&item], &target, true, mask_options(true));
        assert_eq!(run.outcome, Outcome::Ok, "itself={itself}");
        assert!(is_link(&source.join("folder_link")));
        assert_eq!(tree(&outside), OUTSIDE);
        assert_eq!(run.total_bytes, 4 + 2 + 1);
    }
}

#[test]
fn a_masked_move_removes_a_link_it_takes_whole_and_never_its_target() {
    for itself in [false, true] {
        let root = tempdir().unwrap();
        let outside = root.path().join("outside");
        write(&outside.join("a.txt"), "a");
        write(&outside.join("sub/c.txt"), "c");
        let source = root.path().join("source");
        fs::create_dir(&source).unwrap();
        symlink("../outside", source.join("folder_link")).unwrap();
        let target = root.path().join("target");
        fs::create_dir(&target).unwrap();
        let item = if itself {
            source.join("folder_link")
        } else {
            source.clone()
        };
        let run = masked(&[&item], &target, true, mask_options(true));
        assert_eq!(run.outcome, Outcome::Ok, "itself={itself}");
        assert!(!is_link(&source.join("folder_link")), "itself={itself}");
        assert_eq!(tree(&outside), ["a.txt", "sub/", "sub/c.txt"]);
        let copied = if itself {
            target.join("folder_link")
        } else {
            target.join("source/folder_link")
        };
        assert_eq!(tree(&copied), ["a.txt", "sub/", "sub/c.txt"]);
    }
}

#[test]
fn a_masked_move_keeps_a_link_to_an_empty_folder_or_with_a_skipped_conflict() {
    let root = tempdir().unwrap();
    let source = root.path().join("source");
    let target = root.path().join("target");
    write(&root.path().join("full/a.txt"), "new");
    fs::create_dir(root.path().join("nothing")).unwrap();
    fs::create_dir(&source).unwrap();
    symlink("../nothing", source.join("to_nothing")).unwrap();
    symlink("../full", source.join("to_full")).unwrap();
    write(&target.join("source/to_full/a.txt"), "old");
    let mut options = mask_options(true);
    options.conflict_policy = ConflictPolicy::Skip;
    let run = masked(&[&source], &target, true, options);
    let Outcome::Partial { skipped, .. } = &run.outcome else {
        panic!("expected a partial outcome, got {:?}", run.outcome);
    };
    assert_eq!(skipped.len(), 1);
    assert!(is_link(&source.join("to_nothing")));
    assert!(is_link(&source.join("to_full")));
    assert_eq!(tree(&target.join("source")), ["to_full/", "to_full/a.txt"]);
    assert_eq!(fs::read(root.path().join("full/a.txt")).unwrap(), b"new");
}

#[test]
fn a_masked_copy_stops_loops_and_follows_nested_links() {
    for moving in [false, true] {
        let root = tempdir().unwrap();
        let first = root.path().join("first");
        let second = root.path().join("second");
        write(&first.join("one.txt"), "1");
        write(&second.join("two.txt"), "2");
        write(&second.join("two.bin"), "2");
        symlink("../second", first.join("to_second")).unwrap();
        symlink("../first", second.join("back")).unwrap();
        let source = root.path().join("source");
        fs::create_dir(&source).unwrap();
        symlink("../first", source.join("to_first")).unwrap();
        symlink("..", source.join("up")).unwrap();
        let target = root.path().join("target");
        fs::create_dir(&target).unwrap();
        // Copying into a folder inside the parent of the source is fine here:
        // "up" holds the source and is a loop.
        let run = masked(&[&source], &target, moving, mask_options(true));
        let Outcome::Partial { errors, .. } = &run.outcome else {
            panic!("expected a partial outcome, got {:?}", run.outcome);
        };
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert!(errors.iter().all(|error| error.message.contains("loop")));
        assert_eq!(
            tree(&target.join("source")),
            [
                "to_first/",
                "to_first/one.txt",
                "to_first/to_second/",
                "to_first/to_second/two.txt",
            ]
        );
        // Something was left out behind both links, and nothing behind a link
        // is removed.
        assert!(is_link(&source.join("to_first")) && is_link(&source.join("up")));
        assert!(is_link(&first.join("to_second")) && first.join("one.txt").exists());
        assert!(second.join("two.txt").exists());
    }
}

#[test]
fn a_loop_is_reported_when_the_mask_takes_nothing() {
    let root = tempdir().unwrap();
    let source = root.path().join("source");
    let target = root.path().join("target");
    write(&source.join("file.bin"), "x");
    symlink(".", source.join("here")).unwrap();
    fs::create_dir(&target).unwrap();
    let run = masked(&[&source], &target, false, mask_options(true));
    let Outcome::Partial { errors, .. } = &run.outcome else {
        panic!("expected a partial outcome, got {:?}", run.outcome);
    };
    assert_eq!(errors.len(), 1);
}

#[test]
fn a_masked_move_into_the_linked_folder_is_refused() {
    for moving in [false, true] {
        let root = tempdir().unwrap();
        let (outside, source, _target) = linked_fixture(root.path());
        let run = masked(
            &[&source.join("folder_link")],
            &outside.join("sub"),
            moving,
            mask_options(true),
        );
        assert!(
            matches!(&run.outcome, Outcome::Failed(message) if message.contains("into itself")),
            "{:?}",
            run.outcome
        );
    }
}

#[test]
fn a_masked_move_takes_a_folder_and_the_link_to_it() {
    let root = tempdir().unwrap();
    let source = root.path().join("source");
    let target = root.path().join("target");
    write(&source.join("folder/a.txt"), "a");
    symlink("folder", source.join("folder_link")).unwrap();
    symlink("folder/a.txt", source.join("file_link.txt")).unwrap();
    fs::create_dir(&target).unwrap();
    let run = masked(&[&source], &target, true, mask_options(true));
    assert_eq!(run.outcome, Outcome::Ok);
    let copied = target.join("source");
    assert_eq!(fs::read(copied.join("folder/a.txt")).unwrap(), b"a");
    assert_eq!(fs::read(copied.join("folder_link/a.txt")).unwrap(), b"a");
    assert!(is_real_dir(&copied.join("folder_link")));
    // Folders stay in a masked move; the files and links are gone.
    assert_eq!(tree(&source), ["folder/"]);
}

#[test]
fn a_masked_move_to_another_device_reads_links_before_removing_them() {
    let root = tempdir().unwrap();
    let Ok(other) = tempfile::tempdir_in("/dev/shm") else {
        return;
    };
    if fs::metadata(root.path()).unwrap().dev() == fs::metadata(other.path()).unwrap().dev() {
        return;
    }
    let source = root.path().join("source");
    write(&source.join("z/real.txt"), "real");
    write(&root.path().join("outside/a.txt"), "a");
    symlink("z/real.txt", source.join("b.txt")).unwrap();
    symlink("b.txt", source.join("c.txt")).unwrap();
    symlink("z", source.join("d")).unwrap();
    symlink("../outside", source.join("e")).unwrap();
    let run = masked(&[&source], other.path(), true, mask_options(true));
    assert_eq!(run.outcome, Outcome::Ok);
    let copied = other.path().join("source");
    for name in ["b.txt", "c.txt", "d/real.txt", "z/real.txt"] {
        assert_eq!(fs::read(copied.join(name)).unwrap(), b"real", "{name}");
        assert!(is_real_file(&copied.join(name)), "{name}");
    }
    assert_eq!(tree(&source), ["z/"]);
    assert_eq!(tree(&root.path().join("outside")), ["a.txt"]);
}

#[test]
fn a_masked_move_reports_a_dangling_link_and_keeps_it() {
    let root = tempdir().unwrap();
    let source = root.path().join("source");
    let target = root.path().join("target");
    fs::create_dir(&target).unwrap();
    fs::create_dir(&source).unwrap();
    write(&root.path().join("outside/a.txt"), "a");
    symlink("missing", root.path().join("outside/gone.txt")).unwrap();
    symlink("../outside", source.join("link")).unwrap();
    let run = masked(&[&source], &target, true, mask_options(true));
    let Outcome::Partial { errors, .. } = &run.outcome else {
        panic!("expected a partial outcome, got {:?}", run.outcome);
    };
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(is_link(&source.join("link")));
    assert!(is_link(&root.path().join("outside/gone.txt")));
}

#[test]
fn a_rename_mask_names_a_linked_folder_and_keeps_the_names_inside() {
    let root = tempdir().unwrap();
    let (_outside, source, target) = linked_fixture(root.path());
    let mut options = mask_options(true);
    options.rename_mask = Some("*_copy".to_owned());
    let run = masked(&[&source.join("folder_link")], &target, false, options);
    assert_eq!(run.outcome, Outcome::Ok);
    assert_eq!(
        tree(&target),
        [
            "folder_link_copy/",
            "folder_link_copy/a.txt",
            "folder_link_copy/sub/",
            "folder_link_copy/sub/c.txt",
        ]
    );
}

#[test]
fn a_masked_move_through_a_link_leaves_the_comments_behind_it() {
    let root = tempdir().unwrap();
    let source = root.path().join("source");
    let target = root.path().join("target");
    let outside = root.path().join("outside");
    fs::create_dir(&target).unwrap();
    fs::create_dir(&source).unwrap();
    write(&outside.join("a.txt"), "a");
    write(&outside.join("descript.ion"), "a.txt about a\n");
    write(&source.join("descript.ion"), "link about the link\n");
    symlink("../outside", source.join("link")).unwrap();
    let mut operation = Move::new(
        vec![Location::local(source.join("link"))],
        Location::local(&target),
    );
    operation.options.copy_options = CopyOptions {
        mask: Some(Mask::parse("*").unwrap()),
        ..options(true)
    };
    operation.set_comment_sync(CommentSync::new(
        CommentStorage::DescriptIon,
        CodePage::Cp1252,
    ));
    let run = run(
        Arc::new(VfsRegistry::default()),
        operation,
        &[Answer::Overwrite],
    );
    assert_eq!(run.outcome, Outcome::Ok);
    assert!(!is_link(&source.join("link")));
    assert_eq!(
        fs::read_to_string(outside.join("descript.ion")).unwrap(),
        "a.txt about a\n"
    );
    let moved = fs::read_to_string(target.join("descript.ion")).unwrap();
    assert!(moved.contains("about the link"), "{moved}");
}

#[test]
fn a_masked_transfer_reports_a_skipped_link_and_a_move_keeps_it() {
    for moving in [false, true] {
        let root = tempdir().unwrap();
        // Another device, so that the move cannot just rename the link.
        let Ok(other) = tempfile::tempdir_in("/dev/shm") else {
            return;
        };
        let source = root.path().join("source");
        write(&source.join("real.txt"), "real");
        symlink("real.txt", source.join("link.txt")).unwrap();
        let sources = vec![Location::local(&source)];
        let target = Location::local(other.path());
        let registry = registry_without_links(other.path());
        let skip = [Answer::Skip];
        let run = if moving {
            let mut operation = Move::new(sources, target);
            operation.options.copy_options = mask_options(false);
            run(registry, operation, &skip)
        } else {
            let operation = Copy::with_options(sources, target, mask_options(false));
            run(registry, operation, &skip)
        };
        let Outcome::Partial { errors, .. } = &run.outcome else {
            panic!("expected a partial outcome, got {:?}", run.outcome);
        };
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(is_link(&source.join("link.txt")), "moving={moving}");
        assert_eq!(tree(&other.path().join("source")), ["real.txt"]);
    }
}

#[test]
fn a_masked_move_of_a_link_onto_itself_is_refused_like_a_folder() {
    let root = tempdir().unwrap();
    let source = root.path().join("source");
    write(&root.path().join("outside/a.txt"), "a");
    fs::create_dir(&source).unwrap();
    symlink("../outside", source.join("link")).unwrap();
    let run = masked(&[&source.join("link")], &source, true, mask_options(true));
    assert!(
        matches!(run.outcome, Outcome::Failed(_)),
        "{:?}",
        run.outcome
    );
    assert!(is_link(&source.join("link")));
    assert_eq!(tree(&root.path().join("outside")), ["a.txt"]);
}

/// Reading a FIFO waits for a writer that never comes, beyond the reach of
/// Cancel: a copy leaves it out, and a move keeps the folder holding it.
#[cfg(target_os = "linux")]
#[test]
fn a_pipe_is_left_out_of_a_copy_not_read() {
    let dir = tempdir().unwrap();
    let from = dir.path().join("from");
    let to = dir.path().join("to");
    fs::create_dir_all(&from).unwrap();
    fs::create_dir_all(&to).unwrap();
    fs::write(from.join("file.txt"), b"data").unwrap();
    rustix::fs::mknodat(
        rustix::fs::CWD,
        from.join("pipe"),
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::from_raw_mode(0o600),
        0,
    )
    .unwrap();

    let copied = run(
        Arc::new(VfsRegistry::default()),
        copy(&from, &to, false),
        &[Answer::Abort],
    );

    assert_eq!(fs::read(to.join("from/file.txt")).unwrap(), b"data");
    assert!(fs::symlink_metadata(to.join("from/pipe")).is_err());
    let Outcome::Partial { errors, .. } = &copied.outcome else {
        panic!("{:?}", copied.outcome);
    };
    assert!(
        errors
            .iter()
            .any(|error| error.message.contains("pipes, sockets and devices")),
        "{errors:?}"
    );

    // On its own it is asked about.
    let alone = run(
        Arc::new(VfsRegistry::default()),
        copy(&from.join("pipe"), &to, false),
        &[Answer::Abort],
    );
    assert_eq!(alone.errors.len(), 1, "{:?}", alone.errors);
    assert!(fs::symlink_metadata(to.join("pipe")).is_err());
}

/// A marked file that another program deleted meanwhile is that file's own
/// trouble: it is asked about and the others are copied and moved.
#[test]
fn a_source_that_vanished_does_not_stop_the_others() {
    let dir = tempdir().unwrap();
    let from = dir.path().join("from");
    let copied = dir.path().join("copied");
    let moved = dir.path().join("moved");
    for folder in [&from, &copied, &moved] {
        fs::create_dir_all(folder).unwrap();
    }
    fs::write(from.join("a"), b"a").unwrap();
    fs::write(from.join("c"), b"c").unwrap();
    let sources = || {
        ["a", "gone", "c"]
            .map(|name| Location::local(from.join(name)))
            .to_vec()
    };
    let registry = Arc::new(VfsRegistry::default());

    let copy = run(
        registry.clone(),
        Copy::with_options(sources(), Location::local(&copied), CopyOptions::default()),
        &[Answer::Abort],
    );
    assert_eq!(copy.errors.len(), 1, "{:?}", copy.outcome);
    assert_eq!(fs::read(copied.join("a")).unwrap(), b"a");
    assert_eq!(fs::read(copied.join("c")).unwrap(), b"c");

    let move_run = run(
        registry,
        Move::new(sources(), Location::local(&moved)),
        &[Answer::Abort],
    );
    assert_eq!(move_run.errors.len(), 1, "{:?}", move_run.outcome);
    assert_eq!(fs::read(moved.join("a")).unwrap(), b"a");
    assert_eq!(fs::read(moved.join("c")).unwrap(), b"c");
}

/// The same for Delete, to the trash and for good: what is still there goes.
#[test]
fn a_vanished_source_does_not_stop_a_delete() {
    for mode in [
        crate::jobs::DeleteMode::Permanent,
        crate::jobs::DeleteMode::Trash,
    ] {
        // To the trash from the mount of the home trash: `/tmp` may be another
        // one, without a trash.
        #[cfg(target_os = "linux")]
        let dir = {
            let data = directories::BaseDirs::new().unwrap().data_dir().to_owned();
            fs::create_dir_all(&data).unwrap();
            tempfile::tempdir_in(data).unwrap()
        };
        #[cfg(not(target_os = "linux"))]
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("a"), b"a").unwrap();
        fs::write(dir.path().join("c"), b"c").unwrap();
        let sources = ["a", "gone", "c"]
            .map(|name| Location::local(dir.path().join(name)))
            .to_vec();
        let delete = run(
            Arc::new(VfsRegistry::default()),
            super::Delete::with_options(
                sources,
                super::DeleteOptions {
                    mode,
                    ..super::DeleteOptions::default()
                },
            ),
            &[Answer::Abort],
        );
        let Outcome::Partial { errors, .. } = &delete.outcome else {
            panic!("{mode:?}: {:?}", delete.outcome);
        };
        assert_eq!(errors.len(), 1, "{mode:?}: {errors:?}");
        assert!(!dir.path().join("a").exists(), "{mode:?}");
        assert!(!dir.path().join("c").exists(), "{mode:?}");
    }
}

/// With every source gone there is nothing to ask about: the job fails.
#[test]
fn a_job_whose_sources_are_all_gone_fails() {
    let dir = tempdir().unwrap();
    let to = dir.path().join("to");
    fs::create_dir(&to).unwrap();
    let gone = || vec![Location::local(dir.path().join("gone"))];
    let registry = Arc::new(VfsRegistry::default());
    for outcome in [
        run(
            registry.clone(),
            Copy::with_options(gone(), Location::local(&to), CopyOptions::default()),
            &[],
        )
        .outcome,
        run(registry, Move::new(gone(), Location::local(&to)), &[]).outcome,
    ] {
        assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
    }
}

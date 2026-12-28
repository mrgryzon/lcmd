//! Comments follow their files through copy, move, rename and delete jobs.

use crate::CancelToken;
use crate::Location;
use crate::jobs::Answer;
use crate::jobs::Operation;
use crate::jobs::Outcome;

use std::fs;
use std::path::Path;
use std::time::Duration;

use tempfile::tempdir;

use super::*;
use crate::CommentStorage;
use crate::code_page::CodePage;
use crate::comments::{CommentSync, DescriptIon, FILE_NAME, xattr};
use crate::jobs::{JobEvent, JobManager, JobState};

fn sync() -> CommentSync {
    CommentSync::new(CommentStorage::DescriptIon, CodePage::Cp1252)
}

fn run(operation: impl Operation + 'static) -> Outcome {
    let manager = JobManager::new(1);
    let events = manager.subscribe();
    let id = manager.submit(operation);
    loop {
        match events.recv_timeout(Duration::from_secs(10)).unwrap() {
            JobEvent::Question { reply, .. } => reply.send(Answer::Skip).unwrap(),
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => return outcome,
            _ => {}
        }
    }
}

/// The entries of the folder's descript.ion, sorted (also those of names
/// without a file).
fn comments(dir: &Path) -> Vec<(String, String)> {
    let Ok(bytes) = fs::read(dir.join(FILE_NAME)) else {
        return Vec::new();
    };
    let mut names: Vec<(String, String)> = DescriptIon::parse(&bytes, CodePage::Cp1252)
        .comments()
        .into_iter()
        .map(|(name, comment)| (name.to_owned(), comment.to_owned()))
        .collect();
    names.sort();
    names
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut list: Vec<(String, String)> = list
        .iter()
        .map(|(name, comment)| ((*name).to_owned(), (*comment).to_owned()))
        .collect();
    list.sort();
    list
}

/// `from/` with a.txt, b.txt and descript.ion, and an empty `to/`.
fn fixture() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let root = tempdir().unwrap();
    let (from, to) = (root.path().join("from"), root.path().join("to"));
    fs::create_dir(&from).unwrap();
    fs::create_dir(&to).unwrap();
    fs::write(from.join("a.txt"), "a").unwrap();
    fs::write(from.join("b.txt"), "b").unwrap();
    fs::write(from.join("c.txt"), "c").unwrap();
    fs::write(
        from.join(FILE_NAME),
        "a.txt about a\r\nb.txt about b\r\nc.txt about c\r\n",
    )
    .unwrap();
    (root, from, to)
}

fn copy(sources: &[&Path], to: &Path, policy: ConflictPolicy, synced: bool) -> Outcome {
    let mut operation = Copy::with_options(
        sources.iter().copied().map(Location::local).collect(),
        Location::local(to),
        CopyOptions {
            conflict_policy: policy,
            ..CopyOptions::default()
        },
    );
    if synced {
        operation.set_comment_sync(sync());
    }
    run(operation)
}

#[test]
fn copying_files_copies_their_entries_and_leaves_the_source_alone() {
    let (_root, from, to) = fixture();
    let outcome = copy(
        &[&from.join("a.txt"), &from.join("b.txt")],
        &to,
        ConflictPolicy::Ask,
        true,
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(
        comments(&to),
        pairs(&[("a.txt", "about a"), ("b.txt", "about b")])
    );
    assert_eq!(comments(&from).len(), 3, "the source keeps its comments");
}

#[test]
fn the_descript_ion_of_the_source_folder_is_not_copied_along_with_files() {
    let (_root, from, to) = fixture();
    // "Select all" with hidden files shown marks the descript.ion too.
    let outcome = copy(
        &[
            &from.join("a.txt"),
            &from.join(FILE_NAME),
            &from.join("b.txt"),
        ],
        &to,
        ConflictPolicy::Ask,
        true,
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(
        comments(&to),
        pairs(&[("a.txt", "about a"), ("b.txt", "about b")])
    );
}

#[test]
fn a_descript_ion_copied_on_its_own_is_an_ordinary_file() {
    let (_root, from, to) = fixture();
    assert_eq!(
        copy(&[&from.join(FILE_NAME)], &to, ConflictPolicy::Ask, true),
        Outcome::Ok
    );
    assert!(to.join(FILE_NAME).exists());
}

#[test]
fn with_the_setting_off_nothing_changes() {
    let (_root, from, to) = fixture();
    assert_eq!(
        copy(&[&from.join("a.txt")], &to, ConflictPolicy::Ask, false),
        Outcome::Ok
    );
    assert!(!to.join(FILE_NAME).exists());
    let config = crate::config::CommentsConfig {
        keep_in_sync: false,
        ..crate::config::CommentsConfig::default()
    };
    assert_eq!(CommentSync::from_config(&config), None);
    assert!(CommentSync::from_config(&crate::config::CommentsConfig::default()).is_some());
}

#[test]
fn an_overwritten_file_gets_the_comment_of_its_source_or_none() {
    let (_root, from, to) = fixture();
    fs::write(to.join("a.txt"), "old").unwrap();
    fs::write(to.join("b.txt"), "old").unwrap();
    fs::write(to.join("keep.txt"), "x").unwrap();
    fs::write(
        to.join(FILE_NAME),
        "a.txt old a\r\nb.txt old b\r\nkeep.txt keep me\r\n",
    )
    .unwrap();
    // c.txt gets no entry: remove the source comment of b.
    fs::write(from.join(FILE_NAME), "a.txt about a\r\nc.txt about c\r\n").unwrap();
    let outcome = copy(
        &[&from.join("a.txt"), &from.join("b.txt")],
        &to,
        ConflictPolicy::Overwrite,
        true,
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(
        comments(&to),
        pairs(&[("a.txt", "about a"), ("keep.txt", "keep me")]),
        "a replaced, b lost its comment with its content"
    );
}

#[test]
fn a_skipped_file_keeps_its_own_comment() {
    let (_root, from, to) = fixture();
    fs::write(to.join("a.txt"), "old").unwrap();
    fs::write(to.join(FILE_NAME), "a.txt old a\r\n").unwrap();
    let outcome = copy(
        &[&from.join("a.txt"), &from.join("b.txt")],
        &to,
        ConflictPolicy::Skip,
        true,
    );
    assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
    assert_eq!(
        comments(&to),
        pairs(&[("a.txt", "old a"), ("b.txt", "about b")])
    );
}

#[test]
fn a_copy_renamed_on_a_conflict_gets_the_comment_under_its_new_name() {
    let (_root, from, to) = fixture();
    fs::write(to.join("a.txt"), "old").unwrap();
    fs::write(to.join(FILE_NAME), "a.txt old a\r\n").unwrap();
    let outcome = copy(
        &[&from.join("a.txt")],
        &to,
        ConflictPolicy::AutoRename,
        true,
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(
        comments(&to),
        pairs(&[("a (1).txt", "about a"), ("a.txt", "old a")])
    );
}

#[test]
fn moving_files_takes_their_entries_along_and_the_empty_file_goes() {
    let (_root, from, to) = fixture();
    let mut operation = Move::new(
        vec![
            Location::local(from.join("a.txt")),
            Location::local(from.join("b.txt")),
            Location::local(from.join("c.txt")),
        ],
        Location::local(&to),
    );
    operation.set_comment_sync(sync());
    assert_eq!(run(operation), Outcome::Ok);
    assert_eq!(
        comments(&to),
        pairs(&[
            ("a.txt", "about a"),
            ("b.txt", "about b"),
            ("c.txt", "about c")
        ])
    );
    assert!(!from.join(FILE_NAME).exists(), "nothing left in it");
}

#[test]
fn moving_one_file_leaves_the_other_entries_in_place() {
    let (_root, from, to) = fixture();
    let mut operation = Move::new(
        vec![Location::local(from.join("a.txt"))],
        Location::local(&to),
    );
    operation.set_comment_sync(sync());
    assert_eq!(run(operation), Outcome::Ok);
    assert_eq!(comments(&to), pairs(&[("a.txt", "about a")]));
    assert_eq!(
        comments(&from),
        pairs(&[("b.txt", "about b"), ("c.txt", "about c")])
    );
}

#[test]
fn renaming_moves_the_entry_to_the_new_name() {
    let (_root, from, _to) = fixture();
    let mut operation = Rename::new(
        Location::local(from.join("a.txt")),
        Location::local(from.join("renamed.txt")),
    );
    operation.set_comment_sync(sync());
    assert_eq!(run(operation), Outcome::Ok);
    assert_eq!(
        comments(&from),
        pairs(&[
            ("renamed.txt", "about a"),
            ("b.txt", "about b"),
            ("c.txt", "about c")
        ])
    );
    // A rename done as a move (the F2 dialog) does the same.
    let mut operation = Move::new(
        vec![Location::local(from.join("b.txt"))],
        Location::local(from.join("gone.txt")),
    );
    operation.options.copy_options.exact_destination = true;
    operation.set_comment_sync(sync());
    assert_eq!(run(operation), Outcome::Ok);
    assert_eq!(comments(&from).len(), 3);
    assert!(comments(&from).contains(&("gone.txt".to_owned(), "about b".to_owned())));
}

#[test]
fn deleting_removes_the_entries_and_the_file_when_it_is_empty() {
    let (_root, from, _to) = fixture();
    let mut operation = Delete::permanent(vec![
        Location::local(from.join("a.txt")),
        Location::local(from.join("b.txt")),
    ]);
    operation.set_comment_sync(sync());
    assert_eq!(run(operation), Outcome::Ok);
    assert_eq!(comments(&from), pairs(&[("c.txt", "about c")]));
    let mut operation = Delete::permanent(vec![Location::local(from.join("c.txt"))]);
    operation.set_comment_sync(sync());
    assert_eq!(run(operation), Outcome::Ok);
    assert!(!from.join(FILE_NAME).exists());
}

#[test]
fn deleting_with_the_setting_off_keeps_the_entries() {
    let (_root, from, _to) = fixture();
    assert_eq!(
        run(Delete::permanent(vec![Location::local(from.join("a.txt"))])),
        Outcome::Ok
    );
    assert_eq!(comments(&from).len(), 3, "the entries stay, orphaned");
}

#[test]
fn a_folder_carries_its_own_comment_and_those_of_its_files() {
    let (_root, from, to) = fixture();
    let folder = from.join("sub");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("inner.txt"), "i").unwrap();
    fs::write(folder.join(FILE_NAME), "inner.txt about inner\r\n").unwrap();
    fs::write(
        from.join(FILE_NAME),
        "sub about the folder\r\na.txt about a\r\n",
    )
    .unwrap();
    assert_eq!(
        copy(&[&folder], &to, ConflictPolicy::Ask, true),
        Outcome::Ok
    );
    assert_eq!(comments(&to), pairs(&[("sub", "about the folder")]));
    assert_eq!(
        comments(&to.join("sub")),
        pairs(&[("inner.txt", "about inner")])
    );
    // Moving it takes both along and clears the entry at the source.
    let moved_to = to.join("deeper");
    fs::create_dir(&moved_to).unwrap();
    let mut operation = Move::new(vec![Location::local(&folder)], Location::local(&moved_to));
    operation.set_comment_sync(sync());
    assert_eq!(run(operation), Outcome::Ok);
    assert_eq!(comments(&moved_to), pairs(&[("sub", "about the folder")]));
    assert_eq!(
        comments(&moved_to.join("sub")),
        pairs(&[("inner.txt", "about inner")])
    );
    assert_eq!(comments(&from), pairs(&[("a.txt", "about a")]));
}

#[test]
fn a_mask_copy_carries_the_comments_of_the_files_it_copies() {
    let (_root, from, to) = fixture();
    let mut operation = Copy::with_options(
        vec![Location::local(&from)],
        Location::local(&to),
        CopyOptions {
            mask: Some(Mask::parse("a.*").unwrap()),
            ..CopyOptions::default()
        },
    );
    operation.set_comment_sync(sync());
    assert_eq!(run(operation), Outcome::Ok);
    assert_eq!(comments(&to.join("from")), pairs(&[("a.txt", "about a")]));
}

#[test]
fn a_comment_that_cannot_be_written_is_a_warning_and_the_files_are_still_copied() {
    let (_root, from, to) = fixture();
    // A folder with something in it in the way of the descript.ion file.
    fs::create_dir(to.join(FILE_NAME)).unwrap();
    fs::write(to.join(FILE_NAME).join("blocker"), "x").unwrap();
    let outcome = copy(&[&from.join("a.txt")], &to, ConflictPolicy::Ask, true);
    let Outcome::Partial {
        errors, skipped, ..
    } = outcome
    else {
        panic!("{outcome:?}");
    };
    assert_eq!(skipped, Vec::<Location>::new());
    assert_eq!(errors.len(), 1);
    assert!(
        errors[0].message.contains("comments"),
        "{}",
        errors[0].message
    );
    assert_eq!(fs::read(to.join("a.txt")).unwrap(), b"a", "copied anyway");
}

#[test]
fn into_an_archive_no_comment_moves() {
    let (_root, from, _to) = fixture();
    let mut batch = crate::comments::CommentBatch::new(Some(sync()));
    let inside = Location::Archive {
        container: Box::new(Location::local(from.join("x.zip"))),
        inner: crate::location::ArchivePath("a.txt".into()),
    };
    batch.copied(&Location::local(from.join("a.txt")), &inside, false);
    batch.copied(&inside, &Location::local(from.join("renamed.txt")), false);
    let registry = crate::VfsRegistry::default();
    assert!(batch.finish(&registry, &CancelToken::default()).is_none());
    assert_eq!(comments(&from).len(), 3);
    assert!(
        !comments(&from)
            .iter()
            .any(|(name, _)| name == "renamed.txt")
    );
}

#[test]
fn extended_attributes_follow_a_copy_of_a_file_and_of_a_folder() {
    let (_root, from, to) = fixture();
    let folder = from.join("sub");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("inner.txt"), "i").unwrap();
    if xattr::write(&from.join("a.txt"), Some("attr a")).is_err() {
        return; // this file system keeps no user attributes
    }
    xattr::write(&folder, Some("attr folder")).unwrap();
    xattr::write(&folder.join("inner.txt"), Some("attr inner")).unwrap();
    let mut operation = Copy::new(
        vec![
            Location::local(from.join("a.txt")),
            Location::local(from.join("b.txt")),
            Location::local(&folder),
        ],
        Location::local(&to),
    );
    operation.set_comment_sync(CommentSync::new(CommentStorage::Xattr, CodePage::Cp1252));
    if !xattr::supported() {
        return;
    }
    assert_eq!(run(operation), Outcome::Ok);
    assert_eq!(
        xattr::read(&to.join("a.txt")).unwrap().as_deref(),
        Some("attr a")
    );
    assert_eq!(xattr::read(&to.join("b.txt")).unwrap(), None);
    assert_eq!(
        xattr::read(&to.join("sub")).unwrap().as_deref(),
        Some("attr folder")
    );
    assert_eq!(
        xattr::read(&to.join("sub/inner.txt")).unwrap().as_deref(),
        Some("attr inner")
    );
    // The descript.ion of the source is not involved.
    assert!(!to.join(FILE_NAME).exists());
}

#[test]
fn undoing_a_move_brings_the_comment_back() {
    let (_root, from, to) = fixture();
    let mut operation = Move::new(
        vec![Location::local(from.join("a.txt"))],
        Location::local(&to),
    );
    operation.set_comment_sync(sync());
    let recorder = crate::undo::UndoRecorder::new();
    operation.set_undo(recorder.clone());
    assert_eq!(run(operation), Outcome::Ok);
    let (_, steps) = recorder.take().expect("the move can be undone");
    let (mut undo, _) = crate::undo::Undo::new(steps);
    undo.set_comment_sync(sync());
    assert_eq!(run(undo), Outcome::Ok);
    assert_eq!(
        comments(&from),
        pairs(&[
            ("a.txt", "about a"),
            ("b.txt", "about b"),
            ("c.txt", "about c")
        ])
    );
    assert!(!to.join(FILE_NAME).exists(), "nothing left where it was");
}

#[test]
fn a_change_of_case_keeps_the_comment_of_a_folder() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("docs")).unwrap();
    fs::write(root.path().join(FILE_NAME), "docs about the folder\r\n").unwrap();
    let mut operation = Move::new(
        vec![Location::local(root.path().join("docs"))],
        Location::local(root.path().join("Docs")),
    );
    operation.options.copy_options.exact_destination = true;
    operation.set_comment_sync(sync());
    assert_eq!(run(operation), Outcome::Ok);
    assert_eq!(
        comments(root.path()),
        pairs(&[("Docs", "about the folder")])
    );
}

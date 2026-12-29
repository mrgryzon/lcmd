use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::apply::{ApplyOutcome, apply_action};
use super::plan::{check_actions, plan_sync};
use super::{
    CompareBy, DiffItem, DiffStatus, SyncAction, SyncOptions, SyncPlanError, SyncRun, SyncStep,
    compare, compare_entries, compare_stream, date_order, dates_match, default_action, recompare,
};
use crate::jobs::{DeleteMode, Operation};
use crate::vfs::{CancelToken, Vfs, VfsRegistry};
use crate::{Entry, EntryKind, Location, Mask, VfsError};

use crate::BasicPlatform;
use crate::jobs::{JobEvent, JobManager, JobState, Outcome};
use std::fs::{self, FileTimes};
use std::sync::Arc;
use std::time::UNIX_EPOCH;
use tempfile::tempdir;

/// How long to wait for what must come: long enough for a busy computer.
const EVENT_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

fn selection_item(left: bool, right: bool, status: DiffStatus) -> DiffItem {
    let entry = || {
        Some(crate::Entry {
            name: "x".into(),
            location: Location::local("/x"),
            kind: crate::EntryKind::File,
            size: Some(1),
            modified: None,
            created: None,
            attrs: crate::Attrs::default(),
            content_type: None,
            extra: crate::Properties::default(),
        })
    };
    DiffItem {
        rel_path: PathBuf::from("x"),
        right_path: None,
        clash: None,
        left: if left { entry() } else { None },
        right: if right { entry() } else { None },
        status,
        action: default_action(status),
        left_via_link: false,
        right_via_link: false,
    }
}

#[test]
fn recompare_updates_status_after_a_file_changes() {
    let dir = tempdir().unwrap();
    let (left, right) = (dir.path().join("l"), dir.path().join("r"));
    fs::create_dir(&left).unwrap();
    fs::create_dir(&right).unwrap();
    fs::write(left.join("f.txt"), "one\n").unwrap();
    fs::write(right.join("f.txt"), "two\n").unwrap();
    let registry = VfsRegistry::default();
    let options = SyncOptions {
        by: CompareBy::Content,
        ..SyncOptions::default()
    };
    let cancel = CancelToken::default();
    let items = compare(
        &registry,
        &Location::local(&left),
        &Location::local(&right),
        &options,
        &cancel,
    )
    .unwrap();
    assert_eq!(items.len(), 1);
    assert_ne!(items[0].status, DiffStatus::Same);
    fs::write(right.join("f.txt"), "one\n").unwrap();
    let again = recompare(&registry, &items[0], &options, &cancel).unwrap();
    assert_eq!(again.status, DiffStatus::Same);
    assert_eq!(again.action, SyncAction::Skip);
    assert_eq!(again.rel_path, items[0].rel_path);
    // One-sided rows come back unchanged.
    let lonely = selection_item(true, false, DiffStatus::OnlyLeft);
    assert_eq!(
        recompare(&registry, &lonely, &options, &cancel).unwrap(),
        lonely
    );
}

#[test]
fn apply_action_respects_validity_and_counts() {
    let mut items = vec![
        selection_item(true, false, DiffStatus::OnlyLeft),
        selection_item(false, true, DiffStatus::OnlyRight),
        selection_item(true, true, DiffStatus::Different),
        selection_item(true, true, DiffStatus::TypeMismatch),
    ];
    let all = [0, 1, 2, 3];
    let outcome = apply_action(&mut items, &all, Some(SyncAction::CopyToRight));
    assert_eq!(
        outcome,
        ApplyOutcome {
            applied: 3,
            total: 4,
            skipped: Vec::new(),
        }
    );
    assert_eq!(items[0].action, SyncAction::CopyToRight);
    assert_eq!(items[1].action, SyncAction::CopyToLeft, "unchanged");
    assert_eq!(items[2].action, SyncAction::CopyToRight);
    assert_eq!(items[3].action, SyncAction::CopyToRight, "replace");
    let outcome = apply_action(&mut items, &all, Some(SyncAction::DeleteRight));
    assert_eq!(outcome.applied, 3);
    assert_eq!(items[0].action, SyncAction::CopyToRight);
    assert_eq!(items[1].action, SyncAction::DeleteRight);
    let outcome = apply_action(&mut items, &all, Some(SyncAction::DeleteLeft));
    assert_eq!(outcome.applied, 3);
    assert_eq!(items[1].action, SyncAction::DeleteRight);
    let outcome = apply_action(&mut items, &all, Some(SyncAction::Skip));
    assert_eq!(outcome.applied, 4);
    assert!(items.iter().all(|item| item.action == SyncAction::Skip));
    let outcome = apply_action(&mut items, &all, None);
    assert_eq!(outcome.applied, 4);
    assert_eq!(items[0].action, SyncAction::CopyToRight);
    assert_eq!(items[1].action, SyncAction::CopyToLeft);
    assert_eq!(items[3].action, SyncAction::Skip);
}

#[test]
fn apply_action_ignores_unknown_and_repeated_indices() {
    let mut items = vec![selection_item(true, false, DiffStatus::OnlyLeft)];
    let outcome = apply_action(&mut items, &[0, 0, 5], Some(SyncAction::Skip));
    assert_eq!(
        outcome,
        ApplyOutcome {
            applied: 1,
            total: 1,
            skipped: Vec::new(),
        }
    );
    assert_eq!(apply_action(&mut items, &[], None).total, 0);
}

#[test]
fn allows_matches_the_row_buttons() {
    let right_only = selection_item(false, true, DiffStatus::OnlyRight);
    assert!(!right_only.allows(SyncAction::CopyToRight));
    assert!(!right_only.allows(SyncAction::DeleteLeft));
    assert!(right_only.allows(SyncAction::CopyToLeft));
    assert!(right_only.allows(SyncAction::DeleteRight));
    let mismatch = selection_item(true, true, DiffStatus::TypeMismatch);
    assert!(mismatch.allows(SyncAction::CopyToLeft), "replace");
    assert!(mismatch.allows(SyncAction::CopyToRight), "replace");
    assert!(mismatch.allows(SyncAction::DeleteLeft));
    assert_eq!(mismatch.action, SyncAction::Skip, "default stays skip");
    assert_eq!(default_action(DiffStatus::TypeMismatch), SyncAction::Skip);
}

fn create_file(root: &Path, relative: &str, content: &[u8]) -> PathBuf {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, content).unwrap();
    path
}

fn compare_local(
    left: &Path,
    right: &Path,
    options: &SyncOptions,
) -> Result<Vec<DiffItem>, VfsError> {
    compare(
        &VfsRegistry::default(),
        &Location::local(left),
        &Location::local(right),
        options,
        &CancelToken::default(),
    )
}

fn set_mtime(path: &Path, seconds: i64) {
    let modified = if seconds >= 0 {
        UNIX_EPOCH + Duration::from_secs(seconds.unsigned_abs())
    } else {
        UNIX_EPOCH - Duration::from_secs(seconds.unsigned_abs())
    };
    fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_times(FileTimes::new().set_modified(modified))
        .unwrap();
}

#[test]
fn compare_reports_sides_dates_and_dst_tolerance() {
    let temp = tempdir().unwrap();
    let left = temp.path().join("left");
    let right = temp.path().join("right");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    let newer = create_file(&left, "newer.txt", b"left!");
    let old_newer = create_file(&right, "newer.txt", b"right");
    let right_newer = create_file(&right, "older.txt", b"right");
    let old_left = create_file(&left, "older.txt", b"left");
    create_file(&left, "left-only", b"x");
    create_file(&right, "right-only", b"x");
    set_mtime(&newer, 1_700_000_010);
    set_mtime(&old_newer, 1_700_000_000);
    set_mtime(&right_newer, 1_700_000_020);
    set_mtime(&old_left, 1_700_000_000);

    let items = compare_local(&left, &right, &SyncOptions::default()).unwrap();
    let status = items
        .iter()
        .map(|item| (item.rel_path.to_string_lossy().into_owned(), item.status))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(status["older.txt"], DiffStatus::Older);
    assert_eq!(status["left-only"], DiffStatus::OnlyLeft);
    assert_eq!(status["right-only"], DiffStatus::OnlyRight);
    assert_eq!(status["newer.txt"], DiffStatus::Newer);

    let close_time_options = SyncOptions {
        ignore_dst_diff_seconds: 15,
        ..SyncOptions::default()
    };
    let close_items = compare_local(&left, &right, &close_time_options).unwrap();
    assert_eq!(
        close_items
            .iter()
            .find(|item| item.rel_path == Path::new("newer.txt"))
            .unwrap()
            .status,
        DiffStatus::Same
    );
}

#[test]
fn compare_by_size_and_name_use_the_selected_criterion() {
    let temp = tempdir().unwrap();
    let left = temp.path().join("left");
    let right = temp.path().join("right");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    let left_file = create_file(&left, "file", b"xx");
    let right_file = create_file(&right, "file", b"long");
    set_mtime(&left_file, 1_700_000_000);
    set_mtime(&right_file, 1_700_000_000);

    let size_items = compare_local(
        &left,
        &right,
        &SyncOptions {
            by: CompareBy::Size,
            ..SyncOptions::default()
        },
    )
    .unwrap();
    assert_eq!(size_items[0].status, DiffStatus::Different);

    let name_items = compare_local(
        &left,
        &right,
        &SyncOptions {
            by: CompareBy::Name,
            ..SyncOptions::default()
        },
    )
    .unwrap();
    assert_eq!(name_items[0].status, DiffStatus::Same);
}

#[test]
fn compare_handles_content_masks_hidden_recursion_and_type_mismatch() {
    let temp = tempdir().unwrap();
    let left = temp.path().join("left");
    let right = temp.path().join("right");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    create_file(&left, "same.txt", b"same");
    create_file(&right, "same.txt", b"same");
    create_file(&left, "different.txt", b"left");
    create_file(&right, "different.txt", b"right");
    create_file(&left, "paired/file.txt", b"left");
    create_file(&right, "paired/file.txt", b"right");
    let hidden = create_file(&left, ".hidden.txt", b"hidden");
    crate::test_util::hide(&hidden);
    create_file(&left, "nested/file.txt", b"nested");
    fs::write(right.join("nested"), b"file").unwrap();
    create_file(&left, "ignored.bin", b"ignored");

    let options = SyncOptions {
        by: CompareBy::Content,
        ignore_hidden: true,
        masks: Some(Mask::parse("*.txt;nested").unwrap()),
        ..SyncOptions::default()
    };
    let items = compare_local(&left, &right, &options).unwrap();
    assert_eq!(
        items
            .iter()
            .find(|item| item.rel_path == Path::new("same.txt"))
            .unwrap()
            .status,
        DiffStatus::Same
    );
    assert_eq!(
        items
            .iter()
            .find(|item| item.rel_path == Path::new("different.txt"))
            .unwrap()
            .status,
        DiffStatus::Different
    );
    assert_eq!(
        items
            .iter()
            .find(|item| item.rel_path == Path::new("paired/file.txt"))
            .unwrap()
            .status,
        DiffStatus::Different
    );
    assert_eq!(
        items
            .iter()
            .find(|item| item.rel_path == Path::new("nested"))
            .unwrap()
            .status,
        DiffStatus::TypeMismatch
    );
    let mut type_mismatch = items
        .iter()
        .find(|item| item.rel_path == Path::new("nested"))
        .unwrap()
        .clone();
    // Copying over another type is a replace: delete, then copy. A folder
    // cannot replace it while the filters hide part of its contents.
    type_mismatch.action = SyncAction::CopyToRight;
    assert!(matches!(
        plan_sync(
            &[type_mismatch.clone()],
            &Location::local(&left),
            &Location::local(&right),
            &options,
        ),
        Err(SyncPlanError::FilteredDirectoryReplace(_))
    ));
    let options = SyncOptions::default();
    let operations = plan_sync(
        &[type_mismatch.clone()],
        &Location::local(&left),
        &Location::local(&right),
        &options,
    )
    .unwrap();
    assert_eq!(
        operations.iter().map(Operation::kind).collect::<Vec<_>>(),
        [permanent_delete(), crate::JobKind::Copy]
    );
    // A row that is not a type mismatch never deletes.
    type_mismatch.status = DiffStatus::Different;
    assert!(matches!(
        plan_sync(
            &[type_mismatch],
            &Location::local(&left),
            &Location::local(&right),
            &options
        ),
        Err(SyncPlanError::TypeMismatch(path)) if path == Path::new("nested")
    ));
    assert!(!items.iter().any(|item| {
        item.rel_path == Path::new(".hidden.txt")
            || item.rel_path == Path::new("ignored.bin")
            || item.rel_path == Path::new("nested/file.txt")
    }));

    let shallow = SyncOptions {
        recursive: false,
        ..options
    };
    let shallow_items = compare_local(&left, &right, &shallow).unwrap();
    assert!(
        !shallow_items
            .iter()
            .any(|item| item.rel_path == Path::new("nested/file.txt"))
    );
}

#[cfg(unix)]
#[test]
fn compare_symlinks_without_following_them() {
    use std::os::unix::fs::symlink;

    let temp = tempdir().unwrap();
    let left = temp.path().join("left");
    let right = temp.path().join("right");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    symlink("target-a", left.join("link")).unwrap();
    symlink("target-b", right.join("link")).unwrap();

    let items = compare_local(
        &left,
        &right,
        &SyncOptions {
            by: CompareBy::Content,
            ..SyncOptions::default()
        },
    )
    .unwrap();
    assert_eq!(items[0].status, DiffStatus::Different);
}

#[test]
fn plan_maps_actions_to_copy_delete_and_mkdir_jobs() {
    let temp = tempdir().unwrap();
    let left = temp.path().join("left");
    let right = temp.path().join("right");
    fs::create_dir_all(left.join("folder")).unwrap();
    fs::create_dir_all(&right).unwrap();
    let folder_entry = crate::LocalVfs
        .stat(&Location::local(left.join("folder")))
        .unwrap();
    let item = DiffItem {
        rel_path: PathBuf::from("folder"),
        right_path: None,
        clash: None,
        left: Some(folder_entry),
        right: None,
        status: DiffStatus::OnlyLeft,
        action: SyncAction::CopyToRight,
        left_via_link: false,
        right_via_link: false,
    };
    let operations = plan_sync(
        &[item],
        &Location::local(&left),
        &Location::local(&right),
        &SyncOptions::default(),
    )
    .unwrap();
    assert_eq!(operations.len(), 1);
    assert_eq!(operations[0].kind(), crate::JobKind::Copy);

    let partial = DiffItem {
        rel_path: PathBuf::from("folder"),
        right_path: None,
        clash: None,
        left: Some(
            crate::LocalVfs
                .stat(&Location::local(left.join("folder")))
                .unwrap(),
        ),
        right: None,
        status: DiffStatus::OnlyLeft,
        action: SyncAction::CopyToRight,
        left_via_link: false,
        right_via_link: false,
    };
    let child = DiffItem {
        rel_path: PathBuf::from("folder/file.txt"),
        right_path: None,
        clash: None,
        left: Some(
            crate::LocalVfs
                .stat(&Location::local(create_file(
                    &left,
                    "folder/file.txt",
                    b"x",
                )))
                .unwrap(),
        ),
        right: None,
        status: DiffStatus::OnlyLeft,
        action: SyncAction::Skip,
        left_via_link: false,
        right_via_link: false,
    };
    let operations = plan_sync(
        &[partial, child],
        &Location::local(&left),
        &Location::local(&right),
        &SyncOptions::default(),
    )
    .unwrap();
    assert_eq!(operations.len(), 1);
    assert_eq!(operations[0].kind(), crate::JobKind::Mkdir);

    let delete = DiffItem {
        rel_path: PathBuf::from("folder/file.txt"),
        right_path: None,
        clash: None,
        left: None,
        right: Some(
            crate::LocalVfs
                .stat(&Location::local(right.join("folder/file.txt")))
                .unwrap_or_else(|_| {
                    let file = create_file(&right, "folder/file.txt", b"x");
                    crate::LocalVfs.stat(&Location::local(file)).unwrap()
                }),
        ),
        status: DiffStatus::OnlyRight,
        action: SyncAction::DeleteRight,
        left_via_link: false,
        right_via_link: false,
    };
    let operations = plan_sync(
        &[delete],
        &Location::local(&left),
        &Location::local(&right),
        &SyncOptions::default(),
    )
    .unwrap();
    assert_eq!(
        operations[0].kind(),
        crate::JobKind::Delete {
            mode: DeleteMode::Permanent
        }
    );
}

#[test]
fn compare_stream_cancels_between_emitted_rows() {
    let temp = tempdir().unwrap();
    let left = temp.path().join("left");
    let right = temp.path().join("right");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    create_file(&left, "a", b"a");
    create_file(&left, "b", b"b");
    let cancel = CancelToken::default();
    let mut emitted = 0;
    let result = compare_stream(
        &VfsRegistry::default(),
        &Location::local(&left),
        &Location::local(&right),
        &SyncOptions::default(),
        &cancel,
        |_| {
            emitted += 1;
            cancel.cancel();
        },
    );
    assert!(matches!(result, Err(VfsError::Cancelled)));
    assert_eq!(emitted, 1);
}

#[test]
fn sync_plan_preserves_selected_empty_directories_and_filters_descendants() {
    let temp = tempdir().unwrap();
    let left = temp.path().join("left");
    let right = temp.path().join("right");
    create_file(&left, "folder/keep.txt", b"keep");
    create_file(&left, "folder/skip.txt", b"skip");
    create_file(&left, "folder/skipped.bin", b"mask");
    let secret = create_file(&left, "folder/.hidden/secret.txt", b"hidden");
    crate::test_util::hide(secret.parent().unwrap());
    fs::create_dir_all(left.join("folder/empty")).unwrap();
    fs::create_dir_all(&right).unwrap();
    let registry = Arc::new(VfsRegistry::default());
    let options = SyncOptions {
        by: CompareBy::Content,
        ignore_hidden: true,
        masks: Some(Mask::parse("*.txt").unwrap()),
        ..SyncOptions::default()
    };
    let left_root = Location::local(&left);
    let right_root = Location::local(&right);
    let mut items = compare(
        &registry,
        &left_root,
        &right_root,
        &options,
        &CancelToken::default(),
    )
    .unwrap();
    items
        .iter_mut()
        .find(|item| item.rel_path == Path::new("folder/skip.txt"))
        .unwrap()
        .action = SyncAction::Skip;
    let operations = plan_sync(&items, &left_root, &right_root, &options).unwrap();
    assert_eq!(operations.len(), 2);
    // The copied file and the empty folder.
    assert_eq!(SyncStep::rows(&operations), 2);

    let manager = JobManager::with_services(2, registry, Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let ids = operations
        .into_iter()
        .map(|operation| manager.enqueue(Box::new(operation)))
        .collect::<BTreeSet<_>>();
    let mut finished = BTreeSet::new();
    while finished.len() < ids.len() {
        if let JobEvent::State {
            id,
            state: JobState::Finished(outcome),
        } = events.recv_timeout(EVENT_WAIT).unwrap()
            && ids.contains(&id)
        {
            assert!(matches!(outcome, Outcome::Ok), "job failed: {outcome:?}");
            finished.insert(id);
        }
    }

    assert_eq!(fs::read(right.join("folder/keep.txt")).unwrap(), b"keep");
    assert!(right.join("folder/empty").is_dir());
    assert!(!right.join("folder/skip.txt").exists());
    assert!(!right.join("folder/skipped.bin").exists());
    assert!(!right.join("folder/.hidden").exists());
}

#[test]
fn sync_plan_does_not_mkdir_an_existing_directory_target() {
    let temp = tempdir().unwrap();
    let left = temp.path().join("left");
    let right = temp.path().join("right");
    fs::create_dir_all(left.join("folder")).unwrap();
    fs::create_dir_all(right.join("folder")).unwrap();
    let item = DiffItem {
        rel_path: PathBuf::from("folder"),
        right_path: None,
        clash: None,
        left: Some(
            crate::LocalVfs
                .stat(&Location::local(left.join("folder")))
                .unwrap(),
        ),
        right: Some(
            crate::LocalVfs
                .stat(&Location::local(right.join("folder")))
                .unwrap(),
        ),
        status: DiffStatus::Same,
        action: SyncAction::CopyToRight,
        left_via_link: false,
        right_via_link: false,
    };

    let operations = plan_sync(
        &[item],
        &Location::local(&left),
        &Location::local(&right),
        &SyncOptions {
            ignore_hidden: true,
            ..SyncOptions::default()
        },
    )
    .unwrap();
    assert!(operations.is_empty());
    assert!(right.join("folder").is_dir());
}

#[test]
fn sync_plan_copies_below_a_skipped_missing_local_parent() {
    let temp = tempdir().unwrap();
    let left = temp.path().join("left");
    let right = temp.path().join("right");
    create_file(&left, "folder/file.txt", b"selected");
    fs::create_dir_all(&right).unwrap();
    let parent = DiffItem {
        rel_path: PathBuf::from("folder"),
        right_path: None,
        clash: None,
        left: Some(
            crate::LocalVfs
                .stat(&Location::local(left.join("folder")))
                .unwrap(),
        ),
        right: None,
        status: DiffStatus::OnlyLeft,
        action: SyncAction::Skip,
        left_via_link: false,
        right_via_link: false,
    };
    let child = DiffItem {
        rel_path: PathBuf::from("folder/file.txt"),
        right_path: None,
        clash: None,
        left: Some(
            crate::LocalVfs
                .stat(&Location::local(left.join("folder/file.txt")))
                .unwrap(),
        ),
        right: None,
        status: DiffStatus::OnlyLeft,
        action: SyncAction::CopyToRight,
        left_via_link: false,
        right_via_link: false,
    };
    let operations = plan_sync(
        &[parent, child],
        &Location::local(&left),
        &Location::local(&right),
        &SyncOptions::default(),
    )
    .unwrap();
    assert_eq!(operations.len(), 1);
    assert_eq!(operations[0].kind(), crate::JobKind::Copy);

    let manager =
        JobManager::with_services(2, Arc::new(VfsRegistry::default()), Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let id = manager.enqueue(Box::new(operations.into_iter().next().unwrap()));
    loop {
        if let JobEvent::State {
            id: finished_id,
            state: JobState::Finished(outcome),
        } = events.recv_timeout(EVENT_WAIT).unwrap()
            && finished_id == id
        {
            assert!(matches!(outcome, Outcome::Ok), "job failed: {outcome:?}");
            break;
        }
    }
    assert_eq!(
        fs::read(right.join("folder/file.txt")).unwrap(),
        b"selected"
    );
}

#[cfg(unix)]
#[test]
fn sync_plan_rejects_symlink_copy_under_missing_parent() {
    use std::os::unix::fs::symlink;

    let temp = tempdir().unwrap();
    let left = temp.path().join("left");
    let right = temp.path().join("right");
    fs::create_dir_all(left.join("folder")).unwrap();
    fs::create_dir_all(&right).unwrap();
    symlink("target", left.join("folder/link")).unwrap();
    let options = SyncOptions {
        ignore_hidden: true,
        ..SyncOptions::default()
    };
    let items = compare_local(&left, &right, &options).unwrap();
    assert!(matches!(
        plan_sync(
            &items,
            &Location::local(&left),
            &Location::local(&right),
            &options,
        ),
        Err(SyncPlanError::MissingParentForCopy(path)) if path == Path::new("folder/link")
    ));
}

#[test]
fn sync_plan_rejects_missing_nonlocal_parent_dependencies() {
    let temp = tempdir().unwrap();
    let left = temp.path().join("left");
    create_file(&left, "folder/file.txt", b"selected");
    let parent = DiffItem {
        rel_path: PathBuf::from("folder"),
        right_path: None,
        clash: None,
        left: Some(
            crate::LocalVfs
                .stat(&Location::local(left.join("folder")))
                .unwrap(),
        ),
        right: None,
        status: DiffStatus::OnlyLeft,
        action: SyncAction::Skip,
        left_via_link: false,
        right_via_link: false,
    };
    let child = DiffItem {
        rel_path: PathBuf::from("folder/file.txt"),
        right_path: None,
        clash: None,
        left: Some(
            crate::LocalVfs
                .stat(&Location::local(left.join("folder/file.txt")))
                .unwrap(),
        ),
        right: None,
        status: DiffStatus::OnlyLeft,
        action: SyncAction::CopyToRight,
        left_via_link: false,
        right_via_link: false,
    };

    assert!(matches!(
        plan_sync(
            &[parent, child],
            &Location::local(&left),
            &Location::Remote {
                uri: "sftp://example.invalid/destination".to_owned()
            },
            &SyncOptions::default()
        ),
        Err(SyncPlanError::MissingParentForCopy(path))
            if path == Path::new("folder/file.txt")
    ));
}

#[test]
fn sync_plan_rejects_overlapping_local_roots() {
    let temp = tempdir().unwrap();
    let left = temp.path().join("left");
    let nested = left.join("nested");
    fs::create_dir_all(&nested).unwrap();

    assert!(matches!(
        plan_sync(
            &[],
            &Location::local(&left),
            &Location::local(&nested),
            &SyncOptions::default()
        ),
        Err(SyncPlanError::OverlappingLocalRoots(_, _))
    ));
    assert!(matches!(
        plan_sync(
            &[],
            &Location::local(&left),
            &Location::local(&left),
            &SyncOptions::default()
        ),
        Err(SyncPlanError::OverlappingLocalRoots(_, _))
    ));
}

#[test]
fn sync_plan_respects_hidden_filter_when_copying_directories() {
    let temp = tempdir().unwrap();
    let left = temp.path().join("left");
    let right = temp.path().join("right");
    let hidden = create_file(&left, "folder/.hidden", b"hidden");
    crate::test_util::hide(&hidden);
    create_file(&left, "folder/visible", b"visible");
    fs::create_dir_all(&right).unwrap();
    let registry = Arc::new(VfsRegistry::default());
    let options = SyncOptions {
        by: CompareBy::Content,
        ignore_hidden: true,
        ..SyncOptions::default()
    };
    let left_root = Location::local(&left);
    let right_root = Location::local(&right);
    let items = compare(
        &registry,
        &left_root,
        &right_root,
        &options,
        &CancelToken::default(),
    )
    .unwrap();
    let operations = plan_sync(&items, &left_root, &right_root, &options).unwrap();
    assert_eq!(operations.len(), 1);

    let manager = JobManager::with_services(2, registry, Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let ids = operations
        .into_iter()
        .map(|operation| manager.enqueue(Box::new(operation)))
        .collect::<BTreeSet<_>>();
    let mut finished = BTreeSet::new();
    while finished.len() < ids.len() {
        if let JobEvent::State {
            id,
            state: JobState::Finished(outcome),
        } = events.recv_timeout(EVENT_WAIT).unwrap()
            && ids.contains(&id)
        {
            assert!(matches!(outcome, Outcome::Ok), "job failed: {outcome:?}");
            finished.insert(id);
        }
    }
    assert_eq!(fs::read(right.join("folder/visible")).unwrap(), b"visible");
    assert!(!right.join("folder/.hidden").exists());
}

#[test]
fn sync_plan_refuses_filtered_recursive_directory_deletes() {
    let temp = tempdir().unwrap();
    let left = temp.path().join("left");
    let right = temp.path().join("right");
    fs::create_dir_all(&left).unwrap();
    let hidden = create_file(&right, "folder/.hidden", b"hidden");
    crate::test_util::hide(&hidden);
    let item = DiffItem {
        rel_path: PathBuf::from("folder"),
        right_path: None,
        clash: None,
        left: None,
        right: Some(
            crate::LocalVfs
                .stat(&Location::local(right.join("folder")))
                .unwrap(),
        ),
        status: DiffStatus::OnlyRight,
        action: SyncAction::DeleteRight,
        left_via_link: false,
        right_via_link: false,
    };
    let options = SyncOptions {
        ignore_hidden: true,
        ..SyncOptions::default()
    };
    assert!(matches!(
        plan_sync(
            &[item],
            &Location::local(&left),
            &Location::local(&right),
            &options
        ),
        Err(SyncPlanError::FilteredDirectoryDelete(path)) if path == Path::new("folder")
    ));
}

#[test]
fn sync_plan_rejects_overlapping_roots_before_copying_onto_itself() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    let file = create_file(root, "same.txt", b"same");
    let item = DiffItem {
        rel_path: PathBuf::from("same.txt"),
        right_path: None,
        clash: None,
        left: Some(crate::LocalVfs.stat(&Location::local(&file)).unwrap()),
        right: Some(crate::LocalVfs.stat(&Location::local(&file)).unwrap()),
        status: DiffStatus::Different,
        action: SyncAction::CopyToRight,
        left_via_link: false,
        right_via_link: false,
    };
    assert!(matches!(
        plan_sync(
            &[item],
            &Location::local(root),
            &Location::local(root),
            &SyncOptions::default()
        ),
        Err(SyncPlanError::OverlappingLocalRoots(_, _))
    ));
}

proptest::proptest! {
    #![proptest_config(proptest::test_runner::Config::with_cases(24))]

    #[test]
    fn copying_one_sided_files_is_idempotent(
        left_mask in proptest::collection::vec(proptest::bool::ANY, 0..7),
        right_mask in proptest::collection::vec(proptest::bool::ANY, 0..7),
    ) {
        let temp = tempdir().unwrap();
        let left = temp.path().join("left");
        let right = temp.path().join("right");
        fs::create_dir_all(&left).unwrap();
        fs::create_dir_all(&right).unwrap();
        for (index, present) in left_mask.iter().enumerate() {
            if *present {
                create_file(
                    &left,
                    &format!("item-{index}.dat"),
                    &index.to_le_bytes(),
                );
            }
        }
        for (index, present) in right_mask.iter().enumerate() {
            if *present {
                create_file(
                    &right,
                    &format!("item-{index}.dat"),
                    &index.to_le_bytes(),
                );
            }
        }

        let registry = Arc::new(VfsRegistry::default());
        let options = SyncOptions {
            by: CompareBy::Content,
            ..SyncOptions::default()
        };
        let left_location = Location::local(&left);
        let right_location = Location::local(&right);
        let items = compare(&registry, &left_location, &right_location, &options, &CancelToken::default()).unwrap();
        let operations = plan_sync(&items, &left_location, &right_location, &options).unwrap();
        let manager = JobManager::with_services(2, registry.clone(), Arc::new(BasicPlatform));
        let events = manager.subscribe();
        let ids = operations.into_iter().map(|operation| manager.enqueue(Box::new(operation))).collect::<BTreeSet<_>>();
        let mut finished = BTreeSet::new();
        while finished.len() < ids.len() {
            let event = events.recv_timeout(EVENT_WAIT).unwrap();
            if let JobEvent::State { id, state: JobState::Finished(outcome) } = event
                && ids.contains(&id)
            {
                proptest::prop_assert!(matches!(outcome, Outcome::Ok), "job failed: {outcome:?}");
                finished.insert(id);
            }
        }
        let after = compare(&registry, &left_location, &right_location, &options, &CancelToken::default()).unwrap();
        proptest::prop_assert!(after.iter().all(|item| item.status == DiffStatus::Same));
    }
}

#[test]
fn date_helpers_handle_missing_and_pre_epoch_times() {
    let epoch = UNIX_EPOCH;
    assert!(!dates_match(None, None, 0));
    assert!(!dates_match(None, Some(epoch), 0));
    assert_eq!(
        date_order(Some(epoch + Duration::from_secs(10)), Some(epoch), 1),
        Some(DiffStatus::Newer)
    );
    assert_eq!(
        date_order(
            Some(UNIX_EPOCH - Duration::from_secs(10)),
            Some(UNIX_EPOCH),
            1
        ),
        Some(DiffStatus::Older)
    );
}

#[test]
fn unknown_metadata_does_not_compare_as_equal() {
    let temp = tempdir().unwrap();
    let file = create_file(temp.path(), "file", b"content");
    let mut left = crate::LocalVfs.stat(&Location::local(file)).unwrap();
    left.size = None;
    left.modified = None;
    let right = left.clone();
    for by in [CompareBy::Size, CompareBy::Date] {
        assert_eq!(
            compare_entries(
                &crate::LocalVfs,
                &left,
                &crate::LocalVfs,
                &right,
                &SyncOptions {
                    by,
                    ..SyncOptions::default()
                },
                [false; 2],
                &CancelToken::default(),
            )
            .unwrap(),
            DiffStatus::Different
        );
    }
}

/// The job kind that replaces a type mismatch: a permanent delete.
fn permanent_delete() -> crate::JobKind {
    crate::JobKind::Delete {
        mode: DeleteMode::Permanent,
    }
}

fn mismatch_fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let temp = tempdir().unwrap();
    let left = temp.path().join("left");
    let right = temp.path().join("right");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    (temp, left, right)
}

/// Runs the plan as one job, as the application does.
fn run_plan(operations: Vec<SyncStep>) {
    let manager =
        JobManager::with_services(2, Arc::new(VfsRegistry::default()), Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let roots = (Location::local("/left"), Location::local("/right"));
    let id = manager.submit(SyncRun::new(operations, roots, 0, 0));
    loop {
        let event = events.recv_timeout(Duration::from_secs(10)).unwrap();
        if let JobEvent::State {
            id: finished,
            state: JobState::Finished(outcome),
        } = event
            && finished == id
        {
            assert!(matches!(outcome, Outcome::Ok), "job failed: {outcome:?}");
            break;
        }
    }
}

fn row<'a>(items: &'a mut [DiffItem], path: &str) -> &'a mut DiffItem {
    items
        .iter_mut()
        .find(|item| item.rel_path == Path::new(path))
        .unwrap_or_else(|| panic!("no row {path}"))
}

fn plan_kinds(
    items: &[DiffItem],
    left: &Path,
    right: &Path,
    options: &SyncOptions,
) -> Result<Vec<crate::JobKind>, SyncPlanError> {
    plan_sync(
        items,
        &Location::local(left),
        &Location::local(right),
        options,
    )
    .map(|operations| operations.iter().map(Operation::kind).collect())
}

#[test]
fn replace_is_a_delete_then_a_copy_for_each_direction() {
    for (source_is_left, folder_source) in
        [(true, true), (true, false), (false, true), (false, false)]
    {
        let (_temp, left, right) = mismatch_fixture();
        let (source, target) = if source_is_left {
            (&left, &right)
        } else {
            (&right, &left)
        };
        if folder_source {
            create_file(source, "m/a.txt", b"a");
            create_file(source, "m/sub/b.txt", b"b");
            fs::write(target.join("m"), b"file").unwrap();
        } else {
            fs::write(source.join("m"), b"file").unwrap();
            create_file(target, "m/old.txt", b"old");
            create_file(target, "m/sub/old2.txt", b"old");
        }
        let options = SyncOptions::default();
        let mut items = compare_local(&left, &right, &options).unwrap();
        assert_eq!(items.len(), 1, "a mismatch is not descended into");
        assert_eq!(items[0].status, DiffStatus::TypeMismatch);
        assert_eq!(items[0].action, SyncAction::Skip);
        let copy = if source_is_left {
            SyncAction::CopyToRight
        } else {
            SyncAction::CopyToLeft
        };
        assert_eq!(apply_action(&mut items, &[0], Some(copy)).applied, 1);
        assert!(items[0].is_replace());
        let operations = plan_sync(
            &items,
            &Location::local(&left),
            &Location::local(&right),
            &options,
        )
        .unwrap();
        let kinds = operations.iter().map(Operation::kind).collect::<Vec<_>>();
        assert_eq!(kinds, [permanent_delete(), crate::JobKind::Copy]);
        assert_eq!(SyncStep::rows(&operations), 1);
        run_plan(operations);
        let after = compare_local(&left, &right, &options).unwrap();
        assert!(
            after.iter().all(|i| i.status == DiffStatus::Same),
            "{after:?}"
        );
        if folder_source {
            assert_eq!(fs::read(target.join("m/sub/b.txt")).unwrap(), b"b");
        } else {
            assert_eq!(fs::read(target.join("m")).unwrap(), b"file");
        }
    }
}

/// A mismatch row with rows below it, as a list that was compared another way
/// (or edited) can hold: `m` is `target_is_dir` on the target side.
fn mismatch_with_child(left: &Path, right: &Path, left_is_dir: bool) -> Vec<DiffItem> {
    let mut items = compare_local(left, right, &SyncOptions::default()).unwrap();
    assert_eq!(items.len(), 1);
    let mut child = items[0].clone();
    child.rel_path = PathBuf::from("m/child.txt");
    child.status = if left_is_dir {
        DiffStatus::OnlyLeft
    } else {
        DiffStatus::OnlyRight
    };
    // The entry as a comparison sees it: the run looks at it again.
    let seen = |root: &Path| {
        let at = Location::local(root.join("m/child.txt"));
        Some(crate::Vfs::stat(&crate::LocalVfs, &at).unwrap())
    };
    child.left = left_is_dir.then(|| seen(left)).flatten();
    child.right = (!left_is_dir).then(|| seen(right)).flatten();
    child.action = default_action(child.status);
    items.push(child);
    items
}

#[test]
fn replacing_a_folder_with_rows_below_it_skips_them_and_refuses_otherwise() {
    let (_temp, left, right) = mismatch_fixture();
    create_file(&left, "m/child.txt", b"old");
    fs::write(right.join("m"), b"file").unwrap();
    let options = SyncOptions::default();
    let mut items = mismatch_with_child(&left, &right, true);
    // The child would copy into the deleted folder's place: refused.
    items[0].action = SyncAction::CopyToLeft;
    assert_eq!(items[1].action, SyncAction::CopyToRight);
    assert_eq!(
        plan_kinds(&items, &left, &right, &options),
        Err(SyncPlanError::ReplaceConflict {
            path: PathBuf::from("m"),
            child: PathBuf::from("m/child.txt"),
        })
    );
    items[1].action = SyncAction::DeleteLeft;
    assert!(matches!(
        plan_kinds(&items, &left, &right, &options),
        Err(SyncPlanError::ReplaceConflict { .. })
    ));
    // Setting replace through apply_action skips the child automatically.
    items[0].action = SyncAction::Skip;
    items[1].action = SyncAction::CopyToRight;
    let outcome = apply_action(&mut items, &[0], Some(SyncAction::CopyToLeft));
    assert_eq!(outcome.skipped, [1]);
    assert_eq!(items[1].action, SyncAction::Skip);
    assert_eq!(
        plan_kinds(&items, &left, &right, &options).unwrap(),
        [permanent_delete(), crate::JobKind::Copy]
    );
}

#[test]
fn rows_below_a_replacing_folder_copy_after_the_replacement() {
    // The right side holds a file `m`; the left one the folder `m`.
    let (_temp, left, right) = mismatch_fixture();
    create_file(&left, "m/child.txt", b"child");
    create_file(&left, "m/other.txt", b"other");
    fs::write(right.join("m"), b"file").unwrap();
    let options = SyncOptions::default();
    let mut items = mismatch_with_child(&left, &right, true);
    let mut other = items[1].clone();
    other.rel_path = PathBuf::from("m/other.txt");
    other.left = Some(
        crate::Vfs::stat(&crate::LocalVfs, &Location::local(left.join("m/other.txt"))).unwrap(),
    );
    other.action = SyncAction::Skip;
    items.push(other);
    items[0].action = SyncAction::CopyToRight;
    let kinds = plan_kinds(&items, &left, &right, &options).unwrap();
    // Delete the file, create the folder, then copy the selected row.
    assert_eq!(
        kinds,
        [
            permanent_delete(),
            crate::JobKind::Mkdir,
            crate::JobKind::Copy
        ]
    );
    run_plan(
        plan_sync(
            &items,
            &Location::local(&left),
            &Location::local(&right),
            &options,
        )
        .unwrap(),
    );
    assert_eq!(fs::read(right.join("m/child.txt")).unwrap(), b"child");
    assert!(!right.join("m/other.txt").exists());
    // All rows copying: one copy of the whole folder after the delete.
    items[2].action = SyncAction::CopyToRight;
    assert_eq!(
        plan_kinds(&items, &left, &right, &options).unwrap(),
        [permanent_delete(), crate::JobKind::Copy]
    );
}

#[test]
fn replacing_with_a_folder_needs_filters_off_and_links_not_followed() {
    let (_temp, left, right) = mismatch_fixture();
    create_file(&left, "m/old.txt", b"old");
    fs::write(right.join("m"), b"file").unwrap();
    for options in [
        SyncOptions {
            ignore_hidden: true,
            ..SyncOptions::default()
        },
        SyncOptions {
            masks: Some(Mask::parse("*").unwrap()),
            ..SyncOptions::default()
        },
        SyncOptions {
            follow_links: true,
            ..SyncOptions::default()
        },
    ] {
        let mut items = compare_local(&left, &right, &options).unwrap();
        items[0].action = SyncAction::CopyToRight;
        assert_eq!(
            plan_kinds(&items, &left, &right, &options),
            Err(SyncPlanError::FilteredDirectoryReplace(PathBuf::from("m")))
        );
    }
    // Deleting a folder while filters hide part of it is refused as for deletes.
    let (_temp, left, right) = mismatch_fixture();
    fs::write(left.join("m"), b"file").unwrap();
    create_file(&right, "m/old.txt", b"old");
    let options = SyncOptions {
        ignore_hidden: true,
        ..SyncOptions::default()
    };
    let mut items = compare_local(&left, &right, &options).unwrap();
    items[0].action = SyncAction::CopyToRight;
    assert_eq!(
        plan_kinds(&items, &left, &right, &options),
        Err(SyncPlanError::FilteredDirectoryDelete(PathBuf::from("m")))
    );
}

#[test]
fn replace_never_runs_on_skipped_or_unselected_mismatches() {
    let (_temp, left, right) = mismatch_fixture();
    fs::write(left.join("m"), b"file").unwrap();
    fs::create_dir(right.join("m")).unwrap();
    let options = SyncOptions::default();
    let items = compare_local(&left, &right, &options).unwrap();
    assert_eq!(plan_kinds(&items, &left, &right, &options), Ok(Vec::new()));
}

#[test]
fn replace_refuses_same_location() {
    let (_temp, left, right) = mismatch_fixture();
    fs::write(left.join("m"), b"file").unwrap();
    fs::create_dir(right.join("m")).unwrap();
    let options = SyncOptions::default();
    let mut items = compare_local(&left, &right, &options).unwrap();
    row(&mut items, "m").action = SyncAction::CopyToRight;
    assert_eq!(
        plan_sync(
            &items,
            &Location::local(&left),
            &Location::local(&left),
            &options
        )
        .err(),
        Some(SyncPlanError::OverlappingLocalRoots(
            left.clone(),
            left.clone()
        ))
    );
    row(&mut items, "m").rel_path = PathBuf::from("../m");
    assert!(matches!(
        plan_kinds(&items, &left, &right, &options),
        Err(SyncPlanError::UnsafeRelativePath(_))
    ));
}

#[test]
fn replace_is_refused_where_deleting_is_refused() {
    let (_temp, left, right) = mismatch_fixture();
    fs::write(left.join("m"), b"file").unwrap();
    fs::create_dir(right.join("m")).unwrap();
    let options = SyncOptions::default();
    let mut items = compare_local(&left, &right, &options).unwrap();
    let registry = VfsRegistry::default();
    let (left_root, right_root) = (Location::local(&left), Location::local(&right));
    items[0].action = SyncAction::CopyToRight;
    assert!(check_actions(&registry, &items, &left_root, &right_root).is_ok());
    // An archive root is read-only: replacing in it (either side) is refused.
    let archive = Location::Archive {
        container: Box::new(Location::local(left.join("x.rar"))),
        inner: crate::location::ArchivePath(PathBuf::new()),
    };
    let denial = check_actions(&registry, &items, &left_root, &archive).unwrap_err();
    assert!(denial.reason.contains("read-only"), "{}", denial.reason);
    items[0].action = SyncAction::CopyToLeft;
    assert!(check_actions(&registry, &items, &archive, &right_root).is_err());
    // Remote roots follow the delete rule: a replace is refused exactly
    // where deleting the target is.
    let remote = Location::Remote {
        uri: "sftp://example.invalid/x".to_owned(),
    };
    let mut deleting = items.clone();
    deleting[0].action = SyncAction::DeleteLeft;
    items[0].action = SyncAction::CopyToLeft;
    assert_eq!(
        check_actions(&registry, &items, &remote, &right_root)
            .err()
            .map(|denial| denial.code),
        check_actions(&registry, &deleting, &remote, &right_root)
            .err()
            .map(|denial| denial.code),
    );
}

#[cfg(unix)]
#[test]
fn replacing_a_link_removes_the_link_not_its_target() {
    use std::os::unix::fs::symlink;
    let (temp, left, right) = mismatch_fixture();
    let outside = temp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("precious.txt"), b"keep").unwrap();
    // left: a link to a folder; right: a real folder (mismatch).
    symlink(&outside, left.join("m")).unwrap();
    fs::create_dir(right.join("m")).unwrap();
    fs::write(right.join("m/inner.txt"), b"x").unwrap();
    let options = SyncOptions::default();
    let mut items = compare_local(&left, &right, &options).unwrap();
    assert_eq!(row(&mut items, "m").status, DiffStatus::TypeMismatch);
    // Replace the right folder by the left link.
    let indices = (0..items.len()).collect::<Vec<_>>();
    apply_action(&mut items, &indices, Some(SyncAction::Skip));
    let mismatch = items
        .iter()
        .position(|i| i.rel_path == Path::new("m"))
        .unwrap();
    apply_action(&mut items, &[mismatch], Some(SyncAction::CopyToRight));
    run_plan(
        plan_sync(
            &items,
            &Location::local(&left),
            &Location::local(&right),
            &options,
        )
        .unwrap(),
    );
    assert!(
        fs::symlink_metadata(right.join("m"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(outside.join("precious.txt").exists());
    // Replace the link on the left by the (now identical) link: no mismatch.
    // And the other way: a link replaced by a folder removes only the link.
    fs::remove_file(right.join("m")).unwrap();
    fs::create_dir(right.join("m")).unwrap();
    fs::write(right.join("m/inner.txt"), b"x").unwrap();
    let mut items = compare_local(&left, &right, &options).unwrap();
    for item in &mut items {
        item.action = SyncAction::Skip;
    }
    row(&mut items, "m").action = SyncAction::CopyToLeft;
    run_plan(
        plan_sync(
            &items,
            &Location::local(&left),
            &Location::local(&right),
            &options,
        )
        .unwrap(),
    );
    assert!(fs::symlink_metadata(left.join("m")).unwrap().is_dir());
    assert_eq!(fs::read(left.join("m/inner.txt")).unwrap(), b"x");
    assert_eq!(fs::read(outside.join("precious.txt")).unwrap(), b"keep");
}

#[cfg(unix)]
#[test]
fn replacing_through_a_link_ancestor_is_refused_when_following_links() {
    use std::os::unix::fs::symlink;
    let (temp, left, right) = mismatch_fixture();
    let outside = temp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::create_dir(outside.join("m")).unwrap();
    fs::write(outside.join("m/precious.txt"), b"keep").unwrap();
    symlink(&outside, right.join("dirlink")).unwrap();
    create_file(&left, "dirlink/m", b"file");
    let options = SyncOptions {
        follow_links: true,
        ..SyncOptions::default()
    };
    let mut items = compare_local(&left, &right, &options).unwrap();
    for item in &mut items {
        item.action = SyncAction::Skip;
    }
    row(&mut items, "dirlink/m").action = SyncAction::CopyToRight;
    assert_eq!(
        plan_kinds(&items, &left, &right, &options),
        Err(SyncPlanError::DeleteThroughLink(PathBuf::from("dirlink/m")))
    );
    assert!(outside.join("m/precious.txt").exists());
}

#[cfg(unix)]
mod links {
    use super::*;
    use std::os::unix::fs::symlink;

    fn roots() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temp = tempdir().unwrap();
        let left = temp.path().join("left");
        let right = temp.path().join("right");
        fs::create_dir_all(&left).unwrap();
        fs::create_dir_all(&right).unwrap();
        (temp, left, right)
    }

    fn follow() -> SyncOptions {
        SyncOptions {
            follow_links: true,
            by: CompareBy::Content,
            ..SyncOptions::default()
        }
    }

    fn status(items: &[DiffItem], path: &str) -> DiffStatus {
        items
            .iter()
            .find(|item| item.rel_path == Path::new(path))
            .unwrap_or_else(|| panic!("no row for {path}: {items:?}"))
            .status
    }

    fn run(
        items: &[DiffItem],
        left: &Path,
        right: &Path,
        options: &SyncOptions,
    ) -> Result<(), String> {
        let registry = Arc::new(VfsRegistry::default());
        let operations = plan_sync(
            items,
            &Location::local(left),
            &Location::local(right),
            options,
        )
        .map_err(|error| error.to_string())?;
        let manager = JobManager::with_services(2, registry, Arc::new(BasicPlatform));
        let events = manager.subscribe();
        let ids = operations
            .into_iter()
            .map(|operation| manager.enqueue(Box::new(operation)))
            .collect::<BTreeSet<_>>();
        let mut finished = BTreeSet::new();
        while finished.len() < ids.len() {
            if let JobEvent::State {
                id,
                state: JobState::Finished(outcome),
            } = events.recv_timeout(EVENT_WAIT).unwrap()
                && ids.contains(&id)
            {
                if !matches!(outcome, Outcome::Ok) {
                    return Err(format!("{outcome:?}"));
                }
                finished.insert(id);
            }
        }
        Ok(())
    }

    #[test]
    fn links_with_same_target_are_same_and_different_targets_differ() {
        let (_temp, left, right) = roots();
        symlink("t", left.join("same")).unwrap();
        symlink("t", right.join("same")).unwrap();
        symlink("a", left.join("diff")).unwrap();
        symlink("b", right.join("diff")).unwrap();
        // The targets exist on one side only; content must not matter.
        fs::write(left.join("t"), b"x").unwrap();
        fs::write(right.join("t"), b"y").unwrap();
        let items = compare_local(&left, &right, &SyncOptions::default()).unwrap();
        assert_eq!(status(&items, "same"), DiffStatus::Same);
        assert_eq!(status(&items, "diff"), DiffStatus::Different);
        assert!(
            items
                .iter()
                .all(|item| !item.left_via_link && !item.right_via_link)
        );
    }

    #[test]
    fn link_against_file_or_directory_is_a_type_mismatch() {
        let (_temp, left, right) = roots();
        fs::write(left.join("target.txt"), b"data").unwrap();
        symlink("target.txt", left.join("file")).unwrap();
        fs::write(right.join("file"), b"data").unwrap();
        fs::create_dir(left.join("realdir")).unwrap();
        symlink("realdir", left.join("dir")).unwrap();
        fs::create_dir(right.join("dir")).unwrap();
        let items = compare_local(&left, &right, &SyncOptions::default()).unwrap();
        assert_eq!(status(&items, "file"), DiffStatus::TypeMismatch);
        assert_eq!(status(&items, "dir"), DiffStatus::TypeMismatch);
        // Not descended into through the link.
        assert!(
            !items
                .iter()
                .any(|item| item.rel_path.starts_with("dir") && item.rel_path != Path::new("dir"))
        );
    }

    #[test]
    fn dangling_links_compare_without_error_in_both_modes() {
        let (_temp, left, right) = roots();
        symlink("missing", left.join("gone")).unwrap();
        symlink("missing", right.join("gone")).unwrap();
        symlink("other-missing", left.join("gone2")).unwrap();
        symlink("missing", right.join("gone2")).unwrap();
        for options in [SyncOptions::default(), follow()] {
            let items = compare_local(&left, &right, &options).unwrap();
            assert_eq!(status(&items, "gone"), DiffStatus::Same);
            assert_eq!(status(&items, "gone2"), DiffStatus::Different);
            assert!(items.iter().all(|item| !item.left_via_link));
        }
    }

    #[test]
    fn not_following_never_descends_into_a_directory_link() {
        let (_temp, left, right) = roots();
        fs::create_dir(left.join("real")).unwrap();
        fs::write(left.join("real/inner.txt"), b"inner").unwrap();
        symlink("real", left.join("alias")).unwrap();
        let items = compare_local(&left, &right, &SyncOptions::default()).unwrap();
        assert_eq!(status(&items, "alias"), DiffStatus::OnlyLeft);
        assert!(
            !items
                .iter()
                .any(|item| item.rel_path.starts_with("alias")
                    && item.rel_path != Path::new("alias"))
        );
        assert!(
            items
                .iter()
                .any(|item| item.rel_path == Path::new("real/inner.txt"))
        );
    }

    #[test]
    fn following_compares_file_links_by_content_and_recurses_into_dir_links() {
        let (_temp, left, right) = roots();
        fs::write(left.join("a.txt"), b"same").unwrap();
        fs::write(right.join("b.txt"), b"same").unwrap();
        // Different link targets, equal content: same when following.
        symlink("a.txt", left.join("file")).unwrap();
        symlink("b.txt", right.join("file")).unwrap();
        fs::write(left.join("c.txt"), b"left").unwrap();
        fs::write(right.join("d.txt"), b"right").unwrap();
        symlink("c.txt", left.join("changed")).unwrap();
        symlink("d.txt", right.join("changed")).unwrap();
        // A link against a regular file compares by content.
        symlink("a.txt", left.join("plain")).unwrap();
        fs::write(right.join("plain"), b"same").unwrap();
        fs::create_dir(left.join("realdir")).unwrap();
        fs::write(left.join("realdir/inner.txt"), b"inner").unwrap();
        symlink("realdir", left.join("dir")).unwrap();

        let items = compare_local(&left, &right, &follow()).unwrap();
        assert_eq!(status(&items, "file"), DiffStatus::Same);
        assert_eq!(status(&items, "changed"), DiffStatus::Different);
        assert_eq!(status(&items, "plain"), DiffStatus::Same);
        assert_eq!(status(&items, "dir"), DiffStatus::OnlyLeft);
        assert_eq!(status(&items, "dir/inner.txt"), DiffStatus::OnlyLeft);
        let file = items
            .iter()
            .find(|i| i.rel_path == Path::new("file"))
            .unwrap();
        assert!(file.left_via_link && file.right_via_link);
        assert_eq!(file.left.as_ref().unwrap().kind, EntryKind::File);
        let plain = items
            .iter()
            .find(|i| i.rel_path == Path::new("plain"))
            .unwrap();
        assert!(plain.left_via_link && !plain.right_via_link);
    }

    #[test]
    fn following_detects_a_cycle_back_to_an_ancestor() {
        let (_temp, left, right) = roots();
        fs::create_dir(left.join("sub")).unwrap();
        fs::write(left.join("sub/file.txt"), b"x").unwrap();
        symlink("..", left.join("sub/up")).unwrap();
        symlink(".", left.join("self")).unwrap();
        let items = compare_local(&left, &right, &follow()).unwrap();
        assert_eq!(items.len(), 4, "{items:?}");
        // Cyclic links stay links and are not descended into.
        let up = items
            .iter()
            .find(|i| i.rel_path == Path::new("sub/up"))
            .unwrap();
        assert!(up.left.as_ref().unwrap().is_link());
        assert!(!up.left_via_link);
        assert!(
            !items
                .iter()
                .any(|i| i.rel_path.starts_with("sub/up") && i.rel_path != Path::new("sub/up"))
        );
        assert!(
            !items
                .iter()
                .any(|i| i.rel_path.starts_with("self") && i.rel_path != Path::new("self"))
        );
    }

    #[test]
    fn following_a_link_shared_by_both_trees_does_not_loop() {
        let (_temp, left, right) = roots();
        // Each side links to a sibling that links back: a -> b -> a.
        fs::create_dir(left.join("a")).unwrap();
        fs::create_dir(left.join("b")).unwrap();
        symlink("../b", left.join("a/b")).unwrap();
        symlink("../a", left.join("b/a")).unwrap();
        let items = compare_local(&left, &right, &follow()).unwrap();
        assert!(items.len() < 20, "{} rows", items.len());
    }

    #[test]
    fn sync_recreates_links_as_links_when_not_following() {
        let (_temp, left, right) = roots();
        fs::create_dir(left.join("realdir")).unwrap();
        fs::write(left.join("realdir/inner.txt"), b"inner").unwrap();
        fs::write(left.join("file.txt"), b"data").unwrap();
        symlink("file.txt", left.join("filelink")).unwrap();
        symlink("realdir", left.join("dirlink")).unwrap();
        symlink("nowhere", left.join("dangling")).unwrap();
        let options = SyncOptions::default();
        let items = compare_local(&left, &right, &options).unwrap();
        run(&items, &left, &right, &options).unwrap();
        for (name, target) in [
            ("filelink", "file.txt"),
            ("dirlink", "realdir"),
            ("dangling", "nowhere"),
        ] {
            let path = right.join(name);
            assert!(
                fs::symlink_metadata(&path)
                    .unwrap()
                    .file_type()
                    .is_symlink(),
                "{name} is not a link"
            );
            assert_eq!(fs::read_link(&path).unwrap(), Path::new(target));
        }
        assert_eq!(fs::read(right.join("realdir/inner.txt")).unwrap(), b"inner");
        let again = compare_local(&left, &right, &options).unwrap();
        assert!(
            again.iter().all(|item| item.status == DiffStatus::Same),
            "{again:?}"
        );
    }

    #[test]
    fn sync_replaces_a_link_with_different_target_by_a_link() {
        let (_temp, left, right) = roots();
        symlink("new", left.join("l")).unwrap();
        symlink("old", right.join("l")).unwrap();
        let options = SyncOptions::default();
        let mut items = compare_local(&left, &right, &options).unwrap();
        items[0].action = SyncAction::CopyToRight;
        run(&items, &left, &right, &options).unwrap();
        assert_eq!(fs::read_link(right.join("l")).unwrap(), Path::new("new"));
    }

    #[test]
    fn sync_copies_resolved_content_when_following() {
        let (_temp, left, right) = roots();
        fs::create_dir(left.join("realdir")).unwrap();
        fs::write(left.join("realdir/inner.txt"), b"inner").unwrap();
        fs::write(left.join("file.txt"), b"data").unwrap();
        symlink("file.txt", left.join("filelink")).unwrap();
        symlink("realdir", left.join("dirlink")).unwrap();
        symlink("nowhere", left.join("dangling")).unwrap();
        let options = follow();
        let items = compare_local(&left, &right, &options).unwrap();
        run(&items, &left, &right, &options).unwrap();
        let meta = |name: &str| fs::symlink_metadata(right.join(name)).unwrap();
        assert!(meta("filelink").is_file());
        assert_eq!(fs::read(right.join("filelink")).unwrap(), b"data");
        assert!(meta("dirlink").is_dir());
        assert_eq!(fs::read(right.join("dirlink/inner.txt")).unwrap(), b"inner");
        // Dangling links cannot be followed and are recreated as links.
        assert!(meta("dangling").file_type().is_symlink());
    }

    #[test]
    fn following_refuses_to_delete_through_a_link() {
        let (_temp, left, right) = roots();
        let outside = left.parent().unwrap().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("precious.txt"), b"keep").unwrap();
        symlink(&outside, right.join("dirlink")).unwrap();
        let options = follow();
        let mut items = compare_local(&left, &right, &options).unwrap();
        assert!(
            items
                .iter()
                .any(|i| i.rel_path == Path::new("dirlink/precious.txt"))
        );
        for item in &mut items {
            item.action = SyncAction::DeleteRight;
        }
        let error = run(&items, &left, &right, &options).unwrap_err();
        assert!(error.contains("symbolic link"), "{error}");
        assert!(outside.join("precious.txt").exists());
    }
}

#[test]
fn next_action_cycles_without_deleting_or_replacing() {
    use SyncAction::{CopyToLeft, CopyToRight, DeleteLeft, Skip};
    let entry = |name: &str| {
        Some(Entry {
            name: name.into(),
            location: Location::local(name),
            kind: EntryKind::File,
            size: Some(1),
            modified: None,
            created: None,
            attrs: crate::Attrs::default(),
            content_type: None,
            extra: crate::Properties::default(),
        })
    };
    let item = |left: bool, right: bool, status, action| DiffItem {
        rel_path: "x".into(),
        right_path: None,
        clash: None,
        left: left.then(|| entry("l")).flatten(),
        right: right.then(|| entry("r")).flatten(),
        status,
        action,
        left_via_link: false,
        right_via_link: false,
    };
    let both = |action| item(true, true, DiffStatus::Newer, action).next_action();
    assert_eq!(both(CopyToRight), Some(CopyToLeft));
    assert_eq!(both(CopyToLeft), Some(Skip));
    assert_eq!(both(Skip), Some(CopyToRight));
    assert_eq!(both(DeleteLeft), Some(CopyToRight), "leaving a delete");
    let left_only = |action| item(true, false, DiffStatus::OnlyLeft, action).next_action();
    assert_eq!(left_only(CopyToRight), Some(Skip));
    assert_eq!(left_only(Skip), Some(CopyToRight));
    let mismatch = |action| item(true, true, DiffStatus::TypeMismatch, action).next_action();
    assert_eq!(mismatch(Skip), None, "copying would replace");
    assert_eq!(mismatch(CopyToRight), Some(Skip));
}

#[test]
fn sync_progress_counts_the_files_of_every_operation() {
    let temp = tempdir().unwrap();
    let left = temp.path().join("left");
    let right = temp.path().join("right");
    create_file(&left, "whole/a", b"a");
    create_file(&left, "whole/inner/b", b"b");
    create_file(&left, "whole/inner/c", b"c");
    create_file(&left, "single", b"s");
    create_file(&right, "gone/x", b"x");
    create_file(&right, "gone/y", b"y");
    let registry = Arc::new(VfsRegistry::default());
    let options = SyncOptions::default();
    let left_root = Location::local(&left);
    let right_root = Location::local(&right);
    let mut items = compare(
        &registry,
        &left_root,
        &right_root,
        &options,
        &CancelToken::default(),
    )
    .unwrap();
    for item in &mut items {
        if item.rel_path.starts_with("gone") {
            item.action = SyncAction::DeleteRight;
        }
    }
    let operations = plan_sync(&items, &left_root, &right_root, &options).unwrap();

    let manager = JobManager::with_services(1, registry, Arc::new(BasicPlatform));
    let events = manager.subscribe();
    // The total the sync window counts: the rows that are not folders.
    manager.submit(SyncRun::new(operations, (left_root, right_root), 6, 0));
    let mut counts = Vec::new();
    loop {
        match events.recv_timeout(EVENT_WAIT).unwrap() {
            JobEvent::Progress { progress, .. }
                if progress.phase != crate::jobs::JobPhase::Removing =>
            {
                counts.push((progress.files_done, progress.files_total));
            }
            JobEvent::State {
                state: JobState::Finished(outcome),
                ..
            } => {
                assert_eq!(outcome, Outcome::Ok);
                break;
            }
            _ => {}
        }
    }
    assert!(
        counts.iter().all(|(done, total)| done <= total),
        "{counts:?}"
    );
    assert!(counts.is_sorted(), "{counts:?}");
    assert_eq!(counts.last(), Some(&(6, 6)), "{counts:?}");
}

/// One item that cannot be copied or deleted does not stop the others, and
/// nothing that depends on it runs.
#[cfg(unix)]
mod run_past_failures {
    use super::*;
    use crate::jobs::{Answer, JobQuestion};
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    pub(super) fn mode(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    pub(super) struct Trees {
        dir: tempfile::TempDir,
    }

    impl Trees {
        pub(super) fn new(left: &[&str], right: &[&str]) -> Self {
            let trees = Self {
                dir: tempdir().unwrap(),
            };
            // Root would read them anyway and the tests would prove nothing.
            assert_ne!(fs::metadata(trees.dir.path()).unwrap().uid(), 0);
            fs::create_dir(trees.left()).unwrap();
            fs::create_dir(trees.right()).unwrap();
            for name in left {
                create_file(&trees.left(), name, b"left");
            }
            for name in right {
                create_file(&trees.right(), name, b"right");
            }
            trees
        }

        pub(super) fn left(&self) -> PathBuf {
            self.dir.path().join("left")
        }

        pub(super) fn right(&self) -> PathBuf {
            self.dir.path().join("right")
        }

        pub(super) fn items(&self) -> Vec<DiffItem> {
            compare(
                &VfsRegistry::default(),
                &Location::local(self.left()),
                &Location::local(self.right()),
                &SyncOptions::default(),
                &CancelToken::default(),
            )
            .unwrap()
        }

        /// Runs the plan of `items` as one job, as the app does: the outcome
        /// and what was asked about.
        pub(super) fn run(
            &self,
            items: &[DiffItem],
            mut answer: impl FnMut(&Location) -> Answer,
        ) -> (Outcome, Vec<Location>) {
            let roots = (Location::local(self.left()), Location::local(self.right()));
            let steps = plan_sync(items, &roots.0, &roots.1, &SyncOptions::default()).unwrap();
            let manager = JobManager::with_services(
                1,
                Arc::new(VfsRegistry::default()),
                Arc::new(BasicPlatform),
            );
            let events = manager.subscribe();
            manager.submit(SyncRun::new(steps, roots, items.len() as u64, 0));
            let mut asked = Vec::new();
            loop {
                match events.recv_timeout(Duration::from_secs(20)).unwrap() {
                    JobEvent::Question {
                        question: JobQuestion::Error { loc, .. },
                        reply,
                        ..
                    } => {
                        assert!(asked.len() < 30, "endless questions");
                        reply.send(answer(&loc)).unwrap();
                        asked.push(loc);
                    }
                    JobEvent::Question {
                        question: JobQuestion::ReadOnlyFolders { loc },
                        reply,
                        ..
                    } => {
                        reply.send(answer(&loc)).unwrap();
                        asked.push(loc);
                    }
                    JobEvent::State {
                        state: JobState::Finished(outcome),
                        ..
                    } => return (outcome, asked),
                    _ => {}
                }
            }
        }
    }

    /// The paths the outcome names, relative to the trees.
    fn named(trees: &Trees, outcome: &Outcome) -> Vec<String> {
        let Outcome::Partial {
            errors, skipped, ..
        } = outcome
        else {
            return Vec::new();
        };
        errors
            .iter()
            .map(|error| &error.location)
            .chain(skipped)
            .map(|location| {
                let Location::Local(path) = location else {
                    panic!("{location}");
                };
                path.strip_prefix(trees.dir.path())
                    .unwrap()
                    .display()
                    .to_string()
            })
            .collect()
    }

    fn twenty() -> Vec<String> {
        (0..20).map(|index| format!("f{index:02}")).collect()
    }

    #[test]
    fn skip_copies_the_rest_and_abort_ends() {
        let names = twenty();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        for (answer, arrived) in [(Answer::Skip, 19), (Answer::Abort, 3)] {
            let trees = Trees::new(&names, &[]);
            mode(&trees.left().join("f03"), 0);
            let (outcome, asked) = trees.run(&trees.items(), |_| answer.clone());
            assert_eq!(asked, [Location::local(trees.left().join("f03"))]);
            assert_eq!(named(&trees, &outcome), ["left/f03"], "{outcome:?}");
            assert_eq!(fs::read_dir(trees.right()).unwrap().count(), arrived);
        }
    }

    #[test]
    fn nothing_is_deleted_after_something_could_not_be_copied() {
        let trees = Trees::new(&["b", "c", "d"], &["a_old", "c_old", "z_old/x"]);
        mode(&trees.left().join("b"), 0);
        let mut items = trees.items();
        for item in &mut items {
            if item.status == DiffStatus::OnlyRight {
                item.action = SyncAction::DeleteRight;
            }
        }
        let (outcome, _) = trees.run(&items, |_| Answer::Skip);
        // `a_old` comes before the failure and is gone, as when a failure
        // ended the synchronization; what comes after it stays.
        assert!(!trees.right().join("a_old").exists());
        assert!(trees.right().join("c_old").exists());
        assert!(trees.right().join("z_old/x").exists());
        assert!(trees.right().join("c").exists());
        assert!(trees.right().join("d").exists());
        assert_eq!(
            named(&trees, &outcome),
            ["left/b", "right/c_old", "right/z_old"]
        );
    }

    #[test]
    fn a_retried_copy_leaves_the_deletions_in_place() {
        let trees = Trees::new(&["b"], &["c_old"]);
        mode(&trees.left().join("b"), 0);
        let mut items = trees.items();
        row(&mut items, "c_old").action = SyncAction::DeleteRight;
        let (outcome, _) = trees.run(&items, |location| {
            let Location::Local(path) = location else {
                panic!("{location}");
            };
            mode(path, 0o644);
            Answer::Retry
        });
        assert_eq!(outcome, Outcome::Ok);
        assert!(!trees.right().join("c_old").exists());
        assert!(trees.right().join("b").exists());
    }

    #[test]
    fn a_failed_deletion_stops_nothing_else() {
        let trees = Trees::new(&["z"], &["a/locked/x", "b"]);
        mode(&trees.right().join("a/locked"), 0o555);
        let mut items = trees.items();
        for item in &mut items {
            if item.status == DiffStatus::OnlyRight {
                item.action = SyncAction::DeleteRight;
            }
        }
        let (outcome, _) = trees.run(&items, |_| Answer::Skip);
        mode(&trees.right().join("a/locked"), 0o755);
        assert_eq!(named(&trees, &outcome).len(), 1, "{outcome:?}");
        assert!(!trees.right().join("b").exists());
        assert!(trees.right().join("z").exists());
    }

    /// `name` replaces what has another type on the right.
    fn replace(items: &mut [DiffItem], names: &[&str]) {
        for name in names {
            row(items, name).action = SyncAction::CopyToRight;
        }
    }

    #[test]
    fn what_cannot_be_read_replaces_nothing() {
        // A file over a folder, and a folder over a file.
        for name in ["file", "folder"] {
            let trees = Trees::new(&["file", "folder/x"], &["file/keep", "folder"]);
            mode(&trees.left().join(name), 0);
            let mut items = trees.items();
            replace(&mut items, &[name]);
            row(&mut items, "file").action = if name == "file" {
                SyncAction::CopyToRight
            } else {
                SyncAction::Skip
            };
            let (outcome, asked) = trees.run(&items, |_| Answer::Skip);
            mode(&trees.left().join(name), 0o755);
            assert_eq!(asked, [Location::local(trees.left().join(name))]);
            assert!(trees.right().join("file/keep").exists());
            assert_eq!(fs::read(trees.right().join("folder")).unwrap(), b"right");
            assert_eq!(named(&trees, &outcome), [format!("left/{name}")]);
        }
    }

    /// A link is copied as a link: that it leads nowhere keeps nothing from
    /// being replaced by it.
    #[test]
    fn a_dangling_link_still_replaces() {
        let trees = Trees::new(&[], &["name/old"]);
        std::os::unix::fs::symlink("nowhere", trees.left().join("name")).unwrap();
        let mut items = trees.items();
        replace(&mut items, &["name"]);
        let (outcome, asked) = trees.run(&items, |_| Answer::Skip);
        assert_eq!(outcome, Outcome::Ok);
        assert_eq!(asked, [] as [Location; 0]);
        assert!(trees.right().join("name").is_symlink());
    }

    #[test]
    fn nothing_is_replaced_after_something_could_not_be_copied() {
        let trees = Trees::new(&["a", "file", "folder/x"], &["file/keep", "folder"]);
        mode(&trees.left().join("a"), 0);
        let mut items = trees.items();
        replace(&mut items, &["file", "folder"]);
        let (outcome, asked) = trees.run(&items, |_| Answer::Skip);
        assert_eq!(asked.len(), 1);
        assert!(trees.right().join("file/keep").exists());
        assert_eq!(fs::read(trees.right().join("folder")).unwrap(), b"right");
        assert_eq!(
            named(&trees, &outcome),
            ["left/a", "right/file", "right/folder"]
        );
    }

    /// The new item is in place first; what of the old one cannot be deleted
    /// stays beside it, and the job says where.
    #[test]
    fn an_old_folder_that_cannot_be_deleted_is_kept_beside_the_new_item() {
        let trees = Trees::new(&["file", "z"], &["file/locked/keep", "old"]);
        mode(&trees.right().join("file/locked"), 0o555);
        let mut items = trees.items();
        replace(&mut items, &["file"]);
        row(&mut items, "old").action = SyncAction::DeleteRight;
        let (outcome, asked) = trees.run(&items, |_| Answer::Skip);
        let aside = trees.right().join("file.lcmd-old");
        mode(&aside.join("locked"), 0o755);
        assert_eq!(asked.len(), 1, "{outcome:?}");
        assert!(aside.join("locked/keep").exists());
        assert_eq!(fs::read(trees.right().join("file")).unwrap(), b"left");
        assert!(named(&trees, &outcome).contains(&"right/file.lcmd-old".to_owned()));
        // Not a failed copy: the other steps run, deletions too.
        assert!(trees.right().join("z").exists());
        assert!(!trees.right().join("old").exists());
    }
}

/// A folder that cannot be listed is shown as such and left out: never empty,
/// never missing.
#[cfg(unix)]
mod unreadable_folders {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    fn mode(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    /// `both` exists on both sides, `only` on the left; `locked` of each is
    /// unreadable. The right side has `both/locked` readable with a file.
    fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempdir().unwrap();
        // Root would list them anyway and the tests would prove nothing.
        assert_ne!(fs::metadata(dir.path()).unwrap().uid(), 0);
        let (left, right) = (dir.path().join("left"), dir.path().join("right"));
        for path in ["both/locked/x", "both/a", "only/locked/y", "only/b"] {
            create_file(&left, path, b"left");
        }
        create_file(&right, "both/locked/x", b"right");
        mode(&left.join("both/locked"), 0);
        mode(&left.join("only/locked"), 0);
        (dir, left, right)
    }

    fn unlock(left: &Path) {
        mode(&left.join("both/locked"), 0o755);
        mode(&left.join("only/locked"), 0o755);
    }

    fn statuses(items: &[DiffItem]) -> Vec<(String, DiffStatus)> {
        items
            .iter()
            .map(|item| (item.rel_path.display().to_string(), item.status))
            .collect()
    }

    #[test]
    fn are_rows_of_their_own_that_nothing_can_be_done_with() {
        for swapped in [false, true] {
            let (_dir, left, right) = fixture();
            let (first, second) = if swapped {
                (&right, &left)
            } else {
                (&left, &right)
            };
            let items = compare_local(first, second, &SyncOptions::default()).unwrap();
            unlock(&left);
            let found = statuses(&items);
            let lone = if swapped {
                DiffStatus::OnlyRight
            } else {
                DiffStatus::OnlyLeft
            };
            assert_eq!(
                found,
                [
                    ("both".into(), DiffStatus::Same),
                    ("both/a".into(), lone),
                    ("both/locked".into(), DiffStatus::Unreadable),
                    ("only".into(), lone),
                    ("only/b".into(), lone),
                    ("only/locked".into(), DiffStatus::Unreadable),
                ]
            );
            for item in items
                .iter()
                .filter(|item| item.status == DiffStatus::Unreadable)
            {
                assert_eq!(item.action, SyncAction::Skip);
                for action in [
                    SyncAction::CopyToLeft,
                    SyncAction::CopyToRight,
                    SyncAction::DeleteLeft,
                    SyncAction::DeleteRight,
                ] {
                    assert!(!item.allows(action), "{action:?}");
                }
                assert_eq!(item.next_action(), None);
            }
        }
    }

    #[test]
    fn a_mirror_leaves_the_other_side_of_them_alone() {
        // The unreadable side is the source: its counterpart is not "only
        // there" and no folder around it may be deleted with it.
        let (_dir, left, right) = fixture();
        let mut items = compare_local(&right, &left, &SyncOptions::default()).unwrap();
        unlock(&left);
        let all: Vec<usize> = (0..items.len()).collect();
        apply_action(&mut items, &all, Some(SyncAction::DeleteRight));
        assert_eq!(row(&mut items, "both/locked").action, SyncAction::Skip);
        assert_eq!(row(&mut items, "only/locked").action, SyncAction::Skip);
        let plan = plan_kinds(&items, &right, &left, &SyncOptions::default());
        assert_eq!(
            plan.unwrap_err(),
            SyncPlanError::UnreadableInside {
                path: PathBuf::from("both"),
                child: PathBuf::from("both/locked"),
            }
        );
    }

    #[test]
    fn what_is_beside_them_is_synchronized() {
        let (_dir, left, right) = fixture();
        let items = compare_local(&left, &right, &SyncOptions::default()).unwrap();
        run_plan(
            plan_sync(
                &items,
                &Location::local(&left),
                &Location::local(&right),
                &SyncOptions::default(),
            )
            .unwrap(),
        );
        unlock(&left);
        assert!(right.join("both/a").exists());
        assert!(right.join("only/b").exists());
        assert!(!right.join("only/locked").exists());
        assert_eq!(fs::read(right.join("both/locked/x")).unwrap(), b"right");
    }

    #[test]
    fn a_file_that_cannot_be_read_for_its_contents_is_one_too() {
        let dir = tempdir().unwrap();
        let (left, right) = (dir.path().join("left"), dir.path().join("right"));
        for root in [&left, &right] {
            create_file(root, "a", b"same");
            create_file(root, "b", b"same");
        }
        mode(&left.join("a"), 0);
        let options = SyncOptions {
            by: CompareBy::Content,
            ..SyncOptions::default()
        };
        assert_eq!(
            statuses(&compare_local(&left, &right, &options).unwrap()),
            [
                ("a".into(), DiffStatus::Unreadable),
                ("b".into(), DiffStatus::Same),
            ]
        );
    }
}

/// A server that copies into existing folders only must still get what is
/// beside an unreadable folder of a folder it does not have.
#[test]
fn the_parent_of_an_unreadable_folder_is_made_before_what_is_beside_it() {
    let entry = |path: &str, kind: EntryKind| {
        Some(Entry {
            name: path.rsplit('/').next().unwrap().into(),
            location: Location::local(format!("/left/{path}")),
            kind,
            size: None,
            modified: None,
            created: None,
            attrs: crate::Attrs::default(),
            content_type: None,
            extra: crate::Properties::default(),
        })
    };
    let item = |path: &str, kind: EntryKind, status: DiffStatus| DiffItem {
        rel_path: PathBuf::from(path),
        right_path: None,
        clash: None,
        left: entry(path, kind),
        right: None,
        status,
        action: default_action(status),
        left_via_link: false,
        right_via_link: false,
    };
    let items = [
        item("dir", EntryKind::Dir, DiffStatus::OnlyLeft),
        item("dir/file", EntryKind::File, DiffStatus::OnlyLeft),
        item("dir/locked", EntryKind::Dir, DiffStatus::Unreadable),
    ];
    let steps = plan_sync(
        &items,
        &Location::local("/left"),
        &Location::Remote {
            uri: "sftp://host/right".into(),
        },
        &SyncOptions::default(),
    )
    .unwrap();
    assert_eq!(
        steps.iter().map(Operation::kind).collect::<Vec<_>>(),
        [crate::JobKind::Mkdir, crate::JobKind::Copy]
    );
}

/// On Windows a file can be hidden by its attribute on one side only: "Ignore
/// hidden" must not leave the other to be copied over it unasked.
#[test]
fn a_hidden_target_of_a_compared_name_is_listed_again() {
    let file = |name: &str| {
        selection_item(true, false, DiffStatus::OnlyLeft)
            .left
            .map(|mut entry| {
                entry.name = name.into();
                entry
            })
    };
    let listing = |kept: &[&str], out: &[&str]| {
        let by_name = |names: &[&str]| {
            names
                .iter()
                .map(|name| (name.into(), file(name).unwrap()))
                .collect()
        };
        super::Listing {
            entries: by_name(kept),
            left_out: by_name(out),
            ..super::Listing::default()
        }
    };
    let mut left = listing(&["a", "b"], &["c"]);
    let mut right = listing(&["d"], &["a", "c"]);
    let restored = super::restore_targets(&mut left, &mut right, [false, false]);
    assert_eq!(restored, BTreeSet::from(["a".into()]));
    assert!(right.entries.contains_key(std::ffi::OsStr::new("a")));
    assert!(!right.entries.contains_key(std::ffi::OsStr::new("c")));
}

/// New folders get the times of their sources, whichever step makes them: a
/// copy of the whole folder, a step of its own, or a copy on the way.
#[test]
fn new_folders_keep_the_times_of_their_sources() {
    let time = |seconds| UNIX_EPOCH + Duration::from_secs(1_500_000_000 + seconds);
    let set = |path: &Path, seconds| {
        let mut options = fs::File::options();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.write(true).custom_flags(0x0200_0000);
        }
        let folder = options.open(path).unwrap();
        folder.set_modified(time(seconds)).unwrap();
    };
    let folders = ["full", "full/sub", "full/sub/deep", "empty", "there/new"];
    for (mask, skip_rows) in [(None, false), (Some("*.txt"), false), (None, true)] {
        let (_temp, left, right) = mismatch_fixture();
        for folder in folders {
            fs::create_dir_all(left.join(folder)).unwrap();
        }
        fs::create_dir(right.join("there")).unwrap();
        for file in ["full/a.txt", "full/sub/deep/b.txt", "there/new/c.txt"] {
            fs::write(left.join(file), "text").unwrap();
        }
        for (index, folder) in folders.iter().enumerate() {
            set(&left.join(folder), index as u64);
        }
        set(&left.join("there"), 20);
        let options = SyncOptions {
            masks: mask.map(|mask| Mask::parse(mask).unwrap()),
            ..SyncOptions::default()
        };
        let (from, to) = (Location::local(&left), Location::local(&right));
        let mut items = compare(
            &VfsRegistry::default(),
            &from,
            &to,
            &options,
            &CancelToken::default(),
        )
        .unwrap();
        if skip_rows {
            // Only the files: their copies make the folders.
            for item in &mut items {
                if item.left.as_ref().is_some_and(Entry::is_dir) {
                    item.action = SyncAction::Skip;
                }
            }
        }
        run_plan(plan_sync(&items, &from, &to, &options).unwrap());
        for (index, folder) in folders.iter().enumerate() {
            let made = right.join(folder);
            if *folder == "empty" && (skip_rows || !made.exists()) {
                continue;
            }
            assert_eq!(
                fs::metadata(&made).unwrap().modified().unwrap(),
                time(index as u64),
                "{folder} with {mask:?}, {skip_rows}"
            );
        }
        // It was there.
        let there = fs::metadata(right.join("there")).unwrap();
        assert_ne!(there.modified().unwrap(), time(20));
    }
}

/// Copies are as private as their sources, whichever step makes them.
#[cfg(unix)]
mod permissions {
    use super::run_past_failures::{Trees, mode};
    use super::*;
    use crate::jobs::Answer;
    use std::os::unix::fs::PermissionsExt;

    fn mode_of(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o7777
    }

    fn no_question(location: &Location) -> Answer {
        panic!("asked about {location}")
    }

    /// Every action the comparison suggests, without questions or errors.
    fn synchronize(trees: &Trees) {
        assert_eq!(trees.run(&trees.items(), no_question).0, Outcome::Ok);
        for item in trees.items() {
            assert_eq!(item.status, DiffStatus::Same, "{:?}", item.rel_path);
        }
    }

    /// Without the rows of the folders: the copies of the files, or of the empty
    /// folder, make those on the way.
    fn leave_out_folders(items: &mut [DiffItem]) {
        for item in items {
            if item.rel_path != Path::new("safe/sub/empty")
                && item.left.as_ref().is_some_and(Entry::is_dir)
            {
                item.action = SyncAction::Skip;
            }
        }
    }

    #[test]
    fn private_files_and_folders_stay_private() {
        for only_files in [false, true] {
            let trees = Trees::new(&["key", "safe/sub/note", "old", "run"], &["old"]);
            fs::create_dir(trees.left().join("safe/sub/empty")).unwrap();
            // The one on the right is open to others and older.
            let past = std::time::UNIX_EPOCH + Duration::from_secs(1_500_000_001);
            let old = fs::File::open(trees.right().join("old")).unwrap();
            old.set_modified(past).unwrap();
            let modes = [
                ("key", 0o600),
                ("old", 0o600),
                ("run", 0o750),
                ("safe/sub/note", 0o644),
                ("safe/sub/empty", 0o710),
                ("safe/sub", 0o750),
                ("safe", 0o700),
            ];
            for (path, bits) in modes {
                mode(&trees.left().join(path), bits);
            }
            let mut items = trees.items();
            if only_files {
                leave_out_folders(&mut items);
            }
            assert_eq!(trees.run(&items, no_question).0, Outcome::Ok);
            for (path, bits) in modes {
                let made = trees.right().join(path);
                assert_eq!(mode_of(&made), bits, "{path}, {only_files}");
            }
            assert_eq!(fs::read(trees.right().join("old")).unwrap(), b"left");
        }
    }

    /// What is copied into a private folder is not open to others meanwhile
    /// (looked at while the job asks), nor after it was given up.
    #[test]
    fn a_private_folder_is_never_open_while_it_is_filled() {
        for only_files in [false, true] {
            for answer in [Answer::Skip, Answer::Abort] {
                let trees = Trees::new(&["safe/sub/a", "safe/sub/b"], &[]);
                fs::create_dir(trees.left().join("safe/sub/empty")).unwrap();
                mode(&trees.left().join("safe/sub/b"), 0);
                mode(&trees.left().join("safe/sub"), 0o700);
                mode(&trees.left().join("safe"), 0o700);
                let mut items = trees.items();
                if only_files {
                    leave_out_folders(&mut items);
                }
                let closed = || {
                    for folder in ["safe", "safe/sub"] {
                        let bits = mode_of(&trees.right().join(folder));
                        assert_eq!(bits & 0o077, 0, "{folder}: {bits:o}, {only_files}");
                    }
                };
                let (_, asked) = trees.run(&items, |_| {
                    closed();
                    answer.clone()
                });
                assert_eq!(asked.len(), 1);
                closed();
            }
        }
    }

    /// A folder that others may not enter hides an open file in it from the start.
    #[test]
    fn an_empty_folder_on_the_way_is_made_private() {
        let trees = Trees::new(&[], &[]);
        fs::create_dir_all(trees.left().join("safe/sub/empty")).unwrap();
        mode(&trees.left().join("safe"), 0o700);
        let mut items = trees.items();
        leave_out_folders(&mut items);
        assert_eq!(trees.run(&items, no_question).0, Outcome::Ok);
        assert!(trees.right().join("safe/sub/empty").is_dir());
        assert_eq!(mode_of(&trees.right().join("safe")), 0o700);
    }

    /// The copy of a read-only file is replaced, and one of a read-only folder
    /// written into, the next time.
    #[test]
    fn read_only_items_synchronize_again() {
        let trees = Trees::new(&["file", "folder/in"], &[]);
        mode(&trees.left().join("file"), 0o444);
        mode(&trees.left().join("folder/in"), 0o444);
        mode(&trees.left().join("folder"), 0o555);
        synchronize(&trees);
        assert_eq!(mode_of(&trees.right().join("file")), 0o444);
        assert_eq!(mode_of(&trees.right().join("folder/in")), 0o444);
        // Only its owner may write into it.
        assert_eq!(mode_of(&trees.right().join("folder")), 0o755);

        mode(&trees.left().join("folder"), 0o755);
        let later = std::time::SystemTime::now() + Duration::from_secs(100);
        for path in ["file", "folder/in"] {
            let path = trees.left().join(path);
            fs::remove_file(&path).unwrap();
            fs::write(&path, "changed").unwrap();
            fs::File::open(&path).unwrap().set_modified(later).unwrap();
            mode(&path, 0o444);
        }
        fs::write(trees.left().join("folder/new"), "new").unwrap();
        mode(&trees.left().join("folder"), 0o555);
        synchronize(&trees);
        assert_eq!(
            fs::read_to_string(trees.right().join("folder/in")).unwrap(),
            "changed"
        );
        assert!(trees.right().join("folder/new").exists());
        mode(&trees.left().join("folder"), 0o755);
    }

    #[test]
    fn other_permissions_alone_are_no_difference() {
        let trees = Trees::new(&["file"], &[]);
        synchronize(&trees);
        mode(&trees.left().join("file"), 0o600);
        mode(&trees.right().join("file"), 0o644);
        let items = trees.items();
        assert_eq!(items[0].status, DiffStatus::Same);
        assert_eq!(items[0].action, SyncAction::Skip);
    }
}

/// What comparing by date and size says of two files of these sizes and times.
fn by_date_and_size(left: (Option<u64>, i64), right: (Option<u64>, i64)) -> DiffStatus {
    let temp = tempdir().unwrap();
    let path = create_file(temp.path(), "file", b"content");
    let entry = |(size, seconds): (Option<u64>, i64)| {
        set_mtime(&path, 1_700_000_000 + seconds);
        let mut entry = crate::LocalVfs.stat(&Location::local(&path)).unwrap();
        entry.size = size;
        entry
    };
    compare_entries(
        &crate::LocalVfs,
        &entry(left),
        &crate::LocalVfs,
        &entry(right),
        &SyncOptions {
            ignore_dst_diff_seconds: 2,
            ..SyncOptions::default()
        },
        [false; 2],
        &CancelToken::default(),
    )
    .unwrap()
}

#[test]
fn the_default_comparison_looks_at_date_and_size() {
    for (left, right, expected) in [
        ((Some(5), 0), (Some(5), 0), DiffStatus::Same),
        ((Some(5), 0), (Some(6), 0), DiffStatus::Different),
        // Within the tolerance neither side is newer.
        ((Some(5), 2), (Some(6), 0), DiffStatus::Different),
        ((Some(5), 0), (Some(6), 2), DiffStatus::Different),
        // The newer one wins, whatever the sizes.
        ((Some(5), 9), (Some(6), 0), DiffStatus::Newer),
        ((Some(6), 0), (Some(5), 9), DiffStatus::Older),
        ((Some(5), 9), (Some(5), 0), DiffStatus::Newer),
        // A size that is not known says nothing.
        ((None, 0), (Some(6), 0), DiffStatus::Same),
        ((Some(5), 0), (None, 0), DiffStatus::Same),
        ((None, 0), (None, 0), DiffStatus::Same),
    ] {
        assert_eq!(
            by_date_and_size(left, right),
            expected,
            "{left:?} {right:?}"
        );
    }
}

#[test]
fn files_of_one_date_and_other_sizes_wait_for_a_choice() {
    let temp = tempdir().unwrap();
    let (left, right) = (temp.path().join("left"), temp.path().join("right"));
    let short = create_file(&left, "folder/file", b"short");
    let long = create_file(&right, "folder/file", b"much longer");
    set_mtime(&short, 1_700_000_000);
    set_mtime(&long, 1_700_000_000);
    let items = compare_local(&left, &right, &SyncOptions::default()).unwrap();
    let status = |path: &str| {
        let item = items
            .iter()
            .find(|item| item.rel_path == Path::new(path))
            .unwrap();
        (item.status, item.action)
    };
    assert_eq!(
        status("folder/file"),
        (DiffStatus::Different, SyncAction::Skip)
    );
    assert_eq!(status("folder"), (DiffStatus::Same, SyncAction::Skip));
}

/// The local file system, described as a mounted vfat volume.
struct Vfat(crate::LocalVfs);

impl Vfs for Vfat {
    fn capabilities(&self) -> crate::VfsCaps {
        self.0.capabilities()
    }
    fn info(&self, location: &Location) -> crate::FsInfo {
        let mut info = self.0.info(location);
        info.label = "Local file system (vfat)".into();
        info
    }
    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        self.0.read_dir(location, cancel, sink)
    }
    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        self.0.stat(location)
    }
    fn open_read(&self, location: &Location) -> Result<Box<dyn crate::ReadSeek + Send>, VfsError> {
        self.0.open_read(location)
    }
    fn open_write(
        &self,
        location: &Location,
        opts: crate::WriteOpts,
    ) -> Result<Box<dyn std::io::Write + Send>, VfsError> {
        self.0.open_write(location, opts)
    }
    fn create_dir(&self, location: &Location) -> Result<(), VfsError> {
        self.0.create_dir(location)
    }
    fn remove(&self, location: &Location, recursive: bool) -> Result<(), VfsError> {
        self.0.remove(location, recursive)
    }
    fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        self.0.rename(from, to)
    }
}

/// What FAT could not write down (a date before 1980) is not offered for
/// copying back, and only where a side is FAT.
#[test]
fn the_lowest_fat_date_is_the_same_as_an_earlier_one() {
    const FAT_EPOCH: i64 = 315_532_800;
    let temp = tempdir().unwrap();
    let source = temp.path().join("source");
    let stick = temp.path().join("stick");
    fs::create_dir_all(&source).unwrap();
    fs::create_dir_all(&stick).unwrap();
    // (name, time on the source, time on the stick, contents differ in size)
    let files = [
        // 1980-01-01 local time, one hour east of Greenwich.
        ("old", 100, FAT_EPOCH - 3600),
        ("utc", 100, FAT_EPOCH),
        // Stored with another size: something else is there.
        ("size", 100, FAT_EPOCH),
        // Not the lowest time: the stick's file is the newer one.
        ("later", 100, FAT_EPOCH + 3 * 24 * 3600),
        // Changed since it was copied: the source is newer.
        ("changed", 1_700_000_000, FAT_EPOCH),
    ];
    for (name, there, here) in files {
        let original = create_file(&source, name, b"data");
        let copy: &[u8] = if name == "size" { b"longer" } else { b"data" };
        let copy = create_file(&stick, name, copy);
        set_mtime(&original, there);
        set_mtime(&copy, here);
    }
    let registry = VfsRegistry::default();
    registry.register(Location::local(&stick), Arc::new(Vfat(crate::LocalVfs)));
    let statuses = |registry: &VfsRegistry, left: &Path, right: &Path| {
        compare(
            registry,
            &Location::local(left),
            &Location::local(right),
            &SyncOptions::default(),
            &CancelToken::default(),
        )
        .unwrap()
        .into_iter()
        .map(|item| (item.rel_path.to_string_lossy().into_owned(), item.status))
        .collect::<BTreeMap<_, _>>()
    };
    let found = statuses(&registry, &source, &stick);
    assert_eq!(found["old"], DiffStatus::Same);
    assert_eq!(found["utc"], DiffStatus::Same);
    assert_eq!(found["size"], DiffStatus::Different);
    assert_eq!(found["later"], DiffStatus::Older);
    assert_eq!(found["changed"], DiffStatus::Newer);
    let swapped = statuses(&registry, &stick, &source);
    assert_eq!(swapped["old"], DiffStatus::Same);
    assert_eq!(swapped["later"], DiffStatus::Newer);
    // Without a FAT side the date counts.
    let plain = statuses(&VfsRegistry::default(), &source, &stick);
    assert_eq!(plain["old"], DiffStatus::Older);
}

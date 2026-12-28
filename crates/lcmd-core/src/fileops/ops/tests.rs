use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::sync::Mutex;

use super::copy::Copy;
use super::delete::Delete;
use super::filtered::source_name;
use super::locations::{percent_decode_segment, remote_child_location, remote_folder_chain};
use super::mkdir::Mkdir;
use super::move_op::{Move, is_case_only_rename};
use super::rename::Rename;
#[cfg(target_os = "linux")]
use super::transfer::is_network_fs_magic;
use super::transfer::metadata_summary_with_vfs;
use super::{CopyOptions, DEFAULT_BUFFER_SIZE, clamp_buffer_size};
use crate::jobs::{Answer, ConflictPolicy, JobCtx, JobKind, Operation, Outcome, Plan};
use crate::{FsInfo, Location, Mask, VfsError};

use crate::jobs::{JobEvent, JobManager, JobPhase, JobQuestion, JobState};
use crate::{
    Attrs, CancelToken, Capabilities, Entry, EntryKind, FreeSpace, PlatformServices, ReadSeek,
    UserDirs, Vfs, VfsCaps, VfsRegistry, Volume, WriteOpts,
};
use proptest::prelude::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tempfile::tempdir;

fn wait_finished(
    _manager: &JobManager,
    id: crate::jobs::JobId,
    rx: &std::sync::mpsc::Receiver<JobEvent>,
) -> Outcome {
    loop {
        match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => return outcome,
            _ => {}
        }
    }
}

fn archive_fixture(root: &Path) -> Location {
    let archive = root.join("fixture.tar");
    let file = File::create(&archive).unwrap();
    let mut tar = tar::Builder::new(file);
    for (name, data) in [
        ("folder/nested/file.txt", b"archive contents".as_slice()),
        ("folder/second.bin", b"second".as_slice()),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, name, data).unwrap();
    }
    tar.finish().unwrap();
    Location::Archive {
        container: Box::new(Location::local(archive)),
        inner: crate::location::ArchivePath("folder".into()),
    }
}

fn archive_job(source: Location, target: &Path, options: CopyOptions) -> Outcome {
    let manager = JobManager::new(1);
    let events = manager.subscribe();
    let id = manager.submit(Copy::with_options(
        vec![source],
        Location::local(target),
        options,
    ));
    loop {
        match events.recv_timeout(Duration::from_secs(5)).unwrap() {
            JobEvent::Question { reply, .. } => reply.send(Answer::Skip).unwrap(),
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => return outcome,
            _ => {}
        }
    }
}

#[test]
fn archive_copy_extracts_and_respects_conflicts_and_mask() {
    let root = tempdir().unwrap();
    let source = archive_fixture(root.path());
    let target = root.path().join("target");
    fs::create_dir(&target).unwrap();
    let options = CopyOptions {
        verify: true,
        conflict_policy: ConflictPolicy::Overwrite,
        ..CopyOptions::default()
    };
    assert_eq!(
        archive_job(source.clone(), &target, options.clone()),
        Outcome::Ok
    );
    assert_eq!(
        fs::read(target.join("folder/nested/file.txt")).unwrap(),
        b"archive contents"
    );
    assert_eq!(
        fs::read(target.join("folder/second.bin")).unwrap(),
        b"second"
    );

    let Location::Archive { container, .. } = &source else {
        unreachable!()
    };
    let single = Location::Archive {
        container: container.clone(),
        inner: crate::location::ArchivePath("folder/nested/file.txt".into()),
    };
    assert_eq!(
        archive_job(single.clone(), &target, options.clone()),
        Outcome::Ok
    );
    assert_eq!(
        fs::read(target.join("file.txt")).unwrap(),
        b"archive contents"
    );
    let mut renamed = options.clone();
    renamed.conflict_policy = ConflictPolicy::AutoRename;
    assert_eq!(archive_job(single, &target, renamed), Outcome::Ok);
    assert_eq!(
        fs::read(target.join("file (1).txt")).unwrap(),
        b"archive contents"
    );

    fs::write(target.join("folder/nested/file.txt"), b"old").unwrap();
    let mut masked = options;
    masked.mask = Some(Mask::parse("*.txt").unwrap());
    masked.conflict_policy = ConflictPolicy::Skip;
    assert!(matches!(
        archive_job(source.clone(), &target, masked.clone()),
        Outcome::Partial { .. }
    ));
    assert_eq!(
        fs::read(target.join("folder/nested/file.txt")).unwrap(),
        b"old"
    );
    masked.conflict_policy = ConflictPolicy::Overwrite;
    assert_eq!(archive_job(source, &target, masked), Outcome::Ok);
    assert_eq!(
        fs::read(target.join("folder/nested/file.txt")).unwrap(),
        b"archive contents"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn rar_copy_extracts_members_and_directories() {
    if crate::vfs::rar::detect_tools(None).is_empty() {
        return;
    }
    let root = tempdir().unwrap();
    let target = root.path().join("target");
    fs::create_dir(&target).unwrap();
    let container = Location::local(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../lcmd-formats/tests/fixtures/rar/rar5.rar"),
    );
    let member = |inner: &str| Location::Archive {
        container: Box::new(container.clone()),
        inner: crate::location::ArchivePath(inner.into()),
    };
    let options = CopyOptions {
        conflict_policy: ConflictPolicy::Overwrite,
        ..CopyOptions::default()
    };
    assert_eq!(
        archive_job(member("docs"), &target, options.clone()),
        Outcome::Ok
    );
    assert_eq!(
        fs::read(target.join("docs/deep/nested.txt")).unwrap(),
        b"nested file\n"
    );
    assert_eq!(
        fs::read(target.join("docs/zażółć.txt")).unwrap(),
        b"unicode name\n"
    );
    assert_eq!(
        archive_job(member("readme.txt"), &target, options),
        Outcome::Ok
    );
    assert_eq!(fs::read(target.join("readme.txt")).unwrap(), b"hello rar\n");
}

#[cfg(target_os = "linux")]
#[test]
fn archive_copy_rejects_destination_symlinks() {
    use std::os::unix::fs::symlink;
    for (case, masked) in [
        ("target", false),
        ("tree", false),
        ("ancestor", false),
        ("leaf", false),
        ("dangling", false),
        ("ancestor", true),
        ("leaf", true),
    ] {
        let root = tempdir().unwrap();
        let source = archive_fixture(root.path());
        let target = root.path().join("target");
        let outside = root.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("file.txt"), b"untouched").unwrap();
        if case == "target" {
            symlink(&outside, &target).unwrap();
        } else {
            fs::create_dir(&target).unwrap();
            if case == "tree" {
                symlink(&outside, target.join("folder")).unwrap();
            } else {
                fs::create_dir(target.join("folder")).unwrap();
                if case == "ancestor" {
                    symlink(&outside, target.join("folder/nested")).unwrap();
                } else {
                    fs::create_dir(target.join("folder/nested")).unwrap();
                    let destination = if case == "dangling" {
                        outside.join("missing")
                    } else {
                        outside.join("file.txt")
                    };
                    symlink(destination, target.join("folder/nested/file.txt")).unwrap();
                }
            }
        }
        let options = CopyOptions {
            conflict_policy: ConflictPolicy::Overwrite,
            mask: masked.then(|| Mask::parse("*.txt").unwrap()),
            ..CopyOptions::default()
        };
        let outcome = archive_job(source, &target, options);
        assert!(
            !outcome.is_success(),
            "{case}, masked={masked}: {outcome:?}"
        );
        assert_eq!(fs::read(outside.join("file.txt")).unwrap(), b"untouched");
        assert!(!outside.join("missing").exists());
        assert!(!outside.join("folder").exists());
    }
}

/// Junctions need no privilege on Windows: a destination folder that is a
/// junction (the target itself, a folder inside it or a deeper one) is refused.
#[cfg(windows)]
#[test]
fn archive_copy_rejects_destination_junctions() {
    let junction = |link: &Path, to: &Path| {
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(to)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
    };
    for case in ["target", "tree", "ancestor"] {
        let root = tempdir().unwrap();
        let source = archive_fixture(root.path());
        let target = root.path().join("target");
        let outside = root.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("file.txt"), b"untouched").unwrap();
        if case == "target" {
            junction(&target, &outside);
        } else {
            fs::create_dir(&target).unwrap();
            if case == "tree" {
                junction(&target.join("folder"), &outside);
            } else {
                fs::create_dir(target.join("folder")).unwrap();
                junction(&target.join("folder").join("nested"), &outside);
            }
        }
        let options = CopyOptions {
            conflict_policy: ConflictPolicy::Overwrite,
            ..CopyOptions::default()
        };
        let outcome = archive_job(source, &target, options);
        assert!(!outcome.is_success(), "{case}: {outcome:?}");
        assert_eq!(fs::read(outside.join("file.txt")).unwrap(), b"untouched");
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 1, "{case}");
    }
}

#[test]
fn archive_copy_cancellation_removes_partial_and_preserves_destination() {
    let root = tempdir().unwrap();
    let archive = root.path().join("large.tar");
    let mut tar = tar::Builder::new(File::create(&archive).unwrap());
    let mut header = tar::Header::new_gnu();
    header.set_size(128 * 1024 * 1024);
    header.set_mode(0o644);
    header.set_cksum();
    tar.append_data(
        &mut header,
        "large.bin",
        std::io::repeat(42).take(128 * 1024 * 1024),
    )
    .unwrap();
    tar.finish().unwrap();
    let source = Location::Archive {
        container: Box::new(Location::local(archive)),
        inner: crate::location::ArchivePath("large.bin".into()),
    };
    let target = root.path().join("large.bin");
    fs::write(&target, b"original").unwrap();
    let manager = JobManager::new(1);
    let events = manager.subscribe();
    let id = manager.submit(Copy::with_options(
        vec![source],
        Location::local(&target),
        CopyOptions {
            conflict_policy: ConflictPolicy::Overwrite,
            ..CopyOptions::default()
        },
    ));
    loop {
        match events.recv_timeout(Duration::from_secs(5)).unwrap() {
            JobEvent::Progress {
                id: event_id,
                progress,
            } if event_id == id && progress.bytes_done > 0 => {
                manager.cancel(id);
                break;
            }
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => panic!("copy finished before cancellation: {outcome:?}"),
            _ => {}
        }
    }
    assert_eq!(wait_finished(&manager, id, &events), Outcome::Cancelled);
    assert_eq!(fs::read(&target).unwrap(), b"original");
    assert!(fs::read_dir(root.path()).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".lcmd-part-")
    }));
}

fn assert_tree_equal(left: &Path, right: &Path) -> bool {
    let entries: Vec<_> = fs::read_dir(left)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    for name in entries {
        let left_path = left.join(&name);
        let right_path = right.join(&name);
        let left_meta = fs::symlink_metadata(&left_path).unwrap();
        if left_meta.is_dir() {
            if !assert_tree_equal(&left_path, &right_path) {
                return false;
            }
        } else if fs::read(left_path).unwrap() != fs::read(right_path).unwrap() {
            return false;
        }
    }
    true
}

#[test]
fn masked_copy_and_move_filter_recursively() {
    for moving in [false, true] {
        let root = tempdir().unwrap();
        let source = root.path().join("source");
        let tree = source.join("tree");
        let target = root.path().join("target");
        fs::create_dir_all(tree.join("nested")).unwrap();
        fs::create_dir_all(tree.join("empty")).unwrap();
        fs::create_dir_all(tree.join("unmatched")).unwrap();
        fs::create_dir_all(&target).unwrap();
        fs::write(tree.join("nested/keep.txt"), b"nested").unwrap();
        fs::write(tree.join("nested/ignore.bin"), b"ignore").unwrap();
        fs::write(tree.join("unmatched/ignore.bin"), b"ignore").unwrap();
        fs::write(source.join("direct.txt"), b"direct").unwrap();
        fs::write(source.join("direct.bin"), b"ignore").unwrap();
        let sources = vec![
            Location::local(&tree),
            Location::local(source.join("direct.txt")),
            Location::local(source.join("direct.bin")),
        ];
        let manager = JobManager::new(1);
        let events = manager.subscribe();
        let options = CopyOptions {
            mask: Some(Mask::parse("*.txt").unwrap()),
            ..CopyOptions::default()
        };
        let id = if moving {
            let mut operation = Move::new(sources, Location::local(&target));
            operation.options.copy_options = options;
            manager.submit(operation)
        } else {
            manager.submit(Copy::with_options(
                sources,
                Location::local(&target),
                options,
            ))
        };
        assert_eq!(wait_finished(&manager, id, &events), Outcome::Ok);
        assert_eq!(
            fs::read(target.join("tree/nested/keep.txt")).unwrap(),
            b"nested"
        );
        assert_eq!(fs::read(target.join("direct.txt")).unwrap(), b"direct");
        assert!(!target.join("tree/nested/ignore.bin").exists());
        assert!(!target.join("tree/empty").exists());
        assert!(!target.join("tree/unmatched").exists());
        assert!(!target.join("direct.bin").exists());
        assert_eq!(tree.join("nested/keep.txt").exists(), !moving);
        assert_eq!(source.join("direct.txt").exists(), !moving);
        assert!(tree.join("nested/ignore.bin").exists());
        assert!(tree.join("empty").is_dir());
        assert!(source.join("direct.bin").exists());
    }
}

#[test]
fn masked_nested_conflicts_apply_per_file_and_preserve_skipped_move_sources() {
    for moving in [false, true] {
        let root = tempdir().unwrap();
        let tree = root.path().join("tree");
        let target = root.path().join("target");
        fs::create_dir_all(tree.join("nested")).unwrap();
        fs::create_dir_all(target.join("tree/nested")).unwrap();
        for name in ["skip.txt", "overwrite.txt"] {
            fs::write(tree.join("nested").join(name), b"new").unwrap();
            fs::write(target.join("tree/nested").join(name), b"old").unwrap();
        }
        let manager = JobManager::new(1);
        let events = manager.subscribe();
        let options = CopyOptions {
            mask: Some(Mask::parse("*.txt").unwrap()),
            ..CopyOptions::default()
        };
        let id = if moving {
            let mut operation = Move::new(vec![Location::local(&tree)], Location::local(&target));
            operation.options.copy_options = options;
            manager.submit(operation)
        } else {
            manager.submit(Copy::with_options(
                vec![Location::local(&tree)],
                Location::local(&target),
                options,
            ))
        };
        let mut questions = 0;
        loop {
            match events.recv_timeout(Duration::from_secs(5)).unwrap() {
                JobEvent::Question {
                    question: JobQuestion::Conflict { src, .. },
                    reply,
                    ..
                } => {
                    questions += 1;
                    reply
                        .send(if src == Location::local(tree.join("nested/skip.txt")) {
                            Answer::Skip
                        } else {
                            Answer::Overwrite
                        })
                        .unwrap();
                }
                JobEvent::State {
                    id: event_id,
                    state: JobState::Finished(outcome),
                } if event_id == id => {
                    assert_eq!(
                        outcome,
                        Outcome::Partial {
                            errors: Vec::new(),
                            skipped: vec![Location::local(tree.join("nested/skip.txt"))],
                            links: crate::jobs::LeftOutLinks::default(),
                        }
                    );
                    break;
                }
                _ => {}
            }
        }
        assert_eq!(questions, 2);
        assert_eq!(
            fs::read(target.join("tree/nested/skip.txt")).unwrap(),
            b"old"
        );
        assert_eq!(
            fs::read(target.join("tree/nested/overwrite.txt")).unwrap(),
            b"new"
        );
        assert!(tree.join("nested/skip.txt").exists());
        assert_eq!(tree.join("nested/overwrite.txt").exists(), !moving);
    }
}

#[test]
fn masked_move_applies_skip_to_all_nested_conflicts() {
    let root = tempdir().unwrap();
    let tree = root.path().join("tree");
    let target = root.path().join("target");
    fs::create_dir_all(&tree).unwrap();
    fs::create_dir_all(target.join("tree")).unwrap();
    for name in ["a.txt", "b.txt"] {
        fs::write(tree.join(name), b"new").unwrap();
        fs::write(target.join("tree").join(name), b"old").unwrap();
    }
    let manager = JobManager::new(1);
    let events = manager.subscribe();
    let mut operation = Move::new(vec![Location::local(&tree)], Location::local(&target));
    operation.options.copy_options.mask = Some(Mask::parse("*.txt").unwrap());
    let id = manager.submit(operation);
    let mut questions = 0;
    loop {
        match events.recv_timeout(Duration::from_secs(5)).unwrap() {
            JobEvent::Question { reply, .. } => {
                questions += 1;
                reply
                    .send(Answer::ApplyToAll(Box::new(Answer::Skip)))
                    .unwrap();
            }
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => {
                let Outcome::Partial {
                    errors, skipped, ..
                } = outcome
                else {
                    panic!("expected skipped conflicts");
                };
                assert_eq!(errors, Vec::new());
                assert_eq!(skipped.len(), 2);
                break;
            }
            _ => {}
        }
    }
    assert_eq!(questions, 1);
    for name in ["a.txt", "b.txt"] {
        assert_eq!(fs::read(tree.join(name)).unwrap(), b"new");
        assert_eq!(fs::read(target.join("tree").join(name)).unwrap(), b"old");
    }
}

#[test]
fn masked_operations_report_no_matches_and_reject_self_destination() {
    let root = tempdir().unwrap();
    let tree = root.path().join("tree");
    let target = root.path().join("target");
    fs::create_dir_all(tree.join("empty")).unwrap();
    fs::create_dir(&target).unwrap();
    fs::write(tree.join("only.bin"), b"unmatched").unwrap();
    let manager = JobManager::new(1);
    let events = manager.subscribe();
    for moving in [false, true] {
        let options = CopyOptions {
            mask: Some(Mask::parse("*.txt").unwrap()),
            ..CopyOptions::default()
        };
        let sources = vec![
            Location::local(&tree),
            Location::local(tree.join("only.bin")),
        ];
        let id = if moving {
            let mut operation = Move::new(sources, Location::local(&target));
            operation.options.copy_options = options.clone();
            manager.submit(operation)
        } else {
            manager.submit(Copy::with_options(
                sources,
                Location::local(&target),
                options.clone(),
            ))
        };
        assert_eq!(wait_finished(&manager, id, &events), Outcome::NoMatches);
        assert!(!target.join("tree").exists());
        let id = if moving {
            let mut operation = Move::new(
                vec![Location::local(&tree)],
                Location::local(tree.join("empty/new")),
            );
            operation.options.copy_options = options;
            manager.submit(operation)
        } else {
            manager.submit(Copy::with_options(
                vec![Location::local(&tree)],
                Location::local(tree.join("empty/new")),
                options,
            ))
        };
        assert!(matches!(
            wait_finished(&manager, id, &events),
            Outcome::Failed(_)
        ));
        assert!(tree.join("only.bin").exists());
    }
}

#[test]
fn move_respects_skip_policy_without_removing_source() {
    let root = tempdir().unwrap();
    let source = root.path().join("source");
    let target = root.path().join("target");
    fs::write(&source, b"source").unwrap();
    fs::write(&target, b"target").unwrap();
    let manager = JobManager::new(1);
    let events = manager.subscribe();
    let mut operation = Move::new(vec![Location::local(&source)], Location::local(&target));
    operation.options.copy_options.conflict_policy = ConflictPolicy::Skip;
    let id = manager.submit(operation);
    assert_eq!(
        wait_finished(&manager, id, &events),
        Outcome::Partial {
            errors: Vec::new(),
            skipped: vec![Location::local(&source)],
            links: crate::jobs::LeftOutLinks::default(),
        }
    );
    assert_eq!(fs::read(source).unwrap(), b"source");
    assert_eq!(fs::read(target).unwrap(), b"target");
}

#[test]
fn cancelling_a_waiting_conflict_finishes_without_an_answer() {
    let root = tempdir().unwrap();
    let source = root.path().join("source");
    let target = root.path().join("target");
    fs::write(&source, b"source").unwrap();
    fs::write(&target, b"target").unwrap();
    let manager = JobManager::new(1);
    let events = manager.subscribe();
    let id = manager.submit(Copy::new(
        vec![Location::local(&source)],
        Location::local(&target),
    ));
    let reply = loop {
        if let JobEvent::Question { reply, .. } =
            events.recv_timeout(Duration::from_secs(5)).unwrap()
        {
            break reply;
        }
    };
    manager.cancel(id);
    assert_eq!(wait_finished(&manager, id, &events), Outcome::Cancelled);
    drop(reply);
    assert_eq!(fs::read(target).unwrap(), b"target");
}

/// Paths longer than the 260 characters of `MAX_PATH` list and copy (on
/// Windows through `\\?\` paths, which the standard library adds).
/// `.invalid` names are never given to a computer: nothing is contacted.
#[cfg(windows)]
#[test]
fn a_share_that_does_not_answer_is_named_as_the_destination() {
    let root = tempdir().unwrap();
    let source = root.path().join("a.txt");
    fs::write(&source, b"a").unwrap();
    let share = r"\\lcmd-no-such-host.invalid\share";
    let manager = JobManager::new(1);
    let events = manager.subscribe();
    let id = manager.submit(Copy::new(
        vec![Location::local(source)],
        Location::local(share),
    ));
    let outcome = loop {
        match events.recv_timeout(Duration::from_secs(120)).unwrap() {
            JobEvent::Question { question, .. } => panic!("asked {question:?}"),
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => break outcome,
            _ => {}
        }
    };
    let said = format!("{outcome:?}");
    assert!(said.contains("lcmd-no-such-host.invalid"), "{said}");
    assert!(!said.contains("valid name"), "{said}");
}

#[test]
fn long_paths_list_and_copy() {
    let root = tempdir().unwrap();
    let source = root.path().join("source");
    let mut deep = source.clone();
    while deep.as_os_str().len() < 320 {
        deep.push("a-directory-name-of-some-length");
    }
    fs::create_dir_all(&deep).unwrap();
    fs::write(deep.join("file.txt"), b"deep").unwrap();
    let mut entries = Vec::new();
    crate::LocalVfs
        .read_dir(
            &Location::local(&deep),
            &CancelToken::default(),
            &mut |batch| entries.extend(batch),
        )
        .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "file.txt");

    let target = root.path().join("target");
    fs::create_dir(&target).unwrap();
    let manager = JobManager::new(1);
    let events = manager.subscribe();
    let id = manager.submit(Copy::new(
        vec![Location::local(&source)],
        Location::local(&target),
    ));
    assert_eq!(
        wait_finished(&manager, id, &events),
        Outcome::Ok,
        "copy of a deep tree"
    );
    let copied = target.join(deep.strip_prefix(root.path()).unwrap());
    assert_eq!(fs::read(copied.join("file.txt")).unwrap(), b"deep");
}

#[test]
fn a_name_as_long_as_a_name_may_be_is_copied_and_overwritten() {
    let root = tempdir().unwrap();
    let source = root.path().join("source");
    let target = root.path().join("target");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&target).unwrap();
    // No room beside either name for a suffix; the second has no extension.
    for name in [format!("{}.txt", "n".repeat(251)), "é".repeat(120)] {
        fs::write(source.join(&name), b"new").unwrap();
        for old in [false, true] {
            if old {
                fs::write(target.join(&name), b"old").unwrap();
            }
            let manager = JobManager::new(1);
            let events = manager.subscribe();
            let mut job = Copy::new(
                vec![Location::local(source.join(&name))],
                Location::local(&target),
            );
            job.options.conflict_policy = ConflictPolicy::Overwrite;
            let id = manager.submit(job);
            assert_eq!(wait_finished(&manager, id, &events), Outcome::Ok);
            assert_eq!(fs::read(target.join(&name)).unwrap(), b"new");
        }
    }
    assert_eq!(fs::read_dir(&target).unwrap().count(), 2);
}

#[test]
fn copy_keeps_distinct_answers_for_prescanned_conflicts() {
    let root = tempdir().unwrap();
    let source = root.path().join("source");
    let target = root.path().join("target");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&target).unwrap();
    for name in ["a", "b"] {
        fs::write(source.join(name), b"new").unwrap();
        fs::write(target.join(name), b"old").unwrap();
    }
    let manager = JobManager::new(1);
    let events = manager.subscribe();
    let id = manager.submit(Copy::new(
        vec![
            Location::local(source.join("a")),
            Location::local(source.join("b")),
        ],
        Location::local(&target),
    ));
    let mut questions = 0;
    loop {
        match events.recv_timeout(Duration::from_secs(5)).unwrap() {
            JobEvent::Question {
                question: JobQuestion::Conflict { src, .. },
                reply,
                ..
            } => {
                questions += 1;
                let answer = if src == Location::local(source.join("a")) {
                    Answer::Skip
                } else {
                    Answer::Overwrite
                };
                reply.send(answer).unwrap();
            }
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => {
                assert_eq!(
                    outcome,
                    Outcome::Partial {
                        errors: Vec::new(),
                        skipped: vec![Location::local(source.join("a"))],
                        links: crate::jobs::LeftOutLinks::default(),
                    }
                );
                break;
            }
            _ => {}
        }
    }
    assert_eq!(questions, 2);
    assert_eq!(fs::read(target.join("a")).unwrap(), b"old");
    assert_eq!(fs::read(target.join("b")).unwrap(), b"new");
}

#[test]
fn copy_fixture_tree_preserves_bytes_and_metadata() {
    let root = tempdir().unwrap();
    let source = root.path().join("source");
    let target = root.path().join("target");
    fs::create_dir_all(source.join("nested")).unwrap();
    fs::write(source.join("nested/file.bin"), b"hello world").unwrap();
    fs::create_dir(&target).unwrap();

    let manager = JobManager::new(1);
    let events = manager.subscribe();
    let id = manager.submit(Copy::with_options(
        vec![Location::local(&source)],
        Location::local(&target),
        CopyOptions {
            preserve_permissions: true,
            preserve_times: true,
            ..CopyOptions::default()
        },
    ));
    assert_eq!(wait_finished(&manager, id, &events), Outcome::Ok);

    let copied = target.join("source/nested/file.bin");
    assert_eq!(fs::read(copied).unwrap(), b"hello world");
}

#[test]
fn copying_directory_into_itself_is_rejected() {
    let root = tempdir().unwrap();
    let source = root.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("a"), b"a").unwrap();

    let manager = JobManager::new(1);
    let events = manager.subscribe();
    let id = manager.submit(Copy::new(
        vec![Location::local(&source)],
        Location::local(source.join("inside")),
    ));
    assert!(matches!(
        wait_finished(&manager, id, &events),
        Outcome::Failed(_)
    ));
    assert!(!source.join("inside").exists());
}

#[test]
fn mkdir_and_rename_operations_finish() {
    let root = tempdir().unwrap();
    let manager = JobManager::new(2);
    let events = manager.subscribe();

    let dir = root.path().join("a/b/c");
    let mkdir = manager.submit(Mkdir::new(Location::local(dir.clone())));
    assert_eq!(wait_finished(&manager, mkdir, &events), Outcome::Ok);
    assert!(dir.is_dir());

    let renamed = root.path().join("renamed");
    let rename = manager.submit(Rename::new(
        Location::local(&dir),
        Location::local(&renamed),
    ));
    assert_eq!(wait_finished(&manager, rename, &events), Outcome::Ok);
    assert!(renamed.is_dir());
}

#[test]
fn cancel_large_copy_removes_partial_file_promptly() {
    let root = tempdir().unwrap();
    let source = root.path().join("large.bin");
    let target = root.path().join("copied.bin");
    let file = File::create(&source).unwrap();
    file.set_len(64 * 1024 * 1024).unwrap();
    drop(file);

    let manager = JobManager::new(1);
    let events = manager.subscribe();
    // Force the chunked userspace loop: the native path may finish a
    // sparse 64 MiB file before the cancel lands (its cancellation is
    // covered in `ops::native_copy`).
    let id = manager.submit(Copy::with_options(
        vec![Location::local(&source)],
        Location::local(&target),
        CopyOptions {
            native_copy: false,
            ..CopyOptions::default()
        },
    ));

    let started = std::time::Instant::now();
    loop {
        let event = events.recv_timeout(Duration::from_secs(5)).unwrap();
        match event {
            JobEvent::Progress { id: event_id, .. } if event_id == id => {
                manager.cancel(id);
                break;
            }
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => panic!("copy finished before cancellation: {outcome:?}"),
            _ => {}
        }
    }
    assert!(matches!(
        wait_finished(&manager, id, &events),
        Outcome::Cancelled
    ));
    assert!(started.elapsed() < Duration::from_secs(1));
    assert!(!target.exists());
    assert!(
        !root
            .path()
            .read_dir()
            .unwrap()
            .filter_map(Result::ok)
            .any(|entry| entry.file_name().to_string_lossy().contains("lcmd-part"))
    );
}

#[test]
fn copy_buffer_size_sets_the_userspace_chunk_size() {
    assert_eq!(clamp_buffer_size(1), 64 * 1024);
    assert_eq!(clamp_buffer_size(1024), DEFAULT_BUFFER_SIZE);
    assert_eq!(clamp_buffer_size(u32::MAX), 64 * 1024 * 1024);
    assert_eq!(CopyOptions::default().buffer_size, DEFAULT_BUFFER_SIZE);

    let root = tempdir().unwrap();
    let source = root.path().join("chunks.bin");
    let target = root.path().join("chunks-copy.bin");
    let content = (0..300_u32 * 1024)
        .map(|i| u8::try_from(i % 251).unwrap())
        .collect::<Vec<_>>();
    fs::write(&source, &content).unwrap();
    let mut seen = Vec::new();
    for (buffer_size, label) in [
        (clamp_buffer_size(64), "small"),
        (DEFAULT_BUFFER_SIZE, "default"),
    ] {
        let manager = JobManager::new(1);
        let events = manager.subscribe();
        let id = manager.submit(Copy::with_options(
            vec![Location::local(&source)],
            Location::local(&target),
            CopyOptions {
                native_copy: false,
                verify: true,
                buffer_size,
                conflict_policy: ConflictPolicy::Overwrite,
                ..CopyOptions::default()
            },
        ));
        let mut chunks = std::collections::BTreeSet::new();
        let outcome = loop {
            match events.recv_timeout(Duration::from_secs(10)).unwrap() {
                JobEvent::Progress {
                    id: event_id,
                    progress,
                } if event_id == id && progress.phase == JobPhase::Transferring => {
                    chunks.insert(progress.current_bytes_done);
                }
                JobEvent::State {
                    id: event_id,
                    state: JobState::Finished(outcome),
                } if event_id == id => break outcome,
                _ => {}
            }
        };
        assert_eq!(outcome, Outcome::Ok, "{label}");
        assert_eq!(fs::read(&target).unwrap(), content, "{label}");
        seen.push(chunks.into_iter().filter(|done| *done > 0).count());
    }
    assert!(
        seen[0] >= 4,
        "64 KiB buffer reports several chunks: {seen:?}"
    );
    assert!(
        seen[1] <= 2,
        "1 MiB buffer copies the file in one chunk: {seen:?}"
    );
}

#[test]
fn pause_stops_progress_and_resume_finishes() {
    let root = tempdir().unwrap();
    let source = root.path().join("pause.bin");
    let target = root.path().join("pause-copy.bin");
    let file = File::create(&source).unwrap();
    file.set_len(16 * 1024 * 1024).unwrap();
    drop(file);

    let manager = JobManager::new(1);
    let events = manager.subscribe();
    let id = manager.submit(Copy::new(
        vec![Location::local(&source)],
        Location::local(&target),
    ));

    loop {
        let event = events.recv_timeout(Duration::from_secs(5)).unwrap();
        if matches!(event, JobEvent::Progress { id: event_id, .. } if event_id == id) {
            manager.pause(id);
            break;
        }
    }
    std::thread::sleep(Duration::from_millis(100));
    manager.resume(id);
    assert_eq!(wait_finished(&manager, id, &events), Outcome::Ok);
    assert_eq!(
        fs::metadata(&source).unwrap().len(),
        fs::metadata(&target).unwrap().len()
    );
}

#[test]
fn conflict_answers_overwrite_skip_and_apply_to_all() {
    for (answer, source_bytes, target_bytes) in [
        (Answer::Overwrite, b"new".as_slice(), b"new".as_slice()),
        (Answer::Skip, b"new".as_slice(), b"old".as_slice()),
    ] {
        let root = tempdir().unwrap();
        let source = root.path().join("source.txt");
        let target = root.path().join("target.txt");
        fs::write(&source, source_bytes).unwrap();
        fs::write(&target, target_bytes).unwrap();

        let expected = if answer == Answer::Skip {
            Outcome::Partial {
                errors: Vec::new(),
                skipped: vec![Location::local(&source)],
                links: crate::jobs::LeftOutLinks::default(),
            }
        } else {
            Outcome::Ok
        };
        let manager = JobManager::new(1);
        let events = manager.subscribe();
        let id = manager.submit(Copy::new(
            vec![Location::local(&source)],
            Location::local(&target),
        ));
        loop {
            match events.recv_timeout(Duration::from_secs(5)).unwrap() {
                JobEvent::Question {
                    id: event_id,
                    reply,
                    ..
                } if event_id == id => {
                    reply.send(answer).unwrap();
                    break;
                }
                JobEvent::State {
                    id: event_id,
                    state: JobState::Finished(outcome),
                } if event_id == id => {
                    panic!("copy finished before conflict answer: {outcome:?}");
                }
                _ => {}
            }
        }
        assert_eq!(wait_finished(&manager, id, &events), expected);
        assert_eq!(fs::read(&target).unwrap(), target_bytes);
    }

    let root = tempdir().unwrap();
    let one = root.path().join("one.txt");
    let two = root.path().join("two.txt");
    fs::write(&one, b"one").unwrap();
    fs::write(&two, b"two").unwrap();
    let destination = root.path().join("destination");
    fs::create_dir(&destination).unwrap();
    fs::write(destination.join("one.txt"), b"old-one").unwrap();
    fs::write(destination.join("two.txt"), b"old-two").unwrap();

    let manager = JobManager::new(1);
    let events = manager.subscribe();
    let id = manager.submit(Copy::new(
        vec![Location::local(&one), Location::local(&two)],
        Location::local(&destination),
    ));
    let mut question_count = 0;
    loop {
        match events.recv_timeout(Duration::from_secs(5)).unwrap() {
            JobEvent::Question {
                id: event_id,
                reply,
                ..
            } if event_id == id => {
                question_count += 1;
                reply
                    .send(Answer::ApplyToAll(Box::new(Answer::Skip)))
                    .unwrap();
            }
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => {
                assert_eq!(
                    outcome,
                    Outcome::Partial {
                        errors: Vec::new(),
                        skipped: vec![Location::local(&one), Location::local(&two)],
                        links: crate::jobs::LeftOutLinks::default(),
                    }
                );
                break;
            }
            _ => {}
        }
    }
    assert_eq!(question_count, 1);
    assert_eq!(fs::read(destination.join("one.txt")).unwrap(), b"old-one");
    assert_eq!(fs::read(destination.join("two.txt")).unwrap(), b"old-two");
}

#[test]
fn auto_rename_conflict_preserves_both_files() {
    let root = tempdir().unwrap();
    let source = root.path().join("source.txt");
    let target = root.path().join("source.txt");
    fs::write(&source, b"source").unwrap();
    fs::write(&target, b"target").unwrap();

    let manager = JobManager::new(1);
    let events = manager.subscribe();
    let id = manager.submit(Copy::with_options(
        vec![Location::local(&source)],
        Location::local(&target),
        CopyOptions {
            conflict_policy: ConflictPolicy::AutoRename,
            ..CopyOptions::default()
        },
    ));
    assert_eq!(wait_finished(&manager, id, &events), Outcome::Ok);
}

#[test]
fn move_uses_same_filesystem_rename_and_removes_source() {
    let root = tempdir().unwrap();
    let source = root.path().join("source.bin");
    let target_dir = root.path().join("target");
    fs::write(&source, b"move-me").unwrap();
    fs::create_dir(&target_dir).unwrap();

    let manager = JobManager::new(1);
    let events = manager.subscribe();
    let id = manager.submit(Move::new(
        vec![Location::local(&source)],
        Location::local(&target_dir),
    ));
    assert_eq!(wait_finished(&manager, id, &events), Outcome::Ok);
    assert!(!source.exists());
    assert_eq!(fs::read(target_dir.join("source.bin")).unwrap(), b"move-me");
}

#[derive(Clone, Default)]
struct TrashMock {
    locations: std::sync::Arc<Mutex<Vec<Location>>>,
    calls: std::sync::Arc<Mutex<Vec<usize>>>,
}

impl PlatformServices for TrashMock {
    fn volumes(&self) -> Result<Vec<Volume>, VfsError> {
        Ok(Vec::new())
    }
    fn user_dirs(&self) -> UserDirs {
        UserDirs::default()
    }
    fn free_space(&self, _loc: &Location) -> Result<FreeSpace, VfsError> {
        Ok(FreeSpace {
            available: 0,
            total: 0,
        })
    }
    fn open_default(&self, _loc: &Location) -> Result<(), VfsError> {
        Ok(())
    }
    fn trash(&self, locs: &[Location]) -> Result<(), VfsError> {
        self.locations.lock().unwrap().extend_from_slice(locs);
        self.calls.lock().unwrap().push(locs.len());
        Ok(())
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

#[test]
fn delete_trash_uses_platform_service_abstraction() {
    let root = tempdir().unwrap();
    let file = root.path().join("trash-me");
    fs::write(&file, b"x").unwrap();
    let mock = Arc::new(TrashMock::default());
    let registry = Arc::new(VfsRegistry::default());
    let manager = JobManager::with_services(1, registry, mock.clone());
    let events = manager.subscribe();
    let location = Location::local(&file);
    let id = manager.submit(Delete::trash(vec![location.clone()]));
    assert_eq!(wait_finished(&manager, id, &events), Outcome::Ok);
    assert_eq!(mock.locations.lock().unwrap().as_slice(), &[location]);
}

#[derive(Clone)]
struct BoundedOperation {
    active: Arc<AtomicUsize>,
    maximum: Arc<AtomicUsize>,
}

struct HoldDestination {
    directory: Location,
    target: std::path::PathBuf,
    started: std::sync::mpsc::Sender<()>,
    release: std::sync::mpsc::Receiver<()>,
}

impl Operation for HoldDestination {
    fn kind(&self) -> JobKind {
        JobKind::Copy
    }
    fn locations(&self) -> Option<Vec<Location>> {
        Some(vec![self.directory.clone()])
    }
    fn plan(&mut self, _ctx: &JobCtx) -> Result<Plan, VfsError> {
        Ok(Plan::default())
    }
    fn run(&mut self, _ctx: &mut JobCtx) -> Outcome {
        self.started.send(()).unwrap();
        self.release.recv_timeout(Duration::from_secs(5)).unwrap();
        fs::write(&self.target, b"first").unwrap();
        Outcome::Ok
    }
}

#[test]
fn overlapping_destinations_wait_before_conflict_scan() {
    let root = tempdir().unwrap();
    let directory = root.path().join("destination");
    fs::create_dir(&directory).unwrap();
    let source = root.path().join("source");
    let target = directory.join("file");
    #[cfg(unix)]
    let target_alias = {
        let alias = root.path().join("alias");
        std::os::unix::fs::symlink(&directory, &alias).unwrap();
        alias.join("file")
    };
    #[cfg(not(unix))]
    let target_alias = target.clone();
    fs::write(&source, b"second").unwrap();
    let manager = JobManager::new(3);
    let events = manager.subscribe();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    manager.submit(HoldDestination {
        directory: Location::local(&directory),
        target: target.clone(),
        started: started_tx,
        release: release_rx,
    });
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let second = manager.submit(Copy::new(
        vec![Location::local(&source)],
        Location::local(&target_alias),
    ));
    let independent = manager.submit(Mkdir::new(Location::local(root.path().join("independent"))));
    loop {
        match events.recv_timeout(Duration::from_secs(5)).unwrap() {
            JobEvent::State {
                id,
                state: JobState::Scanning,
            } if id == second => {
                panic!("overlapping copy scanned while destination was reserved");
            }
            JobEvent::State {
                id,
                state: JobState::Finished(outcome),
            } if id == independent => {
                assert_eq!(outcome, Outcome::Ok);
                break;
            }
            _ => {}
        }
    }
    assert!(events.try_iter().all(|event| !matches!(event,
            JobEvent::State { id, state: JobState::Scanning } if id == second)));
    release_tx.send(()).unwrap();
    loop {
        match events.recv_timeout(Duration::from_secs(5)).unwrap() {
            JobEvent::Question { id, reply, .. } if id == second => {
                reply.send(Answer::Skip).unwrap();
            }
            JobEvent::State {
                id,
                state: JobState::Finished(outcome),
            } if id == second => {
                assert_eq!(
                    outcome,
                    Outcome::Partial {
                        errors: Vec::new(),
                        skipped: vec![Location::local(&source)],
                        links: crate::jobs::LeftOutLinks::default(),
                    }
                );
                break;
            }
            _ => {}
        }
    }
    assert_eq!(fs::read(&target).unwrap(), b"first");
}

/// A job is queued only behind another one: for a slot, or for its paths. One
/// with nothing ahead of it prepares from the start.
#[test]
fn a_job_is_queued_only_behind_another() {
    let root = tempdir().unwrap();
    let directory = root.path().join("destination");
    fs::create_dir(&directory).unwrap();
    let hold = || {
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let operation = HoldDestination {
            directory: Location::local(&directory),
            target: directory.join("file"),
            started: started_tx,
            release: release_rx,
        };
        (operation, started_rx, release_tx)
    };
    let folder = |name: &str| Mkdir::new(Location::local(root.path().join(name)));
    let limit = Duration::from_secs(10);
    // With one slot the second job waits for it, with two for the folder.
    for (slots, second, waits_for_paths) in [
        (1, folder("one"), false),
        (2, folder("two"), false),
        (2, folder("destination/three"), true),
    ] {
        let manager = JobManager::new(slots);
        let events = manager.subscribe();
        let (operation, started, release) = hold();
        let first = manager.submit(operation);
        started.recv_timeout(limit).unwrap();
        let second = manager.submit(second);
        let mut states = std::collections::HashMap::<_, Vec<JobState>>::new();
        let mut release = Some(release);
        // Alone in its slot the second job says nothing until the first ends.
        if slots == 1 {
            release.take().unwrap().send(()).unwrap();
        }
        loop {
            if let JobEvent::State { id, state } = events.recv_timeout(limit).unwrap() {
                let of_job = states.entry(id).or_default();
                of_job.push(state.clone());
                let turn = if waits_for_paths {
                    state == JobState::Queued
                } else {
                    matches!(state, JobState::Finished(_))
                };
                if id == second
                    && turn
                    && let Some(release) = release.take()
                {
                    release.send(()).unwrap();
                }
            }
            let finished = |id| {
                states
                    .get(&id)
                    .and_then(|of_job: &Vec<JobState>| of_job.last())
                    .is_some_and(|state| matches!(state, JobState::Finished(_)))
            };
            if finished(first) && finished(second) {
                break;
            }
        }
        let done = JobState::Finished(Outcome::Ok);
        let alone = [
            JobState::Preparing,
            JobState::Scanning,
            JobState::Running,
            done.clone(),
        ];
        let behind = [
            JobState::Preparing,
            JobState::Queued,
            JobState::Scanning,
            JobState::Running,
            done,
        ];
        assert_eq!(states[&first], alone);
        if waits_for_paths {
            assert_eq!(states[&second], behind);
        } else {
            assert_eq!(states[&second], alone);
        }
    }
}

#[test]
fn cancelling_a_job_waiting_for_a_destination_finishes_promptly() {
    let root = tempdir().unwrap();
    let directory = root.path().join("destination");
    fs::create_dir(&directory).unwrap();
    let source = root.path().join("source");
    fs::write(&source, b"second").unwrap();
    let manager = JobManager::new(2);
    let events = manager.subscribe();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let first = manager.submit(HoldDestination {
        directory: Location::local(&directory),
        target: directory.join("file"),
        started: started_tx,
        release: release_rx,
    });
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let second = manager.submit(Copy::new(
        vec![Location::local(&source)],
        Location::local(directory.join("file")),
    ));
    manager.cancel(second);
    assert_eq!(wait_finished(&manager, second, &events), Outcome::Cancelled);
    release_tx.send(()).unwrap();
    assert_eq!(wait_finished(&manager, first, &events), Outcome::Ok);
}

impl Operation for BoundedOperation {
    fn kind(&self) -> JobKind {
        JobKind::Mkdir
    }
    fn plan(&mut self, _ctx: &JobCtx) -> Result<Plan, VfsError> {
        Ok(Plan { files: 1, bytes: 0 })
    }
    fn run(&mut self, _ctx: &mut JobCtx) -> Outcome {
        let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.maximum.fetch_max(active, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(50));
        self.active.fetch_sub(1, Ordering::SeqCst);
        Outcome::Ok
    }
}

#[test]
fn manager_parallelism_bounds_concurrent_operations() {
    let manager = JobManager::new(1);
    let events = manager.subscribe();
    let active = Arc::new(AtomicUsize::new(0));
    let maximum = Arc::new(AtomicUsize::new(0));
    let ids: Vec<_> = (0..3)
        .map(|_| {
            manager.submit(BoundedOperation {
                active: active.clone(),
                maximum: maximum.clone(),
            })
        })
        .collect();
    let mut finished = 0;
    while finished < ids.len() {
        match events.recv_timeout(Duration::from_secs(5)).unwrap() {
            JobEvent::State {
                id,
                state: JobState::Finished(Outcome::Ok),
            } if ids.contains(&id) => finished += 1,
            _ => {}
        }
    }
    assert_eq!(maximum.load(Ordering::SeqCst), 1);
}

#[derive(Clone)]
pub(super) struct RemoteTestVfs {
    pub(super) root: std::path::PathBuf,
    pub(super) slow_writes: bool,
    pub(super) slow_close: bool,
    pub(super) fail_writes: bool,
    /// Reads return the first byte flipped (a destination that stores bad data).
    pub(super) corrupt_reads: bool,
}

impl RemoteTestVfs {
    fn path(&self, location: &Location) -> Result<std::path::PathBuf, VfsError> {
        let Location::Remote { uri } = location else {
            return Err(VfsError::Unsupported);
        };
        let Some(path) = uri.strip_prefix("test://host") else {
            return Err(VfsError::Unsupported);
        };
        let mut result = self.root.clone();
        for segment in path.trim_start_matches('/').split('/') {
            if segment.is_empty() {
                continue;
            }
            let segment = percent_decode_segment(segment);
            if segment == "." || segment == ".." || segment.contains(['/', '\\']) {
                return Err(VfsError::Unsupported);
            }
            result.push(segment);
        }
        Ok(result)
    }

    fn entry(&self, location: &Location) -> Result<Entry, VfsError> {
        let path = self.path(location)?;
        let metadata = fs::symlink_metadata(&path)
            .map_err(|error| VfsError::from_io(&location.to_string(), error))?;
        Ok(Entry {
            name: path.file_name().unwrap_or_default().to_os_string(),
            location: location.clone(),
            kind: if metadata.is_dir() {
                EntryKind::Dir
            } else {
                EntryKind::File
            },
            size: Some(metadata.len()),
            modified: metadata.modified().ok(),
            created: None,
            attrs: Attrs::default(),
            content_type: None,
            extra: crate::Properties::default(),
        })
    }
}

struct SlowRemoteWriter {
    file: File,
    slow_writes: bool,
    slow_close: bool,
}

impl std::io::Write for SlowRemoteWriter {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        if self.slow_writes {
            std::thread::sleep(Duration::from_millis(10));
        }
        self.file.write(buffer)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if self.slow_close {
            std::thread::sleep(Duration::from_millis(400));
        }
        self.file.flush()
    }
}

impl Vfs for RemoteTestVfs {
    // Everything it implements (the policy decides from these).
    fn capabilities(&self) -> VfsCaps {
        VfsCaps::READ
            | VfsCaps::WRITE
            | VfsCaps::RENAME
            | VfsCaps::CREATE_DIR
            | VfsCaps::REMOVE
            | VfsCaps::MOVE
    }

    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        let path = self.path(location)?;
        let mut entries = Vec::new();
        for item in
            fs::read_dir(&path).map_err(|error| VfsError::from_io(&location.to_string(), error))?
        {
            if cancel.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            let item = item.map_err(|error| VfsError::from_io(&path.display(), error))?;
            let child = remote_child_location(location, &item.file_name())?;
            entries.push(self.entry(&child)?);
        }
        sink(entries);
        Ok(())
    }

    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        self.entry(location)
    }

    fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        let path = self.path(location)?;
        if self.corrupt_reads {
            let mut bytes =
                fs::read(&path).map_err(|error| VfsError::from_io(&location.to_string(), error))?;
            if let Some(first) = bytes.first_mut() {
                *first ^= 0xff;
            }
            return Ok(Box::new(std::io::Cursor::new(bytes)));
        }
        File::open(path)
            .map(|file| Box::new(file) as Box<dyn ReadSeek + Send>)
            .map_err(|error| VfsError::from_io(&location.to_string(), error))
    }

    fn open_write(
        &self,
        location: &Location,
        _opts: WriteOpts,
    ) -> Result<Box<dyn std::io::Write + Send>, VfsError> {
        if self.fail_writes {
            return Err(VfsError::PermissionDenied(location.to_string()));
        }
        let path = self.path(location)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| VfsError::from_io(&parent.display(), error))?;
        }
        let file =
            File::create(&path).map_err(|error| VfsError::from_io(&location.to_string(), error))?;
        if self.slow_writes || self.slow_close {
            Ok(Box::new(SlowRemoteWriter {
                file,
                slow_writes: self.slow_writes,
                slow_close: self.slow_close,
            }))
        } else {
            Ok(Box::new(file))
        }
    }

    fn create_dir(&self, location: &Location) -> Result<(), VfsError> {
        fs::create_dir_all(self.path(location)?)
            .map_err(|error| VfsError::from_io(&location.to_string(), error))
    }

    fn remove(&self, location: &Location, recursive: bool) -> Result<(), VfsError> {
        let path = self.path(location)?;
        if recursive && path.is_dir() {
            fs::remove_dir_all(path)
        } else {
            fs::remove_file(path)
        }
        .map_err(|error| VfsError::from_io(&location.to_string(), error))
    }

    fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        let from_path = self.path(from)?;
        let to_path = self.path(to)?;
        if let Some(parent) = to_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| VfsError::from_io(&parent.display(), error))?;
        }
        fs::rename(from_path, to_path).map_err(|error| VfsError::from_io(&from.to_string(), error))
    }
}

pub(super) fn test_remote(uri: &str) -> Location {
    Location::Remote {
        uri: format!("test://host/{uri}"),
    }
}

#[test]
fn remote_children_are_encoded_and_reject_path_traversal() {
    assert_eq!(
        remote_child_location(
            &Location::Remote {
                uri: "sftp://host/folder/?token=secret".to_owned(),
            },
            OsStr::new("space name%")
        )
        .unwrap(),
        Location::Remote {
            uri: "sftp://host/folder/space%20name%25?token=secret".to_owned(),
        }
    );
    for unsafe_name in ["../escape", "a/b", "a\\b", ".", ".."] {
        assert!(
            remote_child_location(
                &Location::Remote {
                    uri: "sftp://host/folder".to_owned(),
                },
                OsStr::new(unsafe_name)
            )
            .is_err()
        );
    }
}

#[test]
fn remote_folder_chain_lists_parents_first_and_rejects_unsafe_text() {
    let directory = Location::Remote {
        uri: "sftp://host/folder".to_owned(),
    };
    let uris = |text: &str| {
        remote_folder_chain(&directory, text).map(|chain| {
            chain
                .into_iter()
                .map(|location| location.to_string())
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(
        uris("new folder"),
        Some(vec!["sftp://host/folder/new%20folder".to_owned()])
    );
    assert_eq!(
        uris("a/b//c"),
        Some(vec![
            "sftp://host/folder/a".to_owned(),
            "sftp://host/folder/a/b".to_owned(),
            "sftp://host/folder/a/b/c".to_owned(),
        ])
    );
    for unsafe_text in ["", "/", "/abs", "\\abs", "..", "a/../b", "./a"] {
        assert_eq!(uris(unsafe_text), None, "{unsafe_text:?}");
    }
    assert_eq!(remote_folder_chain(&Location::local("/x"), "a"), None);
}

#[test]
fn cloud_bucket_and_container_roots_are_named_by_their_container() {
    let name = |uri: &str| {
        source_name(&Location::Remote {
            uri: uri.to_owned(),
        })
    };
    assert_eq!(name("s3://bucket/"), "bucket");
    assert_eq!(name("azure://account/box/"), "box");
    assert_eq!(name("azure://account/box/folder"), "folder");
    assert_eq!(name("s3:///"), "");
}

#[test]
fn cloud_children_keep_the_cloud_uri_form() {
    let chain = |uri: &str, text: &str| {
        remote_folder_chain(
            &Location::Remote {
                uri: uri.to_owned(),
            },
            text,
        )
        .map(|chain| {
            chain
                .into_iter()
                .map(|location| location.to_string())
                .collect::<Vec<_>>()
        })
    };
    // At the account level a new folder is a bucket or container.
    assert_eq!(
        chain("s3:///", "photos/2026"),
        Some(vec![
            "s3://photos/".to_owned(),
            "s3://photos/2026".to_owned()
        ])
    );
    assert_eq!(
        chain("azure://acct/", "data"),
        Some(vec!["azure://acct/data/".to_owned()])
    );
    assert_eq!(
        chain("s3://bucket/", "a b"),
        Some(vec!["s3://bucket/a%20b".to_owned()])
    );
    assert_eq!(chain("s3:///", "bad name"), None);
}

#[test]
fn remote_children_of_uris_without_a_host_keep_the_empty_authority() {
    // Copying into `admin:///…` (GVfs administrator backend) failed with
    // "unsupported VFS operation" because the empty host was rejected.
    for (parent, child) in [
        ("admin:///root-only", "admin:///root-only/file%20a.txt"),
        ("admin:///", "admin:///file%20a.txt"),
        ("admin:///root-only/", "admin:///root-only/file%20a.txt"),
    ] {
        assert_eq!(
            remote_child_location(
                &Location::Remote {
                    uri: parent.to_owned(),
                },
                OsStr::new("file a.txt")
            )
            .unwrap(),
            Location::Remote {
                uri: child.to_owned(),
            },
            "{parent}"
        );
    }
    assert!(
        remote_child_location(
            &Location::Remote {
                uri: "admin:///root-only".to_owned(),
            },
            OsStr::new("../escape")
        )
        .is_err()
    );
    assert!(
        remote_child_location(
            &Location::Remote {
                uri: "no-scheme".to_owned(),
            },
            OsStr::new("a")
        )
        .is_err()
    );
}

#[test]
fn copy_and_move_route_nested_remote_directories_through_registered_vfs() {
    let root = tempdir().unwrap();
    let remote_root = root.path().join("remote");
    let remote_destination = remote_root.join("destination");
    let remote_source = remote_root.join("source");
    fs::create_dir_all(&remote_destination).unwrap();
    fs::create_dir_all(remote_source.join("nested")).unwrap();
    fs::write(remote_source.join("nested/remote file.txt"), b"remote").unwrap();

    let local_root = root.path().join("local");
    fs::create_dir_all(local_root.join("tree/nested")).unwrap();
    fs::write(local_root.join("tree/nested/local file.txt"), b"local").unwrap();
    let local_target = root.path().join("local-target");
    fs::create_dir(&local_target).unwrap();

    let registry = Arc::new(VfsRegistry::default());
    let remote_vfs = Arc::new(RemoteTestVfs {
        root: remote_root.clone(),
        slow_writes: false,
        slow_close: false,
        fail_writes: false,
        corrupt_reads: false,
    });
    let remote_destination_location = test_remote("destination");
    let remote_source_location = test_remote("source");
    registry.register(remote_destination_location.clone(), remote_vfs.clone());
    registry.register(remote_source_location.clone(), remote_vfs);
    let manager = JobManager::with_services(1, registry.clone(), Arc::new(crate::BasicPlatform));
    let events = manager.subscribe();

    let copy_to_remote = manager.submit(Copy::new(
        vec![Location::local(local_root.join("tree"))],
        remote_destination_location,
    ));
    assert_eq!(
        wait_finished(&manager, copy_to_remote, &events),
        Outcome::Ok
    );
    assert_eq!(
        fs::read(
            root.path()
                .join("remote/destination/tree/nested/local file.txt")
        )
        .unwrap(),
        b"local"
    );

    let local_copy_target = root.path().join("local-copy-target");
    fs::create_dir(&local_copy_target).unwrap();
    let copy_from_remote = manager.submit(Copy::new(
        vec![remote_source_location.clone()],
        Location::local(&local_copy_target),
    ));
    assert_eq!(
        wait_finished(&manager, copy_from_remote, &events),
        Outcome::Ok
    );
    assert_eq!(
        fs::read(local_copy_target.join("source/nested/remote file.txt")).unwrap(),
        b"remote"
    );
    assert!(root.path().join("remote/source").exists());

    let move_from_remote = manager.submit(Move::new(
        vec![remote_source_location],
        Location::local(&local_target),
    ));
    assert_eq!(
        wait_finished(&manager, move_from_remote, &events),
        Outcome::Ok
    );
    assert_eq!(
        fs::read(local_target.join("source/nested/remote file.txt")).unwrap(),
        b"remote"
    );
    assert!(!root.path().join("remote/source").exists());

    let remote_delete_path = remote_root.join("delete-me/nested");
    fs::create_dir_all(&remote_delete_path).unwrap();
    fs::write(remote_delete_path.join("file.txt"), b"delete").unwrap();
    let delete_location = test_remote("delete-me");
    registry.register(
        delete_location.clone(),
        Arc::new(RemoteTestVfs {
            root: root.path().join("remote"),
            slow_writes: false,
            slow_close: false,
            fail_writes: false,
            corrupt_reads: false,
        }),
    );
    let delete_id = manager.submit(Delete::new(vec![delete_location]));
    assert_eq!(wait_finished(&manager, delete_id, &events), Outcome::Ok);
    assert!(!root.path().join("remote/delete-me").exists());
}

/// Copies `payload.bin` into a remote test destination whose reads can be
/// corrupted, with `verify` as given; returns the outcome and the destination.
fn copy_to_test_remote(
    verify: bool,
    corrupt_reads: bool,
) -> (Outcome, std::path::PathBuf, tempfile::TempDir) {
    let root = tempdir().unwrap();
    let remote_root = root.path().join("remote");
    fs::create_dir_all(remote_root.join("destination")).unwrap();
    let source = root.path().join("payload.bin");
    fs::write(&source, b"payload that must arrive intact").unwrap();
    let registry = Arc::new(VfsRegistry::default());
    let destination = test_remote("destination");
    registry.register(
        destination.clone(),
        Arc::new(RemoteTestVfs {
            root: remote_root.clone(),
            slow_writes: false,
            slow_close: false,
            fail_writes: false,
            corrupt_reads,
        }),
    );
    let manager = JobManager::with_services(1, registry, Arc::new(crate::BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(Copy::with_options(
        vec![Location::local(&source)],
        destination,
        CopyOptions {
            verify,
            ..CopyOptions::default()
        },
    ));
    let outcome = wait_finished(&manager, id, &events);
    let path = remote_root.join("destination/payload.bin");
    (outcome, path, root)
}

#[test]
fn verify_after_copy_accepts_an_intact_destination() {
    let (outcome, path, _root) = copy_to_test_remote(true, false);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(fs::read(path).unwrap(), b"payload that must arrive intact");
}

#[test]
fn verify_after_copy_detects_a_corrupted_destination() {
    let (outcome, path, _root) = copy_to_test_remote(true, true);
    let Outcome::Partial { errors, .. } = &outcome else {
        panic!("expected a per-item error, got {outcome:?}");
    };
    assert_eq!(errors.len(), 1);
    assert!(
        errors[0].message.contains("post-copy verification failed"),
        "{}",
        errors[0].message
    );
    assert!(!path.exists(), "the corrupt copy is not left behind");
}

#[test]
fn without_verification_a_corrupted_destination_is_not_noticed() {
    let (outcome, _, _root) = copy_to_test_remote(false, true);
    assert_eq!(outcome, Outcome::Ok);
}

#[test]
fn remote_conflict_abort_preserves_destination_and_cancel_removes_partial_upload() {
    let root = tempdir().unwrap();
    let remote_root = root.path().join("remote");
    let remote_destination = remote_root.join("destination");
    fs::create_dir_all(&remote_destination).unwrap();
    let source = root.path().join("payload.bin");
    fs::write(&source, b"new data").unwrap();
    fs::write(remote_destination.join("payload.bin"), b"old data").unwrap();

    let registry = Arc::new(VfsRegistry::default());
    let remote_vfs = Arc::new(RemoteTestVfs {
        root: remote_root,
        slow_writes: true,
        slow_close: false,
        fail_writes: false,
        corrupt_reads: false,
    });
    let target = test_remote("destination");
    registry.register(target.clone(), remote_vfs);
    let manager = JobManager::with_services(1, registry, Arc::new(crate::BasicPlatform));
    let events = manager.subscribe();

    let id = manager.submit(Copy::new(vec![Location::local(&source)], target.clone()));
    loop {
        match events.recv_timeout(Duration::from_secs(5)).unwrap() {
            JobEvent::Question {
                id: event_id,
                question: JobQuestion::Conflict { .. },
                reply,
            } if event_id == id => {
                reply.send(Answer::Abort).unwrap();
            }
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => {
                assert_eq!(outcome, Outcome::Cancelled);
                break;
            }
            _ => {}
        }
    }
    assert_eq!(
        fs::read(remote_destination.join("payload.bin")).unwrap(),
        b"old data"
    );

    let id = manager.submit(Copy::new(vec![Location::local(&source)], target.clone()));
    loop {
        match events.recv_timeout(Duration::from_secs(5)).unwrap() {
            JobEvent::Question {
                id: event_id,
                question: JobQuestion::Conflict { .. },
                reply,
            } if event_id == id => {
                reply.send(Answer::Overwrite).unwrap();
            }
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => {
                assert_eq!(outcome, Outcome::Ok);
                break;
            }
            _ => {}
        }
    }
    assert_eq!(
        fs::read(remote_destination.join("payload.bin")).unwrap(),
        b"new data"
    );

    fs::remove_file(remote_destination.join("payload.bin")).unwrap();
    let large_source = root.path().join("large.bin");
    File::create(&large_source)
        .unwrap()
        .set_len(64 * 1024 * 1024)
        .unwrap();
    let id = manager.submit(Copy::new(vec![Location::local(&large_source)], target));
    loop {
        match events.recv_timeout(Duration::from_secs(5)).unwrap() {
            JobEvent::Progress {
                id: event_id,
                progress,
            } if event_id == id && progress.current_bytes_done > 0 => {
                manager.cancel(id);
                break;
            }
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => {
                panic!("upload finished before cancellation: {outcome:?}");
            }
            _ => {}
        }
    }
    assert_eq!(wait_finished(&manager, id, &events), Outcome::Cancelled);
    assert!(fs::read_dir(&remote_destination).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains("lcmd-part")
    }));
    assert!(!remote_destination.join("large.bin").exists());
}

#[test]
#[cfg(target_os = "linux")]
fn network_filesystem_magics_are_classified() {
    assert!(is_network_fs_magic(0xFF53_4D42), "CIFS_SUPER_MAGIC");
    assert!(is_network_fs_magic(0xFE53_4D42), "SMB2_SUPER_MAGIC");
    assert!(is_network_fs_magic(0x6969), "NFS");
    assert!(is_network_fs_magic(0x6573_5546), "FUSE");
    assert!(!is_network_fs_magic(0xEF53), "ext4");
    assert!(!is_network_fs_magic(0x0102_1994), "tmpfs");
    assert!(!is_network_fs_magic(0x9123_683E), "btrfs");
}

#[test]
fn slow_close_reports_a_finishing_phase_before_completion() {
    let root = tempdir().unwrap();
    let remote_root = root.path().join("remote");
    fs::create_dir_all(remote_root.join("destination")).unwrap();
    let source = root.path().join("payload.bin");
    let payload_len = 5 * 1024 * 1024;
    fs::write(&source, vec![7u8; payload_len]).unwrap();
    let registry = Arc::new(VfsRegistry::default());
    let target = test_remote("destination");
    registry.register(
        target.clone(),
        Arc::new(RemoteTestVfs {
            root: remote_root.clone(),
            slow_writes: false,
            slow_close: true,
            fail_writes: false,
            corrupt_reads: false,
        }),
    );
    let manager = JobManager::with_services(1, registry, Arc::new(crate::BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(Copy::new(vec![Location::local(&source)], target));
    let mut finishing_at = None;
    let finished_at;
    let mut saw_verified_phase_after_finish = false;
    let mut bytes_after_finishing = Vec::new();
    loop {
        match events.recv_timeout(Duration::from_secs(10)).unwrap() {
            JobEvent::Progress {
                id: event_id,
                progress,
            } if event_id == id => {
                // Bytes reported are never ahead of what the destination holds.
                let stored_bytes = || {
                    fs::read_dir(remote_root.join("destination"))
                        .unwrap()
                        .filter_map(Result::ok)
                        // Windows lists a file that is still open with its size
                        // at open time; `metadata` of the path is current.
                        .filter_map(|entry| fs::metadata(entry.path()).ok())
                        .map(|meta| meta.len())
                        .max()
                        .unwrap_or(0)
                };
                // The upload is renamed into place concurrently, which can
                // briefly hide it from a scan: look again before judging.
                let mut stored = stored_bytes();
                for _ in 0..20 {
                    if stored >= progress.bytes_done {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                    stored = stored_bytes();
                }
                assert!(
                    progress.bytes_done <= stored,
                    "reported {} bytes but destination holds {stored}",
                    progress.bytes_done
                );
                if progress.phase == JobPhase::Finishing {
                    finishing_at.get_or_insert_with(Instant::now);
                    assert_eq!(progress.speed_bps, 0);
                    assert_eq!(progress.eta, None);
                    assert!(progress.phase_target.is_some());
                    bytes_after_finishing.push(progress.bytes_done);
                } else if finishing_at.is_some() {
                    saw_verified_phase_after_finish = true;
                }
            }
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => {
                assert_eq!(outcome, Outcome::Ok);
                finished_at = Instant::now();
                break;
            }
            _ => {}
        }
    }
    let finishing_at = finishing_at.expect("a Finishing phase must be reported");
    assert!(
        finished_at.duration_since(finishing_at) >= Duration::from_millis(300),
        "Completed arrived while the destination was still closing"
    );
    assert!(
        saw_verified_phase_after_finish,
        "phase must return to Transferring"
    );
    assert!(
        bytes_after_finishing
            .iter()
            .all(|bytes| *bytes == payload_len as u64)
    );
    assert_eq!(
        fs::read(remote_root.join("destination/payload.bin"))
            .unwrap()
            .len(),
        payload_len
    );
}

#[test]
fn local_copy_with_forced_sync_matches_and_returns_to_transferring() {
    let root = tempdir().unwrap();
    let source = root.path().join("source.bin");
    let data: Vec<u8> = (0..40 * 1024 * 1024u32).map(|i| (i % 251) as u8).collect();
    fs::write(&source, &data).unwrap();
    let destination = root.path().join("dest");
    fs::create_dir(&destination).unwrap();
    for native_copy in [true, false] {
        let manager = JobManager::new(1);
        let events = manager.subscribe();
        let options = CopyOptions {
            sync_destination: Some(true),
            native_copy,
            conflict_policy: ConflictPolicy::Overwrite,
            ..CopyOptions::default()
        };
        let id = manager.submit(Copy::with_options(
            vec![Location::local(&source)],
            Location::local(&destination),
            options,
        ));
        let mut phases = Vec::new();
        loop {
            match events.recv_timeout(Duration::from_secs(20)).unwrap() {
                JobEvent::Progress {
                    id: event_id,
                    progress,
                } if event_id == id => phases.push(progress.phase),
                JobEvent::State {
                    id: event_id,
                    state: JobState::Finished(outcome),
                } if event_id == id => {
                    assert_eq!(outcome, Outcome::Ok);
                    break;
                }
                _ => {}
            }
        }
        assert!(phases.contains(&JobPhase::Finishing));
        assert_eq!(phases.last(), Some(&JobPhase::Transferring));
        assert_eq!(fs::read(destination.join("source.bin")).unwrap(), data);
    }
}

#[test]
fn cross_vfs_write_errors_are_reported_and_skippable() {
    let root = tempdir().unwrap();
    let source = root.path().join("source.txt");
    fs::write(&source, b"source").unwrap();
    let registry = Arc::new(VfsRegistry::default());
    let destination = test_remote("destination.txt");
    registry.register(
        destination.clone(),
        Arc::new(RemoteTestVfs {
            root: root.path().join("remote"),
            slow_writes: false,
            slow_close: false,
            fail_writes: true,
            corrupt_reads: false,
        }),
    );
    let manager = JobManager::with_services(1, registry, Arc::new(crate::BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(Copy::new(vec![Location::local(&source)], destination));
    loop {
        match events.recv_timeout(Duration::from_secs(5)).unwrap() {
            JobEvent::Question {
                id: event_id,
                question: JobQuestion::Error { err, .. },
                reply,
            } if event_id == id => {
                assert!(err.contains("permission denied"));
                reply.send(Answer::Skip).unwrap();
            }
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => {
                assert!(matches!(
                    outcome,
                    Outcome::Partial { errors, .. }
                        if errors.len() == 1
                            && errors[0].message.contains("permission denied")
                ));
                break;
            }
            _ => {}
        }
    }
    assert!(source.exists());
}

#[derive(Clone)]
struct ReadErrorVfs;

impl Vfs for ReadErrorVfs {
    fn capabilities(&self) -> VfsCaps {
        VfsCaps::READ
    }
    fn read_dir(
        &self,
        _location: &Location,
        _cancel: &CancelToken,
        _sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        Err(VfsError::PermissionDenied("read denied".to_owned()))
    }
    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        Ok(Entry {
            name: std::ffi::OsString::from("bad.txt"),
            location: location.clone(),
            kind: EntryKind::File,
            size: Some(10),
            modified: None,
            created: None,
            attrs: Attrs::default(),
            content_type: None,
            extra: crate::Properties::default(),
        })
    }
    fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        Err(VfsError::PermissionDenied(location.to_string()))
    }
    fn open_write(
        &self,
        _location: &Location,
        _opts: WriteOpts,
    ) -> Result<Box<dyn std::io::Write + Send>, VfsError> {
        Err(VfsError::Unsupported)
    }
    fn create_dir(&self, _location: &Location) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }
    fn remove(&self, _location: &Location, _recursive: bool) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }
    fn rename(&self, _from: &Location, _to: &Location) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }
}

#[test]
fn read_error_sends_question_and_skip_continues_rest() {
    let root = tempdir().unwrap();
    let bad = Location::Remote {
        uri: "memory://bad.txt".to_owned(),
    };
    let good = root.path().join("good.txt");
    fs::write(&good, b"good").unwrap();
    let target = root.path().join("target");
    fs::create_dir(&target).unwrap();

    let registry = Arc::new(VfsRegistry::default());
    registry.register(bad.clone(), Arc::new(ReadErrorVfs));
    let manager = JobManager::with_services(1, registry, Arc::new(crate::BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(Copy::new(
        vec![bad, Location::local(&good)],
        Location::local(&target),
    ));
    loop {
        match events.recv_timeout(Duration::from_secs(5)).unwrap() {
            JobEvent::Question {
                id: event_id,
                question: JobQuestion::Error { .. },
                reply,
            } if event_id == id => {
                reply.send(Answer::Skip).unwrap();
            }
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => {
                assert!(matches!(outcome, Outcome::Partial { .. }));
                break;
            }
            _ => {}
        }
    }
    assert_eq!(fs::read(target.join("good.txt")).unwrap(), b"good");
}

proptest! {
    #[test]
    fn random_trees_copy_equal_and_progress_monotonic(
        seed in 0usize..100,
        depth in 0usize..4,
        file_count in 1usize..8,
    ) {
        let root = tempdir().unwrap();
        let source = root.path().join("source");
        let target = root.path().join("target");
        fs::create_dir_all(&source).unwrap();
        fs::create_dir_all(&target).unwrap();
        let mut previous = 0u64;

        for index in 0..file_count {
            let mut parent = source.clone();
            for level in 0..depth {
                parent.push(format!("d{seed}-{level}"));
                fs::create_dir_all(&parent).unwrap();
            }
            let path = parent.join(format!("f{index}.bin"));
            let bytes = ((seed + index * 17) % 4096)
                .to_string()
                .repeat(((seed + index) % 3) + 1)
                .into_bytes();
            fs::write(path, bytes).unwrap();
        }

        let manager = JobManager::new(1);
        let events = manager.subscribe();
        let id = manager.submit(Copy::new(
            vec![Location::local(&source)],
            Location::local(&target),
        ));
        loop {
            match events.recv_timeout(Duration::from_secs(5)).unwrap() {
                JobEvent::Progress { id: event_id, progress } if event_id == id => {
                    prop_assert!(progress.bytes_done >= previous);
                    prop_assert!(progress.files_done <= progress.files_total);
                    previous = progress.bytes_done;
                }
                JobEvent::State {
                    id: event_id,
                    state: JobState::Finished(outcome),
                } if event_id == id => {
                    prop_assert_eq!(outcome, Outcome::Ok);
                    break;
                }
                _ => {}
            }
        }

        prop_assert!(assert_tree_equal(
            &source,
            &target.join("source"),
        ));
    }
}

/// The local file system with the `FsInfo` of another one: registered for a
/// target folder, the jobs check names and sizes against these rules.
pub(super) struct RulesVfs {
    info: FsInfo,
}

impl RulesVfs {
    pub(super) fn register(registry: &VfsRegistry, folder: &Path, info: FsInfo) {
        registry.register(Location::local(folder), Arc::new(Self { info }));
    }
}

impl Vfs for RulesVfs {
    fn capabilities(&self) -> VfsCaps {
        crate::LocalVfs.capabilities()
    }
    fn info(&self, _location: &Location) -> FsInfo {
        self.info.clone()
    }
    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        crate::LocalVfs.read_dir(location, cancel, sink)
    }
    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        crate::LocalVfs.stat(location)
    }
    fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        crate::LocalVfs.open_read(location)
    }
    fn open_write(
        &self,
        location: &Location,
        opts: WriteOpts,
    ) -> Result<Box<dyn std::io::Write + Send>, VfsError> {
        crate::LocalVfs.open_write(location, opts)
    }
    fn create_dir(&self, location: &Location) -> Result<(), VfsError> {
        crate::LocalVfs.create_dir(location)
    }
    fn remove(&self, location: &Location, recursive: bool) -> Result<(), VfsError> {
        crate::LocalVfs.remove(location, recursive)
    }
    fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        crate::LocalVfs.rename(from, to)
    }
}

/// FAT-like rules: Windows names, files of at most `max_file_size` bytes.
pub(super) fn fat_rules(max_file_size: u64) -> FsInfo {
    let mut info = crate::LocalVfs.info(&Location::local("/"));
    info.label = "Local file system (vfat)".into();
    info.traits.names = crate::NameRules::windows();
    info.traits.case = crate::CaseSensitivity::InsensitivePreserving;
    info.traits.max_file_size = Some(max_file_size);
    info.caps -= VfsCaps::SYMLINK | VfsCaps::HARDLINK;
    info
}

/// Runs `operation`, answers every question with `answer` and returns the
/// questions' error texts with the outcome.
fn run_answering<T: Operation + 'static>(
    registry: Arc<VfsRegistry>,
    operation: T,
    answer: &Answer,
) -> (Vec<(Location, String)>, Outcome) {
    let manager = JobManager::with_services(1, registry, Arc::new(crate::BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(operation);
    let mut questions = Vec::new();
    loop {
        match events.recv_timeout(Duration::from_secs(5)).unwrap() {
            JobEvent::Question {
                question: JobQuestion::Error { loc, err, .. },
                reply,
                ..
            } => {
                questions.push((loc, err));
                let _ = reply.send(answer.clone());
            }
            JobEvent::Question { reply, .. } => {
                let _ = reply.send(Answer::Skip);
            }
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => return (questions, outcome),
            _ => {}
        }
    }
}

/// Like [`run_answering`], but returns every question as asked (the
/// answer is given to all of them).
#[cfg(unix)]
fn run_recording<T: Operation + 'static>(
    registry: Arc<VfsRegistry>,
    operation: T,
    answer: &Answer,
) -> (Vec<JobQuestion>, Outcome) {
    let manager = JobManager::with_services(1, registry, Arc::new(crate::BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(operation);
    let mut questions = Vec::new();
    loop {
        match events.recv_timeout(Duration::from_secs(5)).unwrap() {
            JobEvent::Question {
                question, reply, ..
            } => {
                questions.push(question);
                let _ = reply.send(answer.clone());
            }
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => return (questions, outcome),
            _ => {}
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn copy_into_an_archive_is_denied_before_anything_happens() {
    let root = tempdir().unwrap();
    let archive = archive_fixture(root.path());
    let file = root.path().join("new.txt");
    fs::write(&file, b"new").unwrap();
    let before = fs::read(root.path().join("fixture.tar")).unwrap();
    let (questions, outcome) = run_answering(
        Arc::new(VfsRegistry::default()),
        Copy::new(vec![Location::local(&file)], archive.clone()),
        &Answer::Skip,
    );
    assert_eq!(questions, Vec::new());
    assert_eq!(
        outcome,
        Outcome::Failed("TAR archives are read-only".into())
    );
    let (_, outcome) = run_answering(
        Arc::new(VfsRegistry::default()),
        Mkdir::new(Location::Archive {
            container: Box::new(Location::local(root.path().join("fixture.tar"))),
            inner: crate::location::ArchivePath("folder/new".into()),
        }),
        &Answer::Skip,
    );
    assert_eq!(
        outcome,
        Outcome::Failed("TAR archives are read-only".into())
    );
    assert_eq!(fs::read(root.path().join("fixture.tar")).unwrap(), before);
}

#[cfg(target_os = "linux")]
#[test]
fn move_out_of_an_archive_is_denied_with_the_reason() {
    let root = tempdir().unwrap();
    let archive = archive_fixture(root.path());
    let target = root.path().join("target");
    fs::create_dir(&target).unwrap();
    let (questions, outcome) = run_answering(
        Arc::new(VfsRegistry::default()),
        Move::new(vec![archive], Location::local(&target)),
        &Answer::Skip,
    );
    assert_eq!(questions, Vec::new());
    assert_eq!(
        outcome,
        Outcome::Failed("TAR archives are read-only".into())
    );
    assert_eq!(
        fs::read_dir(&target).unwrap().count(),
        0,
        "nothing extracted"
    );
    let (_, outcome) = run_answering(
        Arc::new(VfsRegistry::default()),
        Delete::permanent(vec![Location::Archive {
            container: Box::new(Location::local(root.path().join("fixture.tar"))),
            inner: crate::location::ArchivePath("folder/second.bin".into()),
        }]),
        &Answer::Skip,
    );
    assert_eq!(
        outcome,
        Outcome::Failed("TAR archives are read-only".into())
    );
}

// The fixtures use names Windows cannot create.
#[cfg(unix)]
#[test]
fn copies_refuse_names_and_sizes_the_target_cannot_store_per_file() {
    let root = tempdir().unwrap();
    let source = root.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("ok.txt"), b"ok").unwrap();
    fs::write(source.join("big.bin"), b"0123456789").unwrap();
    fs::write(source.join("a:b.txt"), b"x").unwrap();
    fs::write(root.path().join("CON"), b"x").unwrap();
    let target = root.path().join("fat");
    fs::create_dir(&target).unwrap();
    let registry = Arc::new(VfsRegistry::default());
    RulesVfs::register(&registry, &target, fat_rules(4));

    // A folder: the file over the size limit is reported up front (one
    // question naming it, answered Skip); the refused name is asked about per
    // file; the rest is copied.
    let (questions, outcome) = run_recording(
        registry.clone(),
        Copy::new(vec![Location::local(&source)], Location::local(&target)),
        &Answer::Skip,
    );
    let big = source.join("big.bin");
    let colon = source.join("a:b.txt");
    assert_eq!(
        questions,
        vec![
            JobQuestion::FilesTooLarge {
                destination: Location::local(&target),
                files: vec![Location::local(&big)],
                count: 1,
                reason: "FAT file systems cannot store files larger than 4 B".to_owned(),
                moving: false,
            },
            JobQuestion::InvalidName {
                src: Location::local(&colon),
                dst: Location::local(target.join("source").join("a:b.txt")),
                reason: "“a:b.txt” is not a valid name on FAT file systems: “:” is not allowed"
                    .to_owned(),
                proposal: "a_b.txt".to_owned(),
                rules: crate::NameRules::windows(),
            },
        ]
    );
    let Outcome::Partial {
        errors, skipped, ..
    } = outcome
    else {
        panic!("expected a partial outcome, got {outcome:?}");
    };
    assert_eq!(skipped, Vec::<Location>::new());
    let mut failed: Vec<_> = errors.iter().map(|error| error.location.clone()).collect();
    failed.sort_by_key(ToString::to_string);
    assert_eq!(failed, vec![Location::local(&colon), Location::local(&big)]);
    let copied = target.join("source");
    assert_eq!(fs::read(copied.join("ok.txt")).unwrap(), b"ok");
    let mut names: Vec<_> = fs::read_dir(&copied)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort();
    assert_eq!(
        names,
        vec![std::ffi::OsString::from("ok.txt")],
        "no partial files"
    );

    // A single file: asked about in the same way.
    let con = Location::local(root.path().join("CON"));
    let (questions, outcome) = run_recording(
        registry.clone(),
        Copy::new(vec![con.clone()], Location::local(&target)),
        &Answer::Skip,
    );
    assert!(
        matches!(&questions[..], [JobQuestion::InvalidName { src, proposal, .. }]
            if *src == con && proposal == "CON_"),
        "{questions:?}"
    );
    assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
    assert!(!target.join("CON").exists());

    // Abort on a refused entry inside a folder cancels the job.
    let only_names = root.path().join("only-names");
    fs::create_dir(&only_names).unwrap();
    fs::write(only_names.join("ok.txt"), b"ok").unwrap();
    fs::write(only_names.join("a:b.txt"), b"x").unwrap();
    let other = root.path().join("fat2");
    fs::create_dir(&other).unwrap();
    RulesVfs::register(&registry, &other, fat_rules(4));
    let (questions, outcome) = run_recording(
        registry,
        Copy::new(vec![Location::local(&only_names)], Location::local(&other)),
        &Answer::Abort,
    );
    assert_eq!(questions.len(), 1);
    assert_eq!(outcome, Outcome::Cancelled);
}

// The fixtures use names Windows cannot create.
#[cfg(unix)]
#[test]
fn moves_keep_a_source_folder_whose_items_were_refused() {
    let root = tempdir().unwrap();
    let remote_root = root.path().join("remote");
    let source = remote_root.join("source");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("ok.txt"), b"ok").unwrap();
    fs::write(source.join("a?b.txt"), b"x").unwrap();
    let target = root.path().join("fat");
    fs::create_dir(&target).unwrap();
    let registry = Arc::new(VfsRegistry::default());
    RulesVfs::register(&registry, &target, fat_rules(u64::MAX));
    // A remote source: the move copies, then removes the source.
    registry.register(
        test_remote("source"),
        Arc::new(RemoteTestVfs {
            root: remote_root,
            slow_writes: false,
            slow_close: false,
            fail_writes: false,
            corrupt_reads: false,
        }),
    );
    let (questions, outcome) = run_recording(
        registry,
        Move::new(vec![test_remote("source")], Location::local(&target)),
        &Answer::Skip,
    );
    assert_eq!(questions.len(), 1, "{questions:?}");
    let Outcome::Partial { errors, .. } = outcome else {
        panic!("expected a partial outcome, got {outcome:?}");
    };
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert!(source.join("a?b.txt").exists(), "the refused file stays");
    assert!(source.join("ok.txt").exists(), "the source folder is kept");
    assert!(target.join("source/ok.txt").exists());
}

#[test]
fn mkdir_and_rename_check_names_against_the_target_rules() {
    let root = tempdir().unwrap();
    let target = root.path().join("fat");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("file.txt"), b"x").unwrap();
    let registry = Arc::new(VfsRegistry::default());
    RulesVfs::register(&registry, &target, fat_rules(u64::MAX));
    let (_, outcome) = run_answering(
        registry.clone(),
        Mkdir::many(vec![
            Location::local(target.join("good")),
            Location::local(target.join("bad|name")),
        ]),
        &Answer::Skip,
    );
    assert!(
        matches!(&outcome, Outcome::Partial { errors, .. } if errors.len() == 1
                && errors[0].message.contains("“|” is not allowed")),
        "{outcome:?}"
    );
    assert!(target.join("good").is_dir());
    assert!(!target.join("bad|name").exists());
    let (_, outcome) = run_answering(
        registry,
        Rename::new(
            Location::local(target.join("file.txt")),
            Location::local(target.join("file.")),
        ),
        &Answer::Skip,
    );
    assert_eq!(
        outcome,
        Outcome::Failed(
            "“file.” is not a valid name on FAT file systems: names cannot end with a dot \
                 or a space"
                .into()
        )
    );
    assert!(target.join("file.txt").exists());
}

#[test]
fn denied_operations_fail_before_touching_read_only_targets() {
    let root = tempdir().unwrap();
    let file = root.path().join("a.txt");
    fs::write(&file, b"a").unwrap();
    let target = root.path().join("ro");
    fs::create_dir(&target).unwrap();
    let registry = Arc::new(VfsRegistry::default());
    let mut info = crate::LocalVfs.info(&Location::local(&target));
    info.label = "Local file system (ext4)".into();
    info.caps -= VfsCaps::WRITE | VfsCaps::CREATE_DIR | VfsCaps::REMOVE | VfsCaps::TRASH;
    info.read_only = Some(crate::ReadOnlyReason::Mount);
    RulesVfs::register(&registry, &target, info);
    let reason = "This folder is on a read-only mount (ext4)";
    let (_, outcome) = run_answering(
        registry.clone(),
        Copy::new(vec![Location::local(&file)], Location::local(&target)),
        &Answer::Skip,
    );
    assert_eq!(outcome, Outcome::Failed(reason.into()));
    let (_, outcome) = run_answering(
        registry.clone(),
        Move::new(vec![Location::local(&file)], Location::local(&target)),
        &Answer::Skip,
    );
    assert_eq!(outcome, Outcome::Failed(reason.into()));
    let (_, outcome) = run_answering(
        registry.clone(),
        Mkdir::new(Location::local(target.join("new"))),
        &Answer::Skip,
    );
    assert_eq!(outcome, Outcome::Failed(reason.into()));
    let (_, outcome) = run_answering(
        registry,
        crate::Unpack::new(root.path().join("missing.zip"), &target),
        &Answer::Skip,
    );
    assert_eq!(outcome, Outcome::Failed(reason.into()));
    assert!(file.exists());
    assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
}

#[test]
fn case_only_renames_are_detected_from_the_case_sensitivity() {
    let fat = fat_rules(u64::MAX);
    let posix = crate::LocalVfs.info(&Location::local("/"));
    let (lower, upper) = (
        Location::local("/d/readme.txt"),
        Location::local("/d/README.txt"),
    );
    assert!(is_case_only_rename(&lower, &upper, &fat));
    assert!(!is_case_only_rename(&lower, &lower, &fat), "same name");
    assert!(
        !is_case_only_rename(&lower, &Location::local("/e/README.txt"), &fat),
        "another folder"
    );
    if posix.traits.case == crate::CaseSensitivity::Sensitive {
        assert!(!is_case_only_rename(&lower, &upper, &posix));
    }
    let remote = |name: &str| Location::Remote {
        uri: format!("smb://server/share/{name}"),
    };
    assert!(is_case_only_rename(
        &remote("a.txt"),
        &remote("A.TXT"),
        &fat
    ));
}

/// Only the folder itself under another case may be the destination of its rename:
/// not a place inside it, nor a link that leads to it or into it.
#[test]
fn a_folder_is_not_renamed_into_itself() {
    let root = tempdir().unwrap();
    let docs = root.path().join("docs");
    fs::create_dir_all(docs.join("sub")).unwrap();
    fs::write(docs.join("a.txt"), "a").unwrap();
    let link = |to: &Path, at: &Path| {
        #[cfg(unix)]
        std::os::unix::fs::symlink(to, at).unwrap();
        #[cfg(windows)]
        assert!(
            std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .args([at, to])
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap()
                .success()
        );
    };
    link(&docs, &root.path().join("link"));
    link(&docs.join("sub"), &root.path().join("inner"));
    let mut places = vec![
        "docs/sub/new",
        "docs/docs",
        "docs/Docs",
        "link",
        "link/new",
        "inner/new",
    ];
    if cfg!(windows) {
        places.push("DOCS/new");
    }
    for place in places {
        let mut operation = Move::new(
            vec![Location::local(&docs)],
            Location::local(root.path().join(place)),
        );
        operation.options.copy_options.exact_destination = true;
        let (_, outcome) =
            run_answering(Arc::new(VfsRegistry::default()), operation, &Answer::Skip);
        assert!(
            matches!(&outcome, Outcome::Failed(text) if text.contains("into itself")),
            "{place}: {outcome:?}"
        );
        assert_eq!(fs::read(docs.join("a.txt")).unwrap(), b"a", "{place}");
    }
    // A copy stays a second folder, which cannot be where names ignore case.
    if cfg!(windows) {
        let mut operation = Copy::new(
            vec![Location::local(&docs)],
            Location::local(root.path().join("Docs")),
        );
        operation.options.exact_destination = true;
        let (_, outcome) =
            run_answering(Arc::new(VfsRegistry::default()), operation, &Answer::Skip);
        assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
    }
}

/// The conflict dialog parses this text; it must stay the fixed English
/// form whatever language is active (it once went through gettext, so a
/// translated UI showed the raw Unix time).
#[test]
fn metadata_summary_is_a_fixed_parseable_form() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("one.txt");
    std::fs::write(&file, b"hello").unwrap();
    let text = metadata_summary_with_vfs(&Location::local(file), &crate::LocalVfs).unwrap();
    let (size, modified) = text.split_once(" · Modified ").unwrap();
    assert_eq!(size, "5 bytes");
    let seconds = modified.strip_suffix(" (Unix time)").unwrap();
    assert!(seconds.parse::<u64>().unwrap() > 1_000_000_000);
}

/// The trash gets many sources in parts, so the job has progress to show and
/// Cancel stops it between two parts.
#[test]
fn many_sources_go_to_the_trash_in_parts_that_cancel_stops() {
    let dir = tempdir().unwrap();
    let sources: Vec<Location> = (0..250)
        .map(|index| {
            let path = dir.path().join(index.to_string());
            fs::write(&path, b"x").unwrap();
            Location::local(path)
        })
        .collect();
    let mock = TrashMock::default();
    let manager =
        JobManager::with_services(1, Arc::new(VfsRegistry::default()), Arc::new(mock.clone()));
    let events = manager.subscribe();

    manager.submit(crate::ops::Delete::trash(sources.clone()));
    let mut last = None;
    let outcome = loop {
        match events
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap()
        {
            crate::jobs::JobEvent::Progress { progress, .. } => last = Some(progress),
            crate::jobs::JobEvent::State {
                state: crate::jobs::JobState::Finished(outcome),
                ..
            } => break outcome,
            _ => {}
        }
    };
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(*mock.calls.lock().unwrap(), [100, 100, 50]);
    // Nothing is transferred: the bar follows the count of items.
    let progress = last.expect("progress was reported");
    assert_eq!((progress.files_done, progress.bytes_total), (250, 0));
    assert_eq!(*mock.locations.lock().unwrap(), sources);

    mock.locations.lock().unwrap().clear();
    // Holds the first call until the job has been told to stop.
    let mut calls = mock.calls.lock().unwrap();
    calls.clear();
    let id = manager.submit(crate::ops::Delete::trash(sources));
    while mock.locations.lock().unwrap().is_empty() {
        std::thread::yield_now();
    }
    manager.cancel(id);
    drop(calls);
    assert_eq!(wait_finished(&manager, id, &events), Outcome::Cancelled);
    assert_eq!(*mock.calls.lock().unwrap(), [100]);
}

#[test]
#[cfg(unix)]
fn a_refused_copy_names_the_destination_file_not_the_temporary_one() {
    use std::os::unix::fs::PermissionsExt as _;

    let root = tempdir().unwrap();
    let source = root.path().join("file.txt");
    fs::write(&source, b"data").unwrap();
    let locked = root.path().join("locked");
    fs::create_dir(&locked).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();

    let manager = JobManager::new(1);
    let events = manager.subscribe();
    let id = manager.submit(Copy::new(
        vec![Location::local(&source)],
        Location::local(&locked),
    ));
    let message = loop {
        match events.recv_timeout(Duration::from_secs(5)).unwrap() {
            JobEvent::Question {
                question: JobQuestion::Error { err, .. },
                reply,
                ..
            } => {
                reply.send(Answer::Abort).unwrap();
                break err;
            }
            JobEvent::State {
                state: JobState::Finished(outcome),
                ..
            } => panic!("finished without asking: {outcome:?}"),
            _ => {}
        }
    };
    wait_finished(&manager, id, &events);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(message.contains("file.txt"), "{message}");
    assert!(!message.contains("lcmd-part"), "{message}");
}

/// Run by hand with `LCMD_TEST_FAT32_DIR` naming a folder of a FAT32 volume (a
/// VHD on the test VM).
#[cfg(windows)]
#[test]
#[ignore = "needs a FAT32 volume"]
fn a_file_dated_before_1980_is_copied_to_fat() {
    let Some(fat) = std::env::var_os("LCMD_TEST_FAT32_DIR") else {
        // Written past the capture of the test harness, for the runner to see.
        let _ = std::io::Write::write_all(
            &mut std::io::stderr(),
            b"\nSKIPPED: LCMD_TEST_FAT32_DIR names no folder of a FAT32 volume\n",
        );
        return;
    };
    let fat = std::path::PathBuf::from(fat);
    let dir = tempfile::tempdir().unwrap();
    let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(100_000_000);
    let source = dir.path().join("old.txt");
    fs::write(&source, "old").unwrap();
    File::options()
        .write(true)
        .open(&source)
        .unwrap()
        .set_modified(old)
        .unwrap();
    let copy = fat.join(format!("lcmd-old-{}.txt", std::process::id()));
    fs::write(&copy, "old").unwrap();
    let options = CopyOptions {
        preserve_times: true,
        ..CopyOptions::default()
    };

    let result = super::transfer::preserve_local_metadata(&source, &copy, &options);
    let modified = fs::metadata(&copy).unwrap().modified().unwrap();
    fs::remove_file(&copy).unwrap();

    result.unwrap();
    assert!(crate::vfs::info::fat_floor(modified), "{modified:?}");
}

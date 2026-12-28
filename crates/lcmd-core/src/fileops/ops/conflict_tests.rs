//! The answers of the "already exists" question beyond the basic ones: the
//! size rules, renaming the existing file and resuming a partial copy, for
//! copy and move, with the question (and "Apply to all") and with a policy.

use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

use tempfile::tempdir;

use super::CopyOptions;
use super::conflict::{Compared, same_size_and_time};
use super::copy::Copy;
use super::move_op::Move;
use crate::jobs::{
    Answer, ConflictOffers, ConflictPolicy, JobEvent, JobManager, JobQuestion, JobState, Operation,
    Outcome,
};
use crate::{Location, Mask};

/// Runs `operation`; `answer` replies to every question and sees it.
fn run(
    operation: impl Operation + 'static,
    mut answer: impl FnMut(&JobQuestion) -> Answer,
) -> Outcome {
    let manager = JobManager::new(1);
    let events = manager.subscribe();
    let id = manager.submit(operation);
    loop {
        // A move writes its copies to the disk before the sources go, which
        // takes long on a busy disk.
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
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

fn no_question(question: &JobQuestion) -> Answer {
    panic!("unexpected question {question:?}");
}

fn copy_one(source: &Path, destination: &Path, options: CopyOptions) -> Copy {
    Copy::with_options(
        vec![Location::local(source)],
        Location::local(destination),
        options,
    )
}

fn policy(policy: ConflictPolicy) -> CopyOptions {
    CopyOptions {
        conflict_policy: policy,
        ..CopyOptions::default()
    }
}

fn skipped(source: &Path) -> Outcome {
    Outcome::Partial {
        errors: Vec::new(),
        skipped: vec![Location::local(source)],
        links: crate::jobs::LeftOutLinks::default(),
    }
}

/// The offers of the conflict question a copy of `source` onto `target` asks.
fn offers_of(source: &Path, target: &Path) -> ConflictOffers {
    let mut seen = None;
    run(
        copy_one(source, target, CopyOptions::default()),
        |question| {
            let JobQuestion::Conflict { offers, .. } = question else {
                panic!("unexpected question {question:?}");
            };
            seen = Some(*offers);
            Answer::Skip
        },
    );
    seen.expect("a conflict question")
}

#[test]
fn policies_and_answers_of_the_new_rules_are_understood() {
    for (value, policy) in [
        ("overwrite_smaller", ConflictPolicy::OverwriteSmaller),
        ("overwrite_larger", ConflictPolicy::OverwriteLarger),
        ("rename_existing", ConflictPolicy::RenameExisting),
        ("overwrite_older", ConflictPolicy::OverwriteOlder),
        // The values Preferences wrote before stay as they were.
        ("replace", ConflictPolicy::Overwrite),
        ("rename", ConflictPolicy::AutoRename),
        ("skip", ConflictPolicy::Skip),
        ("ask", ConflictPolicy::Ask),
    ] {
        assert_eq!(ConflictPolicy::parse(value), policy, "{value}");
    }
    assert_eq!(ConflictPolicy::Ask.answer(), None);
    assert_eq!(
        ConflictPolicy::OverwriteSmaller.answer(),
        Some(Answer::OverwriteSmaller)
    );
    assert_eq!(
        ConflictPolicy::RenameExisting.answer(),
        Some(Answer::RenameExisting(String::new()))
    );
    // A job that offers only the basic answers keeps what is there.
    assert_eq!(Answer::OverwriteLarger.plain(), Answer::Skip);
    assert_eq!(Answer::Resume.plain(), Answer::Skip);
    assert_eq!(
        Answer::RenameExisting("x".into()).plain(),
        Answer::Rename("x".into())
    );
}

/// Source 5 bytes; the target is bigger, smaller or equal.
const TARGETS: [(&[u8], bool, bool); 3] = [
    // (target, replaced if smaller, replaced if larger)
    (b"123456789", false, true),
    (b"12", true, false),
    (b"older", false, false),
];

#[test]
fn size_answers_replace_only_when_the_rule_holds() {
    for (target_bytes, if_smaller, if_larger) in TARGETS {
        for (answer, replaced) in [
            (Answer::OverwriteSmaller, if_smaller),
            (Answer::OverwriteLarger, if_larger),
        ] {
            let root = tempdir().unwrap();
            let source = root.path().join("source.txt");
            let target = root.path().join("target.txt");
            fs::write(&source, b"fresh").unwrap();
            fs::write(&target, target_bytes).unwrap();
            let outcome = run(copy_one(&source, &target, CopyOptions::default()), |_| {
                answer.clone()
            });
            let case = format!("{answer:?} onto {} bytes", target_bytes.len());
            if replaced {
                assert_eq!(outcome, Outcome::Ok, "{case}");
                assert_eq!(fs::read(&target).unwrap(), b"fresh", "{case}");
            } else {
                assert_eq!(outcome, skipped(&source), "{case}");
                assert_eq!(fs::read(&target).unwrap(), target_bytes, "{case}");
            }
        }
    }
}

#[test]
fn size_policies_decide_without_asking() {
    for (target_bytes, if_smaller, if_larger) in TARGETS {
        for (rule, replaced) in [
            (ConflictPolicy::OverwriteSmaller, if_smaller),
            (ConflictPolicy::OverwriteLarger, if_larger),
        ] {
            let root = tempdir().unwrap();
            let source = root.path().join("source.txt");
            let target = root.path().join("target.txt");
            fs::write(&source, b"fresh").unwrap();
            fs::write(&target, target_bytes).unwrap();
            let outcome = run(copy_one(&source, &target, policy(rule)), no_question);
            let expected: &[u8] = if replaced { b"fresh" } else { target_bytes };
            assert_eq!(fs::read(&target).unwrap(), expected, "{rule:?}");
            assert_eq!(outcome.is_success(), replaced, "{rule:?}");
        }
    }
}

#[test]
fn size_answers_work_for_moves_and_masked_copies() {
    for answer in [Answer::OverwriteSmaller, Answer::OverwriteLarger] {
        let replaced = answer == Answer::OverwriteSmaller;
        let root = tempdir().unwrap();
        let source = root.path().join("source.txt");
        let target = root.path().join("target.txt");
        fs::write(&source, b"fresh").unwrap();
        fs::write(&target, b"12").unwrap();
        let outcome = run(
            Move::new(vec![Location::local(&source)], Location::local(&target)),
            |_| answer.clone(),
        );
        assert_eq!(source.exists(), !replaced, "{answer:?}: move");
        assert_eq!(outcome.is_success(), replaced, "{answer:?}: move");
        assert_eq!(
            fs::read(&target).unwrap(),
            if replaced { &b"fresh"[..] } else { b"12" }
        );

        let folder = root.path().join("folder");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("a.txt"), b"fresh").unwrap();
        let destination = root.path().join("destination");
        fs::create_dir(&destination).unwrap();
        fs::write(destination.join("a.txt"), b"12").unwrap();
        let options = CopyOptions {
            mask: Some(Mask::parse("*.txt").unwrap()),
            ..CopyOptions::default()
        };
        run(
            Copy::with_options(
                vec![Location::local(folder.join("a.txt"))],
                Location::local(&destination),
                options,
            ),
            |_| answer.clone(),
        );
        assert_eq!(
            fs::read(destination.join("a.txt")).unwrap(),
            if replaced { &b"fresh"[..] } else { b"12" },
            "{answer:?}: masked copy"
        );
    }
}

#[test]
fn folders_are_not_compared_by_size() {
    let root = tempdir().unwrap();
    let source = root.path().join("source");
    let target = root.path().join("target");
    fs::create_dir_all(&source).unwrap();
    fs::create_dir_all(&target).unwrap();
    fs::write(source.join("new.txt"), b"new").unwrap();
    let outcome = run(
        Copy::with_options(
            vec![Location::local(&source)],
            Location::local(root.path().join("other")),
            CopyOptions::default(),
        ),
        no_question,
    );
    assert_eq!(outcome, Outcome::Ok);
    // `other` did not exist; now copy `source` into `target`, which holds a
    // folder of the same name: merged, whatever the sizes.
    fs::create_dir_all(target.join("source")).unwrap();
    let outcome = run(copy_one(&source, &target, CopyOptions::default()), |_| {
        Answer::OverwriteLarger
    });
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(fs::read(target.join("source/new.txt")).unwrap(), b"new");
}

#[test]
fn apply_to_all_remembers_a_size_answer() {
    let root = tempdir().unwrap();
    let from = root.path().join("from");
    let to = root.path().join("to");
    fs::create_dir_all(&from).unwrap();
    fs::create_dir_all(&to).unwrap();
    // `big` is larger than the file at the destination, `small` smaller.
    fs::write(from.join("big.txt"), b"123456").unwrap();
    fs::write(to.join("big.txt"), b"12").unwrap();
    fs::write(from.join("small.txt"), b"12").unwrap();
    fs::write(to.join("small.txt"), b"123456").unwrap();
    let mut questions = 0;
    let outcome = run(
        Copy::new(
            vec![
                Location::local(from.join("big.txt")),
                Location::local(from.join("small.txt")),
            ],
            Location::local(&to),
        ),
        |_| {
            questions += 1;
            Answer::ApplyToAll(Box::new(Answer::OverwriteSmaller))
        },
    );
    assert_eq!(questions, 1);
    assert_eq!(fs::read(to.join("big.txt")).unwrap(), b"123456");
    assert_eq!(fs::read(to.join("small.txt")).unwrap(), b"123456");
    assert_eq!(outcome, skipped(&from.join("small.txt")));
}

#[test]
fn rename_existing_keeps_both_files_with_the_old_one_renamed() {
    let root = tempdir().unwrap();
    let source = root.path().join("src/report.txt");
    fs::create_dir_all(source.parent().unwrap()).unwrap();
    let target = root.path().join("dst");
    fs::create_dir(&target).unwrap();
    fs::write(&source, b"new").unwrap();
    fs::write(target.join("report.txt"), b"old").unwrap();
    let outcome = run(copy_one(&source, &target, CopyOptions::default()), |_| {
        Answer::RenameExisting(String::new())
    });
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(fs::read(target.join("report.txt")).unwrap(), b"new");
    assert_eq!(fs::read(target.join("report (2).txt")).unwrap(), b"old");

    // A typed name; the next free automatic name skips the taken one.
    fs::write(&source, b"newer").unwrap();
    let outcome = run(copy_one(&source, &target, CopyOptions::default()), |_| {
        Answer::RenameExisting("keep.txt".into())
    });
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(fs::read(target.join("keep.txt")).unwrap(), b"new");
    assert_eq!(fs::read(target.join("report.txt")).unwrap(), b"newer");
    fs::write(&source, b"newest").unwrap();
    run(
        copy_one(&source, &target, policy(ConflictPolicy::RenameExisting)),
        no_question,
    );
    assert_eq!(fs::read(target.join("report (3).txt")).unwrap(), b"newer");
    assert_eq!(fs::read(target.join("report.txt")).unwrap(), b"newest");
}

#[test]
fn rename_existing_to_a_taken_name_changes_nothing() {
    let root = tempdir().unwrap();
    let source = root.path().join("source.txt");
    let target = root.path().join("dst");
    fs::create_dir(&target).unwrap();
    fs::write(&source, b"new").unwrap();
    fs::write(target.join("source.txt"), b"old").unwrap();
    fs::write(target.join("taken.txt"), b"other").unwrap();
    let outcome = run(copy_one(&source, &target, CopyOptions::default()), |_| {
        Answer::RenameExisting("taken.txt".into())
    });
    assert!(matches!(outcome, Outcome::Partial { ref errors, .. } if errors.len() == 1));
    assert_eq!(fs::read(target.join("source.txt")).unwrap(), b"old");
    assert_eq!(fs::read(target.join("taken.txt")).unwrap(), b"other");
}

/// The name typed for "Rename" is another file's: neither is written over.
#[test]
fn rename_to_a_taken_name_changes_nothing() {
    for job in ["copy", "move", "masked"] {
        let root = tempdir().unwrap();
        let source = root.path().join("source.txt");
        let target = root.path().join("dst");
        fs::create_dir(&target).unwrap();
        fs::write(&source, b"new").unwrap();
        fs::write(target.join("source.txt"), b"old").unwrap();
        fs::write(target.join("taken.txt"), b"other").unwrap();
        let answer = |_: &JobQuestion| Answer::Rename("taken.txt".into());
        let (sources, to) = (vec![Location::local(&source)], Location::local(&target));
        let outcome = match job {
            "move" => run(Move::new(sources, to), answer),
            "copy" => run(Copy::new(sources, to), answer),
            _ => {
                let options = CopyOptions {
                    mask: Some(Mask::parse("*.txt").unwrap()),
                    ..CopyOptions::default()
                };
                run(Copy::with_options(sources, to, options), answer)
            }
        };
        assert!(
            matches!(outcome, Outcome::Partial { ref errors, .. } if errors.len() == 1),
            "{job}: {outcome:?}"
        );
        assert_eq!(fs::read(&source).unwrap(), b"new", "{job}");
        assert_eq!(fs::read(target.join("source.txt")).unwrap(), b"old");
        assert_eq!(
            fs::read(target.join("taken.txt")).unwrap(),
            b"other",
            "{job}"
        );
    }
}

#[test]
fn rename_existing_applies_to_moves_and_folders() {
    let root = tempdir().unwrap();
    let source = root.path().join("folder");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("new.txt"), b"new").unwrap();
    let target = root.path().join("dst");
    fs::create_dir_all(target.join("folder")).unwrap();
    fs::write(target.join("folder/old.txt"), b"old").unwrap();
    let outcome = run(
        Move::new(vec![Location::local(&source)], Location::local(&target)),
        |_| Answer::RenameExisting(String::new()),
    );
    assert_eq!(outcome, Outcome::Ok);
    assert!(!source.exists());
    assert_eq!(fs::read(target.join("folder/new.txt")).unwrap(), b"new");
    assert!(!target.join("folder/old.txt").exists());
    assert_eq!(fs::read(target.join("folder (2)/old.txt")).unwrap(), b"old");
}

/// A source of `len` bytes that are not the same all through, and a target
/// holding its first `kept` bytes.
fn partial(root: &Path, len: usize, kept: usize) -> (std::path::PathBuf, std::path::PathBuf) {
    let data: Vec<u8> = (0..len)
        .map(|index| u8::try_from(index % 251).unwrap())
        .collect();
    let source = root.join("source.bin");
    let target = root.join("dst");
    fs::create_dir(&target).unwrap();
    fs::write(&source, &data).unwrap();
    fs::write(target.join("source.bin"), &data[..kept]).unwrap();
    (source, target)
}

#[test]
fn resume_continues_a_truncated_copy() {
    for verify in [false, true] {
        let root = tempdir().unwrap();
        let (source, target) = partial(root.path(), 3 * 1024 * 1024 + 17, 1_500_000);
        let mut seen = None;
        let options = CopyOptions {
            verify,
            buffer_size: 64 * 1024,
            ..CopyOptions::default()
        };
        let outcome = run(copy_one(&source, &target, options), |question| {
            let JobQuestion::Conflict { offers, .. } = question else {
                panic!("unexpected question {question:?}");
            };
            seen = Some(*offers);
            Answer::Resume
        });
        assert_eq!(outcome, Outcome::Ok, "verify={verify}");
        assert!(seen.unwrap().resume);
        assert_eq!(
            fs::read(target.join("source.bin")).unwrap(),
            fs::read(&source).unwrap(),
            "verify={verify}"
        );
        // The times are those of the source, as after a normal copy.
        assert_eq!(
            fs::metadata(target.join("source.bin"))
                .unwrap()
                .modified()
                .unwrap(),
            fs::metadata(&source).unwrap().modified().unwrap()
        );
    }
}

#[test]
fn resume_moves_the_file_when_it_is_done() {
    let root = tempdir().unwrap();
    let (source, target) = partial(root.path(), 200_000, 70_000);
    let outcome = run(
        Move::new(vec![Location::local(&source)], Location::local(&target)),
        |_| Answer::Resume,
    );
    assert_eq!(outcome, Outcome::Ok);
    assert!(!source.exists());
    assert_eq!(
        fs::metadata(target.join("source.bin")).unwrap().len(),
        200_000
    );
}

#[test]
fn resume_is_offered_only_for_a_smaller_file() {
    let root = tempdir().unwrap();
    let (source, target) = partial(root.path(), 100_000, 40_000);
    assert!(offers_of(&source, &target).resume);
    // The size rules and renaming are always offered.
    let offers = offers_of(&source, &target);
    assert!(offers.sizes && offers.rename_existing);
    // Equal, larger, or empty: not a partial copy.
    for kept in [100_000, 0] {
        let data = fs::read(&source).unwrap();
        fs::write(target.join("source.bin"), &data[..kept]).unwrap();
        assert!(!offers_of(&source, &target).resume, "{kept} bytes");
    }
    fs::write(target.join("source.bin"), vec![0u8; 150_000]).unwrap();
    assert!(!offers_of(&source, &target).resume);
    // A folder is no partial copy: nothing replaces it at all.
    fs::remove_file(target.join("source.bin")).unwrap();
    fs::create_dir(target.join("source.bin")).unwrap();
    let outcome = run(
        copy_one(&source, &target, CopyOptions::default()),
        |question| {
            assert!(
                matches!(question, JobQuestion::NameTaken { .. }),
                "{question:?}"
            );
            Answer::Skip
        },
    );
    assert_eq!(outcome, skipped(&source));
}

#[test]
fn resume_of_a_different_file_is_refused_and_overwrite_is_offered() {
    for follow_up in [Answer::Overwrite, Answer::Skip, Answer::Abort] {
        let root = tempdir().unwrap();
        let (source, target) = partial(root.path(), 100_000, 40_000);
        // Same size as a partial copy, but other bytes.
        fs::write(target.join("source.bin"), vec![7u8; 40_000]).unwrap();
        let mut not_partial = 0;
        let outcome = run(
            copy_one(&source, &target, CopyOptions::default()),
            |question| match question {
                JobQuestion::Conflict { .. } => Answer::Resume,
                JobQuestion::NotPartialCopy { .. } => {
                    not_partial += 1;
                    follow_up.clone()
                }
                other => panic!("unexpected question {other:?}"),
            },
        );
        assert_eq!(not_partial, 1, "{follow_up:?}");
        let result = fs::read(target.join("source.bin")).unwrap();
        match follow_up {
            Answer::Overwrite => {
                assert_eq!(outcome, Outcome::Ok);
                assert_eq!(result, fs::read(&source).unwrap());
            }
            Answer::Skip => {
                assert_eq!(outcome, skipped(&source));
                assert_eq!(result, vec![7u8; 40_000]);
            }
            _ => {
                assert_eq!(outcome, Outcome::Cancelled);
                assert_eq!(result, vec![7u8; 40_000]);
            }
        }
    }
}

#[test]
fn resume_refuses_a_target_that_differs_only_near_its_end() {
    let root = tempdir().unwrap();
    let (source, target) = partial(root.path(), 100_000, 40_000);
    let mut bytes = fs::read(target.join("source.bin")).unwrap();
    *bytes.last_mut().unwrap() ^= 0xFF;
    fs::write(target.join("source.bin"), &bytes).unwrap();
    let mut refused = false;
    run(
        copy_one(&source, &target, CopyOptions::default()),
        |question| match question {
            JobQuestion::Conflict { .. } => Answer::Resume,
            JobQuestion::NotPartialCopy { .. } => {
                refused = true;
                Answer::Skip
            }
            other => panic!("unexpected question {other:?}"),
        },
    );
    assert!(refused);
    assert_eq!(fs::read(target.join("source.bin")).unwrap(), bytes);
}

#[test]
fn resume_with_apply_to_all_asks_again_where_it_does_not_apply() {
    let root = tempdir().unwrap();
    let from = root.path().join("from");
    let to = root.path().join("to");
    fs::create_dir_all(&from).unwrap();
    fs::create_dir_all(&to).unwrap();
    let data: Vec<u8> = (0..50_000u32).map(|index| (index % 200) as u8).collect();
    fs::write(from.join("a.bin"), &data).unwrap();
    fs::write(to.join("a.bin"), &data[..20_000]).unwrap();
    fs::write(from.join("b.bin"), &data).unwrap();
    fs::write(to.join("b.bin"), &data).unwrap();
    let mut conflicts = 0;
    let mut refused = 0;
    let outcome = run(
        Copy::new(
            vec![
                Location::local(from.join("a.bin")),
                Location::local(from.join("b.bin")),
            ],
            Location::local(&to),
        ),
        |question| match question {
            JobQuestion::Conflict { .. } => {
                conflicts += 1;
                Answer::ApplyToAll(Box::new(Answer::Resume))
            }
            JobQuestion::NotPartialCopy { .. } => {
                refused += 1;
                Answer::Skip
            }
            other => panic!("unexpected question {other:?}"),
        },
    );
    assert_eq!((conflicts, refused), (1, 1));
    assert_eq!(fs::read(to.join("a.bin")).unwrap(), data);
    assert_eq!(outcome, skipped(&from.join("b.bin")));
}

#[test]
fn not_a_partial_copy_can_be_answered_for_all() {
    for overwrite in [false, true] {
        let root = tempdir().unwrap();
        let from = root.path().join("from");
        let to = root.path().join("to");
        fs::create_dir_all(&from).unwrap();
        fs::create_dir_all(&to).unwrap();
        for name in ["a.bin", "b.bin"] {
            fs::write(from.join(name), b"0123456789").unwrap();
            fs::write(to.join(name), b"xyz").unwrap();
        }
        let mut refused = 0;
        run(
            Copy::new(
                vec![
                    Location::local(from.join("a.bin")),
                    Location::local(from.join("b.bin")),
                ],
                Location::local(&to),
            ),
            |question| match question {
                JobQuestion::Conflict { .. } => Answer::ApplyToAll(Box::new(Answer::Resume)),
                JobQuestion::NotPartialCopy { .. } => {
                    refused += 1;
                    Answer::ApplyToAll(Box::new(if overwrite {
                        Answer::Overwrite
                    } else {
                        Answer::Skip
                    }))
                }
                other => panic!("unexpected question {other:?}"),
            },
        );
        assert_eq!(refused, 1, "overwrite {overwrite}");
        let expected: &[u8] = if overwrite { b"0123456789" } else { b"xyz" };
        for name in ["a.bin", "b.bin"] {
            assert_eq!(fs::read(to.join(name)).unwrap(), expected, "{name}");
        }
    }
}

#[test]
fn local_files_append_after_the_kept_bytes() {
    use crate::Vfs;
    use std::io::Write;

    let root = tempdir().unwrap();
    let file = root.path().join("partial.bin");
    fs::write(&file, b"0123456789").unwrap();
    let vfs = crate::LocalVfs;
    let location = Location::local(&file);
    assert!(vfs.supports_append(&location));
    let mut writer = vfs.open_append(&location, 4).unwrap();
    writer.write_all(b"abc").unwrap();
    writer.flush().unwrap();
    drop(writer);
    // Anything after the offset is cut; the first bytes stay.
    assert_eq!(fs::read(&file).unwrap(), b"0123abc");
    assert!(!vfs.supports_append(&Location::Remote {
        uri: "smb://host/share/file".into()
    }));
    assert!(
        vfs.open_append(&Location::local(root.path().join("none")), 0)
            .is_err()
    );
}

/// A time that is not known does not make a file newer.
#[test]
fn an_unknown_time_is_never_newer() {
    use super::conflict::{Compared, rule_allows};
    use std::time::SystemTime;
    let file = |modified| Compared {
        is_dir: false,
        size: Some(1),
        modified,
    };
    let (old, new) = (
        Some(SystemTime::UNIX_EPOCH),
        Some(SystemTime::UNIX_EPOCH + Duration::from_secs(9)),
    );
    for (source, target, allowed) in [
        (new, old, true),
        (old, new, false),
        (None, old, false),
        (new, None, false),
        (None, None, false),
    ] {
        assert_eq!(
            rule_allows(&Answer::OverwriteOlder, &file(source), &file(target)),
            allowed,
            "{source:?} onto {target:?}"
        );
    }
}

#[test]
fn a_member_without_a_time_replaces_nothing_as_newer() {
    for mask in [None, Some("*")] {
        let root = tempdir().unwrap();
        let archive = root.path().join("a.zip");
        fs::write(
            &archive,
            super::archive::undated_zip(&["file", "folder/in", "folder/new"]),
        )
        .unwrap();
        let member = |inner: &str| Location::Archive {
            container: Box::new(Location::local(&archive)),
            inner: crate::location::ArchivePath(inner.into()),
        };
        let target = root.path().join("out");
        fs::create_dir_all(target.join("folder")).unwrap();
        for name in ["file", "folder/in"] {
            fs::write(target.join(name), "mine").unwrap();
        }
        let options = CopyOptions {
            mask: mask.map(|mask| Mask::parse(mask).unwrap()),
            ..policy(ConflictPolicy::OverwriteOlder)
        };
        let copy = Copy::with_options(
            vec![member("file"), member("folder")],
            Location::local(&target),
            options,
        );
        let outcome = run(copy, no_question);
        let Outcome::Partial {
            errors, skipped, ..
        } = outcome
        else {
            panic!("{outcome:?}");
        };
        assert_eq!(errors, []);
        assert_eq!(skipped, [member("file"), member("folder/in")], "{mask:?}");
        for (name, expected) in [
            ("file", "mine"),
            ("folder/in", "mine"),
            ("folder/new", "from the archive"),
        ] {
            assert_eq!(fs::read_to_string(target.join(name)).unwrap(), expected);
        }
    }
}

/// 2024-01-01 00:00:00 UTC.
const THEN: Duration = Duration::from_hours(473_352);

/// Writes `path` with its modification time `later` seconds after [`THEN`].
fn write_at(path: &Path, contents: &str, later: u64) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH + THEN + Duration::from_secs(later))
        .unwrap();
}

/// `source/` and `target/` with a file of the same size and time (`same`),
/// one of another size (`size`) and one of another time (`time`). The
/// contents differ in all: they are never read.
fn mixed_folders(root: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let (source, target) = (root.join("source"), root.join("target"));
    for (name, new, old, later) in [
        ("same", "new", "old", 0),
        ("size", "longer", "old", 0),
        ("time", "new", "old", 5),
    ] {
        write_at(&source.join(name), new, later);
        write_at(&target.join(name), old, 0);
    }
    (source, target)
}

fn locations(paths: &[std::path::PathBuf]) -> Vec<Location> {
    paths.iter().map(Location::local).collect()
}

fn contents(folder: &Path, names: [&str; 3]) -> [String; 3] {
    names.map(|name| fs::read_to_string(folder.join(name)).unwrap())
}

/// The name of what is asked about, and whether the choice is offered.
fn asked(question: &JobQuestion) -> (String, bool) {
    let JobQuestion::Conflict { src, offers, .. } = question else {
        panic!("unexpected question {question:?}");
    };
    let Location::Local(path) = src else {
        panic!("unexpected source {src:?}");
    };
    (
        path.file_name().unwrap().to_string_lossy().into_owned(),
        offers.same.is_some(),
    )
}

#[test]
fn the_same_size_and_time_means_both_known_and_within_the_resolution() {
    let at = |later: u64| Some(SystemTime::UNIX_EPOCH + THEN + Duration::from_millis(later));
    let file = |size, modified| Compared {
        is_dir: false,
        size,
        modified,
    };
    let same = |new: Compared, old: Compared, resolution| {
        same_size_and_time(&new, &old, || Duration::from_millis(resolution))
    };
    assert!(same(file(Some(3), at(0)), file(Some(3), at(0)), 0));
    assert!(!same(file(Some(3), at(0)), file(Some(4), at(0)), 0));
    assert!(!same(file(Some(3), at(0)), file(Some(3), at(1)), 0));
    // FAT stores two seconds, either side of the other.
    assert!(same(file(Some(3), at(1999)), file(Some(3), at(0)), 2000));
    assert!(same(file(Some(3), at(0)), file(Some(3), at(2000)), 2000));
    assert!(!same(file(Some(3), at(0)), file(Some(3), at(2001)), 2000));
    // What is not known is not the same, even on both sides.
    assert!(!same(file(None, at(0)), file(None, at(0)), 2000));
    assert!(!same(file(Some(3), None), file(Some(3), None), 2000));
    assert!(!same(file(Some(3), at(0)), file(Some(3), None), 2000));
    let folder = Compared {
        is_dir: true,
        size: Some(3),
        modified: at(0),
    };
    assert!(!same(folder, file(Some(3), at(0)), 0));
}

#[test]
fn the_policy_skips_the_same_files_and_asks_about_the_others() {
    assert_eq!(ConflictPolicy::parse("skip_same"), ConflictPolicy::SkipSame);
    assert_eq!(ConflictPolicy::SkipSame.answer(), None);
    let root = tempdir().unwrap();
    let (source, target) = mixed_folders(root.path());
    let files = ["same", "size", "time"].map(|name| source.join(name));
    let mut questions = Vec::new();
    let outcome = run(
        Copy::with_options(
            locations(&files),
            Location::local(&target),
            policy(ConflictPolicy::SkipSame),
        ),
        |question| {
            questions.push(asked(question));
            Answer::Overwrite
        },
    );
    assert_eq!(outcome, skipped(&files[0]));
    // Asked without the choice again: it is made.
    assert_eq!(
        questions,
        [("size".to_owned(), false), ("time".to_owned(), false)]
    );
    assert_eq!(
        contents(&target, ["same", "size", "time"]),
        ["old", "longer", "new"]
    );
}

#[test]
fn skip_the_same_for_all_leaves_the_others_their_own_answer() {
    // The choice made for a file that is the same, and for one that differs.
    for first in ["same", "size"] {
        let root = tempdir().unwrap();
        let (source, target) = mixed_folders(root.path());
        write_at(&source.join("again"), "new", 0);
        write_at(&target.join("again"), "old", 0);
        let mut names = vec![first, "size", "same", "time", "again"];
        names.dedup();
        let mut seen = Vec::new();
        names.sort_by_key(|name| *name != first);
        let files: Vec<_> = names
            .iter()
            .enumerate()
            .filter(|(index, name)| !names[..*index].contains(name))
            .map(|(_, name)| source.join(name))
            .collect();
        let outcome = run(
            Copy::new(locations(&files), Location::local(&target)),
            |question| {
                let (name, offered) = asked(question);
                seen.push((name, offered));
                if offered {
                    Answer::ApplyToAll(Box::new(Answer::SkipSame))
                } else {
                    Answer::ApplyToAll(Box::new(Answer::Overwrite))
                }
            },
        );
        // One question with the choice, one for the files that differ, whose
        // answer "for all" does not reach those that are the same.
        assert_eq!(
            seen,
            [(first.to_owned(), true), ("size".to_owned(), false)],
            "{first}"
        );
        assert_eq!(
            contents(&target, ["same", "size", "time"]),
            ["old", "longer", "new"],
            "{first}"
        );
        assert_eq!(fs::read_to_string(target.join("again")).unwrap(), "old");
        let Outcome::Partial {
            errors, skipped, ..
        } = outcome
        else {
            panic!("two files are skipped: {outcome:?}");
        };
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(skipped.len(), 2, "{skipped:?}");
    }
}

#[test]
fn skip_the_same_for_one_file_that_differs_asks_again() {
    let root = tempdir().unwrap();
    let (source, target) = mixed_folders(root.path());
    let files = ["size", "time"].map(|name| source.join(name));
    let mut seen = Vec::new();
    run(
        Copy::new(locations(&files), Location::local(&target)),
        |question| {
            let (name, offered) = asked(question);
            seen.push((name, offered));
            if offered {
                Answer::SkipSame
            } else {
                Answer::Skip
            }
        },
    );
    assert_eq!(
        seen,
        [
            ("size".to_owned(), true),
            ("size".to_owned(), false),
            ("time".to_owned(), true),
            ("time".to_owned(), false),
        ]
    );
    assert_eq!(
        contents(&target, ["same", "size", "time"]),
        ["old", "old", "old"]
    );
}

#[test]
fn a_move_keeps_the_sources_of_the_files_it_skips() {
    let root = tempdir().unwrap();
    let (source, target) = mixed_folders(root.path());
    let files = ["same", "size", "time"].map(|name| source.join(name));
    let mut operation = Move::new(locations(&files), Location::local(&target));
    operation.options.copy_options.conflict_policy = ConflictPolicy::SkipSame;
    let outcome = run(operation, |_| Answer::Overwrite);
    assert_eq!(outcome, skipped(&files[0]));
    assert!(files[0].exists());
    assert!(!files[1].exists() && !files[2].exists());
}

#[test]
fn inside_a_merged_folder_the_files_that_differ_are_asked_about() {
    for moved in [false, true] {
        for policy_given in [false, true] {
            let root = tempdir().unwrap();
            let (source, target) = mixed_folders(&root.path().join("in"));
            let into = root.path().join("out");
            let target = {
                fs::create_dir_all(&into).unwrap();
                fs::rename(target, into.join("source")).unwrap();
                into.join("source")
            };
            let chosen = if policy_given {
                ConflictPolicy::SkipSame
            } else {
                ConflictPolicy::Ask
            };
            let mut seen = Vec::new();
            let reply = |question: &JobQuestion| {
                let JobQuestion::Conflict { offers, .. } = question else {
                    panic!("unexpected question {question:?}");
                };
                if offers.folders {
                    seen.push(("folder".to_owned(), true));
                    return Answer::SkipSame;
                }
                let (name, offered) = asked(question);
                seen.push((name.clone(), offered));
                if name == "size" {
                    Answer::Rename(String::new())
                } else {
                    Answer::Overwrite
                }
            };
            let sources = vec![Location::local(&source)];
            let outcome = if moved {
                let mut operation = Move::new(sources, Location::local(&into));
                operation.options.copy_options.conflict_policy = chosen;
                run(operation, reply)
            } else {
                run(
                    Copy::with_options(sources, Location::local(&into), policy(chosen)),
                    reply,
                )
            };
            let case = format!("moved: {moved}, policy: {policy_given}");
            seen.sort();
            let mut expected = vec![("size".to_owned(), false), ("time".to_owned(), false)];
            // Under the policy the folder is merged without a question.
            if !policy_given {
                expected.insert(0, ("folder".to_owned(), true));
            }
            assert_eq!(seen, expected, "{case}");
            assert_eq!(
                contents(&target, ["same", "size", "time"]),
                ["old", "old", "new"],
                "{case}"
            );
            assert_eq!(
                fs::read_to_string(target.join("size (1)")).unwrap(),
                "longer",
                "{case}"
            );
            assert_eq!(outcome, skipped(&source.join("same")), "{case}");
            assert!(source.join("same").exists(), "{case}");
            assert_eq!(source.join("size").exists(), !moved, "{case}");
            assert_eq!(source.join("time").exists(), !moved, "{case}");
        }
    }
}

#[test]
fn a_folder_merged_into_keeps_the_answers_for_the_files_that_differ() {
    let root = tempdir().unwrap();
    let source = root.path().join("source");
    let into = root.path().join("out");
    for (name, new, later) in [("a", "new a", 0), ("b", "new b", 0), ("c", "old", 0)] {
        write_at(&source.join(name), new, later);
        write_at(&into.join("source").join(name), "old", 0);
    }
    let mut questions = 0;
    run(
        Copy::with_options(
            vec![Location::local(&source)],
            Location::local(&into),
            policy(ConflictPolicy::SkipSame),
        ),
        |_| {
            questions += 1;
            Answer::ApplyToAll(Box::new(Answer::RenameExisting(String::new())))
        },
    );
    assert_eq!(questions, 1);
    for name in ["a", "b"] {
        let target = into.join("source").join(name);
        assert_eq!(fs::read_to_string(target).unwrap(), format!("new {name}"));
        let old = into.join("source").join(format!("{name} (2)"));
        assert_eq!(fs::read_to_string(old).unwrap(), "old");
    }
    assert!(!into.join("source/c (2)").exists());
}

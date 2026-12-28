//! TAR members stored more than once (F5 into the archive, `tar -r`,
//! `tar -u`): the last copy is unpacked, and the earlier ones are no conflicts.
use std::fs;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use tar::EntryType::{Directory, Fifo};
use tar::EntryType::{Link, Regular, Symlink};

use crate::Location;
use crate::jobs::{Answer, ConflictPolicy, Outcome};

use super::conflicts::tests::{run, unpack};
use super::tests::{skipped_of, tar_entry_bytes, tar_with};
use super::{TestArchive, Unpack};

/// One stored member: name, type, link target or data.
type Stored = (&'static str, tar::EntryType, &'static str);

const TWICE: &[Stored] = &[
    ("a", Regular, "old"),
    ("other", Regular, "other"),
    ("a", Regular, "new"),
];

fn archive(root: &Path, members: &[Stored]) -> PathBuf {
    let bytes = tar_with(|builder| {
        for (name, kind, text) in members {
            let (link, data) = if matches!(kind, Link | Symlink) {
                (Some(*text), "")
            } else {
                (None, *text)
            };
            tar_entry_bytes(builder, name, *kind, 0o755, link, data.as_bytes());
        }
    });
    let path = root.join("t.tar");
    fs::write(&path, bytes).unwrap();
    path
}

fn never(_: usize) -> Answer {
    panic!("asked")
}

/// `name: content` (or `name -> target`) of everything in `folder`, sorted.
fn found(folder: &Path) -> Vec<String> {
    let mut found: Vec<_> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            match fs::read_link(entry.path()) {
                Ok(target) => format!("{name} -> {}", target.display()),
                Err(_) if entry.path().is_dir() => format!("{name}/"),
                Err(_) => format!("{name}: {}", fs::read_to_string(entry.path()).unwrap()),
            }
        })
        .collect();
    found.sort();
    found
}

const POLICIES: [ConflictPolicy; 9] = [
    ConflictPolicy::Ask,
    ConflictPolicy::Overwrite,
    ConflictPolicy::Skip,
    ConflictPolicy::OverwriteOlder,
    ConflictPolicy::OverwriteSmaller,
    ConflictPolicy::OverwriteLarger,
    ConflictPolicy::RenameNew,
    ConflictPolicy::AutoRename,
    ConflictPolicy::RenameExisting,
];

#[test]
fn the_last_copy_of_a_member_is_unpacked_without_a_question() {
    let root = tempfile::tempdir().unwrap();
    let archive = archive(root.path(), TWICE);
    for policy in POLICIES {
        for selected in [false, true] {
            let out = tempfile::tempdir().unwrap();
            let mut job = Unpack::new(&archive, out.path()).with_conflict_policy(policy);
            if selected {
                job = job.selected(vec!["a".into()]);
            }
            let (outcome, _) = run(job, never);
            assert_eq!(outcome, Outcome::Ok, "{policy:?}");
            let expected: &[&str] = if selected {
                &["a: new"]
            } else {
                &["a: new", "other: other"]
            };
            assert_eq!(found(out.path()), expected, "{policy:?}");
        }
    }
    assert_eq!(run(TestArchive::new(&archive), never).0, Outcome::Ok);
}

#[test]
fn a_real_conflict_of_a_member_stored_twice_is_asked_once() {
    let root = tempfile::tempdir().unwrap();
    let archive = archive(
        root.path(),
        &[("a", Regular, "old"), ("a", Regular, "mid"), TWICE[2]],
    );
    let cases: &[(Answer, &[&str], bool)] = &[
        (Answer::Overwrite, &["a: new"], false),
        (Answer::Skip, &["a: mine"], true),
        // The file there is newer than every copy.
        (Answer::OverwriteOlder, &["a: mine"], true),
        (
            Answer::Rename(String::new()),
            &["a (copy): new", "a: mine"],
            false,
        ),
        (Answer::Rename("b".into()), &["a: mine", "b: new"], false),
    ];
    for (answer, expected, skips) in cases {
        for all in [false, true] {
            let out = tempfile::tempdir().unwrap();
            fs::write(out.path().join("a"), "mine").unwrap();
            let (outcome, asked) = run(Unpack::new(&archive, out.path()), |_| {
                if all {
                    Answer::ApplyToAll(Box::new(answer.clone()))
                } else {
                    answer.clone()
                }
            });
            assert_eq!(asked, ["a"], "{answer:?}");
            assert_eq!(found(out.path()), *expected, "{answer:?}");
            if *skips {
                // Reported once, not once for every copy.
                assert_eq!(
                    skipped_of(outcome),
                    [Location::local(out.path().join("a"))],
                    "{answer:?}"
                );
            } else {
                assert_eq!(outcome, Outcome::Ok, "{answer:?}");
            }
        }
    }
}

#[test]
fn policies_decide_a_real_conflict_of_a_member_stored_twice_once() {
    let root = tempfile::tempdir().unwrap();
    let archive = archive(root.path(), TWICE);
    for (policy, expected) in [
        (ConflictPolicy::Overwrite, &["a: new"][..]),
        (ConflictPolicy::Skip, &["a: mine"]),
        (ConflictPolicy::AutoRename, &["a (1): new", "a: mine"]),
    ] {
        let out = tempfile::tempdir().unwrap();
        fs::write(out.path().join("a"), "mine").unwrap();
        let job = Unpack::new(&archive, out.path())
            .with_conflict_policy(policy)
            .selected(vec!["a".into()]);
        let (outcome, _) = run(job, never);
        assert_eq!(found(out.path()), expected, "{policy:?}");
        if policy == ConflictPolicy::Skip {
            assert_eq!(skipped_of(outcome).len(), 1);
        } else {
            assert_eq!(outcome, Outcome::Ok, "{policy:?}");
        }
    }
}

/// "Overwrite older": the first copy is older than the file there, the last
/// one newer. The answer is given once and holds for each copy's own time, at
/// the name it was given for.
#[test]
fn an_answer_about_times_is_applied_to_the_later_copy() {
    let root = tempfile::tempdir().unwrap();
    let bytes = tar_with(|builder| {
        for (time, data) in [(1_000_000_000, "old"), (2_000_000_000, "new")] {
            let mut header = tar::Header::new_gnu();
            header.set_size(3);
            header.set_mode(0o644);
            header.set_mtime(time);
            builder
                .append_data(&mut header, "a", data.as_bytes())
                .unwrap();
        }
    });
    let archive = root.path().join("times.tar");
    fs::write(&archive, bytes).unwrap();
    let there = |folder: &Path, name: &str| {
        let path = folder.join(name);
        fs::write(&path, "mine").unwrap();
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_500_000_001);
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(time).unwrap();
    };
    let out = tempfile::tempdir().unwrap();
    there(out.path(), "a");
    let (outcome, asked) = run(Unpack::new(&archive, out.path()), |_| {
        Answer::OverwriteOlder
    });
    assert_eq!((outcome, asked.len()), (Outcome::Ok, 1));
    assert_eq!(found(out.path()), ["a: new"]);

    let out = tempfile::tempdir().unwrap();
    there(out.path(), "a");
    there(out.path(), "b");
    let (outcome, asked) = run(Unpack::new(&archive, out.path()), |question| {
        if question == 1 {
            Answer::Rename("b".into())
        } else {
            Answer::OverwriteOlder
        }
    });
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(asked, ["a", "b"]);
    assert_eq!(found(out.path()), ["a: mine", "b: new"]);
}

#[cfg(unix)]
#[test]
fn copies_of_other_types_replace_each_other() {
    let root = tempfile::tempdir().unwrap();
    // Members, what is unpacked, how many are reported as skipped.
    let cases: &[(&[Stored], &[&str], usize)] = &[
        // Links are made last, but only when they are the last copy.
        (
            &[("a", Symlink, "x"), ("a", Regular, "file")],
            &["a: file"],
            0,
        ),
        (
            &[("a", Regular, "file"), ("a", Symlink, "x")],
            &["a -> x"],
            0,
        ),
        (&[("a", Symlink, "x"), ("a", Symlink, "y")], &["a -> y"], 0),
        (
            &[
                ("a", Regular, "1"),
                ("a", Symlink, "x"),
                ("a", Regular, "2"),
                ("a", Symlink, "y"),
            ],
            &["a -> y"],
            0,
        ),
        // A special file is never made: skipped, unless it is replaced.
        (&[("a", Fifo, ""), ("a", Regular, "file")], &["a: file"], 0),
        (
            &[("a", Regular, "1"), ("a", Fifo, ""), ("a", Regular, "2")],
            &["a: 2"],
            0,
        ),
        (&[("a", Fifo, ""), ("a", Fifo, "")], &[], 1),
        // Hard links: to another file, to the older copy, to themselves.
        (
            &[
                ("b", Regular, "b"),
                ("a", Regular, "a"),
                ("a", Link, "b"),
                ("c", Link, "a"),
            ],
            &["a: b", "b: b", "c: b"],
            0,
        ),
        (
            &[
                ("a", Regular, "old"),
                ("b", Link, "a"),
                ("a", Regular, "new"),
                ("c", Link, "a"),
            ],
            &["a: new", "b: old", "c: new"],
            0,
        ),
        (&[("a", Regular, "a"), ("a", Link, "a")], &["a: a"], 0),
        (&[("a", Link, "none"), ("a", Regular, "a")], &["a: a"], 0),
        // A folder and a file of one name are two members for the browser too.
        (
            &[
                ("a", Directory, ""),
                ("a", Directory, ""),
                ("a", Regular, "f"),
            ],
            &["a (2): f", "a/"],
            0,
        ),
    ];
    for (members, expected, skips) in cases {
        let archive = archive(root.path(), members);
        let out = tempfile::tempdir().unwrap();
        let (outcome, _) = run(Unpack::new(&archive, out.path()), never);
        assert_eq!(found(out.path()), *expected);
        if *skips == 0 {
            assert_eq!(outcome, Outcome::Ok, "{expected:?}");
        } else {
            assert_eq!(skipped_of(outcome).len(), *skips, "{expected:?}");
        }
    }
}

/// A skipped member stays skipped when a later copy is a link, and a file that
/// was there is asked about when the first copy was never written.
#[cfg(unix)]
#[test]
fn answers_hold_for_copies_of_other_types() {
    let root = tempfile::tempdir().unwrap();
    for members in [
        &[("a", Regular, "file"), ("a", Symlink, "x")][..],
        &[("a", Symlink, "x"), ("a", Regular, "file")],
        &[("a", Fifo, ""), ("a", Regular, "file")],
        &[("a", Regular, "file"), ("a", Fifo, ""), ("a", Symlink, "x")],
    ] {
        let archive = archive(root.path(), members);
        for (answer, kept) in [(Answer::Skip, true), (Answer::Overwrite, false)] {
            let out = tempfile::tempdir().unwrap();
            fs::write(out.path().join("a"), "mine").unwrap();
            let (outcome, asked) = run(Unpack::new(&archive, out.path()), |_| answer.clone());
            assert_eq!(asked, ["a"]);
            assert_eq!(found(out.path()) == ["a: mine"], kept);
            assert_eq!(outcome != Outcome::Ok, kept);
        }
    }
}

/// A folder stored twice gets the mode of the last copy, also when the first
/// one could not be opened any more.
#[cfg(unix)]
#[test]
fn a_folder_stored_twice_gets_the_last_mode() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let archive = root.path().join("t.tar");
    let bytes = tar_with(|builder| {
        for mode in [0, 0o700] {
            tar_entry_bytes(builder, "d", Directory, mode, None, b"");
            tar_entry_bytes(builder, "d/f", Regular, 0o600, None, b"f");
        }
    });
    fs::write(&archive, bytes).unwrap();
    let out = root.path().join("out");
    assert_eq!(run(Unpack::new(&archive, &out), never).0, Outcome::Ok);
    let mode = fs::metadata(out.join("d")).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
}

/// Names that differ only in case stay conflicts where the target ignores
/// case, also when they are stored twice.
#[test]
fn case_twins_stored_twice_are_conflicts() {
    let root = tempfile::tempdir().unwrap();
    let twins = [
        ("a", Regular, "1"),
        ("a", Regular, "2"),
        ("A", Regular, "3"),
        ("A", Regular, "4"),
    ];
    let archive_path = archive(root.path(), &twins);
    let texts = |out: &Path| {
        let mut texts: Vec<_> = fs::read_dir(out)
            .unwrap()
            .map(|entry| fs::read_to_string(entry.unwrap().path()).unwrap())
            .collect();
        texts.sort();
        texts
    };
    for (answer, expected) in [
        (Answer::Overwrite, &["4"][..]),
        (Answer::Skip, &["2"]),
        (Answer::Rename(String::new()), &["2", "4"]),
    ] {
        let folder = tempfile::tempdir().unwrap();
        let out = folder.path().join("out");
        let (_, asked) = run(unpack(&archive_path, &out), |_| answer.clone());
        assert_eq!(asked.len(), 1, "{answer:?}");
        assert_eq!(texts(&out), expected, "{answer:?}");
    }
    // The first name again, after its twin took its place: a conflict again.
    let archive_path = archive(root.path(), &[twins[0], twins[2], ("a", Regular, "5")]);
    let folder = tempfile::tempdir().unwrap();
    let out = folder.path().join("out");
    let (_, asked) = run(unpack(&archive_path, &out), |_| Answer::Overwrite);
    assert_eq!(asked.len(), 2);
    assert_eq!(texts(&out), ["5"]);
}

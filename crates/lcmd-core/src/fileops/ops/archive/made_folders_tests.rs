//! Unpacked folders and files are never open to more people than in the end,
//! and what was there before keeps its own.
use std::io::Write as _;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::*;
use crate::JobManager;
use crate::jobs::{Answer, JobEvent, JobState, Outcome};
use crate::ops::archive::Unpack;
use crate::ops::archive::extract::process_umask;
use crate::ops::archive::tests::{tar_entry_bytes, tar_with};

const LONG_AGO: u64 = 1_500_000_000;

/// A member: a folder when its name ends with `/`.
type Item = (&'static str, u32);

/// Folders with an entry before, after or in between what is in them, or none,
/// and "there", which the tests put in the target.
const ITEMS: &[Item] = &[
    ("private/", 0o700),
    ("private/key", 0o600),
    ("group/", 0o750),
    ("group/read-only/", 0o500),
    ("group/read-only/file", 0o440),
    ("late/deep/key", 0o600),
    ("late/deep/", 0o500),
    ("later/key", 0o644),
    ("implied/deep/file", 0o644),
    ("there", 0o644),
    ("later/", 0o700),
    ("group/read-only/last", 0o400),
];

fn zip(items: &[Item]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for &(name, mode) in items {
        let kind = if name.ends_with('/') {
            0o040_000
        } else {
            0o100_000
        };
        let options =
            zip::write::SimpleFileOptions::default().external_attributes((kind | mode) << 16);
        if name.ends_with('/') {
            zip.add_directory(name, options).unwrap();
        } else {
            zip.start_file(name, options).unwrap();
            zip.write_all(b"new").unwrap();
        }
    }
    zip.finish().unwrap().into_inner()
}

fn tar(items: &[Item]) -> Vec<u8> {
    tar_with(|builder| {
        for &(name, mode) in items {
            let (kind, data) = if name.ends_with('/') {
                (tar::EntryType::Directory, &b""[..])
            } else {
                (tar::EntryType::Regular, &b"new"[..])
            };
            tar_entry_bytes(builder, name, kind, mode, None, data);
        }
    })
}

/// The archives of `items`, each with a target folder that holds "there".
fn places(items: &[Item]) -> [Place; 2] {
    [place("a.zip", &zip(items)), place("a.tar", &tar(items))]
}

/// The temporary folder, the archive and the target folder.
type Place = (tempfile::TempDir, PathBuf, PathBuf);

fn place(name: &str, archive: &[u8]) -> Place {
    let root = tempfile::tempdir().unwrap();
    let (path, target) = (root.path().join(name), root.path().join("out"));
    fs::write(&path, archive).unwrap();
    fs::create_dir(&target).unwrap();
    fs::write(target.join("there"), "mine").unwrap();
    (root, path, target)
}

/// Unpacks, answers every question with `answer` and calls `look` at each.
fn unpack(archive: &Path, target: &Path, answer: &Answer, mut look: impl FnMut()) -> Outcome {
    let manager = JobManager::new(1);
    let events = manager.subscribe();
    manager.submit(Unpack::new(archive, target));
    loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::Question { reply, .. } => {
                look();
                reply.send(answer.clone()).unwrap();
            }
            JobEvent::State {
                state: JobState::Finished(outcome),
                ..
            } => return outcome,
            _ => {}
        }
    }
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().mode() & 0o7777
}

fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// Checks that nothing below `target` is open to someone `ITEMS` closes it to,
/// and that a folder whose entry is still to come is open to nobody else.
fn assert_closed(target: &Path, archive: &Path) {
    for (path, allowed) in [
        ("private", 0),
        ("private/key", 0),
        ("group", 0o050),
        ("group/read-only", 0),
        ("group/read-only/file", 0o040),
        ("late", 0),
        ("late/deep", 0),
        ("late/deep/key", 0),
        ("later", 0),
        ("implied", 0),
        ("implied/deep", 0),
    ] {
        let found = mode(&target.join(path));
        assert_eq!(
            found & 0o7077 & !allowed,
            0,
            "{}: {path} {found:o}",
            archive.display()
        );
    }
}

#[test]
fn nothing_is_open_to_others_while_unpacking_and_after_a_cancel() {
    for (_root, archive, target) in places(ITEMS) {
        let mut asked = 0;
        let outcome = unpack(&archive, &target, &Answer::Abort, || {
            asked += 1;
            assert_closed(&target, &archive);
        });
        assert_eq!((outcome, asked), (Outcome::Cancelled, 1));
        assert_closed(&target, &archive);
        // The user can still remove it all.
        fs::remove_dir_all(&target).unwrap();
    }
}

#[test]
fn everything_has_its_mode_and_time_in_the_end() {
    let usual = 0o777 & !process_umask();
    for (_root, archive, target) in places(ITEMS) {
        assert_eq!(
            unpack(&archive, &target, &Answer::Overwrite, || {}),
            Outcome::Ok
        );
        for (path, expected) in [
            ("private", 0o700),
            ("group", 0o750 & usual),
            ("group/read-only", 0o700),
            ("late", usual),
            ("late/deep", 0o700),
            ("later", 0o700),
            ("implied", usual),
            ("implied/deep", usual),
            ("private/key", 0o600),
            ("group/read-only/last", 0o400),
            ("there", 0o644 & usual),
        ] {
            assert_eq!(mode(&target.join(path)), expected, "{archive:?}: {path}");
        }
        if archive.extension().is_some_and(|name| name == "tar") {
            for folder in ["group", "group/read-only", "late/deep", "later"] {
                let time = fs::metadata(target.join(folder)).unwrap().mtime();
                assert_eq!(time, 1_700_000_000, "{folder}");
            }
        }
        let names: Vec<_> = fs::read_dir(&target)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), 6, "{names:?}");
    }
}

#[test]
fn a_folder_that_was_there_keeps_its_mode_and_time() {
    for (_root, archive, target) in
        places(&[("open/", 0o777), ("open/inner/", 0o700), ("closed/", 0o700)])
    {
        let old: SystemTime = UNIX_EPOCH + Duration::from_secs(LONG_AGO);
        // "inner" is there too, so nothing is written into "open".
        fs::create_dir_all(target.join("open/inner")).unwrap();
        fs::create_dir(target.join("closed")).unwrap();
        for (path, mode) in [("open/inner", 0o711), ("open", 0o700), ("closed", 0o755)] {
            let path = target.join(path);
            chmod(&path, mode);
            fs::File::open(&path).unwrap().set_modified(old).unwrap();
        }
        assert_eq!(
            unpack(&archive, &target, &Answer::Abort, || panic!("asked")),
            Outcome::Ok
        );
        for (path, expected) in [("open/inner", 0o711), ("open", 0o700), ("closed", 0o755)] {
            let path = target.join(path);
            assert_eq!(mode(&path), expected, "{archive:?}: {path:?}");
            assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), old);
        }
    }
}

/// `tar -r` stores a folder again: the last entry counts, and closes the folder
/// at once.
#[test]
fn a_later_entry_closes_the_folder_at_once() {
    let items = [
        ("folder/", 0o755),
        ("folder/file", 0o644),
        ("folder/", 0o700),
        ("there", 0o644),
    ];
    let (_root, archive, target) = place("a.tar", &tar(&items));
    let mut seen = Vec::new();
    unpack(&archive, &target, &Answer::Skip, || {
        seen.push(mode(&target.join("folder")));
    });
    assert_eq!(seen, [0o700]);
    assert_eq!(mode(&target.join("folder")), 0o700);
}

/// What new folders inherit in the target holds for those without an entry.
#[test]
fn implied_folders_inherit_the_group_of_the_target() {
    for (_root, archive, target) in places(&[("implied/deep/file", 0o644)]) {
        chmod(&target, 0o2755);
        assert_eq!(
            unpack(&archive, &target, &Answer::Abort, || panic!("asked")),
            Outcome::Ok
        );
        let usual = 0o2000 | (0o777 & !process_umask());
        for path in ["implied", "implied/deep"] {
            assert_eq!(mode(&target.join(path)), usual, "{archive:?}: {path}");
        }
    }
}

/// A set-group-ID or sticky bit of the archive is not even set for a while.
#[test]
fn special_bits_of_the_archive_are_never_set() {
    for (_root, archive, target) in places(&[("odd/", 0o7755), ("there", 0o6755)]) {
        let look = || assert_eq!(mode(&target.join("odd")) & 0o7000, 0);
        let outcome = unpack(&archive, &target, &Answer::Overwrite, look);
        assert_eq!(outcome, Outcome::Ok, "{archive:?}");
        look();
        assert_eq!(mode(&target.join("there")) & 0o7000, 0);
    }
}

/// A link put in the place of a folder while its content is unpacked.
#[test]
fn a_link_in_the_place_of_the_folder_is_refused() {
    let items = [("folder/", 0o777), ("there", 0o644)];
    let (root, archive, target) = place("a.tar", &tar(&items));
    let outside = root.path().join("outside");
    fs::create_dir(&outside).unwrap();
    chmod(&outside, 0o700);
    let outcome = unpack(&archive, &target, &Answer::Skip, || {
        fs::remove_dir(target.join("folder")).unwrap();
        std::os::unix::fs::symlink(&outside, target.join("folder")).unwrap();
    });
    assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
    assert_eq!(mode(&outside), 0o700);
}

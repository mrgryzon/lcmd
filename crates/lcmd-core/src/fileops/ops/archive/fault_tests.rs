//! No file lost or damaged, whatever fails: pack, adding, deleting and unpack
//! with each step made to fail or the process killed there (see
//! [`crate::fileops::fault`]).

// Paths are shown quoted in the messages.
#![allow(clippy::unnecessary_debug_formatting)]

use std::fs;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tempfile::tempdir;

use super::tar_replace_tests::compress;
use super::{AddToArchive, DeleteFromZip, Pack, PackFormat, PackOptions, Unpack};
use crate::fileops::fault::{Action, Point, arm, hits};
use crate::jobs::{
    ConflictPolicy, JobEvent, JobManager, JobQuestion, JobState, Operation, Outcome,
};
use crate::location::ArchivePath;
use crate::ops::fault_tests::{Reply, run};
use crate::ops::{Copy, CopyOptions, Move};
use crate::vfs::archive::Codec;
use crate::vfs::archive::fat::{FloppySize, format_floppy};
use crate::{Answer, Location};

const EIO: i32 = 5;
const ENOSPC: i32 = 28;

/// The formats lcmd writes itself.
const FORMATS: [(PackFormat, &str); 6] = [
    (PackFormat::Tar, "tar"),
    (PackFormat::Zip, "zip"),
    (PackFormat::TarGz, "tar.gz"),
    (PackFormat::TarBz2, "tar.bz2"),
    (PackFormat::TarXz, "tar.xz"),
    (PackFormat::TarZst, "tar.zst"),
];

fn pack(format: PackFormat, sources: &[PathBuf], output: &Path) -> Pack {
    Pack::new(
        sources.iter().map(Location::local).collect(),
        output,
        PackOptions {
            format,
            ..PackOptions::default()
        },
    )
}

/// What the archive unpacks to: each file's name and content.
fn unpacked(archive: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let target = tempdir().unwrap();
    let outcome = run(Unpack::new(archive, target.path()), Reply::Abort);
    assert_eq!(outcome, Outcome::Ok, "{archive:?} is damaged");
    files(target.path())
}

/// Every file below `root`, with its content.
fn files(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut found: Vec<_> = walkdir::WalkDir::new(root)
        .into_iter()
        .map(Result::unwrap)
        .filter(|entry| !entry.file_type().is_dir())
        .map(|entry| {
            (
                entry.path().strip_prefix(root).unwrap().to_path_buf(),
                fs::read(entry.path()).unwrap(),
            )
        })
        .collect();
    found.sort();
    found
}

fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn pair(root: &Path) -> (PathBuf, PathBuf) {
    let from = root.join("from");
    fs::create_dir(&from).unwrap();
    let (first, second) = (from.join("first"), from.join("second"));
    fs::write(&first, vec![b'f'; 3000]).unwrap();
    fs::write(&second, b"second").unwrap();
    (first, second)
}

/// Rewrites the source when it is opened, after its size was listed.
fn change_when_opened(path: &Path, content: Vec<u8>) -> crate::fileops::fault::Armed {
    arm(
        path,
        Point::Read,
        1,
        Action::Call(Arc::new(move |path| fs::write(path, &content).unwrap())),
    )
}

/// Every name in `folder`, noted while a job writes there.
fn names_at(
    root: &Path,
    point: Point,
    folder: &Path,
) -> (
    crate::fileops::fault::Armed,
    Arc<std::sync::Mutex<Vec<String>>>,
) {
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (noted, folder) = (seen.clone(), folder.to_path_buf());
    let armed = arm(
        root,
        point,
        1,
        Action::Call(Arc::new(move |_| *noted.lock().unwrap() = names(&folder))),
    );
    (armed, seen)
}

/// An archive holding `first` and `second`, and a folder with older files of
/// those names.
fn to_unpack(root: &Path, format: PackFormat) -> (PathBuf, PathBuf) {
    let (first, second) = pair(root);
    let archive = root.join("a");
    assert_eq!(
        run(pack(format, &[first, second], &archive), Reply::Abort),
        Outcome::Ok
    );
    let target = root.join("to");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("first"), b"old first").unwrap();
    fs::write(target.join("second"), b"old second").unwrap();
    (archive, target)
}

/// Runs `operation` and cancels it when it reaches `point` below `root`.
fn cancelled_at(operation: impl Operation + 'static, root: &Path, point: Point) -> Outcome {
    cancelled_at_nth(operation, root, point, 1).0
}

/// [`cancelled_at`] the `nth` time the point is reached; also returns the path
/// it was reached for then.
fn cancelled_at_nth(
    operation: impl Operation + 'static,
    root: &Path,
    point: Point,
    nth: usize,
) -> (Outcome, PathBuf) {
    let manager = Arc::new(JobManager::new(1));
    let events = manager.subscribe();
    let id = Arc::new(std::sync::OnceLock::new());
    let (known, jobs) = (id.clone(), Arc::downgrade(&manager));
    let reached = Arc::new(std::sync::OnceLock::new());
    let at = reached.clone();
    let fault = arm(
        root,
        point,
        nth,
        Action::Call(Arc::new(move |path| {
            let _ = at.set(path.to_path_buf());
            if let Some(jobs) = jobs.upgrade() {
                jobs.cancel(*known.wait());
            }
        })),
    );
    id.set(manager.submit(operation)).unwrap();
    loop {
        if let JobEvent::State {
            state: JobState::Finished(outcome),
            ..
        } = events.recv_timeout(Duration::from_secs(60)).unwrap()
        {
            assert!(hits(&fault) > 0, "{point:?} was never reached");
            return (outcome, reached.get().cloned().unwrap_or_default());
        }
    }
}

/// `len` bytes that do not compress.
fn noise(len: usize) -> Vec<u8> {
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    std::iter::repeat_with(|| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state.to_le_bytes()[0]
    })
    .take(len)
    .collect()
}

/// A source of 200000 bytes that do not compress, to be split into volumes.
fn volumes_of(root: &Path) -> (Pack, PathBuf) {
    let source = root.join("noise");
    fs::write(&source, noise(200_000)).unwrap();
    let out = root.join("out");
    fs::create_dir(&out).unwrap();
    let operation = Pack::new(
        vec![Location::local(source)],
        out.join("a.7z"),
        PackOptions {
            format: PackFormat::SevenZip,
            volume_size: Some(81_920),
            ..PackOptions::default()
        },
    );
    (operation, out)
}

#[test]
fn a_source_that_grows_while_it_is_packed_damages_no_archive() {
    for (format, ending) in FORMATS {
        for add in [false, true] {
            if add && ending != "tar" {
                continue;
            }
            let dir = tempdir().unwrap();
            let (first, second) = pair(dir.path());
            let output = dir.path().join(format!("a.{ending}"));
            let what = format!("{ending} add {add}");
            if add {
                let other = dir.path().join("other");
                fs::write(&other, b"other").unwrap();
                assert_eq!(
                    run(pack(format, &[other], &output), Reply::Abort),
                    Outcome::Ok
                );
            }
            let _grow = change_when_opened(&first, vec![b'g'; 5000]);
            let outcome = if add {
                let sources = [&first, &second].map(Location::local).to_vec();
                run(
                    AddToArchive::new(&output, sources, PathBuf::new()),
                    Reply::Abort,
                )
            } else {
                run(
                    pack(format, &[first.clone(), second], &output),
                    Reply::Abort,
                )
            };
            // Whatever the job says, the archive must be a sound one.
            let found = unpacked(&output);
            let Outcome::Partial { errors, .. } = outcome else {
                panic!("{what}: the change is not reported: {outcome:?}");
            };
            assert_eq!(errors[0].location, Location::local(&first), "{what}");
            assert!(
                found.contains(&("first".into(), vec![b'g'; 3000])),
                "{what}"
            );
            assert!(
                found.contains(&("second".into(), b"second".to_vec())),
                "{what}"
            );
        }
    }
}

#[test]
fn a_source_that_shrinks_while_it_is_packed_leaves_the_old_archive() {
    for (format, ending) in FORMATS {
        for add in [false, true] {
            if add && ending != "tar" {
                continue;
            }
            let dir = tempdir().unwrap();
            let (first, second) = pair(dir.path());
            let output = dir.path().join(format!("a.{ending}"));
            let what = format!("{ending} add {add}");
            let other = dir.path().join("other");
            fs::write(&other, b"other").unwrap();
            assert_eq!(
                run(pack(format, &[other], &output), Reply::Abort),
                Outcome::Ok
            );
            let before = fs::read(&output).unwrap();
            let listed = names(dir.path());
            let _shrink = change_when_opened(&first, vec![b's'; 100]);
            let outcome = if add {
                let sources = [&first, &second].map(Location::local).to_vec();
                run(
                    AddToArchive::new(&output, sources, PathBuf::new()),
                    Reply::Abort,
                )
            } else {
                run(pack(format, &[first, second], &output), Reply::Abort)
            };
            assert!(matches!(outcome, Outcome::Failed(_)), "{what}: {outcome:?}");
            assert_eq!(fs::read(&output).unwrap(), before, "{what}");
            assert_eq!(names(dir.path()), listed, "{what}");
        }
    }
}

#[test]
fn partial_files_of_archive_jobs_are_named_as_such() {
    let dir = tempdir().unwrap();
    let (first, second) = pair(dir.path());
    let out = dir.path().join("out");
    fs::create_dir(&out).unwrap();
    let archive = out.join("a.zip");
    let partial = |seen: &std::sync::Mutex<Vec<String>>, known: &[&str], what: &str| {
        let seen = seen.lock().unwrap();
        let new: Vec<_> = seen
            .iter()
            .filter(|name| !known.contains(&name.as_str()))
            .collect();
        assert!(!new.is_empty(), "{what}: nothing was being written");
        assert!(
            new.iter().all(|name| name.starts_with(".lcmd-part-")),
            "{what}: {new:?}"
        );
    };
    let (watch, seen) = names_at(dir.path(), Point::Close, &out);
    assert_eq!(
        run(
            pack(PackFormat::Zip, std::slice::from_ref(&first), &archive),
            Reply::Abort
        ),
        Outcome::Ok
    );
    partial(&seen, &[], "pack");
    drop(watch);
    let (watch, seen) = names_at(dir.path(), Point::Close, &out);
    let add = AddToArchive::new(&archive, vec![Location::local(&second)], PathBuf::new());
    assert_eq!(run(add, Reply::Abort), Outcome::Ok);
    partial(&seen, &["a.zip"], "add");
    drop(watch);
    let (watch, seen) = names_at(dir.path(), Point::Close, &out);
    let delete = DeleteFromZip::new(&archive, vec!["second".into()]);
    assert_eq!(run(delete, Reply::Abort), Outcome::Ok);
    partial(&seen, &["a.zip"], "delete");
    drop(watch);
    let target = dir.path().join("unpacked");
    fs::create_dir(&target).unwrap();
    let (_watch, seen) = names_at(dir.path(), Point::Close, &target);
    assert_eq!(
        run(Unpack::new(&archive, &target), Reply::Abort),
        Outcome::Ok
    );
    partial(&seen, &[], "unpack");
}

#[test]
fn a_change_by_another_program_during_a_rewrite_is_not_lost() {
    for (format, ending) in FORMATS {
        for delete in [false, true] {
            let dir = tempdir().unwrap();
            let (first, second) = pair(dir.path());
            let archive = dir.path().join(format!("a.{ending}"));
            assert_eq!(
                run(pack(format, &[first], &archive), Reply::Abort),
                Outcome::Ok
            );
            let theirs = archive.clone();
            let _other = arm(
                dir.path(),
                Point::Close,
                1,
                Action::Call(Arc::new(move |_| {
                    fs::write(&theirs, b"their archive").unwrap();
                })),
            );
            let outcome = if delete {
                run(
                    DeleteFromZip::new(&archive, vec!["first".into()]),
                    Reply::Abort,
                )
            } else {
                let sources = vec![Location::local(&second)];
                run(
                    AddToArchive::new(&archive, sources, PathBuf::new()),
                    Reply::Abort,
                )
            };
            assert!(
                matches!(outcome, Outcome::Failed(_)),
                "{ending}: {outcome:?}"
            );
            assert_eq!(fs::read(&archive).unwrap(), b"their archive", "{ending}");
            assert_eq!(names(dir.path()), [format!("a.{ending}"), "from".into()]);
        }
    }
}

#[test]
fn an_unpack_with_a_failing_step_keeps_the_old_file_or_the_new_one() {
    for format in [PackFormat::Zip, PackFormat::TarGz] {
        for point in [
            Point::Create,
            Point::Write,
            Point::Close,
            Point::Rename,
            Point::Chmod,
        ] {
            for errno in [ENOSPC, EIO] {
                for nth in 1.. {
                    let dir = tempdir().unwrap();
                    let (archive, target) = to_unpack(dir.path(), format);
                    let (old, new) = (files(&target), files(&dir.path().join("from")));
                    let fault = arm(&target, point, nth, Action::Fail(errno));
                    let outcome = run(
                        Unpack::new(&archive, &target)
                            .with_conflict_policy(ConflictPolicy::Overwrite),
                        Reply::Abort,
                    );
                    let what = format!("{format:?} {point:?} {nth} {errno}: {outcome:?}");
                    let now = files(&target);
                    for file in &now {
                        assert!(old.contains(file) || new.contains(file), "{what}: {file:?}");
                    }
                    assert_eq!(now.len(), old.len(), "{what}: {now:?}");
                    if hits(&fault) < nth {
                        assert_eq!(outcome, Outcome::Ok, "{what}");
                        assert_eq!(now, new, "{what}");
                        break;
                    }
                    assert_ne!(outcome, Outcome::Ok, "{what}");
                }
            }
        }
    }
}

#[test]
fn a_link_that_cannot_be_made_leaves_the_file_it_was_to_replace() {
    for format in [PackFormat::Zip, PackFormat::Tar] {
        for point in [Point::Create, Point::Rename] {
            let dir = tempdir().unwrap();
            let link = dir.path().join("link");
            std::os::unix::fs::symlink("elsewhere", &link).unwrap();
            let archive = dir.path().join("a");
            assert_eq!(
                run(pack(format, &[link], &archive), Reply::Abort),
                Outcome::Ok
            );
            let target = dir.path().join("to");
            fs::create_dir(&target).unwrap();
            fs::write(target.join("link"), b"old file").unwrap();
            let fault = arm(&target, point, 1, Action::Fail(ENOSPC));
            let unpack =
                || Unpack::new(&archive, &target).with_conflict_policy(ConflictPolicy::Overwrite);
            let outcome = run(unpack(), Reply::Abort);
            let what = format!("{format:?} {point:?}: {outcome:?}");
            assert_eq!(hits(&fault), 1, "{what}");
            assert_ne!(outcome, Outcome::Ok, "{what}");
            assert_eq!(
                fs::read(target.join("link")).unwrap(),
                b"old file",
                "{what}"
            );
            assert_eq!(names(&target), ["link"], "{what}");
            drop(fault);
            assert_eq!(run(unpack(), Reply::Abort), Outcome::Ok, "{what}");
            assert_eq!(
                fs::read_link(target.join("link")).unwrap(),
                Path::new("elsewhere")
            );
            assert_eq!(names(&target), ["link"], "{what}");
        }
    }
}

#[test]
fn seven_zip_volumes_are_all_there_or_none() {
    for nth in 1.. {
        let dir = tempdir().unwrap();
        let (operation, out) = volumes_of(dir.path());
        let fault = arm(&out, Point::Rename, nth, Action::Fail(EIO));
        let outcome = run(operation, Reply::Abort);
        if hits(&fault) < nth {
            assert_eq!(outcome, Outcome::Ok);
            assert_eq!(names(&out).len(), 3);
            break;
        }
        assert!(matches!(outcome, Outcome::Failed(_)), "{nth}: {outcome:?}");
        assert_eq!(names(&out), Vec::<String>::new(), "{nth}");
    }
}

#[test]
fn a_cancel_at_the_last_step_of_a_pack_keeps_nothing() {
    let dir = tempdir().unwrap();
    let (operation, out) = volumes_of(dir.path());
    assert_eq!(
        cancelled_at(operation, &out, Point::Close),
        Outcome::Cancelled
    );
    assert_eq!(names(&out), Vec::<String>::new());
    for (format, ending) in FORMATS {
        let dir = tempdir().unwrap();
        let (first, _) = pair(dir.path());
        let archive = dir.path().join(format!("a.{ending}"));
        let outcome = cancelled_at(pack(format, &[first], &archive), dir.path(), Point::Close);
        assert_eq!(outcome, Outcome::Cancelled, "{ending}");
        assert_eq!(names(dir.path()), ["from"], "{ending}");
    }
}

#[test]
fn a_cancel_at_the_last_step_of_an_unpack_ends_it_as_cancelled() {
    for format in [PackFormat::Zip, PackFormat::SevenZip] {
        for point in [Point::Write, Point::Close, Point::Rename] {
            let dir = tempdir().unwrap();
            let (archive, target) = to_unpack(dir.path(), format);
            let operation =
                Unpack::new(&archive, &target).with_conflict_policy(ConflictPolicy::Overwrite);
            // The second file to reach the point is the last one; which of
            // the two that is goes by the order of the file system.
            let (outcome, last) = cancelled_at_nth(operation, &target, point, 2);
            let what = format!("{format:?} {point:?} {}", last.display());
            assert_eq!(outcome, Outcome::Cancelled, "{what}");
            assert_eq!(names(&target), ["first", "second"], "{what}");
            let first = (target.join("first"), vec![b'f'; 3000], "old first");
            let second = (target.join("second"), b"second".to_vec(), "old second");
            let (done, stopped) = if last == first.0 {
                (second, first)
            } else {
                assert_eq!(last, second.0, "{what}");
                (first, second)
            };
            // Each file is the old or the new one, never part of one.
            assert_eq!(fs::read(&done.0).unwrap(), done.1, "{what}");
            let found = fs::read(&stopped.0).unwrap();
            assert!(
                found == stopped.1 || found == stopped.2.as_bytes(),
                "{what}"
            );
        }
    }
}

#[test]
fn a_cancel_at_the_last_step_of_a_delete_keeps_the_archive() {
    let dir = tempdir().unwrap();
    let (archive, _) = to_unpack(dir.path(), PackFormat::Zip);
    let before = fs::read(&archive).unwrap();
    let operation = DeleteFromZip::new(&archive, vec!["first".into()]);
    // The last step a cancel can stop: then the new archive takes the place.
    let outcome = cancelled_at(operation, dir.path(), Point::Close);
    assert_eq!(outcome, Outcome::Cancelled);
    assert!(fs::read(&archive).unwrap() == before);
    assert_eq!(names(dir.path()), ["a", "from", "to"]);
}

/// An empty floppy image in `root`, and the location of its top folder.
fn floppy(root: &Path) -> (PathBuf, Location) {
    let image = root.join("disk.img");
    let data = format_floppy(FloppySize::Kb1440, "TEST", 1).unwrap();
    fs::write(&image, data).unwrap();
    let top = Location::Archive {
        container: Box::new(Location::local(&image)),
        inner: ArchivePath(PathBuf::new()),
    };
    (image, top)
}

/// Copies or moves `first` and `second` of `root` into the image.
fn into_image(moving: bool, root: &Path, top: &Location, reply: Reply) -> Outcome {
    let sources = ["first", "second"]
        .map(|name| Location::local(root.join("from").join(name)))
        .to_vec();
    let options = CopyOptions {
        conflict_policy: ConflictPolicy::Overwrite,
        ..CopyOptions::default()
    };
    if moving {
        let mut operation = Move::new(sources, top.clone());
        operation.options.copy_options = options;
        run(operation, reply)
    } else {
        let mut operation = Copy::new(sources, top.clone());
        operation.options = options;
        run(operation, reply)
    }
}

#[test]
fn a_copy_or_move_into_a_disk_image_that_fails_loses_nothing() {
    for moving in [false, true] {
        for point in [Point::Read, Point::Unlink] {
            for reply in [Reply::Skip, Reply::Abort, Reply::Retry] {
                for nth in 1.. {
                    let dir = tempdir().unwrap();
                    pair(dir.path());
                    let from = dir.path().join("from");
                    let before = files(&from);
                    let (image, top) = floppy(dir.path());
                    // What the second file is to replace.
                    fs::create_dir(dir.path().join("old")).unwrap();
                    let old = dir.path().join("old/second");
                    fs::write(&old, b"old second").unwrap();
                    let seed = Copy::new(vec![Location::local(&old)], top.clone());
                    assert_eq!(run(seed, Reply::Abort), Outcome::Ok);
                    let fault = arm(&from, point, nth, Action::Fail(EIO));
                    let outcome = into_image(moving, dir.path(), &top, reply);
                    let what = format!("{moving} {point:?} {nth} {reply:?}: {outcome:?}");
                    let inside = unpacked(&image);
                    let kept = files(&from);
                    for file in &before {
                        assert!(
                            kept.contains(file) || inside.contains(file),
                            "{what}: {:?} lost",
                            file.0
                        );
                    }
                    for file in &inside {
                        assert!(
                            before.contains(file) || file.1 == b"old second",
                            "{what}: half a file {:?}",
                            file.0
                        );
                    }
                    assert!(
                        inside.iter().any(|file| file.0 == Path::new("second")),
                        "{what}"
                    );
                    if hits(&fault) < nth {
                        assert_eq!(outcome, Outcome::Ok, "{what}");
                        break;
                    }
                    if reply != Reply::Retry {
                        assert_ne!(outcome, Outcome::Ok, "{what}");
                    }
                }
            }
        }
    }
}

#[test]
fn a_move_into_a_full_disk_image_keeps_what_did_not_fit() {
    let dir = tempdir().unwrap();
    let (_, second) = pair(dir.path());
    fs::write(&second, vec![b'x'; 2_000_000]).unwrap();
    let from = dir.path().join("from");
    let before = files(&from);
    let (image, top) = floppy(dir.path());
    let outcome = into_image(true, dir.path(), &top, Reply::Skip);
    assert_ne!(outcome, Outcome::Ok);
    assert_eq!(files(&from), before[1..]);
    assert_eq!(unpacked(&image), before[..1]);
}

#[test]
fn a_move_out_of_a_disk_image_that_fails_loses_nothing() {
    for point in [Point::Write, Point::Rename] {
        for reply in [Reply::Skip, Reply::Abort] {
            for nth in 1.. {
                let dir = tempdir().unwrap();
                pair(dir.path());
                let before = files(&dir.path().join("from"));
                let (image, top) = floppy(dir.path());
                assert_eq!(
                    into_image(false, dir.path(), &top, Reply::Abort),
                    Outcome::Ok
                );
                let to = dir.path().join("to");
                fs::create_dir(&to).unwrap();
                let sources = ["first", "second"]
                    .map(|name| Location::Archive {
                        container: Box::new(Location::local(&image)),
                        inner: ArchivePath(name.into()),
                    })
                    .to_vec();
                let fault = arm(&to, point, nth, Action::Fail(ENOSPC));
                let outcome = run(Move::new(sources, Location::local(&to)), reply);
                let what = format!("{point:?} {nth} {reply:?}: {outcome:?}");
                let inside = unpacked(&image);
                let out = files(&to);
                for file in &before {
                    assert!(
                        inside.contains(file) || out.contains(file),
                        "{what}: {:?} lost",
                        file.0
                    );
                }
                for file in &out {
                    assert!(before.contains(file), "{what}: half a file {:?}", file.0);
                }
                if hits(&fault) < nth {
                    assert_eq!(outcome, Outcome::Ok, "{what}");
                    break;
                }
                assert_ne!(outcome, Outcome::Ok, "{what}");
            }
        }
    }
}

/// A TAR archive with the file `first` of this content, a hard link to it and
/// another file.
fn linked_tar(content: &[u8]) -> Vec<u8> {
    use super::tests::{tar_entry_bytes, tar_with};
    use tar::EntryType::{Link, Regular};
    tar_with(|builder| {
        tar_entry_bytes(builder, "first", Regular, 0o644, None, content);
        tar_entry_bytes(builder, "link", Link, 0o644, Some("first"), b"");
        tar_entry_bytes(builder, "other", Regular, 0o644, None, b"other");
    })
}

const TARS: [(Codec, &str); 5] = [
    (Codec::None, "a.tar"),
    (Codec::Gzip, "a.tar.gz"),
    (Codec::Bzip2, "a.tar.bz2"),
    (Codec::Xz, "a.tar.xz"),
    (Codec::Zstd, "a.tar.zst"),
];

/// The new archive is read before it replaces the old one, whatever happened to
/// it on the way to the disk.
#[test]
fn deleting_from_a_tar_never_puts_a_wrong_archive_in_place() {
    // What is done to the new archive.
    type Damage = fn(&mut Vec<u8>);
    let damages: [(&str, Damage); 4] = [
        ("cut", |bytes| bytes.truncate(bytes.len() / 2)),
        ("empty", Vec::clear),
        ("one bit", |bytes| {
            let middle = bytes.len() / 2;
            bytes[middle] ^= 1;
        }),
        ("more", |bytes| bytes.extend([0; 512])),
    ];
    for (codec, name) in TARS {
        for (what, damage) in damages {
            // Zeros behind compressed data are padding.
            if what == "more" && codec != Codec::None {
                continue;
            }
            let dir = tempdir().unwrap();
            let archive = dir.path().join(name);
            let before = compress(codec, &linked_tar(&noise(5000)));
            fs::write(&archive, &before).unwrap();
            let fault = arm(
                dir.path(),
                Point::Read,
                1,
                Action::Call(Arc::new(move |path| {
                    let mut bytes = fs::read(path).unwrap();
                    damage(&mut bytes);
                    fs::write(path, bytes).unwrap();
                })),
            );
            let delete = DeleteFromZip::new(&archive, vec!["first".into()]);
            let outcome = run(delete, Reply::Abort);
            assert_eq!(hits(&fault), 1, "{name} {what}");
            let Outcome::Failed(error) = outcome else {
                panic!("{name} {what}: {outcome:?}");
            };
            assert!(error.contains("not written correctly"), "{error}");
            assert_eq!(fs::read(&archive).unwrap(), before, "{name} {what}");
            assert_eq!(names(dir.path()), [name], "{what}");
        }
    }
}

#[test]
fn deleting_from_a_tar_that_fails_or_is_cancelled_keeps_the_archive() {
    for (codec, name) in TARS {
        for point in [Point::Read, Point::Close, Point::Rename] {
            for errno in [Some(ENOSPC), Some(EIO), None] {
                let dir = tempdir().unwrap();
                let archive = dir.path().join(name);
                let before = compress(codec, &linked_tar(b"data"));
                fs::write(&archive, &before).unwrap();
                let delete = DeleteFromZip::new(&archive, vec!["first".into()]);
                let what = format!("{name} {point:?} {errno:?}");
                if let Some(errno) = errno {
                    let fault = arm(dir.path(), point, 1, Action::Fail(errno));
                    let outcome = run(delete, Reply::Abort);
                    assert_eq!(hits(&fault), 1, "{what}");
                    assert!(matches!(outcome, Outcome::Failed(_)), "{what}: {outcome:?}");
                } else if point == Point::Rename {
                    // Too late to cancel.
                    continue;
                } else {
                    let outcome = cancelled_at(delete, dir.path(), point);
                    assert_eq!(outcome, Outcome::Cancelled, "{what}");
                }
                assert_eq!(fs::read(&archive).unwrap(), before, "{what}");
                assert_eq!(names(dir.path()), [name], "{what}");
            }
        }
    }
}

const CHILD: &str = "LCMD_ARCHIVE_FAULT_CHILD";
const KILLED: [(&str, Point); 11] = [
    ("pack", Point::Close),
    ("pack", Point::Rename),
    ("add", Point::Close),
    ("add", Point::Rename),
    ("delete", Point::Read),
    ("delete", Point::Close),
    ("delete", Point::Rename),
    ("unpack", Point::Write),
    ("unpack", Point::Rename),
    ("image", Point::Read),
    ("image", Point::Unlink),
];

/// What [`killed_archive_child`] does in `root`, which `set_up` prepared.
fn killed_job(job: &str, root: &Path) -> Outcome {
    let from = root.join("from");
    let sources = vec![from.join("first"), from.join("second")];
    let archive = root.join("a.zip");
    match job {
        "pack" => run(
            pack(PackFormat::Zip, &sources, &root.join("new.zip")),
            Reply::Abort,
        ),
        "add" => {
            let sources = sources.iter().map(Location::local).collect();
            run(
                AddToArchive::new(archive, sources, "x".into()),
                Reply::Abort,
            )
        }
        "delete" => run(
            DeleteFromZip::new(root.join("linked.tar"), vec!["first".into()]),
            Reply::Abort,
        ),
        "unpack" => run(
            Unpack::new(archive, root.join("to")).with_conflict_policy(ConflictPolicy::Overwrite),
            Reply::Abort,
        ),
        _ => {
            let top = Location::Archive {
                container: Box::new(Location::local(root.join("disk.img"))),
                inner: ArchivePath(PathBuf::new()),
            };
            into_image(true, root, &top, Reply::Abort)
        }
    }
}

/// The process that is killed: does nothing unless started by
/// [`a_killed_archive_job_loses_and_damages_nothing`].
#[test]
fn killed_archive_child() {
    let Ok(plan) = std::env::var(CHILD) else {
        return;
    };
    let (number, rest) = plan.split_once('\n').unwrap();
    let (nth, root) = rest.split_once('\n').unwrap();
    let (job, point) = KILLED[number.parse::<usize>().unwrap()];
    let _kill = arm(Path::new(root), point, nth.parse().unwrap(), Action::Kill);
    killed_job(job, Path::new(root));
}

#[test]
fn a_killed_archive_job_loses_and_damages_nothing() {
    let name = format!(
        "{}::killed_archive_child",
        module_path!().split_once("::").unwrap().1
    );
    for (number, (job, point)) in KILLED.into_iter().enumerate() {
        let mut killed = 0;
        for nth in 1.. {
            let dir = tempdir().unwrap();
            let root = dir.path();
            let (archive, target) = to_unpack(root, PackFormat::Zip);
            fs::rename(&archive, root.join("a.zip")).unwrap();
            let archive = root.join("a.zip");
            let (image, _) = floppy(root);
            let from = root.join("from");
            let (before, old) = (files(&from), files(&target));
            let packed = fs::read(&archive).unwrap();
            let linked = root.join("linked.tar");
            fs::write(&linked, linked_tar(b"data")).unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &name])
                .env(CHILD, format!("{number}\n{nth}\n{}", root.display()))
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap();
            let what = format!("{job} killed at {point:?} {nth}");
            // The archive that was there is unchanged or wholly the new one.
            let inside = unpacked(&archive);
            for file in &before {
                assert!(inside.contains(file), "{what}: {:?}", file.0);
            }
            if fs::read(&archive).unwrap() != packed {
                assert_eq!((job, inside.len()), ("add", 4), "{what}");
            }
            let left = unpacked(&linked);
            assert!(left.contains(&("link".into(), b"data".to_vec())), "{what}");
            assert!(
                left.contains(&("other".into(), b"other".to_vec())),
                "{what}"
            );
            if let Ok(found) = fs::metadata(root.join("new.zip")) {
                assert!(found.len() > 0);
                assert_eq!(unpacked(&root.join("new.zip")), before, "{what}");
            }
            for file in files(&target) {
                let partial = file.0.to_string_lossy().starts_with(".lcmd-part-");
                assert!(
                    partial || before.contains(&file) || old.contains(&file),
                    "{what}: half a file {:?}",
                    file.0
                );
            }
            // Every source is where it was, or in the image.
            let (kept, moved) = (files(&from), unpacked(&image));
            for file in &before {
                assert!(
                    kept.contains(file) || moved.contains(file),
                    "{what}: {:?} lost",
                    file.0
                );
            }
            if status.signal() != Some(9) {
                assert!(status.success(), "{what}: {status}");
                break;
            }
            killed += 1;
        }
        assert!(killed > 0, "{job} never reached {point:?}");
    }
}

const LIMITED: &str = "LCMD_ARCHIVE_LIMITED";

/// Started by [`a_write_that_fails_midway_keeps_the_old_archive_and_files`]
/// with a limit on the size of the files it writes, so that each of these jobs
/// meets a real failing write: does nothing otherwise.
#[test]
fn limited_archive_child() {
    let Ok(root) = std::env::var(LIMITED) else {
        return;
    };
    let root = PathBuf::from(root);
    let sources = vec![root.join("from/first"), root.join("from/second")];
    let added: Vec<_> = sources.iter().map(Location::local).collect();
    for (format, ending) in FORMATS {
        let new = root.join(format!("new.{ending}"));
        let outcome = run(pack(format, &sources, &new), Reply::Abort);
        assert!(
            matches!(outcome, Outcome::Failed(_)),
            "{ending}: {outcome:?}"
        );
        let add = AddToArchive::new(root.join(format!("a.{ending}")), added.clone(), "x".into());
        let outcome = run(add, Reply::Abort);
        assert!(
            matches!(outcome, Outcome::Failed(_)),
            "{ending}: {outcome:?}"
        );
    }
    let archives = FORMATS.map(|(_, ending)| (format!("a.{ending}"), "small"));
    for (archive, member) in archives.into_iter().chain([
        // What the link takes over does not even fit where it is put aside.
        ("linked.tar".to_owned(), "first"),
    ]) {
        let delete = DeleteFromZip::new(root.join(&archive), vec![member.into()]);
        let outcome = run(delete, Reply::Abort);
        assert!(
            matches!(outcome, Outcome::Failed(_)),
            "{archive}: {outcome:?}"
        );
    }
    let unpack = Unpack::new(root.join("big.zip"), root.join("to"))
        .with_conflict_policy(ConflictPolicy::Overwrite);
    // Unpacking asks about the member it cannot write, and Cancel ends it.
    assert_eq!(run(unpack, Reply::Abort), Outcome::Cancelled);
}

#[test]
fn a_write_that_fails_midway_keeps_the_old_archive_and_files() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let (first, second) = pair(root);
    // Data that does not compress, far over the limit.
    fs::write(&first, noise(200_000)).unwrap();
    fs::write(&second, noise(100_000)).unwrap();
    let big = root.join("big.zip");
    let sources = [first, second];
    assert_eq!(
        run(pack(PackFormat::Zip, &sources, &big), Reply::Abort),
        Outcome::Ok
    );
    let small = root.join("small");
    fs::write(&small, noise(60_000)).unwrap();
    for (format, ending) in FORMATS {
        let archive = root.join(format!("a.{ending}"));
        let small = std::slice::from_ref(&small);
        assert_eq!(
            run(pack(format, small, &archive), Reply::Abort),
            Outcome::Ok
        );
    }
    for (_, ending) in FORMATS {
        let kept = root.join(format!("a.{ending}"));
        let other = AddToArchive::new(&kept, vec![Location::local(&sources[0])], PathBuf::new());
        assert_eq!(run(other, Reply::Abort), Outcome::Ok);
    }
    fs::write(root.join("linked.tar"), linked_tar(&noise(100_000))).unwrap();
    fs::create_dir(root.join("to")).unwrap();
    fs::write(root.join("to/first"), b"old first").unwrap();
    let before = files(root);
    let name = format!(
        "{}::limited_archive_child",
        module_path!().split_once("::").unwrap().1
    );
    // 64 blocks: 32 KiB or 64 KiB, as the shell counts them.
    let status = std::process::Command::new("sh")
        .args([
            "-c",
            "trap '' XFSZ; ulimit -f 64; exec \"$0\" --exact \"$1\"",
        ])
        .arg(std::env::current_exe().unwrap())
        .arg(name)
        .env(LIMITED, root)
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "{status}");
    assert_eq!(files(root), before);
}

/// Names the damage [`damaged_seven_zip_child`] finds done by its `7z`.
const DAMAGE: &str = "LCMD_TEST_7Z_DAMAGE";

/// What a `7z` that fails without saying so does after it ran (in `$out`, its
/// output folder), or to its listing.
const DAMAGES: [(&str, &str); 5] = [
    ("short", "truncate -s 10 \"$out/first\""),
    ("missing", "rm \"$out/second\""),
    ("nothing", "rm \"$out/first\" \"$out/second\""),
    ("renamed", "mv \"$out/second\" \"$out/second_\""),
    ("unsized", ""),
];

/// Unpacks over older files with a `7z` that [`DAMAGES`] them: does nothing
/// unless started by [`a_member_the_tool_did_not_write_keeps_the_old_file`].
#[test]
fn damaged_seven_zip_child() {
    let Ok(damage) = std::env::var(DAMAGE) else {
        return;
    };
    let dir = tempdir().unwrap();
    let (archive, target) = to_unpack(dir.path(), PackFormat::SevenZip);
    // Only the run that unpacks is to find the damaging `7z`.
    let wrapper = PathBuf::from(std::env::var_os("LCMD_TEST_7Z_WRAPPER").unwrap());
    fs::write(wrapper.join("armed"), "").unwrap();
    let outcome = run(
        Unpack::new(&archive, &target).with_conflict_policy(ConflictPolicy::Overwrite),
        Reply::Abort,
    );
    let new_first = vec![b'f'; 3000];
    let (old_first, old_second) = (b"old first".to_vec(), b"old second".to_vec());
    let failed = |outcome: &Outcome| -> Vec<PathBuf> {
        let Outcome::Partial { errors, .. } = outcome else {
            panic!("{damage}: {outcome:?}");
        };
        errors
            .iter()
            .map(|error| match &error.location {
                Location::Local(path) => path.strip_prefix(&target).unwrap().to_path_buf(),
                other => panic!("{damage}: {other:?}"),
            })
            .collect()
    };
    let now = |name: &str| fs::read(target.join(name)).unwrap();
    match damage.as_str() {
        "short" => {
            assert_eq!(failed(&outcome), [Path::new("first")]);
            assert_eq!(now("first"), old_first);
            assert_eq!(now("second"), b"second");
        }
        "missing" => {
            assert_eq!(failed(&outcome), [Path::new("second")]);
            assert_eq!(now("first"), new_first);
            assert_eq!(now("second"), old_second);
        }
        "nothing" => {
            assert_eq!(failed(&outcome), [Path::new("first"), Path::new("second")]);
            assert_eq!(now("first"), old_first);
            assert_eq!(now("second"), old_second);
        }
        // What the tool wrote under another name is no missing member.
        "renamed" => {
            assert_eq!(outcome, Outcome::Ok);
            assert_eq!(now("second_"), b"second");
            assert_eq!(now("second"), old_second);
        }
        _ => {
            assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
            assert_eq!(now("first"), old_first);
            assert_eq!(now("second"), old_second);
        }
    }
}

#[test]
fn a_member_the_tool_did_not_write_keeps_the_old_file() {
    let Some(real) = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|folder| folder.join("7z"))
        .find(|tool| tool.is_file())
    else {
        return;
    };
    let name = format!(
        "{}::damaged_seven_zip_child",
        module_path!().split_once("::").unwrap().1
    );
    let mut failed = Vec::new();
    for (damage, command) in DAMAGES {
        let wrapper = tempdir().unwrap();
        let real = real.display();
        // It does its damage only once the archive was made.
        let armed = wrapper.path().join("armed");
        let armed = armed.display();
        let script = if damage == "unsized" {
            format!(
                "#!/bin/sh\n\
                 if [ \"$1\" = l ] && [ -e '{armed}' ]; then\n\
                 '{real}' \"$@\" | sed 's/^Size = .*/Size = /'\n\
                 else exec '{real}' \"$@\"; fi\n"
            )
        } else {
            format!(
                "#!/bin/sh\n\
                 '{real}' \"$@\" || exit $?\n\
                 [ \"$1\" = x ] && [ -e '{armed}' ] || exit 0\n\
                 for a; do case $a in -o*) out=${{a#-o}};; esac; done\n\
                 {command}\n"
            )
        };
        let tool = wrapper.path().join("7z");
        fs::write(&tool, script).unwrap();
        fs::set_permissions(&tool, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let mut path = wrapper.path().as_os_str().to_owned();
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap());
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name])
            .env(DAMAGE, damage)
            .env("LCMD_TEST_7Z_WRAPPER", wrapper.path())
            .env("PATH", path)
            .status()
            .unwrap();
        if !status.success() {
            failed.push(damage);
        }
    }
    assert!(failed.is_empty(), "{failed:?}");
}

/// Unpacks `archive` into `target` and gives every question about an error the
/// next of `answers`. Returns the outcome and, for each question, whether it
/// offered Retry.
fn unpack_answering(archive: &Path, target: &Path, answers: Vec<Answer>) -> (Outcome, Vec<bool>) {
    let mut manager = JobManager::new(1);
    manager.set_conflict_policy(ConflictPolicy::Overwrite);
    let events = manager.subscribe();
    let id = manager.submit(Unpack::new(archive, target));
    let mut answers = answers.into_iter();
    let mut asked = Vec::new();
    loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::Question {
                question: JobQuestion::Error { can_retry, err, .. },
                reply,
                ..
            } => {
                asked.push(can_retry);
                let answer = answers.next();
                reply
                    .send(answer.unwrap_or_else(|| panic!("one question too many: {err}")))
                    .unwrap();
            }
            JobEvent::State {
                id: event,
                state: JobState::Finished(outcome),
            } if event == id => return (outcome, asked),
            _ => {}
        }
    }
}

/// An archive of a file that takes several writes, `big`, and a short one,
/// `small`.
fn two_members(root: &Path, format: PackFormat, name: &str) -> (PathBuf, Vec<(PathBuf, Vec<u8>)>) {
    let from = root.join("from");
    fs::create_dir_all(&from).unwrap();
    fs::write(from.join("big"), noise(3_000_000)).unwrap();
    fs::write(from.join("small"), b"small").unwrap();
    let archive = root.join(format!("a.{name}"));
    let sources = [from.join("big"), from.join("small")];
    assert_eq!(
        run(pack(format, &sources, &archive), Reply::Abort),
        Outcome::Ok
    );
    (archive, files(&from))
}

/// Retry writes what was in hand once more, also from an archive that is read
/// as one stream; Skip leaves nothing of the member and goes on.
#[test]
fn a_write_error_while_unpacking_is_asked_about() {
    for (format, name) in FORMATS {
        let root = tempdir().unwrap();
        let (archive, members) = two_members(root.path(), format, name);
        for (point, nth) in [(Point::Create, 1), (Point::Write, 1), (Point::Write, 2)] {
            let what = format!("{name}, {point:?} {nth}");
            let target = tempdir().unwrap();
            let fault = arm(target.path(), point, nth, Action::Fail(ENOSPC));
            let (outcome, asked) = unpack_answering(&archive, target.path(), vec![Answer::Retry]);
            assert!(
                hits(&fault) >= nth,
                "{what}: {outcome:?} {:?} {asked:?} {:?}",
                hits(&fault),
                names(target.path())
            );
            drop(fault);
            assert_eq!(outcome, Outcome::Ok, "{what}");
            assert_eq!(asked, [true], "{what}");
            assert_eq!(files(target.path()), members, "{what}");
        }
        for (point, can_retry) in [
            (Point::Create, true),
            (Point::Write, true),
            (Point::Close, false),
            (Point::Rename, false),
        ] {
            let what = format!("{name}, {point:?}");
            let target = tempdir().unwrap();
            fs::write(target.path().join("big"), b"older").unwrap();
            let fault = arm(target.path(), point, 1, Action::Fail(EIO));
            let (outcome, asked) = unpack_answering(&archive, target.path(), vec![Answer::Skip]);
            drop(fault);
            let Outcome::Partial { errors, .. } = outcome else {
                panic!("{what}: {outcome:?}");
            };
            assert_eq!(errors.len(), 1, "{what}");
            assert_eq!(
                errors[0].location,
                Location::local(target.path().join("big")),
                "{what}"
            );
            assert_eq!(asked, [can_retry], "{what}");
            // The older file and the other member, and nothing else.
            assert_eq!(
                files(target.path()),
                [("big".into(), b"older".to_vec()), members[1].clone()],
                "{what}"
            );
        }
        let target = tempdir().unwrap();
        let _fault = arm(target.path(), Point::Write, 1, Action::Fail(ENOSPC));
        let (outcome, _) = unpack_answering(&archive, target.path(), vec![Answer::Abort]);
        assert_eq!(outcome, Outcome::Cancelled, "{name}");
        assert_eq!(files(target.path()), [], "{name}");
    }
}

/// One answer covers the rest of a full disk, and a remembered Retry does not
/// stand for one that cannot be done.
#[test]
fn an_answer_for_all_write_errors_of_a_kind_holds_for_the_unpack() {
    let root = tempdir().unwrap();
    let (archive, members) = two_members(root.path(), PackFormat::TarGz, "a.tar.gz");

    let target = tempdir().unwrap();
    let _full: Vec<_> = (1..=2)
        .map(|nth| arm(target.path(), Point::Write, nth, Action::Fail(ENOSPC)))
        .collect();
    let all = Answer::ApplyToAll(Box::new(Answer::Skip));
    let (outcome, asked) = unpack_answering(&archive, target.path(), vec![all]);
    let Outcome::Partial { errors, .. } = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!((errors.len(), asked.len()), (2, 1));
    assert_eq!(files(target.path()), []);

    let target = tempdir().unwrap();
    let _write = arm(target.path(), Point::Write, 1, Action::Fail(EIO));
    let _close = arm(target.path(), Point::Close, 2, Action::Fail(EIO));
    let answers = vec![Answer::ApplyToAll(Box::new(Answer::Retry)), Answer::Skip];
    let (outcome, asked) = unpack_answering(&archive, target.path(), answers);
    assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
    assert_eq!(asked, [true, false]);
    assert_eq!(files(target.path()), [members[0].clone()]);
}

/// The folders are checked again after a question: one that has become a link
/// leads nowhere out of the target.
#[test]
fn a_retry_checks_the_folders_again() {
    let root = tempdir().unwrap();
    let from = root.path().join("from/dir");
    fs::create_dir_all(&from).unwrap();
    fs::write(from.join("file"), b"data").unwrap();
    let archive = root.path().join("a.tar");
    assert_eq!(
        run(pack(PackFormat::Tar, &[from], &archive), Reply::Abort),
        Outcome::Ok
    );
    let target = tempdir().unwrap();
    let outside = tempdir().unwrap();
    let (folder, elsewhere) = (target.path().join("dir"), outside.path().to_path_buf());
    let file = target.path().join("dir/file");
    let _swap = arm(
        &file,
        Point::Create,
        1,
        Action::Call(Arc::new(move |_| {
            fs::remove_dir(&folder).unwrap();
            std::os::unix::fs::symlink(&elsewhere, &folder).unwrap();
        })),
    );
    let _fail = arm(&file, Point::Create, 1, Action::Fail(EIO));
    let (outcome, asked) = unpack_answering(&archive, target.path(), vec![Answer::Retry]);
    assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
    assert_eq!(asked, [true]);
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
}

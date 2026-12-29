//! What another program makes under a name that was free while a job unpacks,
//! packs, splits, joins or renames many files: it is not replaced, and the item
//! that was to get the name fails.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tempfile::tempdir;

use super::fault_tests::{Reply, run};
use super::late_tests::Late;
use super::{Pack, PackFormat, PackOptions, Unpack};
use crate::Location;
use crate::fileops::fault::{Action, Armed, Point, arm};
use crate::jobs::{ConflictPolicy, Outcome};
use crate::rename::{MultiRename, RenameItem, RenamePlan, RenameResults, UndoMultiRename};
use crate::split::{JoinFiles, SplitFile};

const EINVAL: i32 = 22;
const LATE: [Late; 3] = [Late::File, Late::Folder, Late::Link];

/// Makes `late` at `at` when a job reaches `point` below `root` for the `nth`
/// time.
fn late_at(root: &Path, point: Point, nth: usize, late: Late, at: PathBuf) -> Armed {
    let call = move |_: &Path| late.make(&at);
    arm(root, point, nth, Action::Call(Arc::new(call)))
}

/// Below `root` the system knows no rename that never replaces.
fn plain_renames(root: &Path) -> Vec<Armed> {
    (1..=12)
        .map(|nth| arm(root, Point::NoReplace, nth, Action::Fail(EINVAL)))
        .collect()
}

fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The one item that failed, as its name was taken; nothing was skipped.
#[track_caller]
fn assert_taken(outcome: &Outcome, at: &Path, what: &str) {
    let Outcome::Partial {
        errors, skipped, ..
    } = outcome
    else {
        panic!("{what}: {outcome:?}");
    };
    assert!(skipped.is_empty(), "{what}: {outcome:?}");
    let [error] = errors.as_slice() else {
        panic!("{what}: {outcome:?}");
    };
    assert_eq!(error.location, Location::local(at), "{what}");
    assert!(
        error.message.to_string().contains("xists"),
        "{what}: {error:?}"
    );
}

/// An archive with the files `first` and `second` and the link `link`, and an
/// empty folder.
fn packed(root: &Path, format: PackFormat) -> (PathBuf, PathBuf) {
    let from = root.join("from");
    fs::create_dir(&from).unwrap();
    fs::write(from.join("first"), "1").unwrap();
    fs::write(from.join("second"), "2").unwrap();
    symlink("first", from.join("link")).unwrap();
    let archive = root.join("archive");
    let sources = ["first", "second", "link"]
        .map(|name| Location::local(from.join(name)))
        .to_vec();
    let options = PackOptions {
        format,
        ..PackOptions::default()
    };
    assert_eq!(
        run(Pack::new(sources, &archive, options), Reply::Abort),
        Outcome::Ok
    );
    let to = root.join("to");
    fs::create_dir(&to).unwrap();
    (archive, to)
}

const FORMATS: [PackFormat; 3] = [PackFormat::Tar, PackFormat::Zip, PackFormat::SevenZip];

#[test]
fn an_unpack_replaces_no_file_that_appears() {
    for format in FORMATS {
        for late in LATE {
            for (name, point) in [("first", Point::Rename), ("link", Point::Create)] {
                for plain in [false, true] {
                    let what = format!("{format:?} {late:?} {name}, plain {plain}");
                    let dir = tempdir().unwrap();
                    let (archive, to) = packed(dir.path(), format);
                    let at = to.join(name);
                    let _late = late_at(&at, point, 1, late, at.clone());
                    let _plain = plain.then(|| plain_renames(&to));
                    let outcome = run(Unpack::new(&archive, &to), Reply::Abort);
                    assert_taken(&outcome, &at, &what);
                    assert!(late.is_at(&at), "{what}: replaced");
                    // The others are there, and nothing else.
                    assert_eq!(names(&to), ["first", "link", "second"], "{what}");
                    assert_eq!(read(&to.join("second")), "2", "{what}");
                }
            }
        }
    }
}

#[test]
fn an_unpack_that_is_to_overwrite_does_so_with_a_file_that_appears() {
    for format in FORMATS {
        let dir = tempdir().unwrap();
        let (archive, to) = packed(dir.path(), format);
        let at = to.join("first");
        let _late = late_at(&at, Point::Rename, 1, Late::File, at.clone());
        let mut unpack = Unpack::new(&archive, &to);
        unpack.conflict_policy = ConflictPolicy::Overwrite;
        assert_eq!(run(unpack, Reply::Abort), Outcome::Ok, "{format:?}");
        assert_eq!(read(&at), "1", "{format:?}");
    }
}

#[test]
fn a_member_stored_twice_still_replaces_the_file_of_the_first_copy() {
    let dir = tempdir().unwrap();
    let archive = dir.path().join("a.tar");
    let mut tar = tar::Builder::new(fs::File::create(&archive).unwrap());
    for content in ["old", "new"] {
        let mut header = tar::Header::new_gnu();
        header.set_size(3);
        header.set_mode(0o644);
        tar.append_data(&mut header, "file", content.as_bytes())
            .unwrap();
    }
    tar.finish().unwrap();
    let to = dir.path().join("to");
    assert_eq!(run(Unpack::new(&archive, &to), Reply::Abort), Outcome::Ok);
    assert_eq!(read(&to.join("file")), "new");
}

#[test]
fn a_pack_replaces_no_file_that_appears() {
    for format in [PackFormat::Tar, PackFormat::Zip] {
        for late in LATE {
            for plain in [false, true] {
                let what = format!("{format:?} {late:?}, plain {plain}");
                let dir = tempdir().unwrap();
                let source = dir.path().join("source");
                fs::write(&source, "1").unwrap();
                let out = dir.path().join("out");
                fs::create_dir(&out).unwrap();
                let archive = out.join("archive");
                // The archive is written and on the disk.
                let _late = late_at(&archive, Point::Close, 1, late, archive.clone());
                let _plain = plain.then(|| plain_renames(&out));
                let options = PackOptions {
                    format,
                    ..PackOptions::default()
                };
                let pack = Pack::new(vec![Location::local(source)], &archive, options);
                let outcome = run(pack, Reply::Abort);
                assert!(
                    matches!(&outcome, Outcome::Failed(text)
                        if text.contains("destination already exists")),
                    "{what}: {outcome:?}"
                );
                assert!(late.is_at(&archive), "{what}: replaced");
                assert_eq!(names(&out), ["archive"], "{what}");
            }
        }
    }
}

#[test]
fn a_volume_whose_name_is_taken_leaves_none_of_them() {
    for late in LATE {
        for plain in [false, true] {
            let what = format!("{late:?}, plain {plain}");
            let dir = tempdir().unwrap();
            let source = dir.path().join("noise");
            let mut state = 1_u32;
            let noise: Vec<u8> = std::iter::repeat_with(|| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                state.to_be_bytes()[0]
            })
            .take(200_000)
            .collect();
            fs::write(&source, noise).unwrap();
            let out = dir.path().join("out");
            fs::create_dir(&out).unwrap();
            let options = PackOptions {
                format: PackFormat::SevenZip,
                volume_size: Some(81_920),
                ..PackOptions::default()
            };
            let pack = Pack::new(vec![Location::local(source)], out.join("a.7z"), options);
            let at = out.join("a.7z.002");
            let _late = late_at(&at, Point::Rename, 1, late, at.clone());
            let _plain = plain.then(|| plain_renames(&out));
            let outcome = run(pack, Reply::Abort);
            assert!(matches!(outcome, Outcome::Failed(_)), "{what}: {outcome:?}");
            assert!(late.is_at(&at), "{what}: replaced");
            assert_eq!(names(&out), ["a.7z.002"], "{what}");
        }
    }
}

/// `big` of 25 bytes, and the folder its parts of 10 bytes go to.
fn to_split(root: &Path) -> (SplitFile, PathBuf) {
    let big = root.join("big");
    fs::write(&big, "aaaaaaaaaabbbbbbbbbbccccc").unwrap();
    let out = root.join("out");
    fs::create_dir(&out).unwrap();
    let split = SplitFile::new(Location::local(big), Location::local(&out), 10, false);
    (split, out)
}

#[test]
fn a_split_replaces_no_part_that_appears() {
    for late in LATE {
        for plain in [false, true] {
            // While the first part is written, and right before the second one
            // gets its name.
            for (point, nth) in [(Point::Write, 1), (Point::Rename, 2)] {
                let what = format!("{late:?} {point:?}, plain {plain}");
                let dir = tempdir().unwrap();
                let (split, out) = to_split(dir.path());
                let at = out.join("big.002");
                let _late = late_at(&out, point, nth, late, at.clone());
                let _plain = plain.then(|| plain_renames(&out));
                let outcome = run(split, Reply::Abort);
                assert!(matches!(outcome, Outcome::Failed(_)), "{what}: {outcome:?}");
                assert!(late.is_at(&at), "{what}: replaced");
                assert_eq!(names(&out), ["big.002"], "{what}");
            }
        }
    }
}

#[test]
fn a_split_replaces_no_size_file_that_appears() {
    for late in LATE {
        let dir = tempdir().unwrap();
        let (split, out) = to_split(dir.path());
        let at = out.join("big.crc");
        let _late = late_at(&out, Point::Rename, 4, late, at.clone());
        assert_taken(&run(split, Reply::Abort), &at, &format!("{late:?}"));
        assert!(late.is_at(&at), "{late:?}: replaced");
        assert_eq!(
            names(&out),
            ["big.001", "big.002", "big.003", "big.crc"],
            "{late:?}"
        );
    }
}

fn to_join(root: &Path, crc: Option<&str>) -> (JoinFiles, PathBuf) {
    let parts = [root.join("big.001"), root.join("big.002")];
    fs::write(&parts[0], "one ").unwrap();
    fs::write(&parts[1], "two").unwrap();
    let crc = crc.map(|text| {
        fs::write(root.join("big.crc"), text).unwrap();
        Location::local(root.join("big.crc"))
    });
    let out = root.join("out");
    fs::create_dir(&out).unwrap();
    let (join, _) = JoinFiles::new(
        parts.iter().map(Location::local).collect(),
        Location::local(out.join("big")),
        crc,
        None,
        "big".to_owned(),
    );
    (join, out)
}

#[test]
fn a_join_replaces_no_file_that_appears() {
    for late in LATE {
        for plain in [false, true] {
            for point in [Point::Write, Point::Rename] {
                let what = format!("{late:?} {point:?}, plain {plain}");
                let dir = tempdir().unwrap();
                let (join, out) = to_join(dir.path(), None);
                let at = out.join("big");
                let _late = late_at(&out, point, 1, late, at.clone());
                let _plain = plain.then(|| plain_renames(&out));
                let outcome = run(join, Reply::Abort);
                assert!(matches!(outcome, Outcome::Failed(_)), "{what}: {outcome:?}");
                assert!(late.is_at(&at), "{what}: replaced");
                assert_eq!(names(&out), ["big"], "{what}");
            }
        }
    }
}

#[test]
fn a_damaged_join_takes_the_next_name_when_the_picked_one_is_taken() {
    let dir = tempdir().unwrap();
    let (join, out) = to_join(dir.path(), Some("filename=big\nsize=9\ncrc32=00000000\n"));
    fs::write(out.join("big"), "old").unwrap();
    let at = out.join("big (1)");
    let _late = late_at(&out, Point::Rename, 1, Late::File, at.clone());
    let outcome = super::fault_tests::run_with_overwrite(join);
    assert!(
        matches!(&outcome, Outcome::Partial { errors, .. }
            if errors[0].location == Location::local(out.join("big (2)"))),
        "{outcome:?}"
    );
    assert!(Late::File.is_at(&at));
    assert_eq!(read(&out.join("big")), "old");
    assert_eq!(read(&out.join("big (2)")), "one two");
    assert_eq!(names(&out), ["big", "big (1)", "big (2)"]);
}

/// Files that hold their own names, and the job that renames them.
fn to_rename(root: &Path, pairs: &[(&str, &str)]) -> (MultiRename, RenameResults) {
    let items = pairs
        .iter()
        .map(|(from, to)| {
            fs::write(root.join(from), from).unwrap();
            RenameItem {
                from: root.join(from),
                to: root.join(to),
                error: None,
                skipped: None,
            }
        })
        .collect();
    MultiRename::new(RenamePlan { items })
}

#[test]
fn a_multi_rename_replaces_nothing_that_appears() {
    for late in LATE {
        for plain in [false, true] {
            let what = format!("{late:?}, plain {plain}");
            let dir = tempdir().unwrap();
            let (job, _) = to_rename(dir.path(), &[("a", "b"), ("c", "d")]);
            let at = dir.path().join("d");
            let _late = late_at(&dir.path().join("c"), Point::Rename, 1, late, at.clone());
            let _plain = plain.then(|| plain_renames(dir.path()));
            let outcome = run(job, Reply::Abort);
            let Outcome::Failed(message) = &outcome else {
                panic!("{what}: {outcome:?}");
            };
            assert!(
                message.to_string().contains("destination already exists"),
                "{what}: {message}"
            );
            assert!(late.is_at(&at), "{what}: replaced");
            // The first one has its old name again.
            assert_eq!(names(dir.path()), ["a", "c", "d"], "{what}");
            assert_eq!(read(&dir.path().join("a")), "a", "{what}");
            assert_eq!(read(&dir.path().join("c")), "c", "{what}");
        }
    }
}

#[test]
fn a_cycle_and_the_way_back_replace_nothing_that_appears() {
    // The third rename gives "a" its new name; "b" has a temporary one.
    let dir = tempdir().unwrap();
    let (job, results) = to_rename(dir.path(), &[("a", "b"), ("b", "a")]);
    let at = dir.path().join("b");
    let _late = late_at(dir.path(), Point::Rename, 3, Late::File, at.clone());
    // "b" could not go back: it is named with where it is.
    let outcome = run(job, Reply::Abort);
    assert!(
        matches!(&outcome, Outcome::Partial { errors, .. } if !errors.is_empty()),
        "{outcome:?}"
    );
    assert!(Late::File.is_at(&at));
    assert_eq!(read(&dir.path().join("a")), "a");
    let moved = results.get().unwrap().moved;
    assert_eq!(moved.len(), 1, "{moved:?}");
    assert_eq!(read(&moved[0].1), "b");
}

#[test]
fn an_undo_of_a_multi_rename_replaces_nothing_that_appears() {
    let dir = tempdir().unwrap();
    let (job, results) = to_rename(dir.path(), &[("a", "b")]);
    assert_eq!(run(job, Reply::Abort), Outcome::Ok);
    let (undo, _) = UndoMultiRename::new(results.get().unwrap().record.unwrap());
    let at = dir.path().join("a");
    let _late = late_at(dir.path(), Point::Rename, 1, Late::File, at.clone());
    let outcome = run(undo, Reply::Abort);
    assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
    assert!(Late::File.is_at(&at));
    assert_eq!(read(&dir.path().join("b")), "a");
}

#[test]
fn a_change_of_case_and_a_swap_still_work() {
    for plain in [false, true] {
        let dir = tempdir().unwrap();
        let _plain = plain.then(|| plain_renames(dir.path()));
        let pairs = [("name", "Name"), ("a", "b"), ("b", "a")];
        let (job, _) = to_rename(dir.path(), &pairs);
        assert_eq!(run(job, Reply::Abort), Outcome::Ok, "plain {plain}");
        for (from, to) in pairs {
            assert_eq!(read(&dir.path().join(to)), from, "plain {plain}");
        }
    }
}

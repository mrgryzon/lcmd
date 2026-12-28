//! Unpacking archives whose members meet on a target that ignores case.
//!
//! Where the test folder ignores case itself (Windows; on Linux with `TMPDIR`
//! on a tmpfs mounted with `casefold`, after `chattr +F`), the jobs meet the
//! real thing; elsewhere [`Folding::Emulated`] finds an existing name whatever
//! its case.
use std::io::Write as _;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use super::*;
use crate::jobs::{JobEvent, JobQuestion, JobState, Operation, Outcome};
use crate::ops::archive::external::ExternalEntry;
use crate::ops::archive::external_passes::{Staged, assign, selection_switches};
use crate::ops::archive::{TestArchive, Unpack};
use crate::vfs::archive::iso::test_builder::IsoBuilder;
use crate::vfs::archive::vdisk::test_fixtures as fixtures;
use crate::{BasicPlatform, JobManager, VfsRegistry};

#[path = "../../../../../lcmd-formats/tests/support/cue_builder.rs"]
mod cue_builder;

/// `path`, or the existing entry of its folder that a file system ignoring
/// case would find for it.
pub(in crate::fileops::ops::archive) fn existing_spelling(path: &Path) -> PathBuf {
    let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
        return path.to_path_buf();
    };
    if exists(path) {
        return path.to_path_buf();
    }
    fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name())
        .find(|existing| fold_name(existing) == fold_name(name))
        .map_or_else(|| path.to_path_buf(), |existing| folder.join(existing))
}

/// A member of a test archive.
#[derive(Clone, Copy)]
pub(in crate::fileops::ops::archive) enum Item {
    File(&'static str, &'static str),
    Dir(&'static str),
    Link(&'static str, &'static str),
}
use Item::{Dir, File, Link};

const TWINS: &[Item] = &[File("a.txt", "lower"), File("A.txt", "UPPER!")];
const MIXED: &[Item] = &[
    Dir("Dir"),
    File("Dir/x", "x"),
    Dir("dir"),
    File("dir/y", "y"),
    File("b", "file b"),
    Dir("B"),
    File("B/z", "z"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::fileops::ops::archive) enum Format {
    Zip,
    Tar,
    SevenZip,
    Rar,
    Iso,
    RawCd,
}
const FORMATS: [Format; 6] = [
    Format::Zip,
    Format::Tar,
    Format::SevenZip,
    Format::Rar,
    Format::Iso,
    Format::RawCd,
];

fn have_seven_zip() -> bool {
    Command::new("7z")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok()
}

fn zip(items: &[Item]) -> Vec<u8> {
    let options = zip::write::SimpleFileOptions::default();
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for item in items {
        match *item {
            File(name, data) => {
                zip.start_file(name, options).unwrap();
                zip.write_all(data.as_bytes()).unwrap();
            }
            Dir(name) => zip.add_directory(name, options).unwrap(),
            Link(name, target) => zip.add_symlink(name, target, options).unwrap(),
        }
    }
    zip.finish().unwrap().into_inner()
}

fn tar_entry(
    builder: &mut tar::Builder<Vec<u8>>,
    name: &str,
    kind: tar::EntryType,
    target: Option<&str>,
    data: &str,
) {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(kind);
    header.set_mode(if kind.is_dir() { 0o755 } else { 0o644 });
    header.set_mtime(1_000_000_000);
    header.set_size(data.len() as u64);
    if let Some(target) = target {
        header.set_link_name(target).unwrap();
    }
    builder
        .append_data(&mut header, name, data.as_bytes())
        .unwrap();
}

fn tar(items: &[Item]) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    for item in items {
        match *item {
            File(name, data) => {
                tar_entry(&mut builder, name, tar::EntryType::Regular, None, data);
            }
            Dir(name) => tar_entry(&mut builder, name, tar::EntryType::Directory, None, ""),
            Link(name, target) => {
                tar_entry(
                    &mut builder,
                    name,
                    tar::EntryType::Symlink,
                    Some(target),
                    "",
                );
            }
        }
    }
    builder.into_inner().unwrap()
}

/// A RAR 5 archive with stored members.
fn rar(items: &[Item]) -> Vec<u8> {
    fn number(mut value: usize) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let byte = u8::try_from(value & 0x7F).unwrap();
            value >>= 7;
            if value == 0 {
                out.push(byte);
                return out;
            }
            out.push(byte | 0x80);
        }
    }
    fn block(body: &[u8]) -> Vec<u8> {
        let checked = [number(body.len()), body.to_vec()].concat();
        [crc32fast::hash(&checked).to_le_bytes().to_vec(), checked].concat()
    }
    let mut out = b"Rar!\x1a\x07\x01\x00".to_vec();
    out.extend(block(&[1, 0, 0]));
    for item in items {
        let (name, data, dir) = match *item {
            File(name, data) => (name, data.as_bytes(), false),
            Dir(name) => (name, &b""[..], true),
            Link(..) => unreachable!("no links in RAR test archives"),
        };
        let mut body = vec![2, if dir { 0 } else { 2 }];
        if !dir {
            body.extend(number(data.len()));
        }
        body.push(if dir { 1 } else { 4 });
        body.extend(number(data.len()));
        body.extend(number(if dir { 0o40_755 } else { 0o100_644 }));
        if !dir {
            body.extend(crc32fast::hash(data).to_le_bytes());
        }
        body.extend([0, 1]);
        body.extend(number(name.len()));
        body.extend(name.as_bytes());
        out.extend(block(&body));
        out.extend(data);
    }
    out.extend(block(&[5, 0, 0]));
    out
}

/// A 7z archive: made of files with other names, renamed in the archive (so
/// that it can be made where case is ignored).
fn seven_zip(root: &Path, items: &[Item]) -> Vec<u8> {
    let work = tempfile::tempdir_in(root).unwrap();
    let archive = work.path().join("made.7z");
    let mut names = Vec::new();
    let mut renames = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let plain = format!("n{index}");
        let path = work.path().join(&plain);
        let name = match *item {
            File(name, data) => {
                fs::write(path, data).unwrap();
                name
            }
            Dir(name) => {
                fs::create_dir(path).unwrap();
                name
            }
            Link(name, target) => {
                super::super::make_symlink(Path::new(target), &path).unwrap();
                name
            }
        };
        renames.extend([
            plain.clone(),
            name.replace('/', std::path::MAIN_SEPARATOR_STR),
        ]);
        names.push(plain);
    }
    for arguments in [
        [vec!["a".into(), "-snl".into(), "made.7z".into()], names].concat(),
        [vec!["rn".into(), "-ssc".into(), "made.7z".into()], renames].concat(),
    ] {
        let status = Command::new("7z")
            .args(&arguments)
            .current_dir(work.path())
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "{arguments:?}");
    }
    fs::read(archive).unwrap()
}

/// Writes an archive of `items`; `None` when 7-Zip is needed and missing.
pub(in crate::fileops::ops::archive) fn make(
    root: &Path,
    format: Format,
    items: &[Item],
) -> Option<PathBuf> {
    if matches!(format, Format::SevenZip | Format::Rar) && !have_seven_zip() {
        eprintln!("{format:?}: skipped, no 7z");
        return None;
    }
    let iso = |items: &[Item]| {
        items
            .iter()
            .fold(IsoBuilder::new("case"), |iso, item| match *item {
                File(name, data) => iso.file(name, data.as_bytes()),
                Dir(name) => iso.dir(name),
                Link(name, target) => iso.symlink(name, target),
            })
            .build()
            .bytes
    };
    let (name, bytes) = match format {
        Format::Zip => ("t.zip", zip(items)),
        Format::Tar => ("t.tar", tar(items)),
        Format::SevenZip => ("t.7z", seven_zip(root, items)),
        Format::Rar => ("t.rar", rar(items)),
        Format::Iso => ("t.iso", iso(items)),
        Format::RawCd => ("t.bin", cue_builder::raw_sectors(&iso(items), 1)),
    };
    let path = root.join(name);
    fs::write(&path, bytes).unwrap();
    Some(path)
}

/// Unpacks into a target that ignores case.
pub(in crate::fileops::ops::archive) fn unpack(archive: &Path, target: &Path) -> Unpack {
    let job = Unpack::new(archive, target);
    if folder_ignores_case(target.parent().unwrap()) {
        job
    } else {
        job.ignoring_case()
    }
}

/// Runs the job, answering its conflict questions with `answer`; returns the
/// outcome and the names asked about.
pub(in crate::fileops::ops::archive) fn run(
    operation: impl Operation + 'static,
    answer: impl Fn(usize) -> Answer,
) -> (Outcome, Vec<String>) {
    let manager =
        JobManager::with_services(1, Arc::new(VfsRegistry::default()), Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(operation);
    let mut asked = Vec::new();
    loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::Question {
                question: JobQuestion::Conflict { dst, .. },
                reply,
                ..
            } => {
                let Location::Local(path) = dst else {
                    panic!("{dst:?}")
                };
                asked.push(path.file_name().unwrap().to_string_lossy().into_owned());
                assert!(asked.len() < 50, "asked for ever: {asked:?}");
                reply.send(answer(asked.len())).unwrap();
            }
            JobEvent::Question { question, .. } => panic!("{question:?}"),
            JobEvent::State {
                id: event,
                state: JobState::Finished(outcome),
            } if event == id => return (outcome, asked),
            _ => {}
        }
    }
}

/// The contents of every file below `root`, sorted.
fn data(root: &Path) -> Vec<String> {
    let mut found: Vec<_> = walkdir::WalkDir::new(root)
        .into_iter()
        .map(Result::unwrap)
        .filter(|entry| entry.file_type().is_file())
        .map(|entry| fs::read_to_string(entry.path()).unwrap())
        .collect();
    found.sort();
    found
}

fn failed(outcome: &Outcome) -> usize {
    match outcome {
        Outcome::Ok => 0,
        Outcome::Partial { errors, .. } => errors.len(),
        other => panic!("{other:?}"),
    }
}

fn skipped(outcome: &Outcome) -> usize {
    match outcome {
        Outcome::Ok => 0,
        Outcome::Partial { skipped, .. } => skipped.len(),
        other => panic!("{other:?}"),
    }
}

/// Checks every answer and policy for an archive with the members `TWINS`.
fn check_twins(what: &str, archive: &Path, root: &Path) {
    let both = ["UPPER!", "lower"];
    let one = |target: &Path| {
        let data = data(target);
        assert_eq!(data.len(), 1, "{what}: {data:?}");
        assert!(both.contains(&data[0].as_str()), "{what}: {data:?}");
    };
    let target = |name: &str| root.join(format!("{what}-{name}"));

    let out = target("rename");
    let (outcome, asked) = run(unpack(archive, &out), |_| Answer::Rename(String::new()));
    assert_eq!(outcome, Outcome::Ok, "{what}");
    assert_eq!(asked.len(), 1, "{what}");
    assert_eq!(data(&out), both, "{what}");

    let out = target("name");
    let (outcome, _) = run(unpack(archive, &out), |_| Answer::Rename("other".into()));
    assert_eq!(outcome, Outcome::Ok, "{what}");
    assert!(out.join("other").is_file(), "{what}");
    assert_eq!(data(&out), both, "{what}");

    let out = target("skip");
    let (outcome, asked) = run(unpack(archive, &out), |_| Answer::Skip);
    assert_eq!((skipped(&outcome), asked.len()), (1, 1), "{what}");
    one(&out);

    let out = target("overwrite");
    let (outcome, asked) = run(unpack(archive, &out), |_| Answer::Overwrite);
    assert_eq!((outcome, asked.len()), (Outcome::Ok, 1), "{what}");
    one(&out);

    let out = target("abort");
    let (outcome, _) = run(unpack(archive, &out), |_| Answer::Abort);
    assert_eq!(outcome, Outcome::Cancelled, "{what}");

    for (policy, files, left_out) in [
        (ConflictPolicy::Overwrite, 1, 0),
        (ConflictPolicy::Skip, 1, 1),
        (ConflictPolicy::RenameNew, 2, 0),
        (ConflictPolicy::RenameExisting, 2, 0),
    ] {
        let out = target(&format!("policy-{policy:?}"));
        let job = unpack(archive, &out).with_conflict_policy(policy);
        let (outcome, asked) = run(job, |_| panic!("asked"));
        assert!(asked.is_empty(), "{what}");
        assert_eq!(skipped(&outcome), left_out, "{what} {policy:?}");
        assert_eq!(failed(&outcome), 0, "{what} {policy:?}");
        assert_eq!(data(&out).len(), files, "{what} {policy:?}");
    }

    // One of them only: nothing to ask, and the right one.
    for (name, text) in [("a.txt", "lower"), ("A.txt", "UPPER!")] {
        // Read out of the archive (F3, F5), each has its own content.
        let member = Location::Archive {
            container: Box::new(Location::local(archive)),
            inner: crate::location::ArchivePath(name.into()),
        };
        let mut read = String::new();
        crate::vfs::Vfs::open_read(&*VfsRegistry::default().archives(), &member)
            .and_then(|mut input| {
                std::io::Read::read_to_string(&mut input, &mut read)
                    .map_err(|error| VfsError::from_io(&what, error))
            })
            .unwrap();
        assert_eq!(read, text, "{what}");
        let out = target(&format!("only-{text}"));
        let job = unpack(archive, &out).selected(vec![name.into()]);
        let (outcome, asked) = run(job, |_| panic!("asked"));
        assert_eq!((outcome, asked.len()), (Outcome::Ok, 0), "{what}");
        assert_eq!(data(&out), [text], "{what}");
    }

    // An ordinary conflict, with a file that was there before, stays one.
    let out = target("before");
    fs::create_dir(&out).unwrap();
    fs::write(out.join("A.TXT"), "before").unwrap();
    let (outcome, asked) = run(unpack(archive, &out), |_| Answer::Skip);
    assert_eq!((skipped(&outcome), asked.len()), (2, 2), "{what}");
    assert_eq!(data(&out), ["before"], "{what}");
}

#[test]
fn case_twins_are_conflicts_in_every_format() {
    let root = tempfile::tempdir().unwrap();
    for format in FORMATS {
        if let Some(archive) = make(root.path(), format, TWINS) {
            check_twins(&format!("{format:?}"), &archive, root.path());
        }
    }
}

/// An archive made by `WinRAR`, not by this file.
#[test]
fn case_twins_of_a_real_rar_archive_are_conflicts() {
    if !have_seven_zip() {
        eprintln!("skipped, no 7z");
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let archive = root.path().join("real.rar");
    fs::copy(fixtures::path("rar", "case-twins.rar"), &archive).unwrap();
    check_twins("WinRAR", &archive, root.path());
}

/// Folders merge; of a file and a folder one stays, the other is reported.
fn check_mixed(what: &str, archive: &Path, out: &Path, inner: &Path) {
    let (outcome, _) = run(unpack(archive, out), |_| Answer::Overwrite);
    assert_eq!(skipped(&outcome), 0, "{what}: {outcome:?}");
    let failures = failed(&outcome);
    let inner = out.join(inner);
    let found = data(&inner);
    assert!(found.contains(&"x".into()) && found.contains(&"y".into()));
    if found.contains(&"z".into()) {
        assert_eq!(found, ["x", "y", "z"], "{what}");
        assert_eq!(failures, 1, "{what}: {outcome:?}");
    } else {
        // The file came first: the folder and what is in it failed.
        assert_eq!(found, ["file b", "x", "y"], "{what}");
        assert_eq!(failures, 2, "{what}: {outcome:?}");
    }
    let folders = fs::read_dir(&inner)
        .unwrap()
        .filter(|entry| entry.as_ref().unwrap().file_name().to_string_lossy() != "lost+found")
        .count();
    assert_eq!(folders, 2, "{what}: Dir and dir did not merge");
}

#[test]
fn case_twin_folders_merge_and_a_file_against_a_folder_fails_alone() {
    let root = tempfile::tempdir().unwrap();
    for format in FORMATS {
        if let Some(archive) = make(root.path(), format, MIXED) {
            let out = root.path().join(format!("out-{format:?}"));
            check_mixed(&format!("{format:?}"), &archive, &out, Path::new(""));
            // A folder that is selected gets all it holds under its own name.
            let out = root.path().join(format!("some-{format:?}"));
            let job = unpack(&archive, &out).selected(vec!["dir".into()]);
            let (outcome, _) = run(job, |_| panic!("asked"));
            assert_eq!(outcome, Outcome::Ok, "{format:?}");
            assert_eq!(data(&out), ["y"], "{format:?}");
        }
    }
}

#[test]
fn case_twins_of_a_disk_image_are_conflicts() {
    let root = tempfile::tempdir().unwrap();
    let image = root.path().join("case.img");
    fs::write(&image, fixtures::vdisk("ext-case.img")).unwrap();
    // All members at once: the twins, two folders, a file against a folder.
    for (name, answer, expected) in [
        (
            "rename",
            Answer::ApplyToAll(Box::new(Answer::Rename(String::new()))),
            &["UPPER!", "file b", "lower", "x", "y", "z"][..],
        ),
        ("skip", Answer::Skip, &["x", "y"][..]),
    ] {
        let out = root.path().join(name);
        let (outcome, asked) = run(unpack(&image, &out), |_| answer.clone());
        let found = data(&out);
        for expected in expected {
            assert!(
                found.contains(&(*expected).to_owned()),
                "{name}: {found:?} {outcome:?}"
            );
        }
        assert!(!asked.is_empty(), "{name}");
        // Whatever is not there is reported.
        assert_eq!(
            found.len() + skipped(&outcome) + failed(&outcome),
            6,
            "{name}: {found:?} {outcome:?}"
        );
    }
}

/// `A` is a link to a folder and `a/x` a file: the file is never written
/// through the link, whichever comes first.
#[test]
fn case_twin_of_a_link_is_never_followed() {
    if cfg!(windows) {
        let dir = tempfile::tempdir().unwrap();
        if super::super::make_symlink(Path::new("x"), &dir.path().join("link")).is_err() {
            eprintln!("skipped, this user may not create symbolic links");
            return;
        }
    }
    let root = tempfile::tempdir().unwrap();
    let link_first = [
        File("real/keep", "keep"),
        Link("A", "real"),
        File("a/x", "x"),
        File("last", "last"),
    ];
    let mut link_last = link_first;
    link_last.swap(1, 2);
    for format in [Format::Zip, Format::Tar, Format::SevenZip, Format::Iso] {
        for (order, items) in [("first", &link_first), ("last", &link_last)] {
            for answer in [Answer::Overwrite, Answer::Skip] {
                let Some(archive) = make(root.path(), format, items) else {
                    continue;
                };
                let what = format!("{format:?}-{order}-{answer:?}");
                let out = root.path().join(&what);
                let (outcome, _) = run(unpack(&archive, &out), |_| answer.clone());
                assert_eq!(failed(&outcome) + skipped(&outcome), 1, "{what}");
                assert!(!exists(&out.join("real/x")), "{what}: written through");
                assert_eq!(data(&out), ["keep", "last", "x"], "{what}");
            }
        }
    }
    // Two links: the second is beneath the first.
    let archive = make(
        root.path(),
        Format::Tar,
        &[
            File("real/keep", "keep"),
            Link("A", "real"),
            Link("a/x", "keep"),
        ],
    )
    .unwrap();
    let out = root.path().join("links");
    let (outcome, _) = run(unpack(&archive, &out), |_| Answer::Overwrite);
    assert_eq!(failed(&outcome), 1, "{outcome:?}");
    assert!(!exists(&out.join("real/x")));
}

#[test]
fn an_obstacle_of_someone_else_still_refuses_the_unpack() {
    let root = tempfile::tempdir().unwrap();
    let archive = make(root.path(), Format::Zip, &[File("A/x", "x")]).unwrap();
    let out = root.path().join("out");
    fs::create_dir(&out).unwrap();
    fs::write(out.join("a"), "mine").unwrap();
    let (outcome, _) = run(unpack(&archive, &out), |_| Answer::Overwrite);
    assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
    assert_eq!(data(&out), ["mine"]);
}

#[test]
fn hard_links_whose_names_differ_only_in_case_are_conflicts() {
    let root = tempfile::tempdir().unwrap();
    let mut builder = tar::Builder::new(Vec::new());
    tar_entry(&mut builder, "a.txt", tar::EntryType::Regular, None, "data");
    tar_entry(
        &mut builder,
        "A.txt",
        tar::EntryType::Link,
        Some("a.txt"),
        "",
    );
    let archive = root.path().join("t.tar");
    fs::write(&archive, builder.into_inner().unwrap()).unwrap();
    for (answer, count) in [(Answer::Rename(String::new()), 2), (Answer::Overwrite, 1)] {
        let out = root.path().join(format!("out{count}"));
        let (outcome, asked) = run(unpack(&archive, &out), |_| answer.clone());
        assert_eq!((outcome, asked.len()), (Outcome::Ok, 1));
        assert_eq!(data(&out), vec!["data"; count]);
    }
}

/// Three spellings: every automatic name is a free one, a typed name that is
/// taken is asked about, and "Apply to all" asks once.
#[test]
fn renamed_twins_never_replace_each_other() {
    let root = tempfile::tempdir().unwrap();
    let items = [
        File("ab.txt", "1"),
        File("Ab.txt", "2"),
        File("aB.txt", "3"),
        File("AB.txt", "4"),
    ];
    let archive = make(root.path(), Format::Zip, &items).unwrap();
    let all = ["1", "2", "3", "4"];
    let out = root.path().join("auto");
    let (outcome, asked) = run(unpack(&archive, &out), |_| Answer::Rename(String::new()));
    assert_eq!((outcome, asked.len()), (Outcome::Ok, 3));
    assert_eq!(data(&out), all);

    let out = root.path().join("all");
    let (outcome, asked) = run(unpack(&archive, &out), |_| {
        Answer::ApplyToAll(Box::new(Answer::Rename(String::new())))
    });
    assert_eq!((outcome, asked.len()), (Outcome::Ok, 1));
    assert_eq!(data(&out), all);

    let out = root.path().join("typed");
    let (outcome, asked) = run(unpack(&archive, &out), |question| {
        Answer::Rename(["c.txt", "C.txt", "d.txt", "e.txt"][question - 1].into())
    });
    assert_eq!(outcome, Outcome::Ok);
    // The third question is about the name typed for the second.
    assert_eq!(asked.len(), 4, "{asked:?}");
    assert_eq!(data(&out), all);

    let out = root.path().join("outside");
    let (outcome, _) = run(unpack(&archive, &out), |_| {
        Answer::Rename("../escape".into())
    });
    assert_eq!(failed(&outcome), 3);
    assert!(!exists(&root.path().join("escape")));
}

#[test]
fn testing_an_archive_with_case_twins_succeeds() {
    let root = tempfile::tempdir().unwrap();
    for format in FORMATS {
        for items in [TWINS, MIXED] {
            if let Some(archive) = make(root.path(), format, items) {
                let (outcome, _) = run(TestArchive::new(&archive), |_| panic!("asked"));
                assert_eq!(outcome, Outcome::Ok, "{format:?}");
            }
        }
    }
}

/// In an elevated session the archive is unpacked into a staging folder first:
/// one that ignores case must not lose a member there.
#[test]
fn elevated_staging_keeps_the_policy_where_case_is_ignored() {
    let staging = crate::ops::archive::elevated::Staging::new().unwrap();
    let job = Unpack::new("t.zip", "out");
    let real = job.staged(&staging).unwrap();
    let folds = folder_ignores_case(&real.target);
    let expected = if folds {
        ConflictPolicy::Ask
    } else {
        ConflictPolicy::Overwrite
    };
    assert_eq!(real.conflict_policy, expected);
    let staged = job.ignoring_case().staged(&staging).unwrap();
    assert_eq!(staged.conflict_policy, ConflictPolicy::Ask);
}

/// A target that keeps case apart: nothing is asked, everything is there.
#[test]
fn case_twins_are_two_files_where_case_counts() {
    let root = tempfile::tempdir().unwrap();
    if folder_ignores_case(root.path()) {
        return;
    }
    for format in FORMATS {
        for (items, expected) in [
            (TWINS, &["UPPER!", "lower"][..]),
            (MIXED, &["file b", "x", "y", "z"][..]),
        ] {
            let Some(archive) = make(root.path(), format, items) else {
                continue;
            };
            let out = tempfile::tempdir_in(root.path()).unwrap();
            let job = Unpack::new(&archive, out.path());
            let (outcome, _) = run(job, |_| panic!("asked"));
            assert_eq!(outcome, Outcome::Ok, "{format:?}");
            assert_eq!(data(out.path()), expected, "{format:?}");
        }
    }
}

fn entry(path: &str) -> ExternalEntry {
    ExternalEntry {
        path: path.trim_end_matches('/').into(),
        renamed: false,
        symlink: false,
        dir: path.ends_with('/'),
        size: 1,
        stored: None,
        link: None,
        odd_name: false,
        modified: None,
    }
}

#[test]
fn passes_keep_names_apart_that_differ_only_in_case() {
    let archive = Path::new("a.7z");
    let passes = |names: &[&str]| {
        let entries: Vec<_> = names.iter().map(|name| entry(name)).collect();
        let entries: Vec<_> = entries.iter().collect();
        assign(&entries, archive).map(|(assigned, count)| {
            assert_eq!(count, assigned.iter().max().map_or(1, |last| last + 1));
            assigned
        })
    };
    assert_eq!(passes(&[]).unwrap(), Vec::<usize>::new());
    assert_eq!(passes(&["a", "b", "c/a", "C/b"]).unwrap(), [0, 0, 0, 0]);
    assert_eq!(passes(&["a", "A", "B/a", "b/A"]).unwrap(), [0, 1, 0, 1]);
    // Folders merge, listed or not, and come first.
    assert_eq!(passes(&["Dir/", "dir/", "DIR/x"]).unwrap(), [0, 0, 0]);
    assert_eq!(passes(&["a", "A/", "A/x"]).unwrap(), [1, 0, 0]);
    assert_eq!(passes(&["a", "A/x"]).unwrap(), [1, 0]);
    // Beneath a file of the second pass there is room in the third only.
    assert_eq!(passes(&["A/x", "a", "a/X"]).unwrap(), [0, 1, 2]);
    assert_eq!(passes(&["É", "é", "ß", "SS"]).unwrap(), [0, 1, 0, 1]);
    // Every spelling of one name a pass: refused, not run a thousand times.
    let spellings: Vec<String> = (0..1024_u32)
        .map(|bits| {
            (0..10)
                .map(|bit| if bits >> bit & 1 == 1 { 'A' } else { 'a' })
                .collect()
        })
        .collect();
    let names: Vec<_> = spellings.iter().map(String::as_str).collect();
    assert!(passes(&names).is_err());
}

#[test]
fn a_member_written_over_another_unnoticed_refuses_the_archive() {
    let root = tempfile::tempdir().unwrap();
    let entries = [entry("one"), entry("two")];
    let staged = Staged::new(entries.iter(), true);
    let archive = Path::new("a.7z");
    let missing = |found: &[&str]| {
        let found: Vec<PathBuf> = found.iter().map(PathBuf::from).collect();
        staged
            .missing(root.path(), &found, archive)
            .map(|missing| missing.len())
    };
    fs::write(root.path().join("one"), "1").unwrap();
    assert_eq!(missing(&["ONE", "two"]).unwrap(), 0);
    assert_eq!(missing(&["one"]).unwrap(), 1);
    // `one` can be opened, but the folder lists no such name: it is an alias
    // of a name that is folded in a way lcmd does not know.
    assert!(missing(&["two"]).is_err());
}

#[test]
fn lists_for_the_tool_hold_exact_names_only() {
    let root = tempfile::tempdir().unwrap();
    let list = root.path().join("list");
    let archive = Path::new("a.7z");
    let entries = [entry(" lead"), entry("@list"), entry("q\"t*")];
    let switches = selection_switches(entries.iter(), true, &list, archive).unwrap();
    assert!(switches.contains(&"-spd".into()) && switches.contains(&"-ssc".into()));
    assert_eq!(
        fs::read_to_string(&list).unwrap(),
        "\" lead\"\n\"@list\"\n\"q\"t*\"\n"
    );
    let mut stored = entry("ê");
    stored.stored = Some(b"\x88".to_vec());
    for bad in [stored, entry("a\nb"), entry("a\rb")] {
        assert!(selection_switches(std::iter::once(&bad), false, &list, archive).is_err());
    }
}

/// Unpacked a second time, what has the size and time of its member is left
/// out without a question, by Unpack and by a copy out of the archive; a file
/// changed since is asked about.
#[test]
fn what_was_unpacked_before_is_skipped_as_the_same() {
    for format in [Format::Zip, Format::Tar] {
        let root = tempfile::tempdir().unwrap();
        let (name, bytes) = match format {
            Format::Zip => ("t.zip", zip(&[File("a", "one"), File("b", "two")])),
            _ => ("t.tar", tar(&[File("a", "one"), File("b", "two")])),
        };
        let archive = root.path().join(name);
        fs::write(&archive, bytes).unwrap();
        let out = root.path().join("out");
        fs::create_dir(&out).unwrap();
        let (outcome, _) = run(unpack(&archive, &out), |_| panic!("asked"));
        assert_eq!(outcome, Outcome::Ok, "{format:?}");
        fs::write(out.join("b"), "changed").unwrap();

        let again = unpack(&archive, &out).with_conflict_policy(ConflictPolicy::SkipSame);
        let (_, asked) = run(again, |_| Answer::Skip);
        assert_eq!(asked, ["b"], "{format:?}");

        let member = Location::Archive {
            container: Box::new(Location::local(&archive)),
            inner: ArchivePath(PathBuf::from("a")),
        };
        let copy = crate::ops::copy::Copy::with_options(
            vec![member],
            Location::local(&out),
            crate::ops::CopyOptions {
                conflict_policy: ConflictPolicy::SkipSame,
                ..crate::ops::CopyOptions::default()
            },
        );
        let (outcome, asked) = run(copy, |_| Answer::Overwrite);
        assert_eq!(asked, Vec::<String>::new(), "{format:?}: {outcome:?}");
    }
}

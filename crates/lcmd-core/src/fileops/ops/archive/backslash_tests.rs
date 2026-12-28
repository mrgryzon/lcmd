//! File names with a `\`, an ordinary character of a name on Unix: packed as
//! they are, kept when an archive is changed, given back by lcmd and by other
//! tools, and refused where they would be a way out on Windows.
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::jobs::{ConflictPolicy, JobError, Operation, Outcome};
use crate::location::ArchivePath;
use crate::vfs::ArchiveVfs;
use crate::{CancelToken, EntryKind, Location, Vfs};

use super::tests::have;
use super::{AddToArchive, DeleteFromZip, Pack, PackFormat, PackOptions, TestArchive, Unpack};

/// Folders (names that end in `/`), files with their contents and links
/// (contents that start with `->`), sorted.
pub(super) type Tree = Vec<(String, String)>;

pub(super) fn tree_of(items: &[(&str, &str)]) -> Tree {
    let mut tree: Tree = items
        .iter()
        .map(|(name, text)| ((*name).to_owned(), (*text).to_owned()))
        .collect();
    tree.sort();
    tree
}

/// The tree on the disk below `root`.
fn on_disk(root: &Path) -> Tree {
    let mut tree: Tree = walkdir::WalkDir::new(root)
        .min_depth(1)
        .into_iter()
        .map(|entry| {
            let entry = entry.unwrap();
            let name = entry.path().strip_prefix(root).unwrap().to_str().unwrap();
            if entry.file_type().is_dir() {
                (format!("{name}/"), String::new())
            } else if entry.file_type().is_symlink() {
                let target = fs::read_link(entry.path()).unwrap();
                (name.to_owned(), format!("->{}", target.display()))
            } else {
                (name.to_owned(), fs::read_to_string(entry.path()).unwrap())
            }
        })
        .collect();
    tree.sort();
    tree
}

/// The tree the archive browser shows.
pub(super) fn browsed(archive: &Path) -> Tree {
    let vfs = ArchiveVfs::default();
    let mut tree = Tree::new();
    let mut folders = vec![PathBuf::new()];
    while let Some(folder) = folders.pop() {
        let location = Location::Archive {
            container: Box::new(Location::local(archive)),
            inner: ArchivePath(folder.clone()),
        };
        let mut entries = Vec::new();
        vfs.read_dir(&location, &CancelToken::default(), &mut |found| {
            entries.extend(found);
        })
        .unwrap();
        for entry in entries {
            let path = folder.join(&entry.name);
            let name = path.to_str().unwrap().to_owned();
            match &entry.kind {
                EntryKind::Dir => {
                    tree.push((format!("{name}/"), String::new()));
                    folders.push(path);
                }
                EntryKind::Symlink { target, .. } => {
                    tree.push((name, format!("->{}", target.display())));
                }
                _ => {
                    let mut text = String::new();
                    std::io::Read::read_to_string(
                        &mut vfs.open_read(&entry.location).unwrap(),
                        &mut text,
                    )
                    .unwrap();
                    tree.push((name, text));
                }
            }
        }
    }
    tree.sort();
    tree
}

pub(super) struct Place(tempfile::TempDir);

impl Place {
    pub(super) fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    pub(super) fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    /// Makes `items` in the folder `src`; the topmost ones as sources.
    pub(super) fn sources(&self, items: &[(&str, &str)]) -> Vec<Location> {
        let root = self.path("src");
        fs::create_dir_all(&root).unwrap();
        for (name, text) in items {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            if name.ends_with('/') {
                fs::create_dir_all(&path).unwrap();
            } else if let Some(target) = text.strip_prefix("->") {
                symlink(target, &path).unwrap();
            } else {
                fs::write(&path, text).unwrap();
            }
        }
        let mut sources: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .map(|entry| Location::local(entry.unwrap().path()))
            .collect();
        sources.sort_by_key(ToString::to_string);
        sources
    }

    fn pack(&self, format: PackFormat, sources: Vec<Location>) -> (PathBuf, Outcome) {
        let archive = self.path(&format!("packed{}", format.suffix()));
        let options = PackOptions::for_format(format);
        let outcome = run(Pack::new(sources, &archive, options));
        (archive, outcome)
    }

    /// What lcmd unpacks from `archive`.
    pub(super) fn unpacked(&self, archive: &Path) -> Tree {
        let out = self.path("out");
        let _ = fs::remove_dir_all(&out);
        assert_eq!(run(Unpack::new(archive, &out)), Outcome::Ok);
        on_disk(&out)
    }
}

/// Runs a job that must ask nothing: a question waits longer than the test.
pub(super) fn run(operation: impl Operation + 'static) -> Outcome {
    let manager = super::tests::manager();
    let events = manager.subscribe();
    let id = manager.submit(operation);
    loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            crate::JobEvent::Question { question, .. } => panic!("{question:?}"),
            crate::JobEvent::State {
                id: event,
                state: crate::JobState::Finished(outcome),
            } if event == id => return outcome,
            _ => {}
        }
    }
}

fn formats() -> Vec<PackFormat> {
    PackFormat::creatable(have("7z"))
}

/// What other tools make of `archive`, by the tool.
fn by_other_tools(place: &Place, archive: &Path, format: PackFormat) -> Vec<(&'static str, Tree)> {
    let tools: &[(&str, &[&str])] = match format {
        PackFormat::Zip => &[
            ("unzip", &["-q", "ARCHIVE"]),
            ("7z", &["x", "-snld", "ARCHIVE"]),
            ("bsdtar", &["-xf", "ARCHIVE"]),
        ],
        PackFormat::SevenZip => &[
            ("7z", &["x", "-snld", "ARCHIVE"]),
            ("bsdtar", &["-xf", "ARCHIVE"]),
        ],
        _ => &[
            ("tar", &["-xf", "ARCHIVE"]),
            ("bsdtar", &["-xf", "ARCHIVE"]),
        ],
    };
    let mut found = Vec::new();
    for (tool, arguments) in tools {
        if !have(tool) {
            continue;
        }
        let out = place.path(&format!("by {tool}"));
        let _ = fs::remove_dir_all(&out);
        fs::create_dir(&out).unwrap();
        let output = Command::new(tool)
            .args(arguments.iter().map(|argument| match *argument {
                "ARCHIVE" => archive.as_os_str(),
                other => other.as_ref(),
            }))
            .current_dir(&out)
            .output()
            .unwrap();
        assert!(output.status.success(), "{tool}: {output:?}");
        found.push((*tool, on_disk(&out)));
    }
    found
}

/// Two of the names were one member before (`q\x27.txt` and `q/x27.txt`).
const NAMES: [(&str, &str); 14] = [
    ("q\\x27.txt", "one"),
    ("q/", ""),
    ("q/x27.txt", "two"),
    ("end\\", "a file"),
    ("top\\folder/", ""),
    ("top\\folder/in\\ner", "three"),
    ("top\\folder/last\\", "four"),
    ("empty\\/", ""),
    ("l\\k", "->q\\x27.txt"),
    ("tree/", ""),
    ("tree/a\\b/", ""),
    ("tree/a\\b/c\\d", "five"),
    ("tree/é\\ü", "six"),
    ("tree/l\\k", "->a\\b/c\\d"),
];

#[test]
fn every_format_gives_the_names_back() {
    let expected = tree_of(&NAMES);
    for format in formats() {
        let place = Place::new();
        let (archive, outcome) = place.pack(format, place.sources(&NAMES));
        assert_eq!(outcome, Outcome::Ok, "{format:?}");
        // The browser opens no 7z archive that has links.
        if format != PackFormat::SevenZip {
            assert_eq!(browsed(&archive), expected, "{format:?}");
        }
        assert_eq!(place.unpacked(&archive), expected, "{format:?}");
        assert_eq!(run(TestArchive::new(&archive)), Outcome::Ok, "{format:?}");
        for (tool, found) in by_other_tools(&place, &archive, format) {
            assert_eq!(found, expected, "{format:?} by {tool}");
        }
    }
}

#[test]
fn a_7z_is_browsed_and_unpacked_under_the_same_names() {
    if !have("7z") {
        return;
    }
    let mut items = NAMES.to_vec();
    items.retain(|(_, text)| !text.starts_with("->"));
    let place = Place::new();
    let (archive, outcome) = place.pack(PackFormat::SevenZip, place.sources(&items));
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(browsed(&archive), tree_of(&items));
    assert_eq!(place.unpacked(&archive), tree_of(&items));
}

#[test]
fn an_encrypted_zip_stores_the_names_with_a_slash() {
    let place = Place::new();
    let archive = place.path("a.zip");
    let options = PackOptions {
        encryption: crate::ops::pack_spec::Encryption::Aes256,
        password: Some(crate::Password::new("secret")),
        ..PackOptions::for_format(PackFormat::Zip)
    };
    let sources = place.sources(&[("q\\x27.txt", "one"), ("end\\", "two")]);
    assert_eq!(run(Pack::new(sources, &archive, options)), Outcome::Ok);
    let zip = zip::ZipArchive::new(fs::File::open(&archive).unwrap()).unwrap();
    let mut names: Vec<_> = zip.file_names().map(Result::unwrap).collect();
    names.sort_unstable();
    // With a `/`, or libarchive takes the `\` for one.
    assert_eq!(names, ["./end\\", "./q\\x27.txt"]);
}

/// Archives with a member `un\ix`, made on Unix, and for ZIP `dos\file`, made
/// on DOS, which is a file in a folder.
fn existing(place: &Place, format: PackFormat) -> (PathBuf, Vec<(&'static str, &'static str)>) {
    if format != PackFormat::Zip {
        let (archive, outcome) = place.pack(format, place.sources(&[("un\\ix", "old")]));
        assert_eq!(outcome, Outcome::Ok);
        fs::remove_dir_all(place.path("src")).unwrap();
        return (archive, vec![("un\\ix", "old")]);
    }
    let archive = place.path("old.zip");
    let mut zip = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
    for (system, name) in [
        (zip::System::Dos, "dos\\file"),
        (zip::System::Unix, "un\\ix"),
        (zip::System::Unix, "..\\up"),
    ] {
        let options = zip::write::SimpleFileOptions::default().system(system);
        zip.start_file(name, options).unwrap();
        zip.write_all(b"old").unwrap();
    }
    zip.finish().unwrap();
    (
        archive,
        vec![
            ("dos/", ""),
            ("dos/file", "old"),
            ("un\\ix", "old"),
            ("..\\up", "old"),
        ],
    )
}

fn changeable() -> impl Iterator<Item = PackFormat> {
    PackFormat::creatable(false).into_iter()
}

#[test]
fn adding_keeps_the_names_of_the_members_and_of_the_sources() {
    for format in changeable() {
        let place = Place::new();
        let (archive, mut expected) = existing(&place, format);
        let add = |sources: Vec<Location>, folder: &str, policy| {
            run(AddToArchive::new(&archive, sources, folder.into()).with_conflict_policy(policy))
        };
        let new = [("q\\x27.txt", "one"), ("f\\d/", ""), ("f\\d/i\\n", "two")];
        let sources = place.sources(&new);
        assert_eq!(
            add(sources.clone(), "", ConflictPolicy::Skip),
            Outcome::Ok,
            "{format:?}"
        );
        expected.extend(new);
        assert_eq!(browsed(&archive), tree_of(&expected), "{format:?}");

        // Into a folder with such a name.
        let file = vec![Location::local(place.path("src/q\\x27.txt"))];
        assert_eq!(add(file.clone(), "f\\d", ConflictPolicy::Skip), Outcome::Ok);
        expected.push(("f\\d/q\\x27.txt", "one"));
        assert_eq!(browsed(&archive), tree_of(&expected), "{format:?}");

        // The same name is a conflict, whatever is done about it.
        fs::write(place.path("src/q\\x27.txt"), "new").unwrap();
        let skipped = add(file.clone(), "", ConflictPolicy::Skip);
        assert!(
            matches!(&skipped, Outcome::Partial { skipped, .. } if *skipped == file),
            "{format:?}: {skipped:?}"
        );
        assert_eq!(
            add(file.clone(), "", ConflictPolicy::RenameNew),
            Outcome::Ok
        );
        expected.push(("q\\x27 (1).txt", "new"));
        assert_eq!(browsed(&archive), tree_of(&expected), "{format:?}");
        assert_eq!(add(file, "", ConflictPolicy::Overwrite), Outcome::Ok);
        expected.retain(|(name, _)| *name != "q\\x27.txt");
        expected.push(("q\\x27.txt", "new"));
        assert_eq!(browsed(&archive), tree_of(&expected), "{format:?}");
        assert_eq!(place.unpacked(&archive), tree_of(&expected), "{format:?}");
    }
}

#[test]
fn deleting_from_a_zip_keeps_the_other_names() {
    let place = Place::new();
    let (archive, mut expected) = existing(&place, PackFormat::Zip);
    for name in ["..\\up", "un\\ix"] {
        assert_eq!(
            run(DeleteFromZip::new(&archive, vec![name.into()])),
            Outcome::Ok,
            "{name}"
        );
        expected.retain(|(member, _)| *member != name);
        assert_eq!(browsed(&archive), tree_of(&expected));
    }
}

/// Names that lead out where `\` separates; the last one is a folder.
const LEADING_OUT: [&str; 6] = ["..\\x", "\\etc", "C:\\x", "a\\..\\..\\b", "x\\..", "..\\f"];

fn sources_leading_out(place: &Place) -> Vec<Location> {
    let mut items: Vec<_> = LEADING_OUT[..5]
        .iter()
        .map(|name| (*name, "evil"))
        .collect();
    items.extend([
        ("..\\f/inside", "evil"),
        ("deep/..\\y", "evil"),
        ("deep/fine", "fine"),
        ("fine", "fine"),
    ]);
    place.sources(&items)
}

#[track_caller]
fn assert_refused(outcome: Outcome, place: &Place) {
    let Outcome::Partial {
        errors, skipped, ..
    } = outcome
    else {
        panic!("{outcome:?}");
    };
    assert_eq!(skipped, []);
    let mut refused: Vec<_> = errors.iter().map(|error| error.location.clone()).collect();
    refused.sort_by_key(ToString::to_string);
    let mut expected: Vec<_> = LEADING_OUT
        .iter()
        .chain(&["deep/..\\y"])
        .map(|name| Location::local(place.path("src").join(name)))
        .collect();
    expected.sort_by_key(ToString::to_string);
    assert_eq!(refused, expected);
    for JobError { message, .. } in errors {
        assert!(message.contains("on Windows"), "{message}");
    }
    // The sources stay.
    assert_eq!(
        fs::read_to_string(place.path("src/..\\f/inside")).unwrap(),
        "evil"
    );
}

#[test]
fn names_that_lead_out_on_windows_are_not_packed() {
    let fine = [("deep/", ""), ("deep/fine", "fine"), ("fine", "fine")];
    for format in formats() {
        let place = Place::new();
        let (archive, outcome) = place.pack(format, sources_leading_out(&place));
        assert_refused(outcome, &place);
        let mut found = browsed(&archive);
        // The folder is one only by the name of its file.
        found.sort();
        assert_eq!(found, tree_of(&fine), "{format:?}");
    }
    for format in changeable() {
        let place = Place::new();
        let (archive, mut expected) = existing(&place, format);
        let sources = sources_leading_out(&place);
        assert_refused(
            run(AddToArchive::new(&archive, sources, PathBuf::new())),
            &place,
        );
        expected.extend(fine);
        assert_eq!(browsed(&archive), tree_of(&expected), "{format:?}");
    }
}

#[test]
fn nothing_is_written_when_no_source_can_be_packed() {
    for format in formats() {
        let place = Place::new();
        let (archive, outcome) = place.pack(format, place.sources(&[("..\\x", "evil")]));
        assert!(
            matches!(&outcome, Outcome::Partial { errors, .. } if errors.len() == 1),
            "{format:?}: {outcome:?}"
        );
        assert!(!archive.exists(), "{format:?}");
    }
    let place = Place::new();
    let (archive, _) = existing(&place, PackFormat::Zip);
    let before = fs::read(&archive).unwrap();
    let sources = place.sources(&[("..\\x", "evil")]);
    let outcome = run(AddToArchive::new(&archive, sources, PathBuf::new()));
    assert!(
        matches!(&outcome, Outcome::Partial { errors, .. } if errors.len() == 1),
        "{outcome:?}"
    );
    assert_eq!(fs::read(&archive).unwrap(), before);
}

/// 7-Zip stores names relative to the common folder of the sources, so with
/// the folders between.
#[test]
fn folders_above_the_sources_of_a_7z_are_looked_at_too() {
    if !have("7z") {
        return;
    }
    let place = Place::new();
    place.sources(&[
        ("..\\p/evil", "evil"),
        ("k\\p/kept", "one"),
        ("other/file", "two"),
    ]);
    let sources = ["..\\p/evil", "k\\p/kept", "other/file"]
        .map(|name| Location::local(place.path("src").join(name)));
    let (archive, outcome) = place.pack(PackFormat::SevenZip, sources.to_vec());
    assert!(
        matches!(&outcome, Outcome::Partial { errors, .. }
            if errors.len() == 1 && errors[0].location == sources[0]),
        "{outcome:?}"
    );
    assert_eq!(
        browsed(&archive),
        tree_of(&[
            ("k\\p/", ""),
            ("k\\p/kept", "one"),
            ("other/", ""),
            ("other/file", "two"),
        ])
    );
}

/// Archives of other tools may have such names. Here they are plain names, and
/// nothing gets out of the destination.
#[test]
fn unpacking_names_that_lead_out_on_windows_stays_inside() {
    // (GNU tar takes a `\b` in an argument for an escape.)
    let names = ["..\\x", "\\etc", "C:\\x", "a\\..\\..\\z"];
    let items = names.map(|name| (name, "evil"));
    for (tool, arguments, archive) in [
        ("7z", &["a", "../a.7z", "--"][..], "a.7z"),
        ("tar", &["-cf", "../a.tar", "--"], "a.tar"),
        ("zip", &["-q", "../a.zip", "--"], "a.zip"),
    ] {
        if !have(tool) {
            continue;
        }
        let place = Place::new();
        place.sources(&items);
        let output = Command::new(tool)
            .args(arguments)
            .args(names)
            .current_dir(place.path("src"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{tool}: {output:?}");
        assert_eq!(
            place.unpacked(&place.path(archive)),
            tree_of(&items),
            "{tool}"
        );
        let mut beside: Vec<_> = fs::read_dir(place.0.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        beside.sort();
        assert_eq!(beside, [archive, "out", "src"], "{tool}");
    }
}

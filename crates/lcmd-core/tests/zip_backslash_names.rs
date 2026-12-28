//! ZIP archives whose names use `\` between folders (Windows PowerShell 5.1
//! `Compress-Archive` and .NET Framework's `ZipFile` write `sub\a.txt`, with
//! "version made by" MS-DOS): browsed as folders, unpacked and tested as that
//! tree, and the `\` forms of traversal, drives, UNC and absolute names go
//! through the same rules as their `/` forms. A `\` in a name made on Unix
//! stays a character of the name. Runs on every system.

use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use lcmd_core::location::ArchivePath;
use lcmd_core::vfs::ArchiveVfs;
use lcmd_core::vfs::archive::member_names::outside_folder_name;
use lcmd_core::{
    Answer, ArchivesConfig, BasicPlatform, CancelToken, EntryKind, JobEvent, JobManager, JobState,
    Location, Operation, Outcome, TestArchive, Unpack, Vfs, VfsRegistry, ZipNameEncoding,
};
use proptest::prelude::*;

/// The hosts whose names use `\` between folders: MS-DOS/FAT, OS/2 HPFS,
/// NTFS (10, and 11 as Info-ZIP writes it), VFAT.
const DOS_HOSTS: [zip::System; 5] = [
    zip::System::Dos,
    zip::System::Os2,
    zip::System::WindowsNTFS,
    zip::System::MVS,
    zip::System::VFAT,
];

/// A stored ZIP of `members` (name, data; a name ending in `\` or `/` is a
/// folder entry), every member made on `system`, without attributes (as
/// .NET Framework writes them).
fn zip_of(system: zip::System, members: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Stored)
        .system(system);
    for (name, data) in members {
        if name.ends_with(['\\', '/']) {
            zip.add_directory(*name, options).unwrap();
        } else {
            zip.start_file(*name, options).unwrap();
            zip.write_all(data).unwrap();
        }
    }
    zip.finish().unwrap().into_inner()
}

/// The tree Windows PowerShell 5.1 `Compress-Archive` wrote on the test VM
/// (names as stored, made by MS-DOS, version 2.0), plus an empty folder as
/// `ZipFile.CreateFromDirectory` stores it.
const POWERSHELL_TREE: [(&str, &[u8]); 4] = [
    ("sub\\a.txt", b"a"),
    ("sub\\deep\\b.txt", b"b"),
    ("top.txt", b"top"),
    ("empty\\", b""),
];

/// Names without the UTF-8 flag in code page 437, whatever the language.
fn config() -> ArchivesConfig {
    ArchivesConfig {
        zip_name_encoding: ZipNameEncoding::Cp437,
        ..ArchivesConfig::default()
    }
}

fn at(container: &Location, inner: impl AsRef<Path>) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.as_ref().to_path_buf()),
    }
}

/// The entries of a folder of the archive: (name, is a folder), sorted.
fn listing(vfs: &dyn Vfs, location: &Location) -> Vec<(String, bool)> {
    let mut names = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |batch| {
        names.extend(batch.into_iter().map(|entry| {
            (
                entry.name.to_string_lossy().into_owned(),
                entry.kind == EntryKind::Dir,
            )
        }));
    })
    .unwrap();
    names.sort();
    names
}

fn read(vfs: &dyn Vfs, location: &Location) -> Vec<u8> {
    let mut data = Vec::new();
    vfs.open_read(location)
        .unwrap()
        .read_to_end(&mut data)
        .unwrap();
    data
}

fn run<T: Operation + 'static>(operation: T) -> Outcome {
    let registry = VfsRegistry::with_archives_config(config());
    let manager = JobManager::with_services(1, Arc::new(registry), Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(operation);
    loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::Question { reply, .. } => {
                let _ = reply.send(Answer::Skip);
            }
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => return outcome,
            _ => {}
        }
    }
}

/// Every file and folder below `root`, relative to it, sorted (folders end
/// in `/`).
fn tree(root: &Path) -> Vec<String> {
    let mut out: Vec<String> = walkdir::WalkDir::new(root)
        .min_depth(1)
        .into_iter()
        .map(|entry| {
            let entry = entry.unwrap();
            let relative = entry.path().strip_prefix(root).unwrap();
            let mut text = relative
                .components()
                .map(|component| component.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            if entry.file_type().is_dir() {
                text.push('/');
            }
            text
        })
        .collect();
    out.sort();
    out
}

/// A folder holding the archive `name`, the folder `dest` and a canary file
/// that nothing may touch.
struct Root {
    dir: tempfile::TempDir,
}

impl Root {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("canary"), b"canary").unwrap();
        Self { dir }
    }

    fn archive(&self, bytes: &[u8]) -> PathBuf {
        let path = self.dir.path().join("windows.zip");
        fs::write(&path, bytes).unwrap();
        path
    }

    fn dest(&self) -> PathBuf {
        self.dir.path().join("dest")
    }

    /// Nothing but the archive, the canary and the destination is there, and
    /// the canary is unchanged.
    fn assert_contained(&self) {
        let mut names: Vec<_> = fs::read_dir(self.dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names.retain(|name| name != "dest");
        assert_eq!(names, ["canary", "windows.zip"]);
        assert_eq!(fs::read(self.dir.path().join("canary")).unwrap(), b"canary");
    }
}

#[test]
fn backslash_names_of_windows_hosts_browse_as_folders() {
    for system in DOS_HOSTS {
        let root = Root::new();
        let archive = Location::local(root.archive(&zip_of(system, &POWERSHELL_TREE)));
        let vfs = ArchiveVfs::new(config());
        let folder = |name: &str| (name.to_owned(), true);
        let file = |name: &str| (name.to_owned(), false);
        assert_eq!(
            listing(&vfs, &at(&archive, "")),
            [folder("empty"), folder("sub"), file("top.txt")],
            "{system:?}"
        );
        assert_eq!(
            listing(&vfs, &at(&archive, "sub")),
            [file("a.txt"), folder("deep")],
            "{system:?}"
        );
        assert_eq!(
            listing(&vfs, &at(&archive, "sub/deep")),
            [file("b.txt")],
            "{system:?}"
        );
        assert_eq!(listing(&vfs, &at(&archive, "empty")), Vec::new());
        // Members are read back by the path shown.
        assert_eq!(read(&vfs, &at(&archive, "sub/deep/b.txt")), b"b");
        assert_eq!(read(&vfs, &at(&archive, "sub/a.txt")), b"a");
    }
}

#[test]
fn backslash_names_of_windows_hosts_unpack_and_test_as_a_tree() {
    for system in DOS_HOSTS {
        let root = Root::new();
        let archive = root.archive(&zip_of(system, &POWERSHELL_TREE));
        assert_eq!(run(Unpack::new(&archive, root.dest())), Outcome::Ok);
        assert_eq!(
            tree(&root.dest()),
            [
                "empty/",
                "sub/",
                "sub/a.txt",
                "sub/deep/",
                "sub/deep/b.txt",
                "top.txt"
            ],
            "{system:?}"
        );
        assert_eq!(fs::read(root.dest().join("sub/deep/b.txt")).unwrap(), b"b");
        root.assert_contained();
        // Unpacking one member by the path the browser shows.
        let selected = root.dir.path().join("dest");
        fs::remove_dir_all(&selected).unwrap();
        assert_eq!(
            run(Unpack::new(&archive, &selected).selected(vec![PathBuf::from("sub/deep/b.txt")])),
            Outcome::Ok
        );
        assert_eq!(tree(&selected), ["sub/", "sub/deep/", "sub/deep/b.txt"]);
        assert_eq!(run(TestArchive::new(&archive)), Outcome::Ok, "{system:?}");
    }
}

#[test]
fn backslash_traversal_of_windows_hosts_stays_inside() {
    let outside = outside_folder_name();
    for system in DOS_HOSTS {
        let root = Root::new();
        let archive_bytes = zip_of(
            system,
            &[
                ("..\\..\\evil.txt", b"up"),
                ("C:\\drive.txt", b"drive"),
                ("\\\\server\\share\\unc.txt", b"unc"),
                ("\\abs.txt", b"abs"),
                ("sub\\..\\..\\climb.txt", b"climb"),
                ("D:\\..\\dotdot.txt", b"dotdot"),
                ("mixed/one\\two.txt", b"mixed"),
            ],
        );
        let archive = root.archive(&archive_bytes);
        let vfs = ArchiveVfs::new(config());
        let container = Location::local(&archive);
        let mut expected = vec![
            ("abs.txt".to_owned(), false),
            ("drive.txt".to_owned(), false),
            ("mixed".to_owned(), true),
            ("server".to_owned(), true),
            (outside.clone(), true),
        ];
        expected.sort();
        assert_eq!(listing(&vfs, &at(&container, "")), expected, "{system:?}");
        assert_eq!(read(&vfs, &at(&container, "server/share/unc.txt")), b"unc");
        assert_eq!(
            read(&vfs, &at(&container, Path::new(&outside).join("evil.txt"))),
            b"up"
        );
        assert_eq!(read(&vfs, &at(&container, "mixed/one/two.txt")), b"mixed");
        assert_eq!(run(Unpack::new(&archive, root.dest())), Outcome::Ok);
        let mut written = vec![
            "abs.txt".to_owned(),
            "drive.txt".to_owned(),
            "mixed/".to_owned(),
            "mixed/one/".to_owned(),
            "mixed/one/two.txt".to_owned(),
            "server/".to_owned(),
            "server/share/".to_owned(),
            "server/share/unc.txt".to_owned(),
            format!("{outside}/"),
            format!("{outside}/climb.txt"),
            format!("{outside}/dotdot.txt"),
            format!("{outside}/evil.txt"),
        ];
        written.sort();
        assert_eq!(tree(&root.dest()), written, "{system:?}");
        root.assert_contained();
    }
}

#[test]
fn backslash_and_slash_forms_of_one_name_stay_apart() {
    let root = Root::new();
    let archive = root.archive(&zip_of(
        zip::System::Dos,
        &[("dir\\same.txt", b"back"), ("dir/same.txt", b"slash")],
    ));
    let vfs = ArchiveVfs::new(config());
    let container = Location::local(&archive);
    assert_eq!(
        listing(&vfs, &at(&container, "dir")),
        [
            ("same (2).txt".to_owned(), false),
            ("same.txt".to_owned(), false)
        ]
    );
    assert_eq!(read(&vfs, &at(&container, "dir/same.txt")), b"back");
    assert_eq!(read(&vfs, &at(&container, "dir/same (2).txt")), b"slash");
    assert_eq!(run(Unpack::new(&archive, root.dest())), Outcome::Ok);
    assert_eq!(
        fs::read(root.dest().join("dir/same (2).txt")).unwrap(),
        b"slash"
    );
}

#[test]
fn backslash_in_names_made_on_unix_stays_a_character() {
    // The name as this system shows a `\` that belongs to the name.
    let shown = if cfg!(windows) {
        "dir\u{FF3C}file.txt"
    } else {
        "dir\\file.txt"
    };
    for system in [zip::System::Unix, zip::System::OsDarwin] {
        let root = Root::new();
        let archive = root.archive(&zip_of(
            system,
            &[("dir\\file.txt", b"one"), ("..\\up.txt", b"up")],
        ));
        let vfs = ArchiveVfs::new(config());
        let container = Location::local(&archive);
        let up = if cfg!(windows) {
            "..\u{FF3C}up.txt"
        } else {
            "..\\up.txt"
        };
        let mut expected = vec![(shown.to_owned(), false), (up.to_owned(), false)];
        expected.sort();
        assert_eq!(listing(&vfs, &at(&container, "")), expected, "{system:?}");
        assert_eq!(read(&vfs, &at(&container, shown)), b"one");
        assert_eq!(run(Unpack::new(&archive, root.dest())), Outcome::Ok);
        let mut written = vec![shown.to_owned(), up.to_owned()];
        written.sort();
        assert_eq!(tree(&root.dest()), written, "{system:?}");
        root.assert_contained();
    }
}

#[test]
fn backslash_names_in_a_dos_code_page_are_decoded_first() {
    // Not UTF-8 and not flagged: decoded with the DOS code page (437 here),
    // whose bytes above 0x7F never decode to `\`.
    let stored = b"D\x81R\\\x9a.txt";
    let placeholder = b"placehold";
    assert_eq!(stored.len(), placeholder.len());
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Stored)
        .system(zip::System::Dos);
    zip.start_file("placehold", options).unwrap();
    zip.write_all(b"x").unwrap();
    let mut bytes = zip.finish().unwrap().into_inner();
    // The stored name (same length) in the local and central headers.
    let mut replaced = 0;
    for index in 0..bytes.len() - placeholder.len() {
        if &bytes[index..index + placeholder.len()] == placeholder {
            bytes[index..index + placeholder.len()].copy_from_slice(stored);
            replaced += 1;
        }
    }
    assert_eq!(replaced, 2);
    let root = Root::new();
    let archive = root.archive(&bytes);
    let vfs = ArchiveVfs::new(config());
    let container = Location::local(&archive);
    assert_eq!(
        listing(&vfs, &at(&container, "")),
        [("DüR".to_owned(), true)]
    );
    assert_eq!(
        listing(&vfs, &at(&container, "DüR")),
        [("Ü.txt".to_owned(), false)]
    );
    assert_eq!(run(Unpack::new(&archive, root.dest())), Outcome::Ok);
    assert_eq!(fs::read(root.dest().join("DüR/Ü.txt")).unwrap(), b"x");
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Any name a Windows host can store, of separators, dots, drive and
    /// name characters: browsing shows only plain names and Unpack writes
    /// only under the destination.
    #[test]
    fn backslash_names_never_leave_the_destination(
        names in proptest::collection::vec(
            proptest::collection::vec(
                prop_oneof![
                    Just('\\'), Just('/'), Just('.'), Just(':'), Just('C'), Just('a'),
                ],
                1..16,
            ),
            1..6,
        ),
        system in proptest::sample::select(DOS_HOSTS.to_vec()),
    ) {
        let names: Vec<String> = names.into_iter().map(|name| name.into_iter().collect()).collect();
        let members: Vec<(&str, &[u8])> =
            names.iter().map(|name| (name.as_str(), &b"data"[..])).collect();
        let root = Root::new();
        // The crate refuses some names (duplicates as written): nothing to test.
        let bytes = {
            let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored)
                .system(system);
            let mut ok = true;
            for (name, data) in &members {
                if zip.start_file(*name, options).is_err() || zip.write_all(data).is_err() {
                    ok = false;
                    break;
                }
            }
            if !ok {
                return Ok(());
            }
            zip.finish().unwrap().into_inner()
        };
        let archive = root.archive(&bytes);
        let vfs = ArchiveVfs::new(config());
        let mut pending = vec![PathBuf::new()];
        let container = Location::local(&archive);
        while let Some(folder) = pending.pop() {
            let mut entries = Vec::new();
            if vfs
                .read_dir(&at(&container, &folder), &CancelToken::default(), &mut |batch| {
                    entries.extend(batch);
                })
                .is_err()
            {
                // An archive the crate wrote but lcmd refuses (a file that
                // is also a folder): refused as a whole, fine.
                break;
            }
            for entry in entries {
                let name = PathBuf::from(&entry.name);
                let mut components = name.components();
                prop_assert!(
                    matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none(),
                    "{name:?} of {names:?}"
                );
                if entry.kind == EntryKind::Dir {
                    pending.push(folder.join(name));
                }
            }
        }
        let _ = run(Unpack::new(&archive, root.dest()));
        root.assert_contained();
    }
}

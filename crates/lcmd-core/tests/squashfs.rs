//! `SquashFS` images made by `mksquashfs` with each of its compressors: whole
//! files, the image inside an `AppImage`, partitions of disk images. What they
//! list and hold is compared with what `unsquashfs` says (`squashfs.list` and
//! `squashfs.sha256` of the fixtures).
#[path = "../../lcmd-formats/tests/support/fixtures.rs"]
mod fixtures;
#[path = "../../lcmd-formats/tests/support/iso_builder.rs"]
mod iso_builder;
#[path = "../../lcmd-formats/tests/support/squashfs_builder.rs"]
mod squashfs_builder;
#[path = "support/read_only_conformance.rs"]
mod support;

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use lcmd_core::jobs::{JobEvent, JobManager, JobState, Operation, Outcome};
use lcmd_core::location::ArchivePath;
use lcmd_core::property::{PropertyValue, keys as standard_keys};
use lcmd_core::vfs::archive::{is_archive_file, is_archive_name, keys, vdisk};
use lcmd_core::vfs::{ArchiveVfs, VfsRegistry};
use lcmd_core::{
    AddToArchive, BasicPlatform, CancelToken, DeleteFromZip, Entry, EntryKind, FsKind, Location,
    TestArchive, Unpack, Vfs, VfsError,
};
use sha2::{Digest, Sha256};

/// The whole images, one for each compressor and one without compression.
const IMAGES: [&str; 7] = ["gzip", "xz", "lzma", "zstd", "lzo", "lz4", "plain"];

fn at(container: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(PathBuf::from(inner)),
    }
}

fn list(vfs: &dyn Vfs, location: &Location) -> Result<Vec<Entry>, VfsError> {
    let mut entries = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |batch| {
        entries.extend(batch);
    })?;
    Ok(entries)
}

fn read_all(vfs: &dyn Vfs, location: &Location) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    let mut reader = vfs.open_read(location).map_err(|error| error.to_string())?;
    reader
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    Ok(bytes)
}

fn store(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, fixtures::vdisk(name)).unwrap();
    path
}

/// What `unsquashfs` lists of an entry: `-rw-r--r-- 1000/100 34`, for links
/// with ` -> target`; the size of a folder is left out.
fn reference_list() -> BTreeMap<String, String> {
    let text = String::from_utf8(fixtures::vdisk("squashfs.list")).unwrap();
    let mut entries = BTreeMap::new();
    for line in text.lines() {
        let Some((fields, path)) = line.split_once(" squashfs-root/") else {
            continue;
        };
        let fields: Vec<&str> = fields.split_whitespace().collect();
        // Mode, owner, size (or "major, minor"), date, time.
        assert_eq!(fields[fields.len() - 2..], ["2024-01-02", "03:04"]);
        let size = if fields[0].starts_with('d') {
            String::new()
        } else {
            fields[2..fields.len() - 2].concat()
        };
        // unsquashfs shows only the low 8 bits of a minor number and adds the
        // rest to the major one; the image was made with 8:300, and Linux
        // decodes it so.
        let size = if size == "4104,44" {
            "8,300".to_owned()
        } else {
            size
        };
        let (path, target) = path.split_once(" -> ").unwrap_or((path, ""));
        entries.insert(
            path.to_owned(),
            format!("{} {} {size} {target}", fields[0], fields[1]),
        );
    }
    // 600 files in `Many`, 25 others.
    assert_eq!(entries.len(), 625);
    entries
}

fn reference_sums() -> BTreeMap<String, String> {
    String::from_utf8(fixtures::vdisk("squashfs.sha256"))
        .unwrap()
        .lines()
        .map(|line| {
            let (sum, path) = line.split_once("  ./").unwrap();
            (path.to_owned(), sum.to_owned())
        })
        .collect()
}

/// The SHA-256 of `bytes` in hexadecimal.
fn sum_of(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut text = String::new();
    for byte in Sha256::digest(bytes) {
        write!(text, "{byte:02x}").unwrap();
    }
    text
}

fn number(entry: &Entry, key: &str) -> u64 {
    match entry.property(key) {
        Some(PropertyValue::UInt(value)) => value,
        Some(PropertyValue::Mode(value)) => u64::from(value),
        other => panic!("{key} of {}: {other:?}", entry.name.display()),
    }
}

/// `entry` in the form of [`reference_list`].
fn described(entry: &Entry) -> String {
    let mode = number(entry, standard_keys::UNIX_MODE);
    let mut text = String::new();
    let special = match entry.property(keys::SPECIAL) {
        Some(PropertyValue::Text(text)) => text.to_string(),
        _ => String::new(),
    };
    let (kind, size, target) = match &entry.kind {
        EntryKind::Dir => ('d', String::new(), String::new()),
        EntryKind::Symlink { target, .. } => {
            let target = target.to_string_lossy().into_owned();
            ('l', target.len().to_string(), target)
        }
        EntryKind::File => ('-', entry.size.unwrap().to_string(), String::new()),
        EntryKind::Special => {
            let device = special
                .rsplit_once(' ')
                .map_or(String::new(), |(_, number)| number.replace(':', ","));
            match special.split(' ').next().unwrap() {
                "Character" => ('c', device, String::new()),
                "Block" => ('b', device, String::new()),
                "FIFO" => ('p', "0".to_owned(), String::new()),
                other => {
                    assert_eq!(other, "Socket");
                    ('s', "0".to_owned(), String::new())
                }
            }
        }
    };
    text.push(kind);
    for shift in [6, 3, 0] {
        for (bit, letter) in [(4, 'r'), (2, 'w'), (1, 'x')] {
            text.push(if mode >> shift & bit == 0 {
                '-'
            } else {
                letter
            });
        }
    }
    format!(
        "{text} {}/{} {size} {target}",
        number(entry, standard_keys::UNIX_UID),
        number(entry, standard_keys::UNIX_GID),
    )
}

/// Lists and reads everything below `root` and compares it with what
/// `unsquashfs` made of the same tree.
fn assert_like_unsquashfs(vfs: &dyn Vfs, root: &Location, what: &str) {
    let mut found = BTreeMap::new();
    let mut sums = BTreeMap::new();
    let mut folders = vec![(root.clone(), String::new())];
    let stamp = UNIX_EPOCH + Duration::from_secs(1_704_164_646);
    while let Some((folder, path)) = folders.pop() {
        for entry in list(vfs, &folder).unwrap() {
            let path = format!("{path}{}", entry.name.to_string_lossy());
            assert_eq!(entry.modified, Some(stamp), "{what}: {path}");
            found.insert(path.clone(), described(&entry));
            match entry.kind {
                EntryKind::Dir => folders.push((entry.location, format!("{path}/"))),
                EntryKind::File => {
                    let bytes = read_all(vfs, &entry.location)
                        .unwrap_or_else(|error| panic!("{what}: {path}: {error}"));
                    let sum = sum_of(&bytes);
                    sums.insert(path, sum);
                }
                _ => {}
            }
        }
    }
    assert_eq!(found, reference_list(), "{what}");
    assert_eq!(sums, reference_sums(), "{what}");
}

#[test]
fn every_compressor_reads_like_unsquashfs() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    for name in IMAGES {
        let path = store(dir.path(), &format!("squashfs-{name}.squashfs"));
        assert_like_unsquashfs(&vfs, &at(&Location::local(path), ""), name);
    }
}

#[test]
fn an_appimage_opens_as_its_image() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    let path = store(dir.path(), "squashfs-tool.AppImage");
    // Never an archive by its name or on Enter: it is a program.
    assert!(!is_archive_name("squashfs-tool.AppImage"));
    assert!(!is_archive_file("squashfs-tool.AppImage", Some(&path)));
    let container = Location::local(&path);
    assert!(vfs.recognises(&container, &CancelToken::default()).unwrap());
    assert_eq!(
        vfs.info(&at(&container, "")).kind,
        FsKind::from_static("archive/squashfs")
    );
    assert_like_unsquashfs(&vfs, &at(&container, ""), "AppImage");
}

#[test]
fn appimages_that_cannot_be_read_say_why() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    let whole = fixtures::vdisk("squashfs-tool.AppImage");
    let start = whole.windows(4).position(|bytes| bytes == b"hsqs").unwrap();
    let mut dwarfs = whole[..start].to_vec();
    dwarfs.extend(b"DWARFS\x02\x05");
    dwarfs.extend([0; 500]);
    let mut old = whole.clone();
    old[start + 28..start + 30].copy_from_slice(&3_u16.to_le_bytes());
    for (name, bytes, reason) in [
        ("dwarfs.AppImage", dwarfs, "DwarFS"),
        (
            "empty.AppImage",
            whole[..start].to_vec(),
            "no SquashFS image",
        ),
        ("old.AppImage", old, "version 3.0"),
        (
            "cut.AppImage",
            whole[..whole.len() - 9000].to_vec(),
            "cut short",
        ),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        let error = list(&vfs, &at(&Location::local(&path), "")).unwrap_err();
        assert!(error.to_string().contains(reason), "{name}: {error}");
        for outcome in [
            await_job(TestArchive::new(&path)),
            await_job(Unpack::new(&path, dir.path().join("out"))),
        ] {
            let Outcome::Failed(error) = outcome else {
                panic!("{name}: {outcome:?}");
            };
            assert!(error.contains(reason), "{name}: {error}");
        }
    }
}

#[test]
fn an_appimage_of_type_1_opens_as_an_iso_image() {
    let dir = tempfile::tempdir().unwrap();
    // An ISO 9660 image whose system area holds the program.
    let mut image = iso_builder::IsoBuilder::new("Disc")
        .file("AppRun", b"#!/bin/sh\n")
        .build()
        .bytes;
    image[..11].copy_from_slice(b"\x7fELF\x02\x01\x01\0AI\x01");
    let path = dir.path().join("old.AppImage");
    std::fs::write(&path, image).unwrap();
    let vfs = ArchiveVfs::default();
    let root = at(&Location::local(&path), "");
    assert_eq!(list(&vfs, &root).unwrap().len(), 1);
    assert_eq!(vfs.info(&root).kind, FsKind::from_static("archive/iso"));
    assert_eq!(await_job(TestArchive::new(&path)), Outcome::Ok);
}

#[test]
fn partitions_with_squashfs_are_browsed() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    for name in ["squashfs-mbr.img", "squashfs-gpt.qcow2"] {
        let path = store(dir.path(), name);
        let container = Location::local(&path);
        let partitions = list(&vfs, &at(&container, "")).unwrap();
        assert_eq!(partitions.len(), 1, "{name}");
        let folder = partitions[0].name.to_string_lossy();
        assert!(folder.contains("SquashFS"), "{name}: {folder}");
        assert_like_unsquashfs(&vfs, &partitions[0].location, name);
        // Read-only although the disk image itself can be changed.
        let info = vfs.info(&partitions[0].location);
        assert!(info.read_only.is_some(), "{name}: {info:?}");
        let error = vfs
            .create_dir(&at(&container, &format!("{folder}/new")))
            .unwrap_err()
            .to_string();
        assert!(error.contains(vdisk::SQUASHFS_WRITE_MESSAGE), "{error}");
    }
}

#[test]
fn a_bare_image_opens_whatever_its_name() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    let image = squashfs_builder::sample();
    for name in [
        "root.img",
        "app_1.snap",
        "layer.sfs",
        "a.sqfs",
        "a.squashfs",
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, &image).unwrap();
        assert!(is_archive_file(name, Some(&path)), "{name}");
        let root = at(&Location::local(&path), "");
        assert_eq!(list(&vfs, &root).unwrap().len(), 2, "{name}");
        assert_eq!(
            vfs.info(&root).kind,
            FsKind::from_static("archive/squashfs"),
            "{name}"
        );
        assert_eq!(await_job(TestArchive::new(&path)), Outcome::Ok, "{name}");
    }
    // Names that say it are archives without a look at the content, and a
    // file that is none says so.
    let text = dir.path().join("text.squashfs");
    std::fs::write(&text, "not an image").unwrap();
    let error = list(&vfs, &at(&Location::local(&text), "")).unwrap_err();
    assert!(
        error.to_string().contains("superblock is missing"),
        "{error}"
    );
    let outcome = await_job(TestArchive::new(&text));
    assert!(matches!(&outcome, Outcome::Failed(error) if error.contains("superblock")));
    // The snapshots of a test tool are texts, not images.
    let snapshot = dir.path().join("button.snap");
    std::fs::write(&snapshot, "exports[`renders 1`] = `<b/>`;").unwrap();
    assert!(!is_archive_file("button.snap", Some(&snapshot)));
}

#[test]
fn images_of_other_formats_keep_theirs() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    let iso = iso_builder::IsoBuilder::new("Disc")
        .file("A.TXT", b"a")
        .build()
        .bytes;
    let path = dir.path().join("disc.img");
    std::fs::write(&path, iso).unwrap();
    assert_eq!(
        vfs.info(&at(&Location::local(&path), "")).kind,
        FsKind::from_static("archive/iso")
    );
    // A TAR archive whose first member is called like the magic.
    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(2);
    header.set_mode(0o644);
    header.set_cksum();
    tar.append_data(&mut header, "hsqs", &b"hi"[..]).unwrap();
    let path = dir.path().join("a.tar");
    std::fs::write(&path, tar.into_inner().unwrap()).unwrap();
    let root = at(&Location::local(&path), "");
    assert_eq!(
        read_all(&vfs, &at(&Location::local(&path), "hsqs")).unwrap(),
        b"hi"
    );
    assert!(vfs.info(&root).kind.as_str().starts_with("archive/tar"));
}

#[test]
fn an_image_inside_an_archive_is_browsed() {
    let dir = tempfile::tempdir().unwrap();
    let image = squashfs_builder::sample();
    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(image.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    tar.append_data(&mut header, "live/root.squashfs", &image[..])
        .unwrap();
    let path = dir.path().join("live.tar");
    std::fs::write(&path, tar.into_inner().unwrap()).unwrap();
    let nested = at(&Location::local(&path), "live/root.squashfs");
    assert_eq!(
        read_all(&ArchiveVfs::default(), &at(&nested, "docs/leaf.txt")).unwrap(),
        b"leaf\n"
    );
}

#[test]
fn read_only_conformance() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    for name in ["squashfs-lz4.squashfs", "squashfs-tool.AppImage"] {
        let path = store(dir.path(), name);
        let container = Location::local(&path);
        let root = at(&container, "");
        let file = at(&container, "README.TXT");
        support::read_only_info_and_properties(&vfs, &root);
        support::read_only_file_io(&vfs, &file, b"hello from mksquashfs\n");
        support::read_only_refuses_writes(&vfs, &file, &at(&container, "new.txt"));
        support::read_only_errors_and_cancellation(&vfs, &root, &file, &at(&container, "missing"));
        // The jobs that change archives refuse, naming the reason, and leave
        // the file as it is.
        let before = std::fs::read(&path).unwrap();
        let added = dir.path().join("added.txt");
        std::fs::write(&added, "x").unwrap();
        for outcome in [
            await_job(AddToArchive::new(
                &path,
                vec![Location::local(added)],
                PathBuf::new(),
            )),
            await_job(DeleteFromZip::new(&path, vec![PathBuf::from("README.TXT")])),
        ] {
            assert!(
                matches!(&outcome, Outcome::Failed(error) if error.contains("read-only")),
                "{outcome:?}"
            );
        }
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
}

#[test]
fn extended_attributes_are_listed() {
    let dir = tempfile::tempdir().unwrap();
    let path = store(dir.path(), "squashfs-zstd.squashfs");
    let extended = ArchiveVfs::default()
        .extended(
            &at(&Location::local(&path), "README.TXT"),
            &CancelToken::default(),
        )
        .unwrap();
    assert_eq!(extended.xattrs()[0].name, "user.comment");
    assert_eq!(extended.xattrs()[0].value, b"a comment");
}

fn await_job(operation: impl Operation + 'static) -> Outcome {
    let manager =
        JobManager::with_services(1, Arc::new(VfsRegistry::default()), Arc::new(BasicPlatform));
    let receiver = manager.subscribe();
    let id = manager.submit(operation);
    loop {
        if let Ok(JobEvent::State {
            id: event_id,
            state: JobState::Finished(outcome),
        }) = receiver.recv_timeout(Duration::from_secs(60))
            && event_id == id
        {
            return outcome;
        }
    }
}

#[test]
fn unpacking_leaves_out_unsafe_links_and_special_files() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["squashfs-xz.squashfs", "squashfs-tool.AppImage"] {
        let path = store(dir.path(), name);
        let target = dir.path().join(format!("out of {name}"));
        for (outcome, unpacked) in [
            (await_job(Unpack::new(&path, &target)), true),
            (await_job(TestArchive::new(&path)), false),
        ] {
            let Outcome::Partial {
                errors,
                skipped,
                links,
            } = outcome
            else {
                panic!("{name}: {outcome:?}");
            };
            assert!(errors.is_empty(), "{name}: {errors:?}");
            let paths = |locations: &mut dyn Iterator<Item = &Location>| -> Vec<String> {
                let mut names: Vec<String> = locations
                    .map(|location| match location {
                        Location::Archive { inner, .. } => {
                            inner.0.to_string_lossy().replace('\\', "/")
                        }
                        other => panic!("{other:?}"),
                    })
                    .collect();
                names.sort();
                names
            };
            assert_eq!(
                paths(&mut links.listed().iter().map(|link| &link.location)),
                ["Docs/escape", "absolute"],
                "{name}, unpacked: {unpacked}"
            );
            let mut names = paths(&mut skipped.iter());
            let mut expected = vec!["dev/disk", "dev/null", "dev/pipe", "dev/socket"];
            if cfg!(windows) && unpacked {
                // Links need a privilege there: created or skipped.
                names.retain(|name| name != "link" && name != "Docs/up");
            }
            expected.sort_unstable();
            assert_eq!(names, expected, "{name}, unpacked: {unpacked}");
        }
        for (path, sum) in reference_sums() {
            let bytes = std::fs::read(target.join(&path)).unwrap();
            let found = sum_of(&bytes);
            assert_eq!(found, sum, "{path}");
        }
        assert!(target.join("Empty folder").is_dir());
        assert!(std::fs::symlink_metadata(target.join("absolute")).is_err());
        assert!(std::fs::symlink_metadata(target.join("Docs/escape")).is_err());
        assert!(std::fs::symlink_metadata(target.join("dev/null")).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &str| {
                std::fs::metadata(target.join(path))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777
            };
            assert_eq!(mode("README.TXT"), 0o600);
            assert_eq!(mode("bin/hello"), 0o755);
            assert_eq!(
                std::fs::read_link(target.join("Docs/up")).unwrap(),
                Path::new("../README.TXT")
            );
        }
    }
}

#[test]
fn a_damaged_image_fails_the_test_job() {
    let dir = tempfile::tempdir().unwrap();
    let mut image = fixtures::vdisk("squashfs-gzip.squashfs");
    // The first data block, right after the superblock.
    for byte in &mut image[200..260] {
        *byte ^= 0x5A;
    }
    let path = dir.path().join("damaged.squashfs");
    std::fs::write(&path, image).unwrap();
    let outcome = await_job(TestArchive::new(&path));
    assert!(
        matches!(&outcome, Outcome::Failed(error) if error.contains("data block")),
        "{outcome:?}"
    );
}

#[test]
fn links_in_a_folder_that_is_a_link_elsewhere_do_not_escape() {
    use squashfs_builder::{DIR, FILE, SYMLINK, SquashBuilder};
    // Two entries of one name: a link out of the folder, then a folder with a
    // file, which would be written through the link.
    let mut image = SquashBuilder::new(4096);
    let link = image.symlink(b"../outside");
    let file = image.file(b"x");
    let folder = image.dir(&[(b"file", FILE, file)]);
    let root = image.dir(&[(b"a", SYMLINK, link), (b"a", DIR, folder)]);
    let image = image.finish(root);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("twice.squashfs");
    std::fs::write(&path, image).unwrap();
    let target = dir.path().join("target");
    std::fs::create_dir_all(dir.path().join("outside")).unwrap();
    // The link is left out, so the folder is an ordinary one.
    for outcome in [
        await_job(Unpack::new(&path, &target)),
        await_job(TestArchive::new(&path)),
    ] {
        assert!(
            matches!(
                &outcome,
                Outcome::Partial { errors, skipped, links }
                    if errors.is_empty() && skipped.is_empty() && links.count() == 1
            ),
            "{outcome:?}"
        );
    }
    assert!(!dir.path().join("outside/file").exists());
    assert_eq!(std::fs::read(target.join("a/file")).unwrap(), b"x");
    assert!(
        std::fs::symlink_metadata(target.join("a"))
            .unwrap()
            .is_dir()
    );
}

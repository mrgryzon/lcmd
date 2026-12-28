//! Links and special files of TAR and ZIP archives: listed (a link with its
//! target, one that leaves the archive as broken; hard links to nothing
//! stored before them, devices, FIFOs and unknown types as special files).
//! Links are followed inside the archive only (read and copied as what they
//! lead to), hard links to a file stored before them read as that file;
//! nothing else is read or copied, and Unpack still refuses links that lead
//! out of the archive.
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

use lcmd_core::location::ArchivePath;
use lcmd_core::vfs::ArchiveVfs;
use lcmd_core::{
    Answer, CancelToken, ConflictPolicy, Copy, CopyOptions, Entry, EntryKind, JobEvent, JobManager,
    JobQuestion, JobState, Location, Outcome, Password, PropertyValue, Unpack, Vfs,
};
use zip::write::SimpleFileOptions;

const README: &[u8] = b"inside the archive\n";

fn at(container: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.into()),
    }
}

fn list(vfs: &ArchiveVfs, location: &Location) -> Vec<Entry> {
    let mut entries = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |batch| {
        entries.extend(batch);
    })
    .unwrap();
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    entries
}

fn by_name<'a>(entries: &'a [Entry], name: &str) -> &'a Entry {
    entries
        .iter()
        .find(|entry| entry.name == name)
        .unwrap_or_else(|| panic!("{name} not listed"))
}

fn read_error(vfs: &ArchiveVfs, location: &Location) -> String {
    match vfs.open_read(location) {
        Ok(mut reader) => {
            let mut data = Vec::new();
            match reader.read_to_end(&mut data) {
                Ok(_) => panic!("{location} read {} bytes", data.len()),
                Err(error) => error.to_string(),
            }
        }
        Err(error) => error.to_string(),
    }
}

fn special_text(entry: &Entry) -> Option<String> {
    match entry.extra.get(lcmd_core::vfs::archive::keys::SPECIAL) {
        Some(PropertyValue::Text(text)) => Some(text.to_string()),
        _ => None,
    }
}

fn tar_entry(
    tar: &mut tar::Builder<Vec<u8>>,
    name: &str,
    kind: tar::EntryType,
    link: Option<&str>,
    data: &[u8],
) {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(kind);
    header.set_size(data.len() as u64);
    header.set_mode(0o644);
    header.set_path(name).unwrap();
    if let Some(link) = link {
        header.set_link_name(link).unwrap();
    }
    if matches!(kind, tar::EntryType::Char | tar::EntryType::Block) {
        header.set_device_major(1).unwrap();
        header.set_device_minor(3).unwrap();
    }
    header.set_cksum();
    tar.append(&header, data).unwrap();
}

/// A gzip-compressed TAR with a file, links inside and outside the archive, an
/// absolute link, hard links (one to a missing member, one carrying data), a
/// FIFO, devices and an entry of an unknown type.
fn tgz_with_links() -> Vec<u8> {
    use tar::EntryType::{Block, Char, Fifo, Link, Regular, Symlink};
    let mut tar = tar::Builder::new(Vec::new());
    tar_entry(&mut tar, "readme.txt", Regular, None, README);
    tar_entry(&mut tar, "inside", Symlink, Some("readme.txt"), b"");
    tar_entry(&mut tar, "dir/up", Symlink, Some("../readme.txt"), b"");
    tar_entry(&mut tar, "escape", Symlink, Some("../../etc/passwd"), b"");
    tar_entry(&mut tar, "absolute", Symlink, Some("/etc/passwd"), b"");
    tar_entry(&mut tar, "hard", Link, Some("readme.txt"), b"");
    tar_entry(&mut tar, "hard_missing", Link, Some("nowhere"), b"");
    // A PAX archive may store data with a hard link: it is skipped, not read.
    tar_entry(
        &mut tar,
        "hard_data",
        Link,
        Some("readme.txt"),
        b"hidden data",
    );
    tar_entry(&mut tar, "pipe", Fifo, None, b"");
    tar_entry(&mut tar, "null", Char, None, b"");
    tar_entry(&mut tar, "disk", Block, None, b"");
    tar_entry(&mut tar, "unknown", tar::EntryType::new(b'Z'), None, b"");
    tar_entry(&mut tar, "after.txt", Regular, None, b"after");
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(&tar.into_inner().unwrap()).unwrap();
    gz.finish().unwrap()
}

/// External attributes with a raw Unix mode (`unix_permissions` keeps only
/// the permission bits).
fn raw_mode(mode: u32) -> SimpleFileOptions {
    SimpleFileOptions::default()
        .system(zip::System::Unix)
        .external_attributes(mode << 16)
}

fn zip_with_links() -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.start_file("readme.txt", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(README).unwrap();
    zip.add_symlink("inside", "readme.txt", SimpleFileOptions::default())
        .unwrap();
    let deflated =
        SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    zip.add_symlink("dir/up", "../readme.txt", deflated)
        .unwrap();
    zip.add_symlink("escape", "../../etc/passwd", SimpleFileOptions::default())
        .unwrap();
    zip.add_symlink("absolute", "/etc/passwd", SimpleFileOptions::default())
        .unwrap();
    // Longer than any target an index keeps: listed with the target unknown.
    zip.add_symlink("long", "a/".repeat(3000), SimpleFileOptions::default())
        .unwrap();
    let encrypted =
        SimpleFileOptions::default().with_aes_encryption(zip::AesMode::Aes256, "secret");
    zip.add_symlink("locked", "readme.txt", encrypted).unwrap();
    zip.start_file("pipe", raw_mode(0o010_644)).unwrap();
    zip.start_file("null", raw_mode(0o020_644)).unwrap();
    zip.start_file("socket", raw_mode(0o140_644)).unwrap();
    zip.write_all(b"never read").unwrap();
    zip.finish().unwrap().into_inner()
}

fn check_listing(vfs: &ArchiveVfs, container: &Location, zip: bool) {
    let root = list(vfs, &at(container, ""));
    let link = |name: &str| match &by_name(&root, name).kind {
        EntryKind::Symlink { target, broken, .. } => (target.clone(), *broken),
        other => panic!("{name}: {other:?}"),
    };
    assert_eq!(link("inside"), ("readme.txt".into(), false));
    let read = |name: &str| {
        let mut data = Vec::new();
        vfs.open_read(&at(container, name))
            .unwrap()
            .read_to_end(&mut data)
            .unwrap();
        data
    };
    // Links that lead to a member of the archive read as that member.
    assert_eq!(read("inside"), README);
    assert_eq!(read("dir/up"), README);
    assert_eq!(link("escape"), ("../../etc/passwd".into(), true));
    assert_eq!(link("absolute"), ("/etc/passwd".into(), true));
    let dir = list(vfs, &at(container, "dir"));
    assert_eq!(
        by_name(&dir, "up").kind,
        EntryKind::Symlink {
            target: "../readme.txt".into(),
            broken: false,
            to_dir: false,
        }
    );
    let specials: &[(&str, &str)] = if zip {
        assert_eq!(link("long"), ("".into(), true));
        assert_eq!(link("locked"), ("".into(), true));
        &[
            ("pipe", "FIFO (named pipe)"),
            ("null", "Character device"),
            ("socket", "Socket"),
        ]
    } else {
        // A hard link to a file stored before it reads as that file (never
        // the data a PAX archive may store with the link itself).
        for name in ["hard", "hard_data"] {
            assert_eq!(by_name(&root, name).kind, EntryKind::File, "{name}");
            assert_eq!(read(name), README, "{name}");
        }
        &[
            ("hard_missing", "Hard link to nowhere"),
            ("pipe", "FIFO (named pipe)"),
            ("null", "Character device 1:3"),
            ("disk", "Block device 1:3"),
            ("unknown", "Unknown entry type"),
        ]
    };
    for (name, text) in specials {
        let entry = by_name(&root, name);
        assert_eq!(entry.kind, EntryKind::Special, "{name}");
        assert_eq!(special_text(entry).as_deref(), Some(*text), "{name}");
    }
    let mut readme = Vec::new();
    vfs.open_read(&at(container, "readme.txt"))
        .unwrap()
        .read_to_end(&mut readme)
        .unwrap();
    assert_eq!(readme, README);
    if !zip {
        let mut after = Vec::new();
        vfs.open_read(&at(container, "after.txt"))
            .unwrap()
            .read_to_end(&mut after)
            .unwrap();
        assert_eq!(after, b"after");
    }
    // No read of a broken link or a special file returns data, whatever it
    // names.
    for entry in root.iter().filter(|entry| {
        matches!(
            entry.kind,
            EntryKind::Symlink { broken: true, .. } | EntryKind::Special
        )
    }) {
        let error = read_error(vfs, &entry.location);
        assert!(
            error.contains("links inside archives are not followed")
                || error.contains("special files inside archives are not read"),
            "{}: {error}",
            entry.name.display()
        );
        // Not an archive to look into either.
        assert!(
            vfs.stat(&at(
                container,
                &format!("{}/x", entry.name.to_string_lossy())
            ))
            .is_err()
        );
    }
}

#[test]
fn tar_links_and_special_files_are_listed_never_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("links.tgz");
    std::fs::write(&path, tgz_with_links()).unwrap();
    check_listing(&ArchiveVfs::default(), &Location::local(&path), false);
}

#[test]
fn zip_links_and_special_modes_are_listed_never_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("links.zip");
    std::fs::write(&path, zip_with_links()).unwrap();
    check_listing(&ArchiveVfs::default(), &Location::local(&path), true);
}

fn run(operation: impl lcmd_core::Operation + 'static) -> Outcome {
    let manager = JobManager::new(1);
    let events = manager.subscribe();
    let id = manager.submit(operation);
    loop {
        match events.recv_timeout(Duration::from_secs(30)).unwrap() {
            JobEvent::Question {
                question: JobQuestion::Password { .. },
                reply,
                ..
            } => reply
                .send(Answer::Password(Password::new("secret")))
                .unwrap(),
            JobEvent::Question { reply, .. } => reply.send(Answer::Skip).unwrap(),
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => return outcome,
            _ => {}
        }
    }
}

/// Every path under `root`, relative, sorted, without following links.
fn tree(root: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            out.push(
                path.strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/"),
            );
            if entry.file_type().unwrap().is_dir() {
                walk(root, &path, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

#[allow(clippy::too_many_lines)]
#[test]
fn copying_out_and_unpacking_leave_out_unsafe_links_and_special_files() {
    for (name, bytes, files) in [
        (
            "links.tgz",
            tgz_with_links(),
            &[
                "after.txt",
                "dir/up",
                "hard",
                "hard_data",
                "inside",
                "readme.txt",
            ][..],
        ),
        (
            "links.zip",
            zip_with_links(),
            &["dir/up", "inside", "readme.txt"][..],
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join(name);
        std::fs::write(&archive, &bytes).unwrap();
        let container = Location::local(&archive);
        let target = dir.path().join("out");
        std::fs::create_dir(&target).unwrap();
        let options = CopyOptions {
            conflict_policy: ConflictPolicy::Overwrite,
            ..CopyOptions::default()
        };
        // The whole archive root: the files and the links inside the archive
        // are copied (the links as the files they lead to), every other link
        // and special file is skipped and reported.
        let outcome = run(Copy::with_options(
            vec![at(&container, "")],
            Location::local(&target),
            options.clone(),
        ));
        let Outcome::Partial { errors, links, .. } = outcome else {
            panic!("{name}: {outcome:?}");
        };
        assert!(links.count() > 0, "{name}");
        let root = list(&ArchiveVfs::default(), &at(&container, ""));
        let not_copied = root
            .iter()
            .filter(|entry| {
                matches!(
                    entry.kind,
                    EntryKind::Symlink { broken: true, .. } | EntryKind::Special
                )
            })
            .count();
        assert_eq!(
            errors.len() + links.listed().len(),
            not_copied,
            "{name}: {errors:?} {links:?}"
        );
        for error in &errors {
            assert!(
                error.message.contains("are not copied"),
                "{name}: {}",
                error.message
            );
        }
        // The root of an archive is copied as its contents.
        let mut expected: Vec<String> = files.iter().map(|file| (*file).to_owned()).collect();
        expected.push("dir".to_owned());
        expected.sort();
        assert_eq!(tree(&target), expected, "{name}");
        assert_eq!(std::fs::read(target.join("readme.txt")).unwrap(), README);
        assert_eq!(std::fs::read(target.join("inside")).unwrap(), README);
        assert!(
            !std::fs::symlink_metadata(target.join("inside"))
                .unwrap()
                .is_symlink()
        );

        // One link or special file on its own: refused, nothing written.
        for member in ["escape", "pipe"] {
            let outcome = run(Copy::with_options(
                vec![at(&container, member)],
                Location::local(&target),
                options.clone(),
            ));
            assert!(
                matches!(outcome, Outcome::Partial { .. }),
                "{name} {member}"
            );
            assert!(
                std::fs::symlink_metadata(target.join(member)).is_err(),
                "{name} {member}"
            );
        }

        // Unpack leaves out the links that lead out, too.
        let unpacked = dir.path().join("unpacked");
        let outcome = run(Unpack::new(&archive, &unpacked));
        let Outcome::Partial { links, .. } = outcome else {
            panic!("{name}: unpack {outcome:?}");
        };
        assert!(links.count() > 0, "{name}");
        assert_eq!(std::fs::read(unpacked.join("readme.txt")).unwrap(), README);
        for link in links.listed() {
            let Location::Archive { inner, .. } = &link.location else {
                panic!("{link:?}");
            };
            assert!(
                std::fs::symlink_metadata(unpacked.join(&inner.0)).is_err(),
                "{name}: {link:?}"
            );
        }
    }
}

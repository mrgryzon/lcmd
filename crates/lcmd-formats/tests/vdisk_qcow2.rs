//! QCOW2 images made by qemu-img (`fixtures/vdisk/qcow2-*`, see its README)
//! browsed through `ArchiveVfs`: every variant reads byte for byte like the
//! raw disk it was made from, its FAT partition opens like a folder, and
//! encrypted images without their encryption header show why they cannot be
//! opened (`vdisk_qcow2_crypt.rs` opens encrypted images,
//! `vdisk_qcow2_chains.rs` overlays and external data files).

#[path = "support/fixtures.rs"]
mod fixtures;

use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

use lcmd_formats::archive::ArchiveVfs;
use lcmd_formats::archive::{is_archive_file, vdisk};
use lcmd_vfs::location::ArchivePath;
use lcmd_vfs::{CancelToken, Entry, FsKind, Location, Vfs, VfsError};

/// The images made from `qcow2-mbr.img`.
const FROM_MBR: &[&str] = &[
    "qcow2-v2.qcow2",
    "qcow2-v3.qcow2",
    "qcow2-deflate.qcow2",
    "qcow2-zstd.qcow2",
    "qcow2-512.qcow2",
    "qcow2-subclusters.qcow2",
    "qcow2-zero.qcow2",
];

fn at(container: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.into()),
    }
}

fn names(vfs: &dyn Vfs, location: &Location) -> Result<Vec<String>, VfsError> {
    let mut all: Vec<Entry> = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |chunk| {
        all.extend(chunk);
    })?;
    let mut names: Vec<String> = all
        .iter()
        .map(|e| e.name.to_string_lossy().into_owned())
        .collect();
    names.sort();
    Ok(names)
}

fn read_all(vfs: &dyn Vfs, location: &Location) -> Vec<u8> {
    let mut out = Vec::new();
    vfs.open_read(location)
        .unwrap()
        .read_to_end(&mut out)
        .unwrap();
    out
}

fn write(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, fixtures::vdisk(name)).unwrap();
    path
}

/// The logical disk of the QCOW2 image `bytes`.
fn logical(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let kind = vdisk::probe(&bytes[..1024], &[], bytes.len() as u64).unwrap();
    assert_eq!(kind.kind(), "archive/qcow2");
    let disk = vdisk::open_disk(&mut Cursor::new(bytes), bytes.len() as u64, kind).unwrap();
    let mut out = Vec::new();
    disk.reader(Cursor::new(bytes))
        .read_to_end(&mut out)
        .map_err(|error| format!("{error} after {} bytes", out.len()))?;
    Ok(out)
}

fn numbers() -> Vec<u8> {
    (1..=1100)
        .flat_map(|n| format!("{n:05} {}\n", ".".repeat(60)).into_bytes())
        .collect()
}

#[test]
fn qemu_img_images_read_like_their_raw_disk() {
    let raw = fixtures::vdisk("qcow2-mbr.img");
    assert_eq!(raw.len(), 4 << 20);
    for name in FROM_MBR {
        let read =
            logical(&fixtures::vdisk(name)).unwrap_or_else(|error| panic!("{name}: {error}"));
        assert!(read == raw, "{name}");
    }
}

#[test]
fn qemu_img_images_open_like_folders() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    let cases = FROM_MBR
        .iter()
        .map(|name| (*name, "Partition 1 – FAT12 – 3 MiB"))
        .chain([("qcow2-gpt.qcow2", "primary – FAT12 – 2 MiB")]);
    for (name, folder) in cases {
        let path = write(dir.path(), name);
        assert!(is_archive_file(name, Some(&path)), "{name}");
        let container = Location::local(&path);
        let root = at(&container, "");
        assert_eq!(names(&vfs, &root).unwrap(), [folder], "{name}");
        assert_eq!(vfs.info(&root).kind, FsKind::from_static("archive/qcow2"));
        assert_eq!(
            names(&vfs, &at(&container, folder)).unwrap(),
            ["Docs", "README.TXT"],
            "{name}"
        );
        assert_eq!(
            read_all(&vfs, &at(&container, &format!("{folder}/README.TXT"))),
            b"hello from qemu-img\n"
        );
        assert!(
            read_all(&vfs, &at(&container, &format!("{folder}/Docs/Numbers.txt"))) == numbers(),
            "{name}"
        );
    }
}

#[test]
fn images_that_cannot_be_opened_say_why() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    for (name, reason) in [
        // An overlay without its backing file.
        (
            "qcow2-backing.qcow2",
            "The parent image qcow2-v3.qcow2 of this differencing image was not found",
        ),
        // Cut after its header cluster: the LUKS header is missing.
        (
            "qcow2-luks.qcow2",
            "the encryption header of this QCOW2 image is missing or damaged",
        ),
    ] {
        let path = write(dir.path(), name);
        assert!(is_archive_file(name, Some(&path)), "{name}");
        let error = names(&vfs, &at(&Location::local(&path), ""))
            .unwrap_err()
            .to_string();
        assert!(error.contains(reason), "{name}: {error}");
    }
}

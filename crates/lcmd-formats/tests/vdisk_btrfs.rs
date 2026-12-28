//! Btrfs volumes made by `mkfs.btrfs --rootdir` (`fixtures/vdisk/btrfs-*`, see
//! its README) browsed through `ArchiveVfs`: a GPT disk as QCOW2, bare volumes
//! as QCOW2 compressed with zlib, LZO and zstd (with xxHash64, SHA-256 and
//! `BLAKE2b` checksums), and a raw MBR disk with mixed block groups. Every
//! volume opens like a folder with names, sizes, times, modes, owners, links
//! and the subvolume, files read back as the source tree, and their extended
//! attributes (POSIX ACLs among them) are those `setfattr` and `setfacl` gave
//! them.

#[path = "support/fixtures.rs"]
mod fixtures;

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use lcmd_formats::archive::ArchiveVfs;
use lcmd_formats::archive::{is_archive_file, keys as archive_keys, vdisk};
use lcmd_vfs::info::{CaseSensitivity, PermissionModel};
use lcmd_vfs::location::ArchivePath;
use lcmd_vfs::property::{PropertyValue, keys};
use lcmd_vfs::{CancelToken, Entry, EntryKind, FsKind, Location, Vfs, VfsError};

/// The time of every file of the source tree (2024-01-02 03:04:06 UTC).
const STAMP: u64 = 1_704_164_646;

fn at(container: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.into()),
    }
}

fn entries(vfs: &dyn Vfs, location: &Location) -> Result<Vec<Entry>, VfsError> {
    let mut all: Vec<Entry> = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |chunk| {
        all.extend(chunk);
    })?;
    all.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(all)
}

fn names(vfs: &dyn Vfs, location: &Location) -> Result<Vec<String>, VfsError> {
    Ok(entries(vfs, location)?
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect())
}

fn read_all(vfs: &dyn Vfs, location: &Location) -> Vec<u8> {
    let mut out = Vec::new();
    vfs.open_read(location)
        .unwrap()
        .read_to_end(&mut out)
        .unwrap_or_else(|error| panic!("{location:?}: {error}"));
    out
}

fn write(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, fixtures::vdisk(name)).unwrap();
    path
}

fn numbers() -> Vec<u8> {
    (1..=3000)
        .flat_map(|n| format!("{n:05} {}\n", ".".repeat(60)).into_bytes())
        .collect()
}

fn inline() -> Vec<u8> {
    (1..=25)
        .flat_map(|n| {
            format!("line {n:04} of a small file that is stored in its inode.\n").into_bytes()
        })
        .collect()
}

fn sparse() -> Vec<u8> {
    let mut data = vec![0; 1 << 20];
    data[..5].copy_from_slice(b"start");
    data[(1 << 20) - 4..].copy_from_slice(b"end!");
    data
}

/// The source tree (`btrfs_tree` in generate.sh) at the root of a volume,
/// without the FIFO.
const ROOT: &[&str] = &[
    "Grüße – ünïcödé.txt",
    "empty",
    "hardlink.txt",
    "inline.txt",
    "link",
    "nested",
    "pipe",
    "private.txt",
    "readme.txt",
    "script.sh",
    "sparse.bin",
    "sub",
];

fn mode(entry: &Entry) -> u32 {
    match entry.extra.get(keys::UNIX_MODE) {
        Some(PropertyValue::Mode(mode)) => *mode,
        other => panic!("{}: no mode ({other:?})", entry.name.display()),
    }
}

/// Checks the volume at `folder` of `container` against the source tree.
fn check_volume(vfs: &ArchiveVfs, container: &Location, folder: &str) {
    let path = |inner: &str| {
        if folder.is_empty() {
            inner.to_owned()
        } else {
            format!("{folder}/{inner}")
        }
    };
    let root = entries(vfs, &at(container, folder)).unwrap();
    let listed: Vec<String> = root
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect();
    assert_eq!(listed, ROOT, "{folder}");
    let entry = |name: &str| {
        root.iter()
            .find(|entry| entry.name == name)
            .unwrap_or_else(|| panic!("{folder}: no {name}"))
    };
    // Contents, byte for byte.
    for (inner, data) in [
        ("readme.txt", b"hello from mkfs.btrfs\n".to_vec()),
        ("hardlink.txt", b"hello from mkfs.btrfs\n".to_vec()),
        ("Grüße – ünïcödé.txt", "grüße\n".as_bytes().to_vec()),
        ("empty", Vec::new()),
        ("inline.txt", inline()),
        ("nested/numbers.txt", numbers()),
        ("nested/deeper/file.txt", b"deep\n".to_vec()),
        ("script.sh", b"#!/bin/sh\necho hi\n".to_vec()),
        ("private.txt", b"secret\n".to_vec()),
        ("sparse.bin", sparse()),
        ("sub/inner/x.txt", b"inside the subvolume\n".to_vec()),
    ] {
        let read = read_all(vfs, &at(container, &path(inner)));
        assert!(read == data, "{folder}/{inner}: {} bytes", read.len());
    }
    assert_eq!(entry("sparse.bin").size, Some(1 << 20));
    assert_eq!(entry("nested").kind, EntryKind::Dir);
    assert_eq!(entry("sub").kind, EntryKind::Dir);
    assert_eq!(names(vfs, &at(container, &path("sub"))).unwrap(), ["inner"]);
    assert_eq!(
        names(vfs, &at(container, &path("nested"))).unwrap(),
        ["deeper", "numbers.txt"]
    );
    match &entry("link").kind {
        EntryKind::Symlink { target, broken, .. } => {
            assert_eq!(target, Path::new("readme.txt"), "{folder}");
            assert!(!broken, "{folder}");
        }
        other => panic!("{folder}/link: {other:?}"),
    }
    assert_eq!(mode(entry("link")) & 0o170_000, 0o120_000);
    // The FIFO is a special file: listed, never read.
    assert_eq!(entry("pipe").kind, EntryKind::Special);
    assert_eq!(
        entry("pipe").property(archive_keys::SPECIAL),
        Some(PropertyValue::text("FIFO (named pipe)"))
    );
    assert!(vfs.open_read(&at(container, &path("pipe"))).is_err());
    // Times (mkfs.btrfs --rootdir records no creation time), modes, owners.
    assert_eq!(entry("readme.txt").created, None);
    // The access time is whatever reading the source tree left.
    assert!(matches!(
        entry("readme.txt").property(keys::ACCESSED),
        Some(PropertyValue::Time(_))
    ));
    assert!(matches!(
        entry("readme.txt").property(keys::UNIX_CTIME),
        Some(PropertyValue::Time(_))
    ));
    for name in ["readme.txt", "nested", "sub", "inline.txt"] {
        assert_eq!(
            entry(name).modified,
            Some(UNIX_EPOCH + Duration::from_secs(STAMP)),
            "{folder}/{name}"
        );
    }
    assert_eq!(mode(entry("script.sh")), 0o100_755);
    assert_eq!(mode(entry("private.txt")), 0o100_600);
    assert_eq!(mode(entry("nested")) & 0o170_000, 0o040_000);
    assert!(matches!(
        entry("readme.txt").extra.get(keys::UNIX_UID),
        Some(PropertyValue::UInt(_))
    ));
    assert!(matches!(
        entry("readme.txt").extra.get(keys::UNIX_GID),
        Some(PropertyValue::UInt(_))
    ));
    check_xattrs(vfs, container, &path);
    // POSIX traits inside the volume.
    let info = vfs.info(&at(container, &path("nested")));
    assert_eq!(info.traits.case, CaseSensitivity::Sensitive);
    assert_eq!(info.traits.permissions, PermissionModel::Posix);
    assert_eq!(info.traits.mtime_resolution, Duration::from_nanos(1));
}

/// The extended attributes of the source tree (`btrfs_tree` in generate.sh),
/// as `getfattr -d -m -` and `getfacl` list them, through
/// `ArchiveVfs::extended`: names and values (ACLs decoded), in key order.
fn check_xattrs(vfs: &ArchiveVfs, container: &Location, path: &dyn Fn(&str) -> String) {
    let cancel = CancelToken::default();
    let xattrs = |name: &str| -> Vec<(String, Option<String>)> {
        vfs.extended(&at(container, &path(name)), &cancel)
            .unwrap_or_else(|error| panic!("{name}: {error}"))
            .xattrs()
            .iter()
            .map(|xattr| {
                (
                    xattr.name.clone(),
                    vdisk::xattr_text(&xattr.name, &xattr.value),
                )
            })
            .collect()
    };
    let readme = [
        (
            "system.posix_acl_access".to_owned(),
            Some(
                "user::rw-,user:1234:r--,group::r--,group:2345:rw-,mask::rw-,other::r--".to_owned(),
            ),
        ),
        (
            "user.comment".to_owned(),
            Some("hello from setfattr".to_owned()),
        ),
    ];
    assert_eq!(xattrs("readme.txt"), readme);
    // A hard link: the same inode.
    assert_eq!(xattrs("hardlink.txt"), readme);
    // Key order (name hashes): user.big, then user.binary (not text).
    assert_eq!(
        xattrs("script.sh"),
        [
            ("user.big".to_owned(), Some("x".repeat(3000))),
            ("user.binary".to_owned(), None),
        ]
    );
    let script = vfs
        .extended(&at(container, &path("script.sh")), &cancel)
        .unwrap();
    assert_eq!(script.xattrs()[1].value, [0x00, 0xFF, 0x01]);
    for name in ["inline.txt", "nested/numbers.txt", "sub/inner/x.txt"] {
        assert!(
            vfs.extended(&at(container, &path(name)), &cancel)
                .unwrap()
                .is_empty(),
            "{name}"
        );
    }
}

#[test]
fn btrfs_partitions_of_a_gpt_disk_open_like_folders() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "btrfs-gpt.qcow2");
    assert!(is_archive_file("btrfs-gpt.qcow2", Some(&path)));
    let vfs = ArchiveVfs::default();
    let container = Location::local(&path);
    let folder = "linux – Btrfs – 128 MiB";
    assert_eq!(names(&vfs, &at(&container, "")).unwrap(), [folder]);
    let root = entries(&vfs, &at(&container, "")).unwrap();
    assert_eq!(
        root[0].property(archive_keys::FILE_SYSTEM),
        Some(PropertyValue::Text("Btrfs".into()))
    );
    check_volume(&vfs, &container, folder);
}

#[test]
fn bare_compressed_btrfs_volumes_open_like_folders() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    for name in ["btrfs-zlib.qcow2", "btrfs-lzo.qcow2", "btrfs-zstd.qcow2"] {
        let container = Location::local(write(dir.path(), name));
        assert_eq!(
            vfs.info(&at(&container, "")).kind,
            FsKind::from_static("archive/qcow2"),
            "{name}"
        );
        check_volume(&vfs, &container, "");
    }
}

#[test]
fn btrfs_volumes_with_mixed_block_groups_open_like_folders() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    let container = Location::local(write(dir.path(), "btrfs-mbr.img"));
    let folder = "Partition 1 – Btrfs – 39 MiB";
    assert_eq!(names(&vfs, &at(&container, "")).unwrap(), [folder]);
    check_volume(&vfs, &container, folder);
}

#[test]
fn bare_btrfs_volume_images_open_like_folders() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "btrfs-bare.img");
    // Recognised by the superblock at 64 KiB, as a raw disk image.
    assert!(is_archive_file("btrfs-bare.img", Some(&path)));
    assert_eq!(
        lcmd_formats::archive::vdisk::probe_file(&path),
        Some(lcmd_formats::archive::vdisk::ContainerKind::RAW)
    );
    let vfs = ArchiveVfs::default();
    let container = Location::local(&path);
    assert_eq!(
        vfs.info(&at(&container, "")).kind,
        FsKind::from_static("archive/disk")
    );
    check_volume(&vfs, &container, "");
    // Inside another archive (a member with a disk image name).
    let tar_path = dir.path().join("images.tar");
    let mut tar = tar::Builder::new(std::fs::File::create(&tar_path).unwrap());
    tar.append_path_with_name(&path, "volume.img").unwrap();
    tar.finish().unwrap();
    drop(tar);
    let member = at(&Location::local(&tar_path), "volume.img");
    assert_eq!(
        names(&vfs, &at(&member, "nested")).unwrap(),
        ["deeper", "numbers.txt"]
    );
    // Without the signature it is no disk image.
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[0x1_0040] ^= 0xFF;
    let plain = dir.path().join("plain.img");
    std::fs::write(&plain, bytes).unwrap();
    assert!(!is_archive_file("plain.img", Some(&plain)));
}

#[test]
fn damaged_btrfs_data_fails_the_read_with_the_file_name() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    let container = Location::local(write(dir.path(), "btrfs-damaged.img"));
    // The listing and the undamaged files are fine.
    let listed = names(&vfs, &at(&container, "")).unwrap();
    assert_eq!(listed, ROOT);
    assert_eq!(
        names(&vfs, &at(&container, "nested")).unwrap(),
        ["deeper", "numbers.txt"]
    );
    assert_eq!(
        read_all(&vfs, &at(&container, "readme.txt")),
        b"hello from mkfs.btrfs\n"
    );
    assert_eq!(read_all(&vfs, &at(&container, "sparse.bin")), sparse());
    // The damaged one fails, naming the file and the damaged sector (line
    // 1500 starts at byte 1499 * 67 = 100433, in the sector at 98304).
    let mut out = Vec::new();
    let error = vfs
        .open_read(&at(&container, "nested/numbers.txt"))
        .unwrap()
        .read_to_end(&mut out)
        .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    assert_eq!(
        error.to_string(),
        "The data of numbers.txt is damaged (checksum mismatch at 98304)"
    );
    // The data before the damaged window was not returned as good data
    // past it.
    assert!(out.len() < 98_304 + 4096, "{} bytes", out.len());
}

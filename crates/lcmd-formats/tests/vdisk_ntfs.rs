//! NTFS volumes made by mkntfs and libntfs-3g (`fixtures/vdisk/ntfs*`, see
//! its README) browsed through `ArchiveVfs`: in a raw MBR disk and a GPT disk
//! as QCOW2, the partition opens like a folder with names, sizes, times,
//! Windows attributes and links; files read back byte for byte (also those
//! compressed by NTFS), and system files and DOS names are not listed.

#[path = "support/fixtures.rs"]
mod fixtures;

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use lcmd_formats::archive::ArchiveVfs;
use lcmd_formats::archive::is_archive_file;
use lcmd_vfs::info::{CaseSensitivity, PermissionModel};
use lcmd_vfs::location::ArchivePath;
use lcmd_vfs::property::{PropertyValue, keys};
use lcmd_vfs::{CancelToken, Entry, EntryKind, Location, Vfs, VfsError};

const MBR: &str = "Partition 1 – NTFS – 2 MiB";
const GPT: &str = "windows – NTFS – 2 MiB";
/// The time of every entry of the volume (2024-01-02 03:04:06 UTC).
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

fn names(vfs: &dyn Vfs, location: &Location) -> Vec<String> {
    entries(vfs, location)
        .unwrap()
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect()
}

fn read_all(vfs: &dyn Vfs, location: &Location) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    vfs.open_read(location)
        .map_err(|error| error.to_string())?
        .read_to_end(&mut out)
        .map_err(|error| error.to_string())?;
    Ok(out)
}

fn write(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, fixtures::vdisk(name)).unwrap();
    path
}

fn numbers() -> Vec<u8> {
    (1..=1200)
        .flat_map(|n| format!("{n:05} {}\n", ".".repeat(52)).into_bytes())
        .collect()
}

/// The root of the volume (`ntfs_tree.py`): no `$MFT`, `$LogFile`, …
const ROOT: &[&str] = &[
    "Docs",
    "Fragments",
    "Junction",
    "Links",
    "Long file name.txt",
    "Packed",
    "System Volume Information",
    "Zażółć gęślą jaźń.txt",
    "empty.txt",
    "hidden.txt",
    "link to numbers",
    "readme.txt",
    "readonly.txt",
    "sparse.bin",
];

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
    for (inner, data) in [
        ("readme.txt", b"hello from ntfs-3g\n".to_vec()),
        ("Docs/readme link.txt", b"hello from ntfs-3g\n".to_vec()),
        ("Docs/numbers.txt", numbers()),
        ("Docs/Nested/deep.txt", b"deep\n".to_vec()),
        ("Long file name.txt", b"a long name\n".to_vec()),
        ("Zażółć gęślą jaźń.txt", "zażółć\n".as_bytes().to_vec()),
        ("empty.txt", Vec::new()),
        ("Links/link 17.txt", b"one file, many names\n".to_vec()),
    ] {
        let read = read_all(vfs, &at(container, &path(inner))).unwrap();
        assert!(read == data, "{folder}/{inner}: {} bytes", read.len());
    }
    let sparse = read_all(vfs, &at(container, &path("sparse.bin"))).unwrap();
    assert_eq!(sparse.len(), 1 << 20);
    assert!(sparse.ends_with(b"tail") && sparse[..4096].iter().all(|&byte| byte == 0));
    let fragment = read_all(vfs, &at(container, &path("Fragments/b.bin"))).unwrap();
    assert_eq!(fragment.len(), 400 * 512);
    assert!(fragment.starts_with(b"b 000 ") && fragment.ends_with(b".\n"));
    assert_eq!(&fragment[399 * 512..399 * 512 + 6], b"b 399 ");
    assert_eq!(names(vfs, &at(container, &path("Links"))).len(), 41);
    // Compressed files (LZNT1) read decompressed.
    assert_eq!(
        read_all(vfs, &at(container, &path("Packed/packed.txt"))).unwrap(),
        b"abcdefgh".repeat(4000)
    );
    let one = read_all(vfs, &at(container, &path("Packed/one.txt"))).unwrap();
    assert_eq!(one.len(), 5 * 8192);
    assert!(one[4 * 8192..].starts_with(b"one, unit 04 of a compressed file\n"));
    // Links: a relative symbolic link and a junction to another drive.
    match &entry("link to numbers").kind {
        EntryKind::Symlink { target, broken, .. } => {
            assert_eq!(target, Path::new("Docs/numbers.txt"));
            assert!(!broken);
        }
        other => panic!("link to numbers: {other:?}"),
    }
    assert!(matches!(&entry("Junction").kind,
        EntryKind::Symlink { target, .. } if target == Path::new("C:\\Windows")));
    // Times, attributes, the hidden attribute.
    assert_eq!(
        entry("readme.txt").modified,
        Some(UNIX_EPOCH + Duration::from_secs(STAMP))
    );
    // Creation, access and file record change times of
    // `$STANDARD_INFORMATION` (the change time is when the tool wrote it).
    assert_eq!(
        entry("readme.txt").created,
        Some(UNIX_EPOCH + Duration::from_secs(STAMP))
    );
    assert_eq!(
        entry("readme.txt").property(keys::ACCESSED),
        Some(PropertyValue::Time(UNIX_EPOCH + Duration::from_secs(STAMP)))
    );
    assert!(matches!(
        entry("readme.txt").property(keys::UNIX_CTIME),
        Some(PropertyValue::Time(_))
    ));
    assert!(entry("hidden.txt").attrs.hidden);
    assert!(!entry("readme.txt").attrs.hidden);
    assert!(entry("readonly.txt").attrs.readonly);
    assert_eq!(entry("Docs").kind, EntryKind::Dir);
    assert_eq!(entry("Fragments").kind, EntryKind::Dir);
    let packed = entries(vfs, &at(container, &path("Packed"))).unwrap();
    let packed = packed
        .iter()
        .find(|entry| entry.name == "packed.txt")
        .unwrap();
    assert_eq!(
        packed.property(keys::WIN_COMPRESSED),
        Some(PropertyValue::Bool(true))
    );
    assert_eq!(packed.size, Some(32000));
    // Windows traits inside the volume.
    let info = vfs.info(&at(container, &path("Docs")));
    assert_eq!(info.traits.case, CaseSensitivity::InsensitivePreserving);
    assert_eq!(info.traits.permissions, PermissionModel::WindowsAttributes);
    assert_eq!(info.traits.mtime_resolution, Duration::from_nanos(100));
}

#[test]
fn ntfs_partitions_of_a_raw_disk_open_like_folders() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "ntfs-mbr.img");
    assert!(is_archive_file("ntfs-mbr.img", Some(&path)));
    let vfs = ArchiveVfs::default();
    let container = Location::local(&path);
    assert_eq!(names(&vfs, &at(&container, "")), [MBR]);
    check_volume(&vfs, &container, MBR);
}

#[test]
fn ntfs_volumes_in_qcow2_images_open_like_folders() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    let container = Location::local(write(dir.path(), "ntfs-gpt.qcow2"));
    assert_eq!(names(&vfs, &at(&container, "")), [GPT]);
    check_volume(&vfs, &container, GPT);
}

#[test]
fn bare_ntfs_volume_images_open_like_folders() {
    // The partition of the raw disk alone, as `dd` dumps it.
    let disk = fixtures::vdisk("ntfs-mbr.img");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("partition.img");
    std::fs::write(&path, &disk[1 << 20..3 << 20]).unwrap();
    assert!(is_archive_file("partition.img", Some(&path)));
    assert_eq!(
        lcmd_formats::archive::vdisk::probe_file(&path),
        Some(lcmd_formats::archive::vdisk::ContainerKind::RAW)
    );
    let vfs = ArchiveVfs::default();
    let container = Location::local(&path);
    check_volume(&vfs, &container, "");
}

/// The metadata volume (`ntfs-meta.img`, a bare volume image): reparse points
/// other than links are named in the properties, special files are listed
/// as such, and `ArchiveVfs::extended` names the streams of a file with their
/// sizes (for the properties).
#[test]
fn metadata_shows_through_the_archive_vfs() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "ntfs-meta.img");
    let vfs = ArchiveVfs::default();
    let container = Location::local(&path);
    let root = entries(&vfs, &at(&container, "")).unwrap();
    let entry = |name: &str| {
        root.iter()
            .find(|entry| entry.name.to_string_lossy() == name)
            .unwrap_or_else(|| panic!("{name} is missing"))
    };
    let text = |entry: &Entry, key: &str| {
        entry
            .property(key)
            .and_then(|value| value.as_text().map(str::to_owned))
    };
    let reparse = "archive.reparse_point";
    let alias = text(entry("app.exe"), reparse).unwrap();
    assert!(alias.starts_with("App execution alias of "), "{alias}");
    assert_eq!(
        text(entry("hsm.bin"), reparse).as_deref(),
        Some("Reparse point with tag 0xC0000004")
    );
    assert_eq!(text(entry("times.txt"), reparse), None);
    assert_eq!(
        text(entry("socket"), "archive.special").as_deref(),
        Some("Socket")
    );
    assert!(matches!(entry("wsl link").kind, EntryKind::Symlink { .. }));
    let cancel = CancelToken::default();
    let extended = vfs
        .extended(&at(&container, "streams.txt"), &cancel)
        .unwrap();
    let streams: Vec<(&str, u64)> = extended
        .streams()
        .iter()
        .map(|stream| (stream.name.as_str(), stream.size))
        .collect();
    assert_eq!(
        streams,
        [
            ("big", 88_000),
            ("empty", 0),
            ("sparse", 256 << 10),
            ("Zone.Identifier", 56)
        ]
    );
    let online = read_all(&vfs, &at(&container, "Cloud/online-only.txt")).unwrap_err();
    assert!(online.contains("online-only"), "{online}");
    assert_eq!(
        read_all(&vfs, &at(&container, "Cloud/local.txt")).unwrap(),
        b"on this disk\n"
    );
}

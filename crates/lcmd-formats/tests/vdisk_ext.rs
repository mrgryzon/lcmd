//! ext2, ext3 and ext4 volumes made by `mkfs.ext* -d` (`fixtures/vdisk/ext*`,
//! see its README) browsed through `ArchiveVfs`: in a raw MBR disk, a GPT disk
//! as QCOW2 and a bare volume as QCOW2, every partition opens like a folder
//! with names, sizes, times, modes, owners and links, files read back as the
//! source tree (inline data and holes over whole indirect blocks included).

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

const EXT2: &str = "Partition 1 – ext2 – 2 MiB";
const EXT3: &str = "Partition 2 – ext3 – 3 MiB";
const EXT4: &str = "Partition 3 – ext4 – 3 MiB";
const INLINE: &str = "Partition 4 – ext4 – 1 MiB";
const LONG: &str = "a-file-with-a-rather-long-name-so-that-links-to-it-need-a-block.txt";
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
        .unwrap();
    out
}

fn write(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, fixtures::vdisk(name)).unwrap();
    path
}

fn numbers() -> Vec<u8> {
    (1..=1100)
        .flat_map(|n| format!("{n:05} {}\n", ".".repeat(60)).into_bytes())
        .collect()
}

fn sparse() -> Vec<u8> {
    let mut data = vec![0; 1 << 20];
    data[..5].copy_from_slice(b"start");
    data[(1 << 20) - 4..].copy_from_slice(b"end!");
    data
}

/// The source tree of the fixtures (`ext_tree` in generate.sh), as listed at
/// the root of a volume, with `lost+found`.
const ROOT: &[&str] = &[
    ".hidden",
    "Grüße – ünïcödé.txt",
    "empty",
    "empty folder",
    "link",
    "long-link",
    "lost+found",
    "nested",
    "private.txt",
    "readme.txt",
    "script.sh",
    "sparse.bin",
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
    // Contents, byte for byte (holes read as zeros).
    for (inner, data) in [
        ("readme.txt", b"hello from mkfs.ext4\n".to_vec()),
        ("Grüße – ünïcödé.txt", "grüße\n".as_bytes().to_vec()),
        ("empty", Vec::new()),
        ("nested/numbers.txt", numbers()),
        ("nested/deeper/deepest/file.txt", b"deep\n".to_vec()),
        (&format!("nested/deeper/deepest/{LONG}"), b"long\n".to_vec()),
        ("script.sh", b"#!/bin/sh\necho hi\n".to_vec()),
    ] {
        let read = read_all(vfs, &at(container, &path(inner)));
        assert!(read == data, "{folder}/{inner}: {} bytes", read.len());
    }
    assert_eq!(entry("sparse.bin").size, Some(1 << 20));
    // Holes read as zeros, also where they span whole indirect blocks of a
    // block map (ext2, ext3).
    let sparse_read = read_all(vfs, &at(container, &path("sparse.bin")));
    assert!(sparse_read == sparse(), "{folder}/sparse.bin");
    assert_eq!(
        names(vfs, &at(container, &path("nested/deeper/deepest"))).unwrap(),
        [LONG, "file.txt"]
    );
    assert_eq!(
        names(vfs, &at(container, &path("empty folder"))).unwrap(),
        Vec::<String>::new()
    );
    // Links, short (in the inode) and long (in a block).
    for (name, target) in [
        ("link", "nested/deeper/deepest/file.txt".to_owned()),
        ("long-link", format!("nested/deeper/deepest/{LONG}")),
    ] {
        match &entry(name).kind {
            EntryKind::Symlink {
                target: found,
                broken,
                ..
            } => {
                assert_eq!(found, Path::new(&target), "{folder}/{name}");
                assert!(!broken, "{folder}/{name}");
            }
            other => panic!("{folder}/{name}: {other:?}"),
        }
        assert_eq!(mode(entry(name)) & 0o170_000, 0o120_000);
    }
    // Times with nanoseconds, modes, owners, hidden files.
    assert_eq!(
        entry("readme.txt").modified,
        Some(UNIX_EPOCH + Duration::new(STAMP, platform_nanos(123_456_789))),
        "{folder}"
    );
    assert_eq!(
        entry("nested").modified,
        Some(UNIX_EPOCH + Duration::from_secs(STAMP))
    );
    assert_eq!(mode(entry("script.sh")), 0o100_755);
    assert_eq!(mode(entry("private.txt")), 0o100_600);
    assert_eq!(mode(entry("nested")) & 0o170_000, 0o040_000);
    assert!(matches!(
        entry("readme.txt").extra.get(keys::UNIX_UID),
        Some(PropertyValue::UInt(_))
    ));
    assert!(matches!(
        entry("lost+found").extra.get(keys::UNIX_UID),
        Some(PropertyValue::UInt(0))
    ));
    assert!(entry(".hidden").attrs.hidden);
    assert!(!entry("readme.txt").attrs.hidden);
    // POSIX traits inside the volume.
    let info = vfs.info(&at(container, &path("nested")));
    assert_eq!(info.traits.case, CaseSensitivity::Sensitive);
    assert_eq!(info.traits.permissions, PermissionModel::Posix);
    assert_eq!(info.traits.mtime_resolution, Duration::from_nanos(1));
}

#[test]
fn ext_partitions_of_a_raw_disk_open_like_folders() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "ext-mbr.img");
    assert!(is_archive_file("ext-mbr.img", Some(&path)));
    let vfs = ArchiveVfs::default();
    let container = Location::local(&path);
    assert_eq!(
        names(&vfs, &at(&container, "")).unwrap(),
        [EXT2, EXT3, EXT4, INLINE]
    );
    assert_eq!(
        vfs.info(&at(&container, "")).kind,
        FsKind::from_static("archive/disk")
    );
    // The fourth volume keeps its small files, folders and long link in its
    // inodes (inline data).
    for folder in [EXT2, EXT3, EXT4, INLINE] {
        check_volume(&vfs, &container, folder);
    }
}

/// The partitions of `ext-mbr.img` cut out as files of their own: bare ext2,
/// ext3 and ext4 volumes as `mkfs.ext*` writes them into a plain file (no
/// partition table), by their file system name.
fn bare_ext_volumes() -> Vec<(&'static str, Vec<u8>)> {
    let disk = fixtures::vdisk("ext-mbr.img");
    ["ext2", "ext3", "ext4", "ext4-inline"]
        .into_iter()
        .enumerate()
        .map(|(index, name)| {
            let entry = 446 + 16 * index;
            let field = |at: usize| {
                u64::from(u32::from_le_bytes(
                    disk[entry + at..entry + at + 4].try_into().unwrap(),
                )) * 512
            };
            let (start, len) = (field(8), field(12));
            let range = usize::try_from(start).unwrap()..usize::try_from(start + len).unwrap();
            (name, disk[range].to_vec())
        })
        .collect()
}

/// A file made by `mkfs.ext2`/`mkfs.ext3`/`mkfs.ext4` without a partition
/// table opens as a raw disk image holding one ext volume at its root (it was
/// taken for an empty TAR archive: its superblock lies past the first
/// kilobyte the probe used to read).
#[test]
fn bare_ext_volume_images_open_like_folders() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    for (name, volume) in bare_ext_volumes() {
        let file = format!("{name}.img");
        let path = dir.path().join(&file);
        std::fs::write(&path, &volume).unwrap();
        assert!(is_archive_file(&file, Some(&path)), "{file}");
        assert_eq!(
            vdisk::probe_file(&path),
            Some(vdisk::ContainerKind::RAW),
            "{file}"
        );
        let container = Location::local(&path);
        assert_eq!(
            vfs.info(&at(&container, "")).kind,
            FsKind::from_static("archive/disk"),
            "{file}"
        );
        check_volume(&vfs, &container, "");
        // Detected by content, also without a disk image name.
        let other = dir.path().join(format!("{name}.data"));
        std::fs::write(&other, &volume).unwrap();
        assert_eq!(
            vfs.info(&at(&Location::local(&other), "")).kind,
            FsKind::from_static("archive/disk"),
            "{name}.data"
        );
    }
}

/// A superblock whose geometry does not fit the file, or a damaged magic, is
/// not a bare ext volume (and not a TAR archive either).
#[test]
fn damaged_bare_ext_superblocks_are_not_volumes() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    let (_, volume) = bare_ext_volumes().swap_remove(2);
    let cases: [(&str, Vec<u8>); 3] = [
        ("cut.img", volume[..volume.len() / 2].to_vec()),
        ("magic.img", {
            let mut bytes = volume.clone();
            bytes[1080] ^= 0xFF;
            bytes
        }),
        ("block-size.img", {
            let mut bytes = volume.clone();
            bytes[1024 + 0x18] = 9;
            bytes
        }),
    ];
    for (file, bytes) in cases {
        let path = dir.path().join(file);
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(vdisk::probe_file(&path), None, "{file}");
        assert!(!is_archive_file(file, Some(&path)), "{file}");
        assert!(
            entries(&vfs, &at(&Location::local(&path), "")).is_err(),
            "{file}"
        );
    }
}

#[test]
fn ext4_volumes_in_qcow2_images_open_like_folders() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    // A GPT disk: the partition is named by the table.
    let gpt = Location::local(write(dir.path(), "ext4-gpt.qcow2"));
    assert_eq!(
        names(&vfs, &at(&gpt, "")).unwrap(),
        ["linux – ext4 – 2 MiB"]
    );
    check_volume(&vfs, &gpt, "linux – ext4 – 2 MiB");
    // A volume without a partition table, at the root.
    let bare = Location::local(write(dir.path(), "ext4-bare.qcow2"));
    check_volume(&vfs, &bare, "");
}

#[test]
fn links_out_of_the_volume_are_listed_as_broken() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    let container = Location::local(write(dir.path(), "ext-escape.img"));
    let folder = "Partition 1 – ext2 – 1 MiB";
    let root = entries(&vfs, &at(&container, folder)).unwrap();
    let escape = root.iter().find(|entry| entry.name == "escape").unwrap();
    assert!(
        matches!(&escape.kind, EntryKind::Symlink { target, broken: true, .. } if target == Path::new("../../outside")),
        "{:?}",
        escape.kind
    );
}

/// A volume laid out like a system root (`ext-root.qcow2`): every name the
/// file system holds is listed, `\\` and `:` included (only `/` separates),
/// and such files read back; absolute links and links out of the volume are
/// listed with their targets. Windows paths cannot hold those names, so they
/// are left out there.
#[test]
fn system_roots_list_every_name() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    let container = Location::local(write(dir.path(), "ext-root.qcow2"));
    let units = "etc/systemd/system";
    let swap = "dev-disk-by\\x2duuid-1234.swap";
    let wants = "sys-subsystem-net-devices-wg\\x2d0.device.wants";
    let root = names(&vfs, &at(&container, "")).unwrap();
    let listed = names(&vfs, &at(&container, units)).unwrap();
    if cfg!(windows) {
        assert!(!root.iter().any(|name| name == "a:b.txt"), "{root:?}");
        assert!(listed.is_empty(), "{listed:?}");
    } else {
        assert!(root.iter().any(|name| name == "a:b.txt"), "{root:?}");
        assert_eq!(read_all(&vfs, &at(&container, "a:b.txt")), b"colon\n");
        assert_eq!(listed, [swap, wants]);
        assert!(read_all(&vfs, &at(&container, &format!("{units}/{swap}"))).starts_with(b"[Swap]"));
        assert_eq!(
            names(&vfs, &at(&container, &format!("{units}/{wants}"))).unwrap(),
            ["a.service"]
        );
        assert_eq!(
            read_all(&vfs, &at(&container, &format!("{units}/{wants}/a.service"))),
            b"[Unit]\n"
        );
    }
    let etc = entries(&vfs, &at(&container, "etc")).unwrap();
    let localtime = etc.iter().find(|entry| entry.name == "localtime").unwrap();
    assert!(
        matches!(&localtime.kind, EntryKind::Symlink { target, .. } if target == Path::new("/usr/share/zoneinfo/UTC")),
        "{:?}",
        localtime.kind
    );
    let user = names(&vfs, &at(&container, "home/user")).unwrap();
    assert_eq!(user, ["escape", "hostname"]);
    // Other characters stay refused in lookups: `..` cannot climb out.
    assert!(vfs.stat(&at(&container, "etc/../../x")).is_err());
}

/// Devices, FIFOs and sockets are listed as special files with their kind
/// (never read), and entries report their creation and access times.
#[test]
fn special_files_are_listed_with_their_kind_and_times() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    let container = Location::local(write(dir.path(), "ext-special.qcow2"));
    assert_eq!(
        names(&vfs, &at(&container, "")).unwrap(),
        [
            "disk",
            "folder",
            "lost+found",
            "null",
            "pipe",
            "readme.txt",
            "socket"
        ]
    );
    let root = entries(&vfs, &at(&container, "")).unwrap();
    let entry = |name: &str| root.iter().find(|entry| entry.name == name).unwrap();
    let accessed = UNIX_EPOCH + Duration::from_secs(1_704_251_046);
    let created = UNIX_EPOCH + Duration::from_secs(STAMP);
    for (name, text) in [
        ("disk", "Block device 8:1"),
        ("null", "Character device 1:3"),
        ("pipe", "FIFO (named pipe)"),
        ("socket", "Socket"),
    ] {
        let special = entry(name);
        assert_eq!(special.kind, EntryKind::Special, "{name}");
        assert_eq!(
            special.property(archive_keys::SPECIAL),
            Some(PropertyValue::text(text)),
            "{name}"
        );
        assert_eq!(special.created, Some(created), "{name}");
        assert_eq!(
            special.property(keys::ACCESSED),
            Some(PropertyValue::Time(accessed)),
            "{name}"
        );
        // Never read.
        let error = vfs.open_read(&at(&container, name)).err().unwrap();
        assert!(
            error.to_string().contains("special files"),
            "{name}: {error}"
        );
    }
    let readme = entry("readme.txt");
    assert_eq!(readme.kind, EntryKind::File);
    assert_eq!(readme.created, Some(created));
    assert_eq!(
        readme.property(keys::ACCESSED),
        Some(PropertyValue::Time(accessed))
    );
    assert_eq!(
        read_all(&vfs, &at(&container, "readme.txt")),
        b"hello from mkfs.ext4\n"
    );
}

/// One entry of a listing that `ext_listing.py` made with e2fsprogs.
#[derive(Debug, PartialEq, Eq)]
struct Listed {
    kind: String,
    mode: String,
    uid: String,
    gid: String,
    /// Files only (folders and links have their own sizes in debugfs).
    size: Option<String>,
    times: [String; 4],
    data: String,
}

/// The listing of the fixture `name`: for each section (`partition N`, or
/// `volume`), its entries by path and the extended attributes of its files
/// (path, name, SHA-256 of the value).
type Section = (
    std::collections::BTreeMap<String, Listed>,
    std::collections::BTreeSet<(String, String, String)>,
);

fn listing(name: &str) -> std::collections::BTreeMap<String, Section> {
    let text = String::from_utf8(fixtures::vdisk(&format!("{name}.listing"))).unwrap();
    let mut sections = std::collections::BTreeMap::new();
    let mut current: Option<String> = None;
    for line in text.lines() {
        if let Some(header) = line
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
        {
            current = Some(header.to_owned());
            sections.insert(header.to_owned(), Section::default());
            continue;
        }
        let section = sections.get_mut(current.as_ref().unwrap()).unwrap();
        let fields: Vec<&str> = line.split('\t').collect();
        if fields[1] == "xattr" {
            section.1.insert((
                fields[0].to_owned(),
                fields[2].to_owned(),
                fields[3].to_owned(),
            ));
            continue;
        }
        assert_eq!(fields.len(), 11, "{line}");
        section.0.insert(
            fields[0].to_owned(),
            Listed {
                kind: fields[1].to_owned(),
                mode: fields[2].to_owned(),
                uid: fields[3].to_owned(),
                gid: fields[4].to_owned(),
                size: (fields[1] == "f").then(|| fields[5].to_owned()),
                times: [fields[6], fields[7], fields[8], fields[9]].map(platform_time_text),
                data: fields[10].to_owned(),
            },
        );
    }
    sections
}

fn hex_sha256(data: &[u8]) -> String {
    use sha2::Digest;
    use std::fmt::Write as _;
    sha2::Sha256::digest(data)
        .iter()
        .fold(String::new(), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        })
}

/// `SystemTime` keeps 100 ns on Windows (FILETIME), so the nanoseconds that
/// e2fsprogs lists are truncated there when they become a `SystemTime`.
fn platform_nanos(nanos: u32) -> u32 {
    if cfg!(windows) {
        nanos / 100 * 100
    } else {
        nanos
    }
}

/// A listed `seconds.nanoseconds` time at the platform's resolution.
fn platform_time_text(text: &str) -> String {
    match text.split_once('.') {
        Some((seconds, nanos)) => match nanos.parse::<u32>() {
            Ok(nanos) => format!("{seconds}.{:09}", platform_nanos(nanos)),
            Err(_) => text.to_owned(),
        },
        None => text.to_owned(),
    }
}

fn time_text(time: Option<std::time::SystemTime>) -> String {
    time.map_or_else(
        || "-".to_owned(),
        |time| {
            let since = time.duration_since(UNIX_EPOCH).unwrap();
            format!("{}.{:09}", since.as_secs(), since.subsec_nanos())
        },
    )
}

/// What lcmd's reader lists and reads in the volumes of the fixture `name`,
/// in the form of its listing.
fn read_by_lcmd(name: &str) -> std::collections::BTreeMap<String, Section> {
    use lcmd_formats::archive::SpecialFile;
    use lcmd_formats::archive::vdisk::{ScanLimits, VolumeEntryKind};
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), name);
    let container = vdisk::probe_file(&path).unwrap();
    let file = std::fs::File::open(&path).unwrap();
    let len = file.metadata().unwrap().len();
    let (image, mut reader) = vdisk::DiskImage::open(file, len, container).unwrap();
    let mut sections = std::collections::BTreeMap::new();
    for volume in &image.volumes {
        if volume
            .file_system
            .driver()
            .is_none_or(|driver| driver.id() != "ext")
        {
            continue;
        }
        let header = volume.partition.as_ref().map_or_else(
            || "volume".to_owned(),
            |partition| format!("partition {}", partition.number),
        );
        let fs = volume
            .open_fs(&mut reader)
            .unwrap_or_else(|error| panic!("{name} {header}: {error}"))
            .unwrap();
        let mut found = Vec::new();
        let limits = ScanLimits {
            max_entries: 100_000,
            max_depth: 64,
        };
        fs.scan(
            &mut volume.reader(&mut reader),
            limits,
            &CancelToken::default(),
            &mut |entry| {
                found.push(entry);
                Ok(())
            },
        )
        .unwrap_or_else(|error| panic!("{name} {header}: {error}"));
        let mut section = Section::default();
        for entry in found {
            let (kind, data) = match &entry.kind {
                VolumeEntryKind::File => {
                    let mut data = Vec::new();
                    fs.open_file(
                        Box::new(volume.reader_send(&mut reader)),
                        entry.file,
                        entry.size,
                    )
                    .unwrap()
                    .read_to_end(&mut data)
                    .unwrap_or_else(|error| panic!("{name} {header} {}: {error}", entry.path));
                    assert_eq!(data.len() as u64, entry.size, "{name} {}", entry.path);
                    let extended = fs
                        .extended(&mut volume.reader(&mut reader), entry.file)
                        .unwrap_or_else(|error| panic!("{name} {header} {}: {error}", entry.path));
                    for xattr in extended.xattrs() {
                        section.1.insert((
                            entry.path.clone(),
                            xattr.name.clone(),
                            hex_sha256(&xattr.value),
                        ));
                    }
                    ("f", hex_sha256(&data))
                }
                VolumeEntryKind::Dir => ("d", "-".to_owned()),
                VolumeEntryKind::Symlink(target) => ("l", target.clone()),
                VolumeEntryKind::Special(special) => match special {
                    SpecialFile::CharDevice(Some(number)) => {
                        ("c", format!("{}:{}", number.major, number.minor))
                    }
                    SpecialFile::BlockDevice(Some(number)) => {
                        ("b", format!("{}:{}", number.major, number.minor))
                    }
                    SpecialFile::Fifo => ("p", "-".to_owned()),
                    SpecialFile::Socket => ("s", "-".to_owned()),
                    other => panic!("{name} {}: {other:?}", entry.path),
                },
            };
            section.0.insert(
                entry.path.clone(),
                Listed {
                    kind: kind.to_owned(),
                    mode: format!("{:o}", entry.mode.unwrap()),
                    uid: entry.uid.unwrap().to_string(),
                    gid: entry.gid.unwrap().to_string(),
                    size: (kind == "f").then(|| entry.size.to_string()),
                    times: [entry.modified, entry.accessed, entry.changed, entry.created]
                        .map(time_text),
                    data,
                },
            );
        }
        sections.insert(header, section);
    }
    sections
}

/// Every ext fixture lists and reads exactly as e2fsprogs lists it at
/// generation time (`*.listing.zst`, see `ext_listing.py`): names, kinds,
/// modes, owners, the four times with nanoseconds, sizes, contents, link
/// targets, device numbers and extended attributes (POSIX ACLs in the
/// `getxattr` form). The features fixture covers `meta_bg`, `bigalloc`,
/// `casefold`, `ea_inode`, block maps with holes over whole indirect blocks
/// and a triple indirect block, an htree folder of `large_dir`, `mmp`,
/// `verity`, `sparse_super2`, 4 KiB blocks with an attribute block and a slow
/// link, inline folders going on in `system.data`, and revision 0; the
/// journal fixture three journals (checksums v3 with 64-bit tags, v2, none)
/// with committed, revoked and uncommitted transactions and an escaped block,
/// compared with e2fsck's replay.
#[test]
fn every_ext_fixture_reads_like_e2fsprogs_lists_it() {
    for name in [
        "ext-mbr.img",
        "ext4-gpt.qcow2",
        "ext4-bare.qcow2",
        "ext-escape.img",
        "ext-root.qcow2",
        "ext-special.qcow2",
        "ext-features.img",
        "ext-journal.img",
    ] {
        let expected = listing(name);
        let found = read_by_lcmd(name);
        assert_eq!(
            found.keys().collect::<Vec<_>>(),
            expected.keys().collect::<Vec<_>>(),
            "{name}: volumes"
        );
        for (section, (entries, xattrs)) in &expected {
            let (found_entries, found_xattrs) = &found[section];
            for (path, listed) in entries {
                assert_eq!(
                    found_entries.get(path),
                    Some(listed),
                    "{name} {section}: {path}"
                );
            }
            assert_eq!(
                found_entries.len(),
                entries.len(),
                "{name} {section}: entries"
            );
            assert_eq!(
                found_xattrs, xattrs,
                "{name} {section}: extended attributes"
            );
        }
    }
}

/// Volumes that were not cleanly unmounted say that their journal was
/// replayed; POSIX ACLs decode as `getfacl` writes them.
#[test]
fn replayed_journals_are_noted_and_acls_decode() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "ext-journal.img");
    let container = vdisk::probe_file(&path).unwrap();
    let file = std::fs::File::open(&path).unwrap();
    let len = file.metadata().unwrap().len();
    let (image, mut reader) = vdisk::DiskImage::open(file, len, container).unwrap();
    for volume in &image.volumes {
        let driver = volume.driver().unwrap();
        let notes = driver.notes(&mut volume.reader(&mut reader), volume.region.len);
        assert_eq!(
            notes,
            ["Not cleanly unmounted: the changes in the journal are shown"],
            "{}",
            volume.folder
        );
    }
    let mut acl = 2_u32.to_le_bytes().to_vec();
    for (tag, permissions, id) in [(1_u16, 6_u16, u32::MAX), (2, 4, 1234), (0x20, 4, u32::MAX)] {
        acl.extend_from_slice(&tag.to_le_bytes());
        acl.extend_from_slice(&permissions.to_le_bytes());
        acl.extend_from_slice(&id.to_le_bytes());
    }
    assert_eq!(
        vdisk::acl_text(&acl).as_deref(),
        Some("user::rw-,user:1234:r--,other::r--")
    );
}

/// `ArchiveVfs::extended` gives the extended attributes of a file of an ext
/// volume (for the properties), and none for a folder.
#[test]
fn extended_attributes_are_read_through_the_archive_vfs() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "ext-features.img");
    let vfs = ArchiveVfs::default();
    let container = Location::local(&path);
    let partition = names(&vfs, &at(&container, ""))
        .unwrap()
        .into_iter()
        .find(|name| name.starts_with("ea_inode"))
        .unwrap();
    let cancel = CancelToken::default();
    let extended = vfs
        .extended(&at(&container, &format!("{partition}/attrs.txt")), &cancel)
        .unwrap();
    let texts: Vec<(String, Option<String>)> = extended
        .xattrs()
        .iter()
        .map(|xattr| {
            (
                xattr.name.clone(),
                vdisk::xattr_text(&xattr.name, &xattr.value),
            )
        })
        .collect();
    assert!(
        texts.contains(&("user.comment".into(), Some("hello from setfattr".into()))),
        "{texts:?}"
    );
    assert!(
        texts.contains(&("user.big".into(), Some("x".repeat(3000)))),
        "{texts:?}"
    );
    let acl = vfs
        .extended(&at(&container, &format!("{partition}/readme.txt")), &cancel)
        .unwrap();
    assert_eq!(
        acl.xattrs()
            .iter()
            .map(|xattr| vdisk::xattr_text(&xattr.name, &xattr.value))
            .collect::<Vec<_>>(),
        [Some(
            "user::rw-,user:1234:r--,group::r--,group:2345:rw-,mask::rw-,other::r--".to_owned()
        )]
    );
    assert!(
        vfs.extended(&at(&container, &partition), &cancel)
            .unwrap()
            .is_empty()
    );
}

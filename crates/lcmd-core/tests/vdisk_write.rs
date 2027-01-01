//! Writing into FAT partitions of disk images through `ArchiveVfs` and the
//! jobs: raw MBR and GPT disks, fixed and dynamic VHDs, normal and fixed VDI
//! images, dynamic and fixed VHDX images, VMDK images (monolithicSparse,
//! streamOptimized, monolithicFlat, twoGbMaxExtentFlat, twoGbMaxExtentSparse
//! and vmfs; new blocks and grains appended, compressed grains appended
//! again; delta images copy their parents' grains) and QCOW2 images
//! (versions 2 and
//! 3, compressed clusters, zero clusters, 512-byte and 4 KiB clusters, 1-,
//! 16- and 64-bit refcounts, lazy refcounts, images with the dirty bit
//! (refcounts rebuilt before the first change), a sparse 4 GiB FAT32 disk that
//! needs new L2 tables and refcount blocks, internal snapshots, extended L2
//! entries, a refcount table that fills up). The partition stays a consistent
//! FAT volume (the FAT writer's own check), QCOW2 images stay consistent
//! (`support/qcow2_check.rs`, like `qemu-img check`), and images or parts of
//! them that cannot be changed say why.
//!
//! Set `LCMD_KEEP_IMAGES=DIR` to keep the changed images in `DIR` (to check
//! them with `qemu-img check`, `qemu-img convert -O raw` + `fsck.fat -n`).
#![allow(clippy::cast_possible_truncation)]

#[path = "../../lcmd-formats/tests/support/fat_builder.rs"]
mod fat_builder;
#[path = "../../lcmd-formats/tests/support/fixtures.rs"]
mod fixtures;
#[path = "../../lcmd-formats/tests/support/qcow2_check.rs"]
mod qcow2_check;
#[path = "../../lcmd-formats/tests/support/vdisk_builder.rs"]
mod vdisk_builder;
#[path = "../../lcmd-formats/tests/support/vhdx_vmdk_builder.rs"]
#[allow(dead_code)]
mod vhdx_vmdk_builder;

use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use fat_builder::FatBuilder;
use lcmd_core::location::ArchivePath;
use lcmd_core::vfs::ArchiveVfs;
use lcmd_core::vfs::archive::fat::write::FatWriter;
use lcmd_core::vfs::archive::fat::{Limits, Region};
use lcmd_core::vfs::archive::vdisk::{self, DiskImage};
use lcmd_core::{
    Answer, BasicPlatform, CancelToken, Copy, Delete, DenialCode, Entry, FsOperation, JobEvent,
    JobManager, JobQuestion, JobState, Location, Move, Operation, Outcome, ReadOnlyReason, Vfs,
    VfsCaps, VfsRegistry, WriteOpts,
};

fn at(container: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.into()),
    }
}

fn list(vfs: &dyn Vfs, location: &Location) -> Vec<String> {
    let mut entries: Vec<Entry> = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |chunk| {
        entries.extend(chunk);
    })
    .unwrap_or_else(|error| panic!("{location}: {error}"));
    let mut names: Vec<String> = entries
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn read(vfs: &dyn Vfs, location: &Location) -> Vec<u8> {
    let mut data = Vec::new();
    vfs.open_read(location)
        .unwrap_or_else(|error| panic!("{location}: {error}"))
        .read_to_end(&mut data)
        .unwrap();
    data
}

fn pattern(len: usize, seed: usize) -> Vec<u8> {
    (0..len).map(|i| ((i * 31 + seed) % 251) as u8).collect()
}

fn store(vfs: &dyn Vfs, location: &Location, data: &[u8]) {
    let mut writer = vfs
        .open_write(location, WriteOpts)
        .unwrap_or_else(|error| panic!("{location}: {error}"));
    writer.write_all(data).unwrap();
    writer.flush().unwrap();
}

/// A disk image file in a temporary folder.
struct Image {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

impl Image {
    /// The fixture `name` (see `fixtures/vdisk/README.md`).
    fn fixture(name: &str) -> Self {
        Self::bytes(name, &fixtures::vdisk(name))
    }

    fn bytes(name: &str, bytes: &[u8]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        fs::write(&path, bytes).unwrap();
        Self { _dir: dir, path }
    }

    fn container(&self) -> Location {
        Location::local(&self.path)
    }

    fn at(&self, inner: &str) -> Location {
        at(&self.container(), inner)
    }

    /// The folder of the first FAT partition (listing the root).
    fn fat_folder(&self, vfs: &dyn Vfs) -> String {
        list(vfs, &self.at(""))
            .into_iter()
            .find(|name| name.contains("FAT"))
            .unwrap_or_else(|| panic!("{}: no FAT partition", self.path.display()))
    }

    fn is_qcow2(&self) -> bool {
        fs::read(&self.path).unwrap().starts_with(b"QFI\xfb")
    }

    /// The image is a consistent QCOW2 image without leaks (when it is one),
    /// and every FAT volume on it is safe to change and loses no cluster.
    fn assert_consistent(&self, label: &str) {
        let bytes = fs::read(&self.path).unwrap();
        if self.is_qcow2() {
            let check = qcow2_check::check(&bytes);
            assert_eq!(check, qcow2_check::Check::default(), "{label}");
        }
        let kind = vdisk::probe_file(&self.path).unwrap();
        let len = bytes.len() as u64;
        // With its parents, if it has any.
        let siblings = vdisk::Siblings::of(&self.path);
        let mut disk =
            vdisk::open_disk_with(&mut Cursor::new(&bytes), len, kind, siblings.as_ref()).unwrap();
        if disk.parent_link().is_some() {
            let chain = vdisk::parent::resolve(
                &disk,
                Some(&self.path),
                vdisk::CONTAINERS,
                &CancelToken::default(),
            )
            .unwrap();
            disk = vdisk::parent::assemble(disk, chain);
        }
        let (image, mut disk) =
            DiskImage::from_disk(Cursor::new(bytes), kind, disk, vdisk::FILE_SYSTEMS).unwrap();
        for volume in image.volumes {
            if volume
                .file_system
                .name()
                .is_none_or(|name| !name.starts_with("FAT"))
            {
                continue;
            }
            assert!(
                volume.region.len <= 64 << 20,
                "{label}: test volumes are small"
            );
            let mut bytes = vec![0; volume.region.len as usize];
            std::io::Seek::seek(&mut disk, std::io::SeekFrom::Start(volume.region.offset)).unwrap();
            disk.read_exact(&mut bytes).unwrap();
            let cancel = CancelToken::default();
            let mut writer = FatWriter::open(
                Cursor::new(bytes),
                Region::whole(volume.region.len),
                false,
                Limits::default(),
                &cancel,
            )
            .unwrap_or_else(|error| panic!("{label}: {error}"));
            assert_eq!(writer.check(&cancel).unwrap().lost, 0, "{label}");
        }
    }

    /// The disk of the image as lcmd reads it (with its extent files).
    fn disk(&self) -> Vec<u8> {
        let bytes = fs::read(&self.path).unwrap();
        let kind = vdisk::probe_file(&self.path).unwrap();
        let siblings = vdisk::Siblings::of(&self.path);
        let disk = vdisk::open_disk_with(
            &mut Cursor::new(&bytes),
            bytes.len() as u64,
            kind,
            siblings.as_ref(),
        )
        .unwrap();
        let mut all = Vec::new();
        disk.reader(fs::File::open(&self.path).unwrap())
            .read_to_end(&mut all)
            .unwrap();
        all
    }

    /// Keeps a copy in `$LCMD_KEEP_IMAGES` for checks with real tools.
    fn keep(&self, name: &str) {
        if let Some(dir) = std::env::var_os("LCMD_KEEP_IMAGES") {
            fs::create_dir_all(&dir).unwrap();
            fs::copy(&self.path, Path::new(&dir).join(name)).unwrap();
        }
    }
}

/// Images whose FAT partition (or FAT volume) can be changed.
const WRITABLE: &[&str] = &[
    "qcow2-mbr.img",
    "gpt-fat.img",
    "fat16-fixed.vhd",
    "mbr-fat.vhd",
    "qcow2-mbr.vhd",
    "qcow2-mbr.vdi",
    "qcow2-mbr-fixed.vdi",
    "gpt-fat-dynamic.vhdx",
    "gpt-fat-fixed.vhdx",
    "qcow2-mbr.vhdx",
    "gpt-fat-sparse.vmdk",
    "qcow2-mbr.vmdk",
    "qcow2-v2.qcow2",
    "qcow2-v3.qcow2",
    "qcow2-deflate.qcow2",
    "qcow2-zstd.qcow2",
    "qcow2-512.qcow2",
    "qcow2-zero.qcow2",
    "qcow2-gpt.qcow2",
    "qcow2-lazy.qcow2",
    "qcow2-dirty.qcow2",
    "qcow2-dirty-snapshots.qcow2",
    "qcow2-refcount1.qcow2",
    "qcow2-refcount64.qcow2",
    "qcow2-snapshot.qcow2",
    "qcow2-snapshots.qcow2",
    "qcow2-subclusters.qcow2",
    "qcow2-subclusters-snapshot.qcow2",
];

#[test]
fn fat_partitions_of_raw_vhd_and_qcow2_images_take_changes() {
    for name in WRITABLE {
        let image = Image::fixture(name);
        take_changes(name, &image);
        image.keep(name);
    }
}

/// `gpt-fat.img` as a streamOptimized image as `VMware` writes it (the grain
/// directory at the end, after the grain tables, then the footer).
fn footer_stream() -> Vec<u8> {
    let zlib = |data: &[u8]| {
        let mut encoder =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    };
    let descriptor = vhdx_vmdk_builder::vmdk_descriptor(
        "streamOptimized",
        "ffffffff",
        &["RW 8192 SPARSE \"footer-stream.vmdk\""],
    );
    vhdx_vmdk_builder::vmdk_sparse(
        &fixtures::vdisk("gpt-fat.img"),
        &vhdx_vmdk_builder::VmdkOptions {
            grain: 128,
            version: 3,
            compress: Some(&zlib),
            descriptor: Some(&descriptor),
            ..vhdx_vmdk_builder::VmdkOptions::default()
        },
    )
    .bytes
}

/// VMDK images of every writable subformat (made by qemu-img; the `vmfs`
/// descriptor as `ESXi` writes it; a streamOptimized image with its grain
/// directory at the end, as `VMware` writes them, by the test builder):
/// streamOptimized, monolithicFlat, twoGbMaxExtentFlat, twoGbMaxExtentSparse
/// and vmfs, with their extent files next to them, take the changes of
/// [`fat_partitions_of_raw_vhd_and_qcow2_images_take_changes`]. With
/// `LCMD_KEEP_IMAGES`, each is kept in a folder of its own with `NAME.raw`,
/// its disk as lcmd reads it, to check with `qemu-img check NAME` and
/// `qemu-img compare NAME NAME.raw`.
#[test]
fn vmdk_subformats_take_changes() {
    type Case = (&'static str, Vec<(&'static str, Vec<u8>)>);
    let raw = fixtures::vdisk("gpt-fat.img");
    let cases: [Case; 5] = [
        ("gpt-fat-stream.vmdk", vec![]),
        (
            "gpt-fat-flat.vmdk",
            vec![("gpt-fat-flat-flat.vmdk", raw.clone())],
        ),
        (
            "gpt-fat-2gbflat.vmdk",
            vec![("gpt-fat-2gbflat-f001.vmdk", raw.clone())],
        ),
        (
            "gpt-fat-2gbsparse.vmdk",
            vec![(
                "gpt-fat-2gbsparse-s001.vmdk",
                fixtures::vdisk("gpt-fat-2gbsparse-s001.vmdk"),
            )],
        ),
        ("esx-base.vmdk", vec![("esx-base-flat.vmdk", raw.clone())]),
    ];
    let footer = footer_stream();
    for (name, extents) in cases.into_iter().chain([("footer-stream.vmdk", vec![])]) {
        let image = if name == "footer-stream.vmdk" {
            Image::bytes(name, &footer)
        } else {
            Image::fixture(name)
        };
        let dir = image.path.parent().unwrap().to_path_buf();
        for (extent, bytes) in &extents {
            fs::write(dir.join(extent), bytes).unwrap();
        }
        let before = fs::read(&image.path).unwrap();
        take_changes(name, &image);
        let after = fs::read(&image.path).unwrap();
        if before.starts_with(b"KDMV") {
            assert!(after.len() > before.len(), "{name}: grains appended");
        } else {
            // A descriptor: only its CID changed.
            assert_eq!(after.len(), before.len(), "{name}");
            let cid = |bytes: &[u8]| {
                String::from_utf8_lossy(bytes)
                    .lines()
                    .find(|line| line.starts_with("CID="))
                    .map(str::to_owned)
            };
            assert_ne!(cid(&after), cid(&before), "{name}");
        }
        for (extent, bytes) in &extents {
            let now = fs::read(dir.join(extent)).unwrap();
            assert!(now != *bytes, "{name}: {extent} changed");
            if !bytes.starts_with(b"KDMV") {
                assert_eq!(now.len(), bytes.len(), "{name}: {extent} keeps its size");
            }
        }
        if let Some(keep) = std::env::var_os("LCMD_KEEP_IMAGES") {
            let folder = Path::new(&keep).join(name.trim_end_matches(".vmdk"));
            fs::create_dir_all(&folder).unwrap();
            for file in std::iter::once(name).chain(extents.iter().map(|(extent, _)| *extent)) {
                fs::copy(dir.join(file), folder.join(file)).unwrap();
            }
            fs::write(folder.join(format!("{name}.raw")), image.disk()).unwrap();
        }
    }
}

/// A VMDK descriptor with extent files that a snapshot in its folder names as
/// its parent (`esx-base.vmdk`, the parent of `esx-base-000001.vmdk`) is
/// not changed; without the snapshot it is.
#[test]
fn vmdk_descriptors_named_as_parents_are_refused() {
    let image = Image::fixture("esx-base.vmdk");
    let dir = image.path.parent().unwrap().to_path_buf();
    let flat = fixtures::vdisk("gpt-fat.img");
    fs::write(dir.join("esx-base-flat.vmdk"), &flat).unwrap();
    for name in ["esx-base-000001.vmdk", "esx-base-000001-delta.vmdk"] {
        fs::write(dir.join(name), fixtures::vdisk(name)).unwrap();
    }
    let vfs = ArchiveVfs::default();
    let folder = image.fat_folder(&vfs);
    let before = fs::read(&image.path).unwrap();
    let error = vfs
        .create_dir(&image.at(&format!("{folder}/New")))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("This image is the parent of esx-base-000001.vmdk"),
        "{error}"
    );
    assert!(fs::read(&image.path).unwrap() == before);
    assert!(fs::read(dir.join("esx-base-flat.vmdk")).unwrap() == flat);
    fs::remove_file(dir.join("esx-base-000001.vmdk")).unwrap();
    let vfs = ArchiveVfs::default();
    vfs.create_dir(&image.at(&format!("{folder}/New"))).unwrap();
    assert!(fs::read(dir.join("esx-base-flat.vmdk")).unwrap() != flat);
}

/// Changes the FAT partition of `image` (the fixture `name`) through the
/// VFS: a folder, files, renames, a time stamp, a folder removed; checks it
/// with a fresh VFS and that the image stays consistent.
fn take_changes(name: &str, image: &Image) {
    {
        let vfs = ArchiveVfs::default();
        let folder = image.fat_folder(&vfs);
        let inside = |path: &str| image.at(&format!("{folder}/{path}"));
        // The partition list is read-only, the FAT partition is not.
        let root = vfs.info(&image.at(""));
        assert!(
            matches!(root.read_only, Some(ReadOnlyReason::Image(_))),
            "{name}: {:?}",
            root.read_only
        );
        let info = vfs.info(&image.at(&folder));
        assert_eq!(info.read_only, None, "{name}");
        assert!(
            info.caps.contains(VfsCaps::WRITE | VfsCaps::CREATE_DIR),
            "{name}"
        );
        let before = list(&vfs, &image.at(&folder));
        assert!(
            before.contains(&"README.TXT".to_owned()),
            "{name}: {before:?}"
        );

        vfs.create_dir(&inside("New folder")).unwrap();
        let big = pattern(150_000, name.len());
        store(&vfs, &inside("New folder/data with a long name.bin"), &big);
        store(&vfs, &inside("SMALL.TXT"), b"small");
        vfs.rename(&inside("README.TXT"), &inside("Read me.txt"))
            .unwrap();
        vfs.rename(&inside("SMALL.TXT"), &inside("New folder/small.txt"))
            .unwrap();
        vfs.set_modified(
            &inside("Read me.txt"),
            std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        )
        .unwrap();
        if before.contains(&"Docs".to_owned()) {
            vfs.remove(&inside("Docs"), true).unwrap();
        }

        let mut expected: Vec<String> = before
            .iter()
            .filter(|name| *name != "README.TXT" && *name != "Docs")
            .cloned()
            .chain(["New folder".to_owned(), "Read me.txt".to_owned()])
            .collect();
        expected.sort();
        // The same file system (its index patched) and a new one agree.
        for vfs in [vfs.clone(), ArchiveVfs::default()] {
            assert_eq!(list(&vfs, &image.at(&folder)), expected, "{name}");
            assert_eq!(
                list(&vfs, &inside("New folder")),
                ["data with a long name.bin", "small.txt"],
                "{name}"
            );
            assert_eq!(
                read(&vfs, &inside("New folder/data with a long name.bin")),
                big,
                "{name}"
            );
            assert_eq!(read(&vfs, &inside("New folder/small.txt")), b"small");
        }
        image.assert_consistent(name);
    }
}

/// A split raw image (`gpt-fat.img` cut into 1 MiB parts by GNU split) takes
/// changes through its first part: written in place into the parts (the FAT
/// partition spans the second and third), no part grows, and the parts
/// joined are a consistent disk.
#[test]
fn split_raw_images_take_changes_in_their_parts() {
    let dir = tempfile::tempdir().unwrap();
    let parts: Vec<PathBuf> = (1..=4)
        .map(|number| {
            let name = format!("gpt-fat-split.img.{number:03}");
            let path = dir.path().join(&name);
            fs::write(&path, fixtures::vdisk(&name)).unwrap();
            path
        })
        .collect();
    let before: Vec<Vec<u8>> = parts.iter().map(|path| fs::read(path).unwrap()).collect();
    let image = Image {
        path: parts[0].clone(),
        _dir: dir,
    };
    let vfs = ArchiveVfs::default();
    let folder = image.fat_folder(&vfs);
    let inside = |path: &str| image.at(&format!("{folder}/{path}"));
    assert_eq!(vfs.info(&image.at(&folder)).read_only, None);
    vfs.create_dir(&inside("New folder")).unwrap();
    let big = pattern(1_200_000, 7);
    store(&vfs, &inside("New folder/data with a long name.bin"), &big);
    vfs.remove(&inside("BIG.TXT"), false).unwrap();
    vfs.rename(&inside("README.TXT"), &inside("Read me.txt"))
        .unwrap();
    for vfs in [vfs.clone(), ArchiveVfs::default()] {
        assert_eq!(
            list(&vfs, &image.at(&folder)),
            ["Docs", "New folder", "Read me.txt"]
        );
        assert_eq!(
            read(&vfs, &inside("New folder/data with a long name.bin")),
            big
        );
    }
    let after: Vec<Vec<u8>> = parts.iter().map(|path| fs::read(path).unwrap()).collect();
    assert_eq!(
        after.iter().map(Vec::len).collect::<Vec<_>>(),
        [1 << 20; 4],
        "no part grows"
    );
    // The FAT partition (1 MiB to 3 MiB) changed in both of its parts; the
    // partition table and the backup GPT did not.
    assert!(after[0] == before[0] && after[3] == before[3]);
    assert!(after[1] != before[1] && after[2] != before[2]);
    let joined = Image::bytes("joined.img", &after.concat());
    joined.assert_consistent("gpt-fat-split.img");
    joined.keep("gpt-fat-split.img");
}

/// The number of non-zero 8-byte entries of the table of `count` entries at
/// the offset in the header field at `field`.
fn table_entries(image: &[u8], field: usize, count: usize) -> usize {
    let at = u64::from_be_bytes(image[field..field + 8].try_into().unwrap()) as usize;
    (0..count)
        .filter(|index| image[at + index * 8..at + index * 8 + 8] != [0; 8])
        .count()
}

#[test]
fn a_sparse_4_gib_qcow2_grows_new_l2_tables_and_refcount_blocks() {
    let image = Image::fixture("fat32-4g.qcow2");
    let before = fs::read(&image.path).unwrap();
    let vfs = ArchiveVfs::default();
    let folder = image.fat_folder(&vfs);
    assert!(folder.contains("FAT32"), "{folder}");
    let file = image.at(&format!("{folder}/Docs/big.bin"));
    // More than a refcount block of 4 KiB clusters covers (8 MiB of image).
    let big = pattern(9 << 20, 3);
    store(&vfs, &file, &big);
    vfs.create_dir(&image.at(&format!("{folder}/Docs/more")))
        .unwrap();
    let after = fs::read(&image.path).unwrap();
    assert!(after.len() > before.len() + big.len(), "the image grew");
    // L1 entries (2048 of them) and refcount table entries (512).
    assert!(table_entries(&after, 40, 2048) > table_entries(&before, 40, 2048));
    assert!(table_entries(&after, 48, 512) > table_entries(&before, 48, 512));
    assert_eq!(read(&ArchiveVfs::default(), &file), big);
    assert_eq!(
        list(&ArchiveVfs::default(), &image.at(&format!("{folder}/Docs"))),
        ["big.bin", "more"]
    );
    assert_eq!(qcow2_check::check(&after), qcow2_check::Check::default());
    let space = vfs
        .free_space_at(&image.at(&folder), &CancelToken::default())
        .unwrap();
    assert!(space.total > 4_000_000_000 && space.available < space.total);
    image.keep("fat32-4g.qcow2");
}

/// The number of allocated entries of the block table of a dynamic VHD, VDI,
/// VHDX or sparse VMDK image.
fn allocated_blocks(image: &[u8]) -> usize {
    let be32 = |at: usize| u32::from_be_bytes(image[at..at + 4].try_into().unwrap());
    let le32 = |at: usize| u32::from_le_bytes(image[at..at + 4].try_into().unwrap());
    let le64 = |at: usize| u64::from_le_bytes(image[at..at + 8].try_into().unwrap());
    if image.starts_with(b"vhdxfile") {
        // Fully present entries in the first 64 KiB of the BAT (more than
        // the small test disks have).
        let table = 192 << 10;
        let bat = (0..le32(table + 8) as usize)
            .map(|index| table + 16 + index * 32)
            .find(|entry| le32(*entry) == 0x2DC2_7766)
            .map(|entry| le64(entry + 16) as usize)
            .unwrap();
        return (0..8192)
            .filter(|index| le64(bat + index * 8) & 7 == 6)
            .count();
    }
    if image.starts_with(b"KDMV") {
        let gd = le64(56) as usize * 512;
        let tables = (le64(12) / le64(20)).div_ceil(u64::from(le32(44))) as usize;
        return (0..tables)
            .map(|table| le32(gd + table * 4) as usize * 512)
            .filter(|at| *at != 0)
            .map(|at| {
                (0..le32(44) as usize)
                    .filter(|index| le32(at + index * 4) > 1)
                    .count()
            })
            .sum();
    }
    if image.starts_with(b"conectix") {
        let header = u64::from_be_bytes(image[16..24].try_into().unwrap()) as usize;
        let table = u64::from_be_bytes(image[header + 16..header + 24].try_into().unwrap());
        (0..be32(header + 28) as usize)
            .filter(|index| be32(table as usize + index * 4) != u32::MAX)
            .count()
    } else {
        let table = le32(0x154) as usize;
        (0..le32(0x180) as usize)
            .filter(|index| le32(table + index * 4) < u32::MAX - 1)
            .count()
    }
}

/// Dynamic VHD and VDI images grow new blocks for a file written where
/// qemu-img (or the test builder, with 64 KiB blocks) stored none; the
/// changed images read back like the file and stay consistent (keep them
/// with `LCMD_KEEP_IMAGES` to check them with `qemu-img convert -O raw` +
/// `fsck.fat -n`, and `qemu-img check` for VDI).
#[test]
fn dynamic_vhd_vdi_vhdx_and_vmdk_images_grow_new_blocks() {
    let disk = fixtures::vdisk("qcow2-mbr.img");
    let images = [
        ("qcow2-mbr.vhd", fixtures::vdisk("qcow2-mbr.vhd")),
        ("qcow2-mbr.vdi", fixtures::vdisk("qcow2-mbr.vdi")),
        ("qcow2-mbr.vhdx", fixtures::vdisk("qcow2-mbr.vhdx")),
        ("qcow2-mbr.vmdk", fixtures::vdisk("qcow2-mbr.vmdk")),
        (
            "small-blocks.vhd",
            vdisk_builder::vhd_dynamic(&disk, 64 << 10).bytes,
        ),
        (
            "small-blocks.vdi",
            vdisk_builder::vdi(&disk, 64 << 10, vdisk_builder::VDI_NORMAL).bytes,
        ),
    ];
    for (name, bytes) in images {
        let image = Image::bytes(name, &bytes);
        let vfs = ArchiveVfs::default();
        let folder = image.fat_folder(&vfs);
        let file = image.at(&format!("{folder}/Docs/big.bin"));
        let big = pattern(1_500_000, 7);
        store(&vfs, &file, &big);
        vfs.create_dir(&image.at(&format!("{folder}/Docs/more")))
            .unwrap();
        let after = fs::read(&image.path).unwrap();
        assert!(after.len() > bytes.len(), "{name}: the image grew");
        assert!(
            allocated_blocks(&after) > allocated_blocks(&bytes),
            "{name}: new blocks"
        );
        if bytes.starts_with(b"<<<") {
            // The header counts every block in use.
            let count = u32::from_le_bytes(after[0x184..0x188].try_into().unwrap());
            assert_eq!(count as usize, allocated_blocks(&after), "{name}");
        } else if bytes.starts_with(b"vhdxfile") {
            // New blocks start at whole MiB.
            assert_eq!(after.len() % (1 << 20), 0, "{name}");
        } else if bytes.starts_with(b"KDMV") {
            // New grains are whole grains.
            assert_eq!(after.len() % (64 << 10), 0, "{name}");
        } else {
            // The footer moved to the new end; its copy is unchanged.
            assert_eq!(after[after.len() - 512..], bytes[bytes.len() - 512..]);
            assert_eq!(after[..512], bytes[..512]);
        }
        assert_eq!(read(&ArchiveVfs::default(), &file), big, "{name}");
        assert_eq!(
            list(&ArchiveVfs::default(), &image.at(&format!("{folder}/Docs"))),
            ["Numbers.txt", "big.bin", "more"],
            "{name}"
        );
        image.assert_consistent(name);
        image.keep(name);
    }
}

/// A delta VMDK two levels above its base (made by qemu-img and qemu-io)
/// takes changes: new grains get the parents' bytes first, the parents keep
/// theirs, and a parent cannot be changed while a child names it.
#[test]
fn vmdk_children_take_changes_and_their_parents_keep_their_bytes() {
    let image = Image::fixture("vmdk-chain-2.vmdk");
    let dir = image.path.parent().unwrap();
    let parents = ["gpt-fat-sparse.vmdk", "vmdk-chain-1.vmdk"];
    for name in parents {
        fs::write(dir.join(name), fixtures::vdisk(name)).unwrap();
    }
    let before = fs::read(&image.path).unwrap();
    let vfs = ArchiveVfs::default();
    let folder = image.fat_folder(&vfs);
    let file = image.at(&format!("{folder}/Docs/big.bin"));
    let big = pattern(300_000, 5);
    store(&vfs, &file, &big);
    vfs.create_dir(&image.at(&format!("{folder}/New"))).unwrap();
    for name in parents {
        assert!(
            fs::read(dir.join(name)).unwrap() == fixtures::vdisk(name),
            "{name} keeps its bytes"
        );
    }
    let after = fs::read(&image.path).unwrap();
    assert!(after.len() > before.len(), "new grains");
    // A new CID; the parent's stays.
    let text = |bytes: &[u8]| String::from_utf8_lossy(&bytes[512..1024]).into_owned();
    let line = |bytes: &[u8], key: &str| {
        text(bytes)
            .lines()
            .find(|line| line.starts_with(key))
            .map(str::to_owned)
    };
    assert_ne!(line(&after, "CID="), line(&before, "CID="));
    assert_eq!(line(&after, "parentCID="), line(&before, "parentCID="));
    let fresh = ArchiveVfs::default();
    assert_eq!(read(&fresh, &file), big);
    assert_eq!(
        list(&fresh, &image.at(&folder)),
        ["BIG.TXT", "Docs", "New", "README.TXT"]
    );
    image.assert_consistent("vmdk-chain-2.vmdk");
    // The first child is the parent of the second.
    let parent = at(
        &Location::local(dir.join(parents[1])),
        &format!("{folder}/Other"),
    );
    let error = fresh.create_dir(&parent).unwrap_err().to_string();
    assert!(
        error.contains("This image is the parent of vmdk-chain-2.vmdk"),
        "{error}"
    );
    assert!(fs::read(dir.join(parents[1])).unwrap() == fixtures::vdisk(parents[1]));
    for name in parents {
        if let Some(keep) = std::env::var_os("LCMD_KEEP_IMAGES") {
            fs::create_dir_all(&keep).unwrap();
            fs::copy(dir.join(name), Path::new(&keep).join(name)).unwrap();
        }
    }
    image.keep("vmdk-chain-2.vmdk");
}

/// A raw disk with two FAT12 partitions.
fn two_partitions() -> Vec<u8> {
    let first = FatBuilder::floppy()
        .file("ONE.TXT", b"one")
        .file("Folder/inner.txt", b"inner")
        .build()
        .bytes;
    let second = FatBuilder::floppy().file("TWO.TXT", b"two").build().bytes;
    vdisk_builder::MbrDisk::new()
        .primary(0x01, 2048, &first)
        .primary(0x01, 8192, &second)
        .build()
        .bytes
}

fn run<T: Operation + 'static>(operation: T) -> (Vec<String>, Outcome) {
    let manager =
        JobManager::with_services(1, Arc::new(VfsRegistry::default()), Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(operation);
    let mut questions = Vec::new();
    loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::Question {
                question, reply, ..
            } => {
                questions.push(match question {
                    JobQuestion::Conflict { dst, .. } => format!("conflict {dst}"),
                    JobQuestion::Error { err, .. } => format!("error {err}"),
                    other => format!("{other:?}"),
                });
                let _ = reply.send(Answer::Skip);
            }
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => return (questions, outcome),
            _ => {}
        }
    }
}

#[test]
fn jobs_copy_into_move_between_and_delete_in_partitions() {
    let image = Image::bytes("two.img", &two_partitions());
    let vfs = ArchiveVfs::default();
    let partitions = list(&vfs, &image.at(""));
    assert_eq!(partitions.len(), 2, "{partitions:?}");
    let (first, second) = (&partitions[0], &partitions[1]);
    let local = tempfile::tempdir().unwrap();
    fs::write(local.path().join("notes.txt"), b"notes").unwrap();
    fs::create_dir(local.path().join("tree")).unwrap();
    fs::write(local.path().join("tree/leaf.txt"), pattern(5000, 1)).unwrap();

    // Copy into the first partition.
    let (questions, outcome) = run(Copy::new(
        vec![
            Location::local(local.path().join("notes.txt")),
            Location::local(local.path().join("tree")),
        ],
        image.at(first),
    ));
    assert!(questions.is_empty(), "{questions:?}");
    assert!(outcome == Outcome::Ok, "{outcome:?}");
    assert_eq!(
        list(&vfs, &image.at(first)),
        ["Folder", "ONE.TXT", "notes.txt", "tree"]
    );
    // Move from the first partition into the second one: a copy and a delete.
    let (questions, outcome) = run(Move::new(
        vec![
            image.at(&format!("{first}/tree")),
            image.at(&format!("{first}/ONE.TXT")),
        ],
        image.at(second),
    ));
    assert!(questions.is_empty(), "{questions:?}");
    assert!(outcome == Outcome::Ok, "{outcome:?}");
    // Move within the first partition: a rename.
    let (_, outcome) = run(Move::new(
        vec![image.at(&format!("{first}/notes.txt"))],
        image.at(&format!("{first}/Folder")),
    ));
    assert!(outcome == Outcome::Ok, "{outcome:?}");
    // Delete in the second partition.
    let (_, outcome) = run(Delete::new(vec![image.at(&format!("{second}/TWO.TXT"))]));
    assert!(outcome == Outcome::Ok, "{outcome:?}");

    for vfs in [vfs, ArchiveVfs::default()] {
        assert_eq!(list(&vfs, &image.at(first)), ["Folder"]);
        assert_eq!(
            list(&vfs, &image.at(&format!("{first}/Folder"))),
            ["inner.txt", "notes.txt"]
        );
        assert_eq!(list(&vfs, &image.at(second)), ["ONE.TXT", "tree"]);
        assert_eq!(
            read(&vfs, &image.at(&format!("{second}/tree/leaf.txt"))),
            pattern(5000, 1)
        );
    }
    // Renaming across partitions is left to copy and delete.
    assert!(
        ArchiveVfs::default()
            .rename(
                &image.at(&format!("{second}/ONE.TXT")),
                &image.at(&format!("{first}/ONE.TXT"))
            )
            .is_err()
    );
    image.assert_consistent("two partitions");
}

#[test]
fn writes_stay_inside_their_partition() {
    let bytes = two_partitions();
    let image = Image::bytes("two.img", &bytes);
    let vfs = ArchiveVfs::default();
    let partitions = list(&vfs, &image.at(""));
    let first = &partitions[0];
    // Fill the first partition (1.44 MB) until it is full.
    let mut index = 0;
    loop {
        let location = image.at(&format!("{first}/fill{index}.bin"));
        let Ok(mut writer) = vfs.open_write(&location, WriteOpts) else {
            break;
        };
        if writer.write_all(&pattern(200_000, index)).is_err() || writer.flush().is_err() {
            break;
        }
        index += 1;
        assert!(index < 20, "the partition never filled");
    }
    let after = fs::read(&image.path).unwrap();
    // The second partition (from sector 8192 on) and the table are untouched.
    assert_eq!(after[8192 * 512..], bytes[8192 * 512..]);
    assert_eq!(after[..2048 * 512], bytes[..2048 * 512]);
    assert_eq!(
        list(&ArchiveVfs::default(), &image.at(&partitions[1])),
        ["TWO.TXT"]
    );
    image.assert_consistent("full partition");
}

/// Writing more than the refcount table of `qcow2-refcount64.qcow2` covers
/// (one cluster: 64 refcount blocks of 64 clusters of 512 bytes, 2 MiB of
/// image) moves the table to a larger one; the image stays consistent
/// without leaks (the old table is freed).
#[test]
fn a_full_qcow2_refcount_table_moves() {
    let image = Image::fixture("qcow2-refcount64.qcow2");
    let before = fs::read(&image.path).unwrap();
    let vfs = ArchiveVfs::default();
    let folder = image.fat_folder(&vfs);
    let file = image.at(&format!("{folder}/Docs/big.bin"));
    let big = pattern(2_500_000, 5);
    store(&vfs, &file, &big);
    let after = fs::read(&image.path).unwrap();
    let field = |bytes: &[u8], at: usize| u64::from_be_bytes(bytes[at..at + 8].try_into().unwrap());
    assert!(field(&after, 48) != field(&before, 48), "the table moved");
    assert!(after[56..60] > before[56..60], "to more clusters");
    assert_eq!(read(&ArchiveVfs::default(), &file), big);
    image.assert_consistent("qcow2-refcount64.qcow2");
    image.keep("qcow2-refcount64-moved.qcow2");
}

/// The disk of the image `bytes`, read through lcmd.
fn disk_bytes(bytes: Vec<u8>) -> Vec<u8> {
    let len = bytes.len() as u64;
    let kind = vdisk::probe(&bytes[..1024], &bytes[bytes.len() - 512..], len).unwrap();
    let (_, mut disk) = DiskImage::open(Cursor::new(bytes), len, kind).unwrap();
    std::io::Seek::seek(&mut disk, std::io::SeekFrom::Start(0)).unwrap();
    let mut all = Vec::new();
    disk.read_to_end(&mut all).unwrap();
    all
}

/// The disks of the internal snapshots of the QCOW2 image `bytes` (by name),
/// read through lcmd with the header pointed to each snapshot's L1 table.
fn snapshot_disks(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
    let be32 = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
    let be16 = |at: usize| usize::from(u16::from_be_bytes([bytes[at], bytes[at + 1]]));
    let mut at = u64::from_be_bytes(bytes[64..72].try_into().unwrap()) as usize;
    let mut disks = Vec::new();
    for _ in 0..be32(60) {
        let mut patched = bytes.to_vec();
        patched[36..40].copy_from_slice(&bytes[at + 8..at + 12]);
        patched[40..48].copy_from_slice(&bytes[at..at + 8]);
        patched[60..64].fill(0);
        let (id, name, extra) = (be16(at + 12), be16(at + 14), be32(at + 36) as usize);
        let start = at + 40 + extra + id;
        let tag = String::from_utf8_lossy(&bytes[start..start + name]).into_owned();
        disks.push((tag, disk_bytes(patched)));
        at = (start + name).next_multiple_of(8);
    }
    disks
}

/// Snapshot tags and the disks they hold, when known.
type Known<'a> = Option<Vec<(&'a str, &'a Vec<u8>)>>;

/// Changing the FAT partition of QCOW2 images with internal snapshots leaves
/// every snapshot as it was (for the images made from `qcow2-mbr.img`: `one`
/// without the writes qemu-io made after it, `two` with the first of them;
/// in the dirty one, each with the writes made before it) and the active
/// disk outside the partition too.
#[test]
fn qcow2_snapshots_keep_their_disks() {
    let raw = fixtures::vdisk("qcow2-mbr.img");
    let mut with_first = raw.clone();
    with_first[512 << 10..576 << 10].fill(0x5A);
    let mut with_second = with_first.clone();
    with_second[576 << 10..640 << 10].fill(0x6B);
    let cases: [(&str, Known); 4] = [
        ("qcow2-snapshot.qcow2", None),
        (
            "qcow2-snapshots.qcow2",
            Some(vec![("one", &raw), ("two", &with_first)]),
        ),
        (
            "qcow2-subclusters-snapshot.qcow2",
            Some(vec![("before", &raw)]),
        ),
        // Dirty: the refcounts are rebuilt first.
        (
            "qcow2-dirty-snapshots.qcow2",
            Some(vec![("one", &with_first), ("two", &with_second)]),
        ),
    ];
    for (name, known) in cases {
        let image = Image::fixture(name);
        let before = fs::read(&image.path).unwrap();
        let snapshots = snapshot_disks(&before);
        assert!(!snapshots.is_empty(), "{name}");
        if let Some(known) = known {
            let known: Vec<(String, Vec<u8>)> = known
                .into_iter()
                .map(|(tag, disk)| (tag.to_owned(), disk.clone()))
                .collect();
            assert!(snapshots == known, "{name}: fixture");
        }
        let active = disk_bytes(before);
        let vfs = ArchiveVfs::default();
        let folder = image.fat_folder(&vfs);
        let big = pattern(300_000, 7);
        store(&vfs, &image.at(&format!("{folder}/Docs/big.bin")), &big);
        vfs.remove(&image.at(&format!("{folder}/README.TXT")), false)
            .unwrap();
        let after = fs::read(&image.path).unwrap();
        assert!(
            snapshot_disks(&after) == snapshots,
            "{name}: snapshots changed"
        );
        let now = disk_bytes(after);
        assert!(
            now[..1 << 20] == active[..1 << 20],
            "{name}: before the partition"
        );
        assert!(now != active, "{name}: the partition changed");
        assert_eq!(
            read(
                &ArchiveVfs::default(),
                &image.at(&format!("{folder}/Docs/big.bin"))
            ),
            big
        );
        image.assert_consistent(name);
        image.keep(name);
    }
}

#[test]
fn images_and_parts_that_cannot_be_changed_say_why() {
    let esx = [
        "esx-base.vmdk",
        "esx-base-000001.vmdk",
        "esx-base-000001-delta.vmdk",
    ];
    let cases: Vec<(&str, Vec<u8>, &str, &[&str])> = vec![
        (
            "esx-base-000001.vmdk",
            fixtures::vdisk("esx-base-000001.vmdk"),
            "ESXi snapshot",
            &esx,
        ),
        (
            "ext4-gpt.qcow2",
            fixtures::vdisk("ext4-gpt.qcow2"),
            "file system cannot be changed",
            &[],
        ),
    ];
    for (name, bytes, reason, others) in cases {
        let image = Image::bytes(name, &bytes);
        let dir = image.path.parent().unwrap();
        for other in others.iter().filter(|other| **other != name) {
            fs::write(dir.join(other), fixtures::vdisk(other)).unwrap();
        }
        if !others.is_empty() {
            fs::write(
                dir.join("esx-base-flat.vmdk"),
                fixtures::vdisk("gpt-fat.img"),
            )
            .unwrap();
        }
        let vfs = ArchiveVfs::default();
        let folder = list(&vfs, &image.at(""))
            .into_iter()
            .next()
            .unwrap_or_else(|| panic!("{name}: no partition"));
        let location = image.at(&folder);
        assert!(!list(&vfs, &location).is_empty(), "{name}");
        let info = vfs.info(&location);
        let Some(ReadOnlyReason::Image(text)) = info.read_only else {
            panic!("{name}: {:?}", info.read_only);
        };
        assert!(text.contains(reason), "{name}: {text}");
        assert!(!info.caps.contains(VfsCaps::WRITE), "{name}");
        let denial = VfsRegistry::default()
            .check(FsOperation::CreateDir, &[], Some(&location))
            .unwrap_err();
        assert_eq!(
            denial.code,
            DenialCode::ReadOnly(ReadOnlyReason::Image(text)),
            "{name}"
        );
        assert!(denial.reason.contains(reason), "{name}: {}", denial.reason);
        assert!(
            vfs.create_dir(&image.at(&format!("{folder}/new"))).is_err(),
            "{name}"
        );
        assert_eq!(fs::read(&image.path).unwrap(), bytes, "{name} unchanged");
    }
}

#[test]
fn the_partition_list_cannot_be_changed() {
    let image = Image::fixture("qcow2-v3.qcow2");
    let bytes = fs::read(&image.path).unwrap();
    let vfs = ArchiveVfs::default();
    let folder = image.fat_folder(&vfs);
    let denial = VfsRegistry::default()
        .check(FsOperation::CreateDir, &[], Some(&image.at("")))
        .unwrap_err();
    assert!(
        denial.reason.contains("open a partition"),
        "{}",
        denial.reason
    );
    assert!(vfs.create_dir(&image.at("New partition")).is_err());
    assert!(vfs.remove(&image.at(&folder), true).is_err());
    assert!(
        vfs.rename(&image.at(&folder), &image.at(&format!("{folder} renamed")))
            .is_err()
    );
    assert!(vfs.open_write(&image.at("file.txt"), WriteOpts).is_err());
    assert_eq!(fs::read(&image.path).unwrap(), bytes);
}

#[test]
fn partitions_that_need_checking_are_read_only_with_the_reason() {
    let mut volume = FatBuilder::floppy().file("A.TXT", b"a").build().bytes;
    // The second FAT copy differs from the first.
    let reserved = usize::from(u16::from_le_bytes([volume[14], volume[15]]));
    let fat_sectors = usize::from(u16::from_le_bytes([volume[22], volume[23]]));
    volume[(reserved + fat_sectors) * 512 + 10] ^= 0xFF;
    let healthy = FatBuilder::floppy().file("B.TXT", b"b").build().bytes;
    let disk = vdisk_builder::MbrDisk::new()
        .primary(0x01, 2048, &volume)
        .primary(0x01, 8192, &healthy)
        .build()
        .bytes;
    let image = Image::bytes("check.img", &disk);
    let vfs = ArchiveVfs::default();
    let partitions = list(&vfs, &image.at(""));
    let (first, second) = (&partitions[0], &partitions[1]);
    assert_eq!(list(&vfs, &image.at(first)), ["A.TXT"]);
    assert_eq!(
        vfs.info(&image.at(first)).read_only,
        Some(ReadOnlyReason::NeedsCheck)
    );
    assert!(vfs.create_dir(&image.at(&format!("{first}/new"))).is_err());
    // The other partition is fine.
    assert_eq!(list(&vfs, &image.at(second)), ["B.TXT"]);
    assert_eq!(vfs.info(&image.at(second)).read_only, None);
    vfs.create_dir(&image.at(&format!("{second}/new"))).unwrap();
    assert_eq!(list(&vfs, &image.at(second)), ["B.TXT", "new"]);
}

#[test]
fn images_inside_archives_and_read_only_files_stay_read_only() {
    let image = Image::fixture("qcow2-v3.qcow2");
    let vfs = ArchiveVfs::default();
    let folder = image.fat_folder(&vfs);
    let mut permissions = fs::metadata(&image.path).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&image.path, permissions).unwrap();
    let vfs = ArchiveVfs::default();
    assert_eq!(
        vfs.info(&image.at(&folder)).read_only,
        Some(ReadOnlyReason::Permission)
    );
    // The same image inside a tar archive.
    let qcow2 = fixtures::vdisk("qcow2-v3.qcow2");
    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(qcow2.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    tar.append_data(&mut header, "disk.qcow2", &qcow2[..])
        .unwrap();
    let archive = Image::bytes("images.tar", &tar.into_inner().unwrap());
    let nested = archive.at("disk.qcow2");
    assert!(list(&vfs, &at(&nested, "")).contains(&folder));
    let info = vfs.info(&at(&nested, &folder));
    assert_eq!(info.read_only, Some(ReadOnlyReason::Nested));
    assert!(!info.allows(VfsCaps::WRITE));
    assert!(
        vfs.create_dir(&at(&nested, &format!("{folder}/new")))
            .is_err()
    );
}

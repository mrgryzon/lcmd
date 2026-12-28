//! Read-only browsing of virtual hard disk images (VHD, VDI, raw disks with a
//! partition table) through `ArchiveVfs`: detection, partition folders and their
//! properties, FAT partitions, unreadable partitions, the read-only conformance
//! checks. The images are written at test time by `support/vdisk_builder.rs`
//! around FAT volumes from `support/fat_builder.rs`, or made with real tools
//! (`fixtures/vdisk/`).
#![allow(clippy::cast_possible_truncation)]

#[path = "../../lcmd-formats/tests/support/exfat_builder.rs"]
mod exfat_builder;
#[path = "../../lcmd-formats/tests/support/fat_builder.rs"]
mod fat_builder;
#[path = "../../lcmd-formats/tests/support/fixtures.rs"]
mod fixtures;
#[path = "../../lcmd-formats/tests/support/iso_builder.rs"]
mod iso_builder;
#[path = "support/read_only_conformance.rs"]
mod support;
#[path = "../../lcmd-formats/tests/support/vdisk_builder.rs"]
mod vdisk_builder;
#[path = "../../lcmd-formats/tests/support/vhdx_vmdk_builder.rs"]
mod vhdx_vmdk_builder;

use std::io::{Read, Seek};
use std::path::{Path, PathBuf};

use fat_builder::{FatBuilder, Preset};
use iso_builder::IsoBuilder;
use lcmd_core::location::ArchivePath;
use lcmd_core::property::PropertyValue;
use lcmd_core::vfs::archive::{is_archive_file, is_archive_name, keys, vdisk};
use lcmd_core::vfs::{ArchiveVfs, VfsRegistry};
use lcmd_core::{CancelToken, Entry, EntryKind, FsKind, Location, Vfs, VfsError};
use vdisk_builder::{GptDisk, MbrDisk};

fn at(container: &Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.into()),
    }
}

fn list(vfs: &dyn Vfs, location: &Location) -> Result<Vec<Entry>, VfsError> {
    let mut all = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |chunk| {
        all.extend(chunk);
    })?;
    all.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(all)
}

fn names(entries: &[Entry]) -> Vec<String> {
    entries
        .iter()
        .map(|e| e.name.to_string_lossy().into_owned())
        .collect()
}

fn read_all(vfs: &dyn Vfs, location: &Location) -> Result<Vec<u8>, String> {
    let mut reader = vfs.open_read(location).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    reader.read_to_end(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

fn write(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

fn error_text(result: Result<Vec<Entry>, VfsError>) -> String {
    match result {
        Ok(entries) => panic!("listed {:?}", names(&entries)),
        Err(error) => error.to_string(),
    }
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 13 % 251) as u8).collect()
}

fn floppy() -> Vec<u8> {
    FatBuilder::floppy()
        .label("SYSTEM")
        .file("AUTOEXEC.BAT", b"@echo off\r\n")
        .file("Games/Long folder name/Save game.dat", &pattern(4000))
        .fragmented("Games/Long folder name/Save game.dat")
        .build()
        .bytes
}

fn ext4() -> Vec<u8> {
    let mut bytes = vec![0_u8; 64 * 1024];
    bytes[1080..1082].copy_from_slice(&[0x53, 0xEF]);
    bytes[1024 + 0x60] = 0x40;
    bytes
}

fn mbr_disk() -> Vec<u8> {
    MbrDisk::new()
        .primary(0x01, 2048, &floppy())
        .primary(0x83, 8192, &ext4())
        .build()
        .bytes
}

const FAT_FOLDER: &str = "Partition 1 – FAT12 – 1.41 MiB";
const EXT4_FOLDER: &str = "Partition 2 – ext4 – 64 KiB";

#[test]
fn vhds_list_partitions_with_properties() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    let disk = mbr_disk();
    for (name, bytes) in [
        (
            "dynamic.vhd",
            vdisk_builder::vhd_dynamic(&disk, 64 * 1024).bytes,
        ),
        ("fixed.vhd", vdisk_builder::vhd_fixed(&disk)),
    ] {
        let path = write(dir.path(), name, &bytes);
        let container = Location::local(&path);
        let root = at(&container, "");
        let entries = list(&vfs, &root).unwrap();
        assert_eq!(names(&entries), [FAT_FOLDER, EXT4_FOLDER], "{name}");
        let info = vfs.info(&root);
        assert_eq!(info.kind, FsKind::from_static("archive/vhd"));
        assert_eq!(info.label, "VHD disk image");
        assert!(info.read_only.is_some());
        let fat = &entries[0];
        assert_eq!(fat.kind, EntryKind::Dir);
        assert_eq!(
            fat.property(keys::PARTITION_TYPE),
            Some(PropertyValue::Text("FAT12 (0x01)".into()))
        );
        assert_eq!(
            fat.property(keys::FILE_SYSTEM),
            Some(PropertyValue::Text("FAT12".into()))
        );
        assert_eq!(
            fat.property(keys::PARTITION_START),
            Some(PropertyValue::Size(2048 * 512))
        );
        assert_eq!(
            fat.property(keys::PARTITION_SIZE),
            Some(PropertyValue::Size(1_474_560))
        );
        let inside = list(&vfs, &at(&container, FAT_FOLDER)).unwrap();
        assert_eq!(names(&inside), ["AUTOEXEC.BAT", "Games"]);
        assert_eq!(
            read_all(
                &vfs,
                &at(
                    &container,
                    &format!("{FAT_FOLDER}/Games/Long folder name/Save game.dat")
                )
            )
            .unwrap(),
            pattern(4000)
        );
        assert!(
            error_text(list(&vfs, &at(&container, EXT4_FOLDER))).contains(
                "the file system of this partition is damaged: the ext block count is invalid"
            )
        );
    }
}

#[test]
fn vdi_and_raw_gpt_disks_open() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    let fat32 = FatBuilder::new(Preset::Fat32Small)
        .file("EFI/BOOT/BOOTX64.EFI", &pattern(3000))
        .build()
        .bytes;
    let gpt = GptDisk::new()
        .partition(vdisk_builder::EFI_SYSTEM, "EFI system", &fat32)
        .partition(vdisk_builder::LINUX_FS, "root", &ext4())
        .build()
        .bytes;
    let fat32_size = vdisk::size_text(fat32.len() as u64);
    let folder = format!("EFI system – FAT32 – {fat32_size}");
    for (name, bytes, kind) in [
        (
            "machine.vdi",
            vdisk_builder::vdi(&gpt, 64 * 1024, vdisk_builder::VDI_NORMAL).bytes,
            "archive/vdi",
        ),
        (
            "fixed.vdi",
            vdisk_builder::vdi(&gpt, 64 * 1024, vdisk_builder::VDI_FIXED).bytes,
            "archive/vdi",
        ),
        ("usb.img", gpt.clone(), "archive/disk"),
        ("disk.raw", gpt.clone(), "archive/disk"),
    ] {
        let path = write(dir.path(), name, &bytes);
        assert!(is_archive_file(name, Some(&path)), "{name}");
        let container = Location::local(&path);
        let root = at(&container, "");
        assert_eq!(
            names(&list(&vfs, &root).unwrap()),
            [folder.clone(), "root – ext4 – 64 KiB".to_owned()],
            "{name}"
        );
        assert_eq!(vfs.info(&root).kind, FsKind::from_static(kind));
        assert_eq!(
            read_all(
                &vfs,
                &at(&container, &format!("{folder}/EFI/BOOT/BOOTX64.EFI"))
            )
            .unwrap(),
            pattern(3000)
        );
    }
}

#[test]
fn three_kinds_of_img_are_told_apart_by_content() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    // A hybrid ISO has an MBR in its system area: it is still a disc image.
    let iso = IsoBuilder::new("HYBRID")
        .system_area(&mbr_disk()[..512])
        .file("readme.txt", b"on the disc")
        .build()
        .bytes;
    for (name, bytes, kind) in [
        ("disc.img", iso, "archive/iso"),
        ("floppy.img", floppy(), "archive/fat"),
        ("hdd.img", mbr_disk(), "archive/disk"),
    ] {
        let path = write(dir.path(), name, &bytes);
        assert!(is_archive_file(name, Some(&path)), "{name}");
        assert!(!is_archive_name(name), "{name}: only by content");
        let root = at(&Location::local(&path), "");
        list(&vfs, &root).unwrap();
        assert_eq!(vfs.info(&root).kind, FsKind::from_static(kind), "{name}");
    }
    // VHDL sources share the `.vhd` suffix; content decides, whatever the
    // disk image suffix.
    let vhdl = write(
        dir.path(),
        "counter.vhd",
        b"entity counter is\nend counter;\n",
    );
    assert!(!is_archive_file("counter.vhd", Some(&vhdl)));
    assert!(!is_archive_name("counter.vhd"));
    let vhd = write(
        dir.path(),
        "disk.vhd",
        &vdisk_builder::vhd_fixed(&mbr_disk()),
    );
    assert!(is_archive_file("disk.vhd", Some(&vhd)));
    assert!(!is_archive_file("disk.vhd", None));
    assert!(is_archive_file("disk.vhdx", Some(&vhd)));
    assert!(!is_archive_file("counter.vhdx", Some(&vhdl)));
    assert_eq!(vdisk::probe_file(&vhd), Some(vdisk::ContainerKind::VHD));
}

#[test]
fn disks_without_a_partition_table_show_their_file_system() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    let path = write(
        dir.path(),
        "whole.vhd",
        &vdisk_builder::vhd_fixed(&floppy()),
    );
    let root = at(&Location::local(&path), "");
    assert_eq!(
        names(&list(&vfs, &root).unwrap()),
        ["AUTOEXEC.BAT", "Games"]
    );
    let path = write(
        dir.path(),
        "linux.vdi",
        &vdisk_builder::vdi(&ext4(), 4096, vdisk_builder::VDI_NORMAL).bytes,
    );
    assert!(
        error_text(list(&vfs, &at(&Location::local(&path), "")))
            .contains("the file system of this partition is damaged")
    );
}

#[test]
fn unsupported_images_say_why() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    let mut bytes = vdisk_builder::vhd_dynamic(&mbr_disk(), 64 * 1024).bytes;
    let len = bytes.len();
    for offset in [0, len - 512] {
        bytes[offset + 60..offset + 64]
            .copy_from_slice(&vdisk_builder::VHD_DIFFERENCING.to_be_bytes());
        vdisk_builder::fix_vhd_checksum(&mut bytes[offset..offset + 512], 64);
    }
    // A differencing VHD whose parent is not found (this one names none).
    let path = write(dir.path(), "child.vhd", &bytes);
    let text = error_text(list(&vfs, &at(&Location::local(&path), "")));
    assert!(
        text.contains("This differencing image does not name its parent image"),
        "{text}"
    );
    let path = write(
        dir.path(),
        "snapshot.vdi",
        &vdisk_builder::vdi(&mbr_disk(), 64 * 1024, vdisk_builder::VDI_DIFFERENCING).bytes,
    );
    // A VDI snapshot without uuidLinkage names no parent either.
    assert!(
        error_text(list(&vfs, &at(&Location::local(&path), "")))
            .contains("This differencing image does not name its parent image")
    );
}

#[test]
fn disk_images_inside_archives() {
    let dir = tempfile::tempdir().unwrap();
    let image = vdisk_builder::vhd_dynamic(&mbr_disk(), 64 * 1024).bytes;
    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(image.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    tar.append_data(&mut header, "vm/disk.vhd", &image[..])
        .unwrap();
    let tar = write(dir.path(), "vm.tar", &tar.into_inner().unwrap());
    let vfs = ArchiveVfs::default();
    let nested = at(&Location::local(&tar), "vm/disk.vhd");
    assert_eq!(
        read_all(&vfs, &at(&nested, &format!("{FAT_FOLDER}/AUTOEXEC.BAT"))).unwrap(),
        b"@echo off\r\n"
    );
}

#[test]
fn read_only_conformance() {
    let dir = tempfile::tempdir().unwrap();
    let volume = FatBuilder::floppy()
        .file("data/report.txt", b"archive conformance data")
        .file("implicit/deep/x", b"x")
        .build()
        .bytes;
    let disk = MbrDisk::new().primary(0x01, 64, &volume).build().bytes;
    // A VMDK descriptor whose flat extent is read-only: its partitions are
    // read-only (the other VMDK subformats, dynamic VHD, VDI and VHDX images
    // can be changed).
    write(dir.path(), "conformance-flat.bin", &disk);
    let sectors = disk.len().div_ceil(512);
    let mut text = vhdx_vmdk_builder::vmdk_descriptor(
        "monolithicFlat",
        "ffffffff",
        &[&format!("RDONLY {sectors} FLAT \"conformance-flat.bin\" 0")],
    );
    // Padded: the descriptor holds a sector.
    text.push_str(&"#".repeat(600));
    let image = write(dir.path(), "conformance.vmdk", text.as_bytes());
    let vfs = ArchiveVfs::default();
    let container = Location::local(&image);
    let root = at(&container, "");
    let folder = "Partition 1 – FAT12 – 1.41 MiB";
    let file = at(&container, &format!("{folder}/data/report.txt"));
    support::read_only_info_and_properties(&vfs, &root);
    support::read_only_file_io(&vfs, &file, b"archive conformance data");
    support::read_only_refuses_writes(&vfs, &file, &at(&container, &format!("{folder}/new.txt")));
    support::read_only_errors_and_cancellation(&vfs, &root, &file, &at(&container, "missing"));
    assert_eq!(
        VfsRegistry::default().info(&root).kind,
        FsKind::from_static("archive/vmdk")
    );
}

#[test]
fn fixtures_made_with_real_tools_open() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "mbr-fat.vhd", &fixtures::vdisk("mbr-fat.vhd"));
    assert!(is_archive_file("mbr-fat.vhd", Some(&path)));
    let vfs = ArchiveVfs::default();
    let container = Location::local(&path);
    let root = at(&container, "");
    let partitions = list(&vfs, &root).unwrap();
    let folder = "Partition 1 – FAT12 – 3 MiB";
    assert_eq!(names(&partitions), [folder]);
    assert_eq!(vfs.info(&root).kind, FsKind::from_static("archive/vhd"));
    assert_eq!(
        partitions[0].property(keys::PARTITION_TYPE),
        Some(PropertyValue::Text("FAT16 (0x0E)".into()))
    );
    assert_eq!(
        names(&list(&vfs, &at(&container, folder)).unwrap()),
        ["Docs", "README.TXT"]
    );
    assert_eq!(
        read_all(&vfs, &at(&container, &format!("{folder}/README.TXT"))).unwrap(),
        b"hello from mtools\n"
    );
    let long = at(&container, &format!("{folder}/Docs/Long file name.txt"));
    assert_eq!(
        read_all(&vfs, &long).unwrap(),
        b"a long name, made by mcopy\n"
    );
    assert!(vfs.stat(&long).unwrap().modified.is_some());
}

/// The VHDX and VMDK fixtures made by qemu-img from `gpt-fat.img`: the files
/// each needs in its folder (name, fixture; flat extents are the source disk).
/// A fixture image, its archive kind and the files next to it (name, fixture).
type VmFixture = (
    &'static str,
    &'static str,
    Vec<(&'static str, &'static str)>,
);

fn vhdx_vmdk_fixtures() -> Vec<VmFixture> {
    let source = "gpt-fat.img";
    vec![
        ("gpt-fat-dynamic.vhdx", "archive/vhdx", vec![]),
        ("gpt-fat-fixed.vhdx", "archive/vhdx", vec![]),
        ("gpt-fat-sparse.vmdk", "archive/vmdk", vec![]),
        ("gpt-fat-stream.vmdk", "archive/vmdk", vec![]),
        (
            "gpt-fat-flat.vmdk",
            "archive/vmdk",
            vec![("gpt-fat-flat-flat.vmdk", source)],
        ),
        (
            "gpt-fat-2gbflat.vmdk",
            "archive/vmdk",
            vec![("gpt-fat-2gbflat-f001.vmdk", source)],
        ),
        (
            "gpt-fat-2gbsparse.vmdk",
            "archive/vmdk",
            vec![("gpt-fat-2gbsparse-s001.vmdk", "gpt-fat-2gbsparse-s001.vmdk")],
        ),
    ]
}

fn big_text() -> Vec<u8> {
    (1..=20000)
        .flat_map(|n| format!("{n}\n").into_bytes())
        .collect()
}

#[test]
fn vhdx_and_vmdk_fixtures_read_like_their_source() {
    let source = fixtures::vdisk("gpt-fat.img");
    for (name, kind, extra) in vhdx_vmdk_fixtures() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), name, &fixtures::vdisk(name));
        for (extent, fixture) in &extra {
            write(dir.path(), extent, &fixtures::vdisk(fixture));
        }
        assert!(is_archive_file(name, Some(&path)), "{name}");
        // The logical disk is the source disk, byte for byte.
        let container = vdisk::probe_file(&path).unwrap();
        assert_eq!(container.kind(), kind, "{name}");
        let file = std::fs::File::open(&path).unwrap();
        let len = file.metadata().unwrap().len();
        let siblings = vdisk::Siblings::of(&path);
        let (image, mut reader) = vdisk::DiskImage::open_with(
            file,
            len,
            container,
            siblings.as_ref(),
            vdisk::FILE_SYSTEMS,
        )
        .unwrap();
        assert_eq!(image.disk.size, source.len() as u64, "{name}");
        let mut logical = Vec::new();
        reader.seek(std::io::SeekFrom::Start(0)).unwrap();
        reader.read_to_end(&mut logical).unwrap();
        let differs = logical.iter().zip(&source).position(|(a, b)| a != b);
        assert_eq!(
            (differs, logical.len()),
            (None, source.len()),
            "{name} differs from its source"
        );
        // Browsing: the GPT partition, its files.
        let vfs = ArchiveVfs::default();
        let container = Location::local(&path);
        let root = at(&container, "");
        let folder = "data – FAT12 – 2 MiB";
        assert_eq!(names(&list(&vfs, &root).unwrap()), [folder], "{name}");
        assert_eq!(vfs.info(&root).kind, FsKind::from_static(kind));
        assert_eq!(
            names(&list(&vfs, &at(&container, folder)).unwrap()),
            ["BIG.TXT", "Docs", "README.TXT"]
        );
        assert_eq!(
            read_all(&vfs, &at(&container, &format!("{folder}/BIG.TXT"))).unwrap(),
            big_text(),
            "{name}"
        );
        assert_eq!(
            read_all(
                &vfs,
                &at(&container, &format!("{folder}/Docs/Long file name.txt"))
            )
            .unwrap(),
            b"a long name, made by mcopy\n"
        );
    }
}

/// VMDK delta links (fixtures made by qemu-img and qemu-io): a child opens
/// with its parent next to it, two levels deep, and is diagnosed without it
/// or with another image under the parent's name.
#[test]
fn vmdk_children_read_through_their_parents() {
    let dir = tempfile::tempdir().unwrap();
    let child = write(dir.path(), "child.vmdk", &fixtures::vdisk("child.vmdk"));
    let folder = "data – FAT12 – 2 MiB";
    let error = error_text(list(
        &ArchiveVfs::default(),
        &at(&Location::local(&child), ""),
    ));
    assert!(
        error.contains(
            "The parent image gpt-fat-sparse.vmdk of this differencing image was not found"
        ),
        "{error}"
    );
    write(
        dir.path(),
        "gpt-fat-sparse.vmdk",
        &fixtures::vdisk("qcow2-mbr.vmdk"),
    );
    let error = error_text(list(
        &ArchiveVfs::default(),
        &at(&Location::local(&child), ""),
    ));
    assert!(error.contains("CID"), "{error}");
    write(
        dir.path(),
        "gpt-fat-sparse.vmdk",
        &fixtures::vdisk("gpt-fat-sparse.vmdk"),
    );
    for name in ["vmdk-chain-1.vmdk", "vmdk-chain-2.vmdk"] {
        write(dir.path(), name, &fixtures::vdisk(name));
    }
    let vfs = ArchiveVfs::default();
    for name in ["child.vmdk", "vmdk-chain-1.vmdk", "vmdk-chain-2.vmdk"] {
        let container = Location::local(dir.path().join(name));
        assert_eq!(
            names(&list(&vfs, &at(&container, "")).unwrap()),
            [folder],
            "{name}"
        );
        assert_eq!(
            read_all(&vfs, &at(&container, &format!("{folder}/BIG.TXT"))).unwrap(),
            big_text(),
            "{name}"
        );
    }
}

/// The `ESXi` snapshot chain of the fixtures (vmfsSparse, then seSparse, over
/// a flat base) browses at its newest state; the snapshots' extents opened
/// alone are refused with what to open instead.
#[test]
fn esx_snapshots_read_through_their_parents() {
    let dir = tempfile::tempdir().unwrap();
    for name in [
        "esx-base.vmdk",
        "esx-base-000001.vmdk",
        "esx-base-000001-delta.vmdk",
        "esx-base-000002.vmdk",
        "esx-base-000002-sesparse.vmdk",
    ] {
        write(dir.path(), name, &fixtures::vdisk(name));
    }
    let newest = Location::local(dir.path().join("esx-base-000002.vmdk"));
    let error = error_text(list(&ArchiveVfs::default(), &at(&newest, "")));
    assert!(
        error.contains("the VMDK extent file esx-base-flat.vmdk cannot be opened"),
        "{error}"
    );
    write(
        dir.path(),
        "esx-base-flat.vmdk",
        &fixtures::vdisk("gpt-fat.img"),
    );
    let vfs = ArchiveVfs::default();
    let folder = "data – FAT12 – 2 MiB";
    for name in ["esx-base-000001.vmdk", "esx-base-000002.vmdk"] {
        let container = Location::local(dir.path().join(name));
        assert_eq!(
            names(&list(&vfs, &at(&container, "")).unwrap()),
            [folder],
            "{name}"
        );
        assert_eq!(
            read_all(&vfs, &at(&container, &format!("{folder}/BIG.TXT"))).unwrap(),
            big_text(),
            "{name}"
        );
    }
    for name in [
        "esx-base-000001-delta.vmdk",
        "esx-base-000002-sesparse.vmdk",
    ] {
        let extent = Location::local(dir.path().join(name));
        let error = error_text(list(&vfs, &at(&extent, "")));
        assert!(error.contains("open the .vmdk descriptor file"), "{error}");
    }
}

#[test]
fn split_vmdk_images_need_their_folder() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    // Extents missing next to the descriptor.
    let flat = write(
        dir.path(),
        "gpt-fat-flat.vmdk",
        &fixtures::vdisk("gpt-fat-flat.vmdk"),
    );
    assert!(
        error_text(list(&vfs, &at(&Location::local(&flat), "")))
            .contains("the VMDK extent file gpt-fat-flat-flat.vmdk cannot be opened")
    );
    // Inside another archive, the extents next to it are not read; a
    // monolithic sparse image needs none.
    let mut tar = tar::Builder::new(Vec::new());
    for (name, bytes) in [
        ("vm/gpt-fat-flat.vmdk", fixtures::vdisk("gpt-fat-flat.vmdk")),
        ("vm/gpt-fat-flat-flat.vmdk", fixtures::vdisk("gpt-fat.img")),
        (
            "vm/gpt-fat-sparse.vmdk",
            fixtures::vdisk("gpt-fat-sparse.vmdk"),
        ),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, name, &bytes[..]).unwrap();
    }
    let tar = write(dir.path(), "vm.tar", &tar.into_inner().unwrap());
    let nested = at(&Location::local(&tar), "vm/gpt-fat-flat.vmdk");
    assert!(error_text(list(&vfs, &at(&nested, ""))).contains("not inside another archive"));
    let sparse = at(&Location::local(&tar), "vm/gpt-fat-sparse.vmdk");
    assert_eq!(
        read_all(&vfs, &at(&sparse, "data – FAT12 – 2 MiB/README.TXT")).unwrap(),
        b"hello from mtools\n"
    );
}

/// Split raw images (fixtures made by GNU split from `gpt-fat.img`): the first
/// part opens as the whole disk, also an MBR disk whose partition starts in
/// the second part; a missing part is refused naming it.
#[test]
fn split_raw_images_read_like_their_source() {
    let source = fixtures::vdisk("gpt-fat.img");
    let dir = tempfile::tempdir().unwrap();
    let parts: Vec<PathBuf> = (1..=4)
        .map(|number| {
            let name = format!("gpt-fat-split.img.{number:03}");
            write(dir.path(), &name, &fixtures::vdisk(&name))
        })
        .collect();
    let path = &parts[0];
    assert!(is_archive_file("gpt-fat-split.img.001", Some(path)));
    assert!(!is_archive_file("gpt-fat-split.img.003", Some(&parts[2])));
    let container = vdisk::probe_file(path).unwrap();
    assert_eq!(container.kind(), "archive/disk");
    let file = std::fs::File::open(path).unwrap();
    let len = file.metadata().unwrap().len();
    assert_eq!(len, 1 << 20);
    let siblings = vdisk::Siblings::of(path);
    let (image, mut reader) =
        vdisk::DiskImage::open_with(file, len, container, siblings.as_ref(), vdisk::FILE_SYSTEMS)
            .unwrap();
    assert_eq!(image.disk.size, source.len() as u64);
    let mut logical = Vec::new();
    reader.seek(std::io::SeekFrom::Start(0)).unwrap();
    reader.read_to_end(&mut logical).unwrap();
    assert!(
        logical == source,
        "the parts joined differ from gpt-fat.img"
    );
    let vfs = ArchiveVfs::default();
    let container = Location::local(path);
    let folder = "data – FAT12 – 2 MiB";
    assert_eq!(names(&list(&vfs, &at(&container, "")).unwrap()), [folder]);
    assert_eq!(
        vfs.info(&at(&container, "")).kind,
        FsKind::from_static("archive/disk")
    );
    assert_eq!(
        read_all(&vfs, &at(&container, &format!("{folder}/BIG.TXT"))).unwrap(),
        big_text()
    );

    // An MBR disk whose only partition starts in the second part.
    let mbr = fixtures::vdisk("qcow2-mbr.img");
    let mbr_dir = tempfile::tempdir().unwrap();
    for (index, chunk) in mbr.chunks(1 << 20).enumerate() {
        write(mbr_dir.path(), &format!("mbr.{:03}", index + 1), chunk);
    }
    let first = mbr_dir.path().join("mbr.001");
    assert!(is_archive_file("mbr.001", Some(&first)));
    let entries = names(&list(&vfs, &at(&Location::local(&first), "")).unwrap());
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert!(
        read_all(
            &vfs,
            &at(
                &Location::local(&first),
                &format!("{}/README.TXT", entries[0])
            )
        )
        .is_ok()
    );

    // The third part missing: refused naming it.
    std::fs::remove_file(&parts[2]).unwrap();
    let error = error_text(list(&ArchiveVfs::default(), &at(&container, "")));
    assert!(
        error.contains("Part gpt-fat-split.img.003 of this split disk image is missing"),
        "{error}"
    );
}

/// The exFAT fixtures made by mkfs.exfat: a bare volume and a GPT partition,
/// both empty, with their labels.
#[test]
fn exfat_fixtures_made_with_mkfs_open() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    let bare = write(dir.path(), "card.img", &fixtures::vdisk("exfat-bare.img"));
    assert!(is_archive_file("card.img", Some(&bare)));
    let container = Location::local(&bare);
    assert_eq!(
        names(&list(&vfs, &at(&container, "")).unwrap()),
        [] as [&str; 0]
    );
    assert_eq!(
        vfs.info(&at(&container, "")).kind,
        FsKind::from_static("archive/disk")
    );
    assert_eq!(
        vfs.volume_label(&container, &CancelToken::default())
            .unwrap()
            .as_deref(),
        Some("SD card")
    );
    let gpt = write(dir.path(), "disk.img", &fixtures::vdisk("exfat-gpt.img"));
    let container = Location::local(&gpt);
    let partitions = list(&vfs, &at(&container, "")).unwrap();
    let folder = "photos – exFAT – 2 MiB";
    assert_eq!(names(&partitions), [folder]);
    assert_eq!(
        partitions[0].property(keys::FILE_SYSTEM),
        Some(PropertyValue::Text("exFAT".into()))
    );
    assert_eq!(
        names(&list(&vfs, &at(&container, folder)).unwrap()),
        [] as [&str; 0]
    );
}

/// Bare exFAT volumes and exFAT partitions with content (from the test
/// builder) list names, sizes, times and attributes and read back.
#[test]
fn exfat_volumes_list_and_read() {
    let dir = tempfile::tempdir().unwrap();
    let vfs = ArchiveVfs::default();
    let volume = exfat_builder::ExFatBuilder::new()
        .label("Camera")
        .file("DCIM/100CANON/IMG_0001.JPG", &pattern(30_000))
        .fragmented("DCIM/100CANON/IMG_0001.JPG")
        .file("Contiguous.bin", &pattern(9_000))
        .no_fat_chain("Contiguous.bin")
        .file("Partial.bin", &pattern(9_000))
        .valid_length("Partial.bin", 1_000)
        .file("Ünïcödé – a name longer than fifteen units.txt", b"u")
        .file("hidden.dat", b"h")
        .attributes("hidden.dat", exfat_builder::ATTR_HIDDEN)
        .build()
        .bytes;
    let bare = write(dir.path(), "card.img", &volume);
    let disk = MbrDisk::new().primary(0x07, 2048, &volume).build().bytes;
    let vhd = write(dir.path(), "disk.vhd", &vdisk_builder::vhd_fixed(&disk));
    for (path, folder) in [(&bare, ""), (&vhd, "Partition 1 – exFAT – 1 MiB/")] {
        assert!(is_archive_file(
            &path.file_name().unwrap().to_string_lossy(),
            Some(path)
        ));
        let container = Location::local(path);
        let inside = |inner: &str| at(&container, &format!("{folder}{inner}"));
        let root = list(&vfs, &inside("")).unwrap();
        assert_eq!(
            names(&root),
            [
                "Contiguous.bin",
                "DCIM",
                "Partial.bin",
                "hidden.dat",
                "Ünïcödé – a name longer than fifteen units.txt"
            ]
        );
        assert_eq!(
            read_all(&vfs, &inside("DCIM/100CANON/IMG_0001.JPG")).unwrap(),
            pattern(30_000)
        );
        assert_eq!(
            read_all(&vfs, &inside("Contiguous.bin")).unwrap(),
            pattern(9_000)
        );
        let mut partial = pattern(9_000);
        partial[1_000..].fill(0);
        assert_eq!(read_all(&vfs, &inside("Partial.bin")).unwrap(), partial);
        let stat = vfs.stat(&inside("Partial.bin")).unwrap();
        assert_eq!(stat.size, Some(9_000));
        assert_eq!(
            stat.modified,
            Some(
                std::time::UNIX_EPOCH
                    + std::time::Duration::from_secs(exfat_builder::DEFAULT_MTIME as u64)
            )
        );
        assert!(vfs.stat(&inside("hidden.dat")).unwrap().attrs.hidden);
        assert!(!stat.attrs.hidden);
        let traits = vfs.info(&inside("")).traits;
        assert_eq!(
            traits.mtime_resolution,
            std::time::Duration::from_millis(10)
        );
    }
}

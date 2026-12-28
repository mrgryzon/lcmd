#![allow(clippy::cast_possible_truncation)]

use std::io::{self, Cursor, Read, Seek, SeekFrom};

use proptest::prelude::*;

use super::test_builder::{
    self as builder, BuiltContainer, BuiltDisk, GptDisk, MbrDisk, MbrEntry, VDI_DIFFERENCING,
    VDI_FIXED, VDI_NORMAL, VDI_UNDO, VHD_DIFFERENCING, fix_gpt_header_crc, fix_vhd_checksum,
};
use super::*;
use crate::archive::fat::MAX_DEPTH;
use crate::archive::fat::test_builder::{FatBuilder, Preset};
use crate::vfs::CancelToken;

pub(super) fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 7 % 251) as u8).collect()
}

fn floppy() -> Vec<u8> {
    FatBuilder::floppy()
        .label("PART ONE")
        .file("README.TXT", b"hello")
        .file("Docs/Long name.txt", &pattern(5000))
        .fragmented("Docs/Long name.txt")
        .build()
        .bytes
}

fn fat16() -> Vec<u8> {
    FatBuilder::new(Preset::Fat16)
        .file("Logical.txt", b"in a logical partition")
        .build()
        .bytes
}

/// A volume with an ext4 superblock (extents feature).
fn ext4() -> Vec<u8> {
    let mut bytes = vec![0_u8; 64 * 1024];
    bytes[1080..1082].copy_from_slice(&[0x53, 0xEF]);
    bytes[1024 + 0x60..1024 + 0x64].copy_from_slice(&0x40_u32.to_le_bytes());
    bytes
}

fn ntfs() -> Vec<u8> {
    let mut bytes = vec![0_u8; 8192];
    bytes[3..11].copy_from_slice(b"NTFS    ");
    bytes
}

pub(super) fn mbr_disk() -> BuiltDisk {
    MbrDisk::new()
        .primary(0x01, 2048, &floppy())
        .primary(0x83, 8192, &ext4())
        .logical(0x06, &fat16())
        .logical(0x07, &ntfs())
        .build()
}

/// Reads the whole logical disk.
pub(super) fn logical_bytes(image: &[u8], kind: ContainerKind) -> Vec<u8> {
    let mut cursor = Cursor::new(image);
    let disk = open_disk(&mut cursor, image.len() as u64, kind).unwrap();
    let mut out = Vec::new();
    disk.reader(Cursor::new(image))
        .read_to_end(&mut out)
        .unwrap();
    out
}

pub(super) fn open(image: &[u8], kind: ContainerKind) -> Result<DiskImage, DiskError> {
    DiskImage::open(Cursor::new(image), image.len() as u64, kind).map(|(image, _)| image)
}

pub(super) fn message(result: Result<DiskImage, DiskError>) -> String {
    match result {
        Ok(image) => panic!("opened {:?}", image.volumes),
        Err(error) => error.to_string(),
    }
}

pub(super) fn folders(image: &DiskImage) -> Vec<&str> {
    image
        .volumes
        .iter()
        .map(|volume| volume.folder.as_str())
        .collect()
}

const LIMITS: ScanLimits = ScanLimits {
    max_entries: 1_000_000,
    max_depth: MAX_DEPTH,
};

/// Every file of the volume `index` of the `kind` image `bytes`, sorted by path.
pub(super) fn files(bytes: &[u8], kind: ContainerKind, index: usize) -> Vec<(String, Vec<u8>)> {
    let (image, mut reader) =
        DiskImage::open(Cursor::new(bytes), bytes.len() as u64, kind).unwrap();
    let volume = &image.volumes[index];
    let fs = volume.open_fs(&mut reader).unwrap().unwrap();
    let mut entries = Vec::new();
    fs.scan(
        &mut volume.reader(&mut reader),
        LIMITS,
        &CancelToken::default(),
        &mut |entry| {
            entries.push(entry);
            Ok(())
        },
    )
    .unwrap();
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    entries
        .into_iter()
        .filter(|entry| !entry.is_dir())
        .map(|entry| {
            let mut data = Vec::new();
            let disk = volume.reader_send(image.disk.reader(Cursor::new(bytes)));
            fs.open_file(Box::new(disk), entry.file, entry.size)
                .unwrap()
                .read_to_end(&mut data)
                .unwrap();
            (entry.path, data)
        })
        .collect()
}

#[test]
fn raw_mbr_disks_list_primary_and_logical_partitions() {
    let disk = mbr_disk();
    assert_eq!(
        probe(&disk.bytes[..1024], &[], disk.bytes.len() as u64),
        Some(ContainerKind::RAW)
    );
    let image = open(&disk.bytes, ContainerKind::RAW).unwrap();
    assert_eq!(image.scheme, Some(Scheme::Mbr));
    let fat16_size = size_text(fat16().len() as u64);
    assert_eq!(
        folders(&image),
        [
            "Partition 1 – FAT12 – 1.41 MiB".to_owned(),
            "Partition 2 – ext4 – 64 KiB".to_owned(),
            format!("Partition 5 – FAT16 – {fat16_size}"),
            "Partition 6 – NTFS – 8 KiB".to_owned(),
        ]
    );
    let first = &image.volumes[0];
    let partition = first.partition.as_ref().unwrap();
    assert_eq!((partition.start, partition.len), (2048 * 512, 1_474_560));
    assert_eq!(first.type_text().unwrap(), "FAT12 (0x01)");
    assert!(first.driver().is_some());
    // Browsed by the ext driver (this superblock is refused when it is opened).
    assert_eq!(image.volumes[1].unreadable, None);
    assert_eq!(image.volumes[1].driver().unwrap().id(), "ext");
    // Browsed by the NTFS driver (this boot sector is refused when it is opened).
    assert_eq!(image.volumes[3].unreadable, None);
    assert_eq!(image.volumes[3].driver().unwrap().id(), "ntfs");
    assert_eq!(
        image.volumes[3].type_text().unwrap(),
        "NTFS or exFAT (0x07)"
    );
    let files = files(&disk.bytes, ContainerKind::RAW, 0);
    assert_eq!(files[0], ("Docs/Long name.txt".to_owned(), pattern(5000)));
    assert_eq!(files[1], ("README.TXT".to_owned(), b"hello".to_vec()));
    let logical = self::files(&disk.bytes, ContainerKind::RAW, 2);
    assert_eq!(logical[0].1, b"in a logical partition");
}

#[test]
fn malformed_extended_partitions_fail() {
    let disk = mbr_disk();
    let [first, second] = disk.ebrs[..] else {
        panic!("two EBRs expected");
    };
    let extended_start = first as u32 / 512;
    // The second EBR points back to the first: a loop.
    let mut looped = disk.bytes.clone();
    looped[second..second + 512].copy_from_slice(&builder::mbr_sector(&[
        MbrEntry {
            status: 0,
            kind: 0x07,
            start: 2,
            count: 16,
        },
        MbrEntry {
            status: 0,
            kind: 0x05,
            start: 0,
            count: 18,
        },
    ]));
    assert!(message(open(&looped, ContainerKind::RAW)).contains("loops"));
    // The next EBR lies past the extended partition.
    let mut outside = disk.bytes.clone();
    outside[first + 446 + 16 + 8..first + 446 + 16 + 12]
        .copy_from_slice(&(u32::MAX - extended_start).to_le_bytes());
    assert!(message(open(&outside, ContainerKind::RAW)).contains("outside the extended partition"));
    // A logical partition larger than the extended partition.
    let mut large = disk.bytes.clone();
    large[second + 446 + 12..second + 446 + 16].copy_from_slice(&0x0100_0000_u32.to_le_bytes());
    assert!(
        message(open(&large, ContainerKind::RAW))
            .contains("a logical partition lies outside the extended partition")
    );
    // A damaged EBR signature.
    let mut damaged = disk.bytes.clone();
    damaged[second + 510] = 0;
    assert!(message(open(&damaged, ContainerKind::RAW)).contains("damaged"));
    // Two extended partitions.
    let mut two = disk.bytes.clone();
    let extended = two[446 + 2 * 16..446 + 3 * 16].to_vec();
    two[446 + 3 * 16..446 + 4 * 16].copy_from_slice(&extended);
    assert!(message(open(&two, ContainerKind::RAW)).contains("more than one extended"));
}

#[test]
fn extended_chains_are_bounded() {
    // MAX_LOGICAL + 1 logical partitions of one sector each.
    let mut disk = MbrDisk::new();
    for _ in 0..=partition::MAX_LOGICAL {
        disk = disk.logical(0x83, &[0; 512]);
    }
    let built = disk.build();
    assert!(message(open(&built.bytes, ContainerKind::RAW)).contains("too many logical"));
}

#[test]
fn overlapping_partitions_fail_and_partitions_past_the_end_are_not_read() {
    let volume = floppy();
    let disk = MbrDisk::new()
        .primary(0x01, 64, &volume)
        .primary(0x01, 64 + 100, &volume)
        .build();
    assert_eq!(
        message(open(&disk.bytes, ContainerKind::RAW)),
        "partitions overlap"
    );
    let mut cut = MbrDisk::new().primary(0x01, 64, &volume).build().bytes;
    cut.truncate(64 * 512 + 100 * 1024);
    let image = open(&cut, ContainerKind::RAW).unwrap();
    assert!(image.volumes[0].partition.as_ref().unwrap().beyond_end);
    assert_eq!(
        image.volumes[0].unreadable.as_deref(),
        Some("the partition extends past the end of the disk image")
    );
    assert!(image.volumes[0].driver().is_none());
    // An entry that starts past the end of the disk is not an MBR.
    let mut past = MbrDisk::new().primary(0x01, 64, &volume).build().bytes;
    past[446 + 8..446 + 12].copy_from_slice(&0x00FF_FFFF_u32.to_le_bytes());
    assert_eq!(probe(&past[..1024], &[], past.len() as u64), None);
    // Bad status bytes are not an MBR either.
    let mut status = MbrDisk::new().primary(0x01, 64, &volume).build().bytes;
    status[446] = 0x12;
    assert_eq!(probe(&status[..1024], &[], status.len() as u64), None);
}

pub(super) fn gpt_disk() -> BuiltDisk {
    GptDisk::new()
        .partition(builder::EFI_SYSTEM, "EFI system", &floppy())
        .partition(builder::LINUX_FS, "root", &ext4())
        .partition(builder::BASIC_DATA, "", &fat16())
        .build()
}

#[test]
fn gpt_disks_list_named_partitions() {
    let disk = gpt_disk();
    let image = open(&disk.bytes, ContainerKind::RAW).unwrap();
    assert_eq!(image.scheme, Some(Scheme::Gpt));
    let fat16_size = size_text(fat16().len() as u64);
    assert_eq!(
        folders(&image),
        [
            "EFI system – FAT12 – 1.41 MiB".to_owned(),
            "root – ext4 – 64 KiB".to_owned(),
            format!("Partition 3 – FAT16 – {fat16_size}"),
        ]
    );
    assert_eq!(
        image.volumes[0].type_text().unwrap(),
        "EFI system partition (C12A7328-F81F-11D2-BA4B-00A0C93EC93B)"
    );
    assert_eq!(
        files(&disk.bytes, ContainerKind::RAW, 0)[1].1,
        b"hello".to_vec()
    );
}

#[test]
fn damaged_gpt_headers_fall_back_to_the_backup_then_to_the_mbr() {
    let disk = gpt_disk();
    let expected = folders(&open(&disk.bytes, ContainerKind::RAW).unwrap())
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    // Primary header CRC.
    let mut bytes = disk.bytes.clone();
    bytes[disk.gpt_primary + 40] ^= 1;
    assert_eq!(
        folders(&open(&bytes, ContainerKind::RAW).unwrap()),
        expected
    );
    // Primary entry array CRC.
    let mut bytes = disk.bytes.clone();
    bytes[disk.gpt_entries + 200] ^= 1;
    assert_eq!(
        folders(&open(&bytes, ContainerKind::RAW).unwrap()),
        expected
    );
    // Both damaged: only the protective MBR is left.
    bytes[disk.gpt_backup + 40] ^= 1;
    assert_eq!(
        message(open(&bytes, ContainerKind::RAW)),
        "the GPT partition table is damaged"
    );
    // A hybrid MBR: its other entries are used.
    let start = disk.partitions[0] as u32 / 512;
    bytes[446 + 16..446 + 32].copy_from_slice(
        &builder::mbr_sector(&[MbrEntry {
            status: 0,
            kind: 0x01,
            start,
            count: 2880,
        }])[446..462],
    );
    let image = open(&bytes, ContainerKind::RAW).unwrap();
    assert_eq!(image.scheme, Some(Scheme::Mbr));
    assert_eq!(folders(&image), ["Partition 2 – FAT12 – 1.41 MiB"]);
}

/// Changes the first entry of both GPT entry arrays with `edit` and fixes the CRCs.
fn edit_gpt_entry(disk: &BuiltDisk, edit: impl Fn(&mut [u8])) -> Vec<u8> {
    let mut bytes = disk.bytes.clone();
    for (header, entries) in [
        (disk.gpt_primary, disk.gpt_entries),
        (disk.gpt_backup, disk.gpt_backup_entries),
    ] {
        edit(&mut bytes[entries..entries + 128]);
        let crc = builder::crc32(&bytes[entries..entries + 128 * 128]);
        bytes[header + 88..header + 92].copy_from_slice(&crc.to_le_bytes());
        fix_gpt_header_crc(&mut bytes, header);
    }
    bytes
}

#[test]
fn malformed_gpt_entries_fail_or_are_ignored() {
    let disk = gpt_disk();
    // An entry whose last sector is before its first one.
    let bytes = edit_gpt_entry(&disk, |entry| {
        entry[40..48].copy_from_slice(&1_u64.to_le_bytes());
    });
    assert!(message(open(&bytes, ContainerKind::RAW)).contains("GPT partition entry is damaged"));
    // A partition reaching past the end of the disk (and over the others).
    let bytes = edit_gpt_entry(&disk, |entry| {
        entry[40..48].copy_from_slice(&(u64::MAX / 512).to_le_bytes());
    });
    assert_eq!(
        message(open(&bytes, ContainerKind::RAW)),
        "partitions overlap"
    );
    // A table declared larger than the limit: the header is not used.
    let mut bytes = disk.bytes.clone();
    for header in [disk.gpt_primary, disk.gpt_backup] {
        bytes[header + 80..header + 84].copy_from_slice(&u32::MAX.to_le_bytes());
        fix_gpt_header_crc(&mut bytes, header);
    }
    assert_eq!(
        message(open(&bytes, ContainerKind::RAW)),
        "the GPT partition table is damaged"
    );
    // Duplicate names get numbered folders.
    let dup = GptDisk::new()
        .partition(builder::BASIC_DATA, "Data", &ntfs())
        .partition(builder::BASIC_DATA, "Data", &ntfs())
        .partition(builder::BASIC_DATA, "Partition 2", &ntfs())
        .build();
    let image = open(&dup.bytes, ContainerKind::RAW).unwrap();
    assert_eq!(
        folders(&image),
        [
            "Data – NTFS – 8 KiB",
            "Partition 2 – NTFS – 8 KiB",
            "Partition 3 – NTFS – 8 KiB"
        ]
    );
    // Unsafe names are not used.
    let unsafe_name = GptDisk::new()
        .partition(builder::BASIC_DATA, "../a/b", &ntfs())
        .build();
    assert_eq!(
        folders(&open(&unsafe_name.bytes, ContainerKind::RAW).unwrap()),
        ["Partition 1 – NTFS – 8 KiB"]
    );
}

#[test]
fn fixed_and_dynamic_vhds_read_like_the_raw_disk() {
    let disk = mbr_disk().bytes;
    let fixed = builder::vhd_fixed(&disk);
    let len = fixed.len() as u64;
    assert_eq!(
        probe(&fixed[..1024], &fixed[fixed.len() - 512..], len),
        Some(ContainerKind::VHD)
    );
    // Without the footer, the fixed VHD is a raw disk.
    assert_eq!(probe(&fixed[..1024], &[], len), Some(ContainerKind::RAW));
    assert_eq!(logical_bytes(&fixed, ContainerKind::VHD), disk);
    let dynamic = builder::vhd_dynamic(&disk, 64 * 1024);
    assert_eq!(
        probe(&dynamic.bytes[..1024], &[], dynamic.bytes.len() as u64),
        Some(ContainerKind::VHD)
    );
    assert!(dynamic.blocks.iter().any(Option::is_none), "sparse blocks");
    assert!(dynamic.bytes.len() < disk.len(), "sparse image");
    assert_eq!(logical_bytes(&dynamic.bytes, ContainerKind::VHD), disk);
    let image = open(&dynamic.bytes, ContainerKind::VHD).unwrap();
    assert_eq!(image.volumes.len(), 4);
    assert_eq!(
        files(&dynamic.bytes, ContainerKind::VHD, 0)[0].1,
        pattern(5000)
    );
    // A dynamic disk whose end was cut off still opens from the footer copy.
    let mut cut = dynamic.bytes.clone();
    cut.truncate(cut.len() - 512);
    assert_eq!(logical_bytes(&cut, ContainerKind::VHD), disk);
}

#[test]
fn unallocated_blocks_read_as_zeros() {
    let mut disk = vec![0_u8; 1024 * 1024];
    disk[..512].copy_from_slice(&builder::mbr_sector(&[MbrEntry {
        status: 0,
        kind: 0x83,
        start: 1,
        count: 2047,
    }]));
    disk[900 * 1024..900 * 1024 + 4].copy_from_slice(b"data");
    let vhd = builder::vhd_dynamic(&disk, 64 * 1024);
    let vdi = builder::vdi(&disk, 64 * 1024, VDI_NORMAL);
    for (bytes, kind) in [
        (&vhd.bytes, ContainerKind::VHD),
        (&vdi.bytes, ContainerKind::VDI),
    ] {
        let mut cursor = Cursor::new(bytes.as_slice());
        let device = open_disk(&mut cursor, bytes.len() as u64, kind).unwrap();
        let mut reader = device.reader(Cursor::new(bytes.as_slice()));
        let mut block = vec![0xAA_u8; 64 * 1024];
        reader.seek(SeekFrom::Start(128 * 1024)).unwrap();
        reader.read_exact(&mut block).unwrap();
        assert!(block.iter().all(|byte| *byte == 0), "{kind:?}");
        let mut data = [0; 4];
        reader.seek(SeekFrom::Start(900 * 1024)).unwrap();
        reader.read_exact(&mut data).unwrap();
        assert_eq!(&data, b"data");
        // Reads stop at the end of the disk.
        reader.seek(SeekFrom::End(-2)).unwrap();
        let mut tail = Vec::new();
        reader.read_to_end(&mut tail).unwrap();
        assert_eq!(tail.len(), 2);
    }
    assert_eq!(vdi.blocks.iter().filter(|block| block.is_some()).count(), 2);
}

#[test]
fn vdi_images_read_like_the_raw_disk() {
    let disk = gpt_disk().bytes;
    for image_type in [VDI_NORMAL, VDI_FIXED] {
        let vdi = builder::vdi(&disk, 1024 * 1024, image_type);
        assert_eq!(
            probe(&vdi.bytes[..1024], &[], vdi.bytes.len() as u64),
            Some(ContainerKind::VDI)
        );
        assert_eq!(logical_bytes(&vdi.bytes, ContainerKind::VDI), disk);
        let image = open(&vdi.bytes, ContainerKind::VDI).unwrap();
        assert_eq!(image.scheme, Some(Scheme::Gpt));
        assert_eq!(files(&vdi.bytes, ContainerKind::VDI, 2)[0].0, "Logical.txt");
    }
}

#[test]
fn differencing_and_undo_images_are_refused() {
    let disk = mbr_disk().bytes;
    let mut vhd = builder::vhd_dynamic(&disk, 64 * 1024).bytes;
    let len = vhd.len();
    for at in [0, len - 512] {
        vhd[at + 60..at + 64].copy_from_slice(&VHD_DIFFERENCING.to_be_bytes());
        fix_vhd_checksum(&mut vhd[at..at + 512], 64);
    }
    // VHD children open (`vhd_tests.rs`); without their parent (and this
    // one names none) they are refused.
    assert_eq!(
        message(open(&vhd, ContainerKind::VHD)),
        "This differencing image does not name its parent image"
    );
    // VDI children and undo images open (`vdi_tests.rs`); these name no
    // parent (no uuidLinkage).
    for image_type in [VDI_DIFFERENCING, VDI_UNDO] {
        let vdi = builder::vdi(&disk, 1024 * 1024, image_type);
        assert_eq!(
            message(open(&vdi.bytes, ContainerKind::VDI)),
            "This differencing image does not name its parent image"
        );
    }
}

fn set_be32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_be_bytes());
}

fn set_le32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

/// The dynamic VHD with its dynamic header changed by `edit` (checksum fixed).
fn vhd_with_header(built: &BuiltContainer, edit: impl Fn(&mut [u8])) -> Vec<u8> {
    let mut bytes = built.bytes.clone();
    let header = &mut bytes[built.header..built.header + 1024];
    edit(header);
    fix_vhd_checksum(header, 36);
    bytes
}

#[test]
fn malformed_vhds_fail() {
    let disk = mbr_disk().bytes;
    let built = builder::vhd_dynamic(&disk, 64 * 1024);
    let first_block = built.blocks.iter().flatten().next().copied().unwrap();
    let entry_of_first = built.blocks.iter().position(Option::is_some).unwrap();
    // A footer with a wrong checksum is not a footer.
    let mut bad = builder::vhd_fixed(&disk);
    let len = bad.len();
    bad[len - 512 + 50] ^= 1;
    assert_eq!(
        probe(&bad[..1024], &bad[len - 512..], len as u64),
        Some(ContainerKind::RAW)
    );
    assert_eq!(message(open(&bad, ContainerKind::VHD)), "not a VHD image");
    // A fixed disk larger than its image.
    let mut large = builder::vhd_fixed(&disk);
    let footer = &mut large[len - 512..];
    footer[48..56].copy_from_slice(&u64::MAX.to_be_bytes());
    fix_vhd_checksum(footer, 64);
    assert!(message(open(&large, ContainerKind::VHD)).contains("larger than its image"));
    // A damaged dynamic header.
    let mut damaged = built.bytes.clone();
    damaged[built.header + 100] ^= 1;
    assert!(message(open(&damaged, ContainerKind::VHD)).contains("dynamic header is damaged"));
    // The dynamic header outside the image.
    let mut far = built.bytes.clone();
    let far_len = far.len();
    for at in [0, far_len - 512] {
        far[at + 16..at + 24].copy_from_slice(&(u64::MAX - 10).to_be_bytes());
        fix_vhd_checksum(&mut far[at..at + 512], 64);
    }
    assert!(message(open(&far, ContainerKind::VHD)).contains("outside the image"));
    // Block sizes that are not a power of two or too large.
    for size in [3 * 1024 * 1024, 0, 1 << 30] {
        let bytes = vhd_with_header(&built, |header| set_be32(header, 32, size));
        assert_eq!(
            message(open(&bytes, ContainerKind::VHD)),
            "unsupported VHD block size"
        );
    }
    // The block table outside the image or over the headers.
    let bytes = vhd_with_header(&built, |header| {
        header[16..24].copy_from_slice(&(u64::MAX - 3).to_be_bytes());
    });
    assert!(message(open(&bytes, ContainerKind::VHD)).contains("lies outside the image"));
    let bytes = vhd_with_header(&built, |header| {
        header[16..24].copy_from_slice(&600_u64.to_be_bytes());
    });
    assert!(message(open(&bytes, ContainerKind::VHD)).contains("overlaps the image headers"));
    // A block outside the image, over the headers or over the table.
    let entry_at = built.table + entry_of_first * 4;
    for (sector, expected) in [
        (u32::MAX - 1, "outside the image"),
        (1, "overlaps the image headers"),
        ((built.table / 512) as u32, "overlaps the image headers"),
    ] {
        let mut bytes = built.bytes.clone();
        set_be32(&mut bytes, entry_at, sector);
        let error = message(open(&bytes, ContainerKind::VHD));
        assert!(error.contains(expected), "{sector}: {error}");
    }
    // A cut-off image: the first block is cut short.
    let mut cut = built.bytes.clone();
    cut.truncate(first_block + 100);
    assert!(message(open(&cut, ContainerKind::VHD)).contains("outside the image"));
}

#[test]
fn malformed_vdis_fail() {
    type Edit = Box<dyn Fn(&mut Vec<u8>)>;
    let disk = mbr_disk().bytes;
    let built = builder::vdi(&disk, 64 * 1024, VDI_NORMAL);
    let entry = built.blocks.iter().position(Option::is_some).unwrap();
    let cases: Vec<(Edit, &str)> = vec![
        (
            Box::new(|bytes| set_le32(bytes, 0x44, 0x0002_0000)),
            "unsupported VDI version",
        ),
        (
            Box::new(|bytes| set_le32(bytes, 0x4C, 9)),
            "unknown VDI image type",
        ),
        (
            Box::new(|bytes| set_le32(bytes, 0x168, 4096)),
            "unsupported VDI sector size",
        ),
        (
            Box::new(|bytes| set_le32(bytes, 0x178, 3000)),
            "unsupported VDI block size",
        ),
        (
            Box::new(|bytes| set_le32(bytes, 0x17C, 512)),
            "unsupported VDI block size",
        ),
        (
            Box::new(|bytes| set_le32(bytes, 0x154, u32::MAX)),
            "block table lies outside the image",
        ),
        (
            Box::new(|bytes| set_le32(bytes, 0x154, 0)),
            "block table overlaps the image headers",
        ),
        (
            Box::new(move |bytes| set_le32(bytes, 512 + entry * 4, 0x00FF_FFFF)),
            "block lies outside the image",
        ),
        (
            Box::new(|bytes| set_le32(bytes, 0x158, 0)),
            "block overlaps the image headers",
        ),
        (
            Box::new(|bytes| {
                // A disk of 2^41 bytes in 512-byte blocks: 2^32 entries.
                set_le32(bytes, 0x178, 512);
                bytes[0x170..0x178].copy_from_slice(&(1_u64 << 41).to_le_bytes());
                set_le32(bytes, 0x180, u32::MAX);
            }),
            "block table is too large",
        ),
        (
            Box::new(|bytes| {
                // A block number far past the image.
                set_le32(bytes, 0x178, 1 << 28);
                set_le32(bytes, 512, 0xFFFF_FFF0);
            }),
            "block lies outside the image",
        ),
    ];
    for (edit, expected) in cases {
        let mut bytes = built.bytes.clone();
        edit(&mut bytes);
        let error = message(open(&bytes, ContainerKind::VDI));
        assert!(error.contains(expected), "{expected}: {error}");
    }
}

/// Counts the bytes read from the image.
pub(super) struct Counting<'a> {
    inner: Cursor<&'a [u8]>,
    pub(super) read: u64,
}

impl<'a> Counting<'a> {
    pub(super) fn new(bytes: &'a [u8]) -> Self {
        Self {
            inner: Cursor::new(bytes),
            read: 0,
        }
    }
}

impl Read for Counting<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buffer)?;
        self.read += count as u64;
        Ok(count)
    }
}

impl Seek for Counting<'_> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.inner.seek(position)
    }
}

#[test]
fn huge_sparse_images_open_reading_only_their_metadata() {
    let size = 100_u64 << 30;
    let bytes = builder::vdi_sparse(size, 1024 * 1024);
    assert!(bytes.len() < 512 * 1024);
    let mut counting = Counting::new(&bytes);
    let disk = open_disk(&mut counting, bytes.len() as u64, ContainerKind::VDI).unwrap();
    assert_eq!(disk.size, size);
    assert!(counting.read <= bytes.len() as u64, "{}", counting.read);
    let mut reader = disk.reader(Counting::new(&bytes));
    reader.seek(SeekFrom::Start(size / 2)).unwrap();
    let mut buffer = [0xAA; 4096];
    reader.read_exact(&mut buffer).unwrap();
    assert!(buffer.iter().all(|byte| *byte == 0));
    assert_eq!(
        reader.get_ref().read,
        0,
        "sparse reads touch no image bytes"
    );
    // Empty: no partition table, no file system.
    let image = open(&bytes, ContainerKind::VDI).unwrap();
    assert_eq!(
        image.volumes[0].unreadable.as_deref(),
        Some("the disk has no partition table and no file system that can be read")
    );
}

#[test]
fn disks_without_a_partition_table_are_one_volume() {
    let volume = floppy();
    let vhd = builder::vhd_fixed(&volume);
    let image = open(&vhd, ContainerKind::VHD).unwrap();
    assert_eq!(image.scheme, None);
    assert_eq!(folders(&image), [""]);
    assert_eq!(files(&vhd, ContainerKind::VHD, 0)[1].1, b"hello");
    let vdi = builder::vdi(&ext4(), 4096, VDI_NORMAL);
    let image = open(&vdi.bytes, ContainerKind::VDI).unwrap();
    assert_eq!(image.volumes[0].file_system.name(), Some("ext4"));
    assert_eq!(image.volumes[0].unreadable, None);
    let ntfs = builder::vdi(&ntfs(), 4096, VDI_NORMAL);
    let image = open(&ntfs.bytes, ContainerKind::VDI).unwrap();
    assert_eq!(image.volumes[0].file_system.name(), Some("NTFS"));
    assert_eq!(image.volumes[0].unreadable, None);
}

#[test]
fn file_systems_are_recognised() {
    let mut exfat = vec![0_u8; 4096];
    exfat[3..11].copy_from_slice(b"EXFAT   ");
    let mut luks = vec![0_u8; 4096];
    luks[..6].copy_from_slice(b"LUKS\xBA\xBE");
    let mut luks2 = luks.clone();
    luks2[7] = 2;
    let mut swap = vec![0_u8; 4096];
    swap[4086..].copy_from_slice(b"SWAPSPACE2");
    let mut lvm = vec![0_u8; 4096];
    lvm[512..520].copy_from_slice(b"LABELONE");
    lvm[536..544].copy_from_slice(b"LVM2 001");
    let mut ext3 = ext4();
    ext3[1024 + 0x60..1024 + 0x64].fill(0);
    ext3[1024 + 0x5C] = 4;
    let mut ext2 = ext3.clone();
    ext2[1024 + 0x5C] = 0;
    let mut hfs = vec![0_u8; 4096];
    hfs[1024..1026].copy_from_slice(b"H+");
    let mut btrfs = vec![0_u8; 0x1_1000];
    btrfs[0x1_0040..0x1_0048].copy_from_slice(b"_BHRfS_M");
    btrfs[0x1_0030..0x1_0038].copy_from_slice(&0x1_0000_u64.to_le_bytes());
    for (bytes, expected) in [
        (exfat, FileSystem::Recognised(Recognised::ExFat)),
        (luks, FileSystem::Recognised(Recognised::Luks)),
        (
            luks2,
            FileSystem::Encrypted {
                format: &super::crypt::luks::Luks,
                name: "LUKS2",
            },
        ),
        (swap, FileSystem::Recognised(Recognised::Swap)),
        (
            lvm,
            FileSystem::Group {
                manager: &super::lvm::LVM2,
                name: "LVM2",
            },
        ),
        (
            ext3,
            FileSystem::Readable {
                driver: &super::ext::ExtDriver,
                name: "ext3",
            },
        ),
        (
            ext2,
            FileSystem::Readable {
                driver: &super::ext::ExtDriver,
                name: "ext2",
            },
        ),
        (hfs, FileSystem::Recognised(Recognised::HfsPlus)),
        (
            btrfs,
            FileSystem::Readable {
                driver: &super::btrfs::BtrfsDriver,
                name: "Btrfs",
            },
        ),
        (vec![0; 100], FileSystem::Unknown),
        (
            ntfs(),
            FileSystem::Readable {
                driver: &super::ntfs_fs::NtfsDriver,
                name: "NTFS",
            },
        ),
    ] {
        let len = bytes.len() as u64;
        assert_eq!(
            identify(&mut Cursor::new(bytes), Region::whole(len)).unwrap(),
            expected
        );
    }
}

#[test]
fn probes_tell_the_kinds_apart() {
    assert!(has_disk_suffix("a.vhd"));
    assert!(has_disk_suffix("a.raw"));
    assert!(!has_disk_suffix(".vhd"));
    assert!(has_disk_suffix("a.vhdx"));
    assert!(has_disk_suffix("a.vmdk"));
    assert!(has_disk_suffix("a.qcow"));
    assert!(!has_disk_suffix("a.vhdl"));
    // A floppy (FAT boot sector, no partition entries) is not a raw disk.
    let floppy = floppy();
    assert_eq!(probe(&floppy[..1024], &[], floppy.len() as u64), None);
    assert_eq!(probe(&[0; 1024], &[0; 512], 1 << 20), None);
    assert_eq!(probe(&[], &[], 0), None);
    assert_eq!(size_text(512 << 20), "512 MiB");
    assert_eq!(size_text(1 << 40), "1 TiB");
    assert_eq!(size_text(1000), "1000 B");
    assert_eq!(size_text(1_474_560), "1.41 MiB");
    assert_eq!(size_text(4200 << 10), "4.10 MiB");
}

/// Opens `bytes` as a `kind` image and scans and reads all of it: no panic, the
/// reads bounded by the image size and the volumes.
pub(super) fn check_bounded(bytes: &[u8], kind: ContainerKind) {
    let len = bytes.len() as u64;
    let mut counting = Counting::new(bytes);
    let Ok((image, mut reader)) = DiskImage::open(&mut counting, len, kind) else {
        return;
    };
    let volumes = image.volumes.len() as u64;
    let bound = 3 * len + (volumes + 2) * 80 * 1024 + 4 * partition::MAX_GPT_TABLE;
    let read = reader.get_ref().read;
    assert!(read <= bound, "{read} of {len}");
    for volume in &image.volumes {
        if let Some(partition) = &volume.partition {
            assert!(partition.beyond_end || partition.start + partition.len <= image.disk.size);
        }
        let Ok(Some(fs)) = volume.open_fs(&mut reader) else {
            continue;
        };
        let mut entries = Vec::new();
        let limits = ScanLimits {
            // About 10 000 records, as the FAT reader counts them.
            max_entries: 476,
            max_depth: MAX_DEPTH,
        };
        let _ = fs.scan(
            &mut volume.reader(&mut reader),
            limits,
            &CancelToken::default(),
            &mut |entry| {
                entries.push(entry);
                Ok(())
            },
        );
        for entry in entries.iter().filter(|entry| !entry.is_dir()).take(64) {
            let mut out = Vec::new();
            let disk = volume.reader_send(image.disk.reader(Cursor::new(bytes)));
            if let Ok(file) = fs.open_file(Box::new(disk), entry.file, entry.size) {
                let _ = file.take(1 << 20).read_to_end(&mut out);
            }
            assert!(out.len() as u64 <= entry.size);
        }
    }
    // Reading the disk stops at its size.
    let mut sink = vec![0_u8; 65536];
    let mut total = 0_u64;
    let mut reader = image.disk.reader(Cursor::new(bytes));
    while total < 4 << 20 {
        match reader.read(&mut sink) {
            Ok(0) | Err(_) => break,
            Ok(count) => total += count as u64,
        }
    }
    assert!(total <= image.disk.size);
}

type Fixture = (Vec<u8>, ContainerKind, Vec<(usize, usize)>);

fn fixtures() -> Vec<Fixture> {
    let mbr = mbr_disk();
    let gpt = gpt_disk();
    let mut mbr_ranges = vec![(0, 512)];
    mbr_ranges.extend(mbr.ebrs.iter().map(|&ebr| (ebr, 512)));
    mbr_ranges.extend(mbr.partitions.iter().map(|&partition| (partition, 1024)));
    let gpt_ranges = vec![
        (0, 512),
        (gpt.gpt_primary, 512),
        (gpt.gpt_entries, 512),
        (gpt.gpt_backup, 512),
        (gpt.partitions[0], 1024),
    ];
    let vhd = builder::vhd_dynamic(&mbr.bytes, 64 * 1024);
    let vhd_len = vhd.bytes.len();
    let vhd_ranges = vec![
        (0, 512),
        (vhd.header, 1024),
        (vhd.table, 256),
        (vhd_len - 512, 512),
    ];
    let vdi = builder::vdi(&gpt.bytes, 64 * 1024, VDI_NORMAL);
    let vdi_ranges = vec![(0, 512), (vdi.table, 256)];
    vec![
        (mbr.bytes, ContainerKind::RAW, mbr_ranges),
        (gpt.bytes, ContainerKind::RAW, gpt_ranges),
        (vhd.bytes, ContainerKind::VHD, vhd_ranges),
        (vdi.bytes, ContainerKind::VDI, vdi_ranges),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn corrupted_images_never_panic(
        index in 0_usize..4,
        edits in prop::collection::vec(
            (any::<prop::sample::Index>(), any::<prop::sample::Index>(), any::<u8>()),
            1..24,
        ),
        cut in prop::option::of(any::<prop::sample::Index>()),
    ) {
        let fixtures = fixtures();
        let (bytes, kind, ranges) = &fixtures[index];
        let mut bytes = bytes.clone();
        for (range, at, value) in edits {
            let (start, len) = ranges[range.index(ranges.len())];
            bytes[start + at.index(len)] = value;
        }
        if let Some(cut) = cut {
            bytes.truncate(cut.index(bytes.len()));
        }
        check_bounded(&bytes, *kind);
    }

    #[test]
    fn random_headers_never_panic(
        kind in prop::sample::select(vec![ContainerKind::RAW, ContainerKind::VHD, ContainerKind::VDI]),
        head in prop::collection::vec(any::<u8>(), 0..4096),
        fields in prop::collection::vec((0_usize..2048, any::<u32>()), 0..16),
        tail in prop::collection::vec(any::<u8>(), 0..1024),
    ) {
        let mut bytes = head;
        bytes.resize(bytes.len().max(2048), 0);
        // Plausible signatures, so that parsing goes past them.
        if kind == ContainerKind::VDI {
            bytes[0x40..0x44].copy_from_slice(&0xBEDA_107F_u32.to_le_bytes());
            bytes[0x44..0x48].copy_from_slice(&0x0001_0001_u32.to_le_bytes());
        } else if kind == ContainerKind::VHD {
            let footer = builder::vhd_footer(1 << 20, 3, 512);
            bytes[..512].copy_from_slice(&footer);
            bytes[512..520].copy_from_slice(b"cxsparse");
        } else {
            bytes[510] = 0x55;
            bytes[511] = 0xAA;
        }
        for (at, value) in fields {
            let at = at & !3;
            bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        if kind == ContainerKind::VHD {
            fix_vhd_checksum(&mut bytes[..512], 64);
            fix_vhd_checksum(&mut bytes[512..1536], 36);
        }
        bytes.extend(tail);
        check_bounded(&bytes, kind);
    }
}

/// A test-only container map: parts of the disk, each backed as given from its
/// start on.
#[derive(Debug)]
struct ToyMap {
    /// (logical start, length, backing of the start).
    parts: Vec<(u64, u64, Backing)>,
}

impl BlockMap for ToyMap {
    fn extent(&self, offset: u64, _: &mut dyn FileAccess) -> io::Result<Extent> {
        let (start, len, backing) = self
            .parts
            .iter()
            .copied()
            .find(|(start, len, _)| (*start..start + len).contains(&offset))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "unmapped"))?;
        let delta = offset - start;
        let backing = match backing {
            Backing::Zero => Backing::Zero,
            Backing::Parent => Backing::Parent,
            Backing::Image { file, offset } => Backing::Image {
                file,
                offset: offset + delta,
            },
            Backing::Compressed { chunk, within } => Backing::Compressed {
                chunk,
                within: within + delta,
            },
        };
        Ok(Extent {
            len: len - delta,
            backing,
        })
    }
}

/// In-memory image files 1 and up.
#[derive(Debug)]
struct MemoryFiles(Vec<Vec<u8>>);

impl ImageFiles for MemoryFiles {
    fn open(&self, file: u32) -> io::Result<Box<dyn crate::vfs::ReadSeek + Send>> {
        let bytes = self
            .0
            .get(file as usize - 1)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such file"))?;
        Ok(Box::new(Cursor::new(bytes.clone())))
    }
}

pub(super) fn zlib(data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

pub(super) fn deflate(data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut encoder =
        flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

/// A toy image: a header, then chunks compressed with each codec and a raw
/// range; returns the image, the map and the logical bytes.
fn toy_image() -> (Vec<u8>, ToyMap, Vec<u8>) {
    let part = 4096_u64;
    let data: Vec<Vec<u8>> = (0..5)
        .map(|n| {
            (0..part as usize)
                .map(|i| ((i * (n + 3)) % 251) as u8)
                .collect()
        })
        .collect();
    let mut image = vec![0xEE_u8; 512];
    let mut parts = Vec::new();
    let mut logical = Vec::new();
    for (n, (codec, encoded)) in [
        (Some(Codec::Zlib), zlib(&data[0])),
        (None, Vec::new()),
        (Some(Codec::Deflate), deflate(&data[2])),
        (
            Some(Codec::Zstd),
            zstd::encode_all(&data[3][..], 3).unwrap(),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let start = n as u64 * part;
        let backing = if let Some(codec) = codec {
            let chunk = Chunk {
                file: 0,
                offset: image.len() as u64,
                // Rounded up to whole sectors, as QCOW2 stores it.
                stored: (encoded.len() as u64).div_ceil(512) * 512,
                decoded: part,
                codec,
            };
            image.extend(&encoded);
            image.resize(image.len().div_ceil(512) * 512, 0);
            logical.extend(&data[n]);
            Backing::Compressed { chunk, within: 0 }
        } else {
            logical.extend(std::iter::repeat_n(0, part as usize));
            Backing::Zero
        };
        parts.push((start, part, backing));
    }
    // A raw range.
    parts.push((
        4 * part,
        part,
        Backing::Image {
            file: 0,
            offset: image.len() as u64,
        },
    ));
    image.extend(&data[4]);
    logical.extend(&data[4]);
    (image, ToyMap { parts }, logical)
}

#[test]
fn block_maps_express_zeros_ranges_and_compressed_chunks() {
    let (image, map, logical) = toy_image();
    let disk = Disk::new(logical.len() as u64, Arc::new(map));
    let mut out = Vec::new();
    disk.reader(Cursor::new(&image))
        .read_to_end(&mut out)
        .unwrap();
    assert_eq!(out, logical);
    // Reads across part boundaries and from the middle of chunks.
    let mut reader = disk.reader(Cursor::new(&image));
    for (at, len) in [(4000, 300), (100, 9000), (12_000, 5000), (16_383, 2)] {
        let mut buffer = vec![0; len];
        reader.seek(SeekFrom::Start(at)).unwrap();
        reader.read_exact(&mut buffer).unwrap();
        assert_eq!(buffer, &logical[at as usize..at as usize + len], "{at}");
    }
}

#[test]
fn decoded_chunks_are_cached_per_reader() {
    let (image, map, logical) = toy_image();
    let disk = Disk::new(logical.len() as u64, Arc::new(map));
    let mut reader = disk.reader(Counting::new(&image));
    let mut buffer = [0; 16];
    reader.read_exact(&mut buffer).unwrap();
    let after_first = reader.get_ref().read;
    assert!(after_first > 0);
    for at in [100, 2000, 4000] {
        reader.seek(SeekFrom::Start(at)).unwrap();
        reader.read_exact(&mut buffer).unwrap();
    }
    assert_eq!(reader.get_ref().read, after_first, "decoded once");
}

#[test]
fn compressed_chunks_decode_to_their_declared_size_and_no_more() {
    let data: Vec<u8> = (0..8192_u32).map(|i| (i % 7) as u8).collect();
    let encoded = zlib(&data);
    let chunk = |decoded: u64| Chunk {
        file: 0,
        offset: 0,
        stored: encoded.len() as u64,
        decoded,
        codec: Codec::Zlib,
    };
    let disk = |decoded: u64, size: u64| {
        Disk::new(
            size,
            Arc::new(ToyMap {
                parts: vec![(
                    0,
                    size,
                    Backing::Compressed {
                        chunk: chunk(decoded),
                        within: 0,
                    },
                )],
            }),
        )
    };
    // The stream holds 8 KiB but declares 4 KiB: decoding stops at 4 KiB, and
    // reads stop at the end of the chunk.
    let mut out = Vec::new();
    let mut reader = disk(4096, 4096).reader(Cursor::new(&encoded));
    reader.read_to_end(&mut out).unwrap();
    assert_eq!(out, &data[..4096]);
    let mut reader = disk(4096, 8192).reader(Cursor::new(&encoded));
    reader.seek(SeekFrom::Start(4096)).unwrap();
    let error = reader.read(&mut [0; 16]).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    // Declaring more than the stream holds is damage, not zeros.
    let mut reader = disk(16384, 16384).reader(Cursor::new(&encoded));
    let error = reader.read(&mut [0; 16]).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    // Declared sizes past the limit are refused before anything is allocated.
    let huge = device::MAX_CHUNK_BYTES + 1;
    let mut reader = disk(huge, huge).reader(Cursor::new(&encoded));
    let error = reader.read(&mut [0; 16]).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    // Garbage is damage.
    let mut reader = disk(4096, 4096).reader(Cursor::new(vec![0x55; 4096]));
    assert!(reader.read(&mut [0; 16]).is_err());
    // A chunk cut off by the end of the image.
    let mut reader = disk(4096, 4096).reader(Cursor::new(&encoded[..encoded.len() / 2]));
    assert!(reader.read_to_end(&mut Vec::new()).is_err());
}

#[test]
fn image_files_besides_the_image_are_opened_on_demand() {
    let other = pattern(8192);
    let map = || {
        Arc::new(ToyMap {
            parts: vec![
                (0, 4096, Backing::Image { file: 0, offset: 0 }),
                (
                    4096,
                    4096,
                    Backing::Image {
                        file: 1,
                        offset: 4096,
                    },
                ),
            ],
        })
    };
    let image = vec![7_u8; 4096];
    let disk = Disk::new(8192, map()).with_files(Arc::new(MemoryFiles(vec![other.clone()])));
    let mut out = Vec::new();
    disk.reader(Cursor::new(&image))
        .read_to_end(&mut out)
        .unwrap();
    assert_eq!(&out[..4096], &image[..]);
    assert_eq!(&out[4096..], &other[4096..]);
    // Without the files, reading them fails.
    let disk = Disk::new(8192, map());
    let mut reader = disk.reader(Cursor::new(&image));
    reader.seek(SeekFrom::Start(4096)).unwrap();
    assert_eq!(
        reader.read(&mut [0; 16]).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn sibling_files_are_plain_names_next_to_the_image() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("disk-flat.vmdk"), b"extent").unwrap();
    let siblings = Siblings::of(&dir.path().join("disk.vmdk")).unwrap();
    let mut text = String::new();
    siblings
        .open("disk-flat.vmdk")
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    assert_eq!(text, "extent");
    for name in [
        "",
        ".",
        "..",
        "../disk-flat.vmdk",
        "/etc/passwd",
        "a\\b",
        "C:x",
        "a\0",
    ] {
        assert_eq!(
            siblings.open(name).unwrap_err().kind(),
            io::ErrorKind::InvalidData,
            "{name:?}"
        );
    }
    let files = SiblingFiles {
        siblings,
        names: Arc::from(vec!["disk-flat.vmdk".to_owned()]),
    };
    assert!(files.open(1).is_ok());
    assert!(files.open(0).is_err());
    assert!(files.open(2).is_err());
}

#[test]
fn volume_readers_stay_inside_their_region() {
    let bytes = pattern(1000);
    let mut volume = VolumeReader::new(
        Cursor::new(&bytes),
        Region {
            offset: 100,
            len: 50,
        },
    );
    let mut out = Vec::new();
    volume.read_to_end(&mut out).unwrap();
    assert_eq!(out, &bytes[100..150]);
    volume.seek(SeekFrom::End(-10)).unwrap();
    out.clear();
    volume.read_to_end(&mut out).unwrap();
    assert_eq!(out, &bytes[140..150]);
    volume.seek(SeekFrom::Start(500)).unwrap();
    assert_eq!(volume.read(&mut [0; 8]).unwrap(), 0);
}

#[test]
fn containers_are_registered_once_with_their_kinds() {
    let kinds: Vec<&str> = CONTAINERS.iter().map(|kind| kind.kind()).collect();
    assert_eq!(
        kinds,
        [
            "archive/vdi",
            "archive/qcow2",
            "archive/vhd",
            "archive/vhdx",
            "archive/vmdk",
            "archive/disk"
        ]
    );
    assert!(CONTAINERS.last().unwrap().container().after_volume_images());
    assert!(wants_tail("disk.vhd"));
    assert!(!wants_tail("disk.vdi"));
    let ids: Vec<&str> = FILE_SYSTEMS.iter().map(|driver| driver.id()).collect();
    assert_eq!(
        ids,
        ["fat", "ext", "exfat", "btrfs", "ntfs", "squashfs", "xfs"]
    );
}

fn exfat_volume() -> Vec<u8> {
    crate::archive::exfat::test_builder::ExFatBuilder::new()
        .label("Camera")
        .file("DCIM/100/IMG_0001.JPG", &pattern(20_000))
        .fragmented("DCIM/100/IMG_0001.JPG")
        .file("Contiguous.bin", &pattern(9_000))
        .no_fat_chain("Contiguous.bin")
        .build()
        .bytes
}

#[test]
fn exfat_partitions_and_bare_volumes_open() {
    let volume = exfat_volume();
    let len = volume.len() as u64;
    // In an MBR partition (type 0x07) of a raw disk and a VHD.
    let disk = MbrDisk::new().primary(0x07, 2048, &volume).build().bytes;
    for (bytes, kind) in [
        (disk.clone(), ContainerKind::RAW),
        (builder::vhd_fixed(&disk), ContainerKind::VHD),
    ] {
        let image = open(&bytes, kind).unwrap();
        assert_eq!(folders(&image), ["Partition 1 – exFAT – 1 MiB"]);
        assert_eq!(image.volumes[0].unreadable, None);
        let files = files(&bytes, kind, 0);
        assert_eq!(files[0], ("Contiguous.bin".to_owned(), pattern(9_000)));
        assert_eq!(
            files[1],
            ("DCIM/100/IMG_0001.JPG".to_owned(), pattern(20_000))
        );
    }
    // A bare volume is a raw disk image of one volume.
    assert_eq!(
        probe(&volume[..HEAD_BYTES], &[], len),
        Some(ContainerKind::RAW)
    );
    let image = open(&volume, ContainerKind::RAW).unwrap();
    assert_eq!(image.scheme, None);
    assert_eq!(folders(&image), [""]);
    assert_eq!(image.volumes[0].file_system.name(), Some("exFAT"));
    assert_eq!(files(&volume, ContainerKind::RAW, 0).len(), 2);
    // Even when its boot code looks like a partition table.
    let mut tricky = volume.clone();
    tricky[446 + 8..446 + 12].copy_from_slice(&1_u32.to_le_bytes());
    tricky[446 + 4] = 0x0C;
    tricky[446 + 12..446 + 16].copy_from_slice(&8_u32.to_le_bytes());
    assert!(partition::is_mbr(&tricky[..512], len));
    let image = open(&tricky, ContainerKind::RAW);
    // The boot region checksum no longer matches: the backup is used.
    let image = image.unwrap();
    assert_eq!(image.scheme, None);
    assert_eq!(files(&tricky, ContainerKind::RAW, 0).len(), 2);
    // A damaged boot region shows a reason, the backup missing too.
    let mut damaged = volume.clone();
    damaged[100] ^= 1;
    damaged[12 * 512 + 100] ^= 1;
    let image = open(&damaged, ContainerKind::RAW).unwrap();
    let error = image.volumes[0]
        .open_fs(&mut Cursor::new(&damaged))
        .map(|_| ())
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "the exFAT boot region checksum does not match"
    );
    // Identified from the backup boot sector when the main one is gone.
    let mut gone = volume.clone();
    gone[..512].fill(0);
    let disk = MbrDisk::new().primary(0x07, 2048, &gone).build().bytes;
    let image = open(&disk, ContainerKind::RAW).unwrap();
    assert_eq!(image.volumes[0].file_system.name(), Some("exFAT"));
    assert_eq!(files(&disk, ContainerKind::RAW, 0).len(), 2);
}

#[test]
fn lvm_and_encrypted_volumes_say_what_they_are() {
    // Members of volume groups list their logical volumes.
    let group = FileSystem::Group {
        manager: &super::lvm::LVM2,
        name: "LVM2",
    };
    assert_eq!(super::refusal(&group), None);
    assert!(group.driver().is_none());
    let encrypted = FileSystem::Encrypted {
        format: &super::crypt::luks::Luks,
        name: "LUKS2",
    };
    // Browsable once unlocked: no refusal, no driver yet.
    assert_eq!(super::refusal(&encrypted), None);
    assert!(encrypted.driver().is_none());
    let volume = Volume {
        folder: "Partition 1 – LUKS2 – 1 MiB".into(),
        partition: None,
        region: Region::whole(1 << 20),
        file_system: encrypted,
        unreadable: None,
        layers: Vec::new(),
        group: None,
        refusal: None,
        logical: None,
        devices: None,
    };
    assert_eq!(volume.file_system_text(), "encrypted (LUKS2)");
    assert!(volume.encryption().is_some());
    assert!(volume.driver().is_none());
}

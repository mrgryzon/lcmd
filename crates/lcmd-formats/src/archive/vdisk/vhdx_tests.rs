#![allow(clippy::cast_possible_truncation)]

use std::io::{Cursor, Read, Seek, SeekFrom};

use proptest::prelude::*;

use super::super::tests::{Counting, check_bounded, files, mbr_disk, message, open};
use super::super::vm_builder::{
    self as builder, BuiltVhdx, HEADER_1, HEADER_2, REGION_1, REGION_2, VhdxOptions,
};
use super::super::{ContainerKind, open_disk, probe};
use super::crc32c;

const KIND: ContainerKind = ContainerKind::VHDX;
const MIB: usize = 1 << 20;
/// Headers with a log GUID over a log without entries.
const NO_LOG_ENTRIES: &str = "the VHDX log has no valid entries";

fn logical(image: &[u8]) -> Vec<u8> {
    let mut cursor = Cursor::new(image);
    let disk = open_disk(&mut cursor, image.len() as u64, KIND).unwrap();
    let mut out = Vec::new();
    disk.reader(Cursor::new(image))
        .read_to_end(&mut out)
        .unwrap();
    out
}

fn edited(built: &BuiltVhdx, fix: bool, edit: impl Fn(&mut BuiltVhdx)) -> Vec<u8> {
    let mut built = built.clone();
    edit(&mut built);
    if fix {
        built.fix_checksums();
    }
    built.bytes
}

fn dynamic() -> BuiltVhdx {
    builder::vhdx(&mbr_disk().bytes, MIB as u32, false)
}

#[test]
fn crc32c_matches_the_reference() {
    assert_eq!(crc32c(b"123456789"), 0xE306_9283);
    assert_eq!(crc32c(b""), 0);
    assert_eq!(builder::crc32c(b"123456789"), 0xE306_9283);
}

#[test]
fn fixed_and_dynamic_vhdx_images_read_like_the_raw_disk() {
    let disk = mbr_disk().bytes;
    for fixed in [false, true] {
        for block in [MIB as u32, 2 * MIB as u32] {
            let built = builder::vhdx(&disk, block, fixed);
            assert_eq!(
                probe(&built.bytes[..1024], &[], built.bytes.len() as u64),
                Some(KIND)
            );
            assert_eq!(logical(&built.bytes), disk, "fixed {fixed} block {block}");
            let image = open(&built.bytes, KIND).unwrap();
            assert_eq!(image.volumes.len(), 4);
            assert_eq!(files(&built.bytes, KIND, 0)[1].1, b"hello");
        }
    }
    // A dynamic image leaves blocks of zeros out.
    let built = builder::vhdx(&disk, MIB as u32, false);
    assert!(built.blocks.contains(&0));
    // A disk of 4 KiB sectors.
    let built = builder::vhdx_with(
        &disk,
        &VhdxOptions {
            logical_sector: 4096,
            size: disk.len().div_ceil(4096) as u64 * 4096,
            ..VhdxOptions::default()
        },
    );
    assert_eq!(&logical(&built.bytes)[..disk.len()], &disk[..]);
}

#[test]
fn the_valid_header_with_the_higher_sequence_number_is_used() {
    let built = dynamic();
    // Header 1 (sequence 1) says the log is dirty, header 2 (sequence 2) not.
    let dirty_first = |built: &mut BuiltVhdx| built.bytes[HEADER_1 + 48] = 1;
    assert!(open(&edited(&built, true, dirty_first), KIND).is_ok());
    // With header 2 damaged, header 1 is used.
    let bad_second = edited(&built, true, dirty_first);
    let mut bad_second = bad_second;
    bad_second[HEADER_2 + 100] ^= 0xFF;
    assert_eq!(message(open(&bad_second, KIND)), NO_LOG_ENTRIES);
    // A higher sequence number on header 1 makes it current.
    let newer_first = edited(&built, true, |built| {
        built.bytes[HEADER_1 + 48] = 1;
        built.bytes[HEADER_1 + 8..HEADER_1 + 16].copy_from_slice(&9_u64.to_le_bytes());
    });
    assert_eq!(message(open(&newer_first, KIND)), NO_LOG_ENTRIES);
    // Both damaged.
    let mut both = built.bytes.clone();
    both[HEADER_1 + 100] ^= 1;
    both[HEADER_2 + 100] ^= 1;
    assert_eq!(message(open(&both, KIND)), "both VHDX headers are damaged");
    // Version 2 headers are not valid.
    let version = edited(&built, true, |built| {
        for at in [HEADER_1, HEADER_2] {
            built.bytes[at + 66] = 2;
        }
    });
    assert_eq!(
        message(open(&version, KIND)),
        "both VHDX headers are damaged"
    );
}

#[test]
fn a_damaged_region_table_falls_back_to_its_copy() {
    let built = dynamic();
    let mut first_bad = built.bytes.clone();
    first_bad[REGION_1 + 40] ^= 0xFF;
    assert_eq!(logical(&first_bad), mbr_disk().bytes);
    let mut both = first_bad.clone();
    both[REGION_2 + 40] ^= 0xFF;
    assert_eq!(
        message(open(&both, KIND)),
        "both VHDX region tables are damaged"
    );
}

#[test]
fn malformed_vhdx_images_fail() {
    let built = dynamic();
    let present = built.blocks.iter().position(|at| *at != 0).unwrap();
    let entry = built.bat_entry(present);
    let set_entry = |value: u64| {
        edited(&built, false, move |built| {
            built.bytes[entry..entry + 8].copy_from_slice(&value.to_le_bytes());
        })
    };
    let len = built.bytes.len() as u64;
    let cases: Vec<(Vec<u8>, &str)> = vec![
        // A block past the end of the file.
        (
            set_entry(((len >> 20) << 20) | 6),
            "a disk image block lies outside the image",
        ),
        (
            set_entry(u64::MAX << 3 | 6),
            "a disk image block lies outside the image",
        ),
        // A block in the header section, the BAT or the metadata region.
        (
            set_entry(6),
            "a disk image block overlaps the image headers",
        ),
        (
            set_entry(((built.bat as u64 >> 20) << 20) | 6),
            "a disk image block overlaps the image headers",
        ),
        (
            set_entry(((built.metadata as u64 >> 20) << 20) | 6),
            "a disk image block overlaps the image headers",
        ),
        (
            set_entry(7),
            "a VHDX block is only partly present, which only differencing disks allow",
        ),
        (set_entry(4), "the VHDX block table is damaged"),
        // Block sizes.
        (
            edited(&built, false, |built| {
                let at = built.file_parameters;
                built.bytes[at..at + 4].copy_from_slice(&(3 * MIB as u32).to_le_bytes());
            }),
            "unsupported VHDX block size",
        ),
        (
            edited(&built, false, |built| {
                let at = built.file_parameters;
                built.bytes[at..at + 4].copy_from_slice(&(512 * 1024_u32).to_le_bytes());
            }),
            "unsupported VHDX block size",
        ),
        (
            edited(&built, false, |built| {
                let at = built.file_parameters + 16;
                built.bytes[at..at + 4].copy_from_slice(&1024_u32.to_le_bytes());
            }),
            "unsupported VHDX sector size",
        ),
        (
            edited(&built, false, |built| {
                let at = built.file_parameters + 8;
                built.bytes[at..at + 8].copy_from_slice(&(u64::MAX - 511).to_le_bytes());
            }),
            "unsupported VHDX disk size",
        ),
        // The disk needs more BAT entries than the region holds.
        (
            edited(&built, false, |built| {
                let at = built.file_parameters + 8;
                built.bytes[at..at + 8].copy_from_slice(&(1_u64 << 40).to_le_bytes());
            }),
            "the VHDX block table is smaller than the disk",
        ),
        // Regions outside the file or overlapping.
        (
            edited(&built, true, |built| {
                for at in [REGION_1, REGION_2] {
                    built.bytes[at + 16 + 16..at + 16 + 24]
                        .copy_from_slice(&(len - 4096).to_le_bytes());
                }
            }),
            "a VHDX region lies outside the image",
        ),
        (
            edited(&built, true, |built| {
                let metadata = built.metadata as u64;
                for at in [REGION_1, REGION_2] {
                    built.bytes[at + 16 + 16..at + 16 + 24]
                        .copy_from_slice(&metadata.to_le_bytes());
                }
            }),
            "the VHDX regions overlap",
        ),
        // An unknown required region or metadata item.
        (
            edited(&built, true, |built| {
                for at in [REGION_1, REGION_2] {
                    built.bytes[at + 48] ^= 0x55;
                }
            }),
            "the VHDX image uses an unsupported region",
        ),
        (
            edited(&built, false, |built| {
                built.bytes[built.metadata + 32] ^= 0x55;
            }),
            "the VHDX image uses unsupported metadata",
        ),
        // Metadata items outside the region.
        (
            edited(&built, false, |built| {
                let at = built.metadata + 32 + 16;
                built.bytes[at..at + 4].copy_from_slice(&(MIB as u32).to_le_bytes());
            }),
            "VHDX metadata lies outside its region",
        ),
        (
            edited(&built, false, |built| {
                built.bytes[built.metadata] = b'X';
            }),
            "the VHDX metadata table is damaged",
        ),
        (
            edited(&built, false, |built| {
                built.bytes[built.metadata + 10] = 2;
            }),
            "the VHDX metadata is incomplete",
        ),
        (built.bytes[..MIB / 2].to_vec(), "not a VHDX image"),
    ];
    for (bytes, expected) in cases {
        assert_eq!(message(open(&bytes, KIND)), expected);
    }
}

#[test]
fn dirty_vhdx_images_without_a_log_and_children_without_a_locator_are_refused() {
    let disk = mbr_disk().bytes;
    let child = builder::vhdx_with(
        &disk,
        &VhdxOptions {
            has_parent: true,
            ..VhdxOptions::default()
        },
    );
    // Differencing VHDX images open (`vhdx_diff_tests.rs`), but must have a
    // parent locator.
    assert_eq!(
        message(open(&child.bytes, KIND)),
        "the VHDX image has no parent locator"
    );
    let dirty = builder::vhdx_with(
        &disk,
        &VhdxOptions {
            dirty_log: true,
            ..VhdxOptions::default()
        },
    );
    // A log GUID with no valid log entries (see `vhdx_log_tests.rs` for logs).
    assert_eq!(message(open(&dirty.bytes, KIND)), NO_LOG_ENTRIES);
}

#[test]
fn huge_sparse_vhdx_images_open_reading_only_their_metadata() {
    let size = 100_u64 << 30;
    let built = builder::vhdx_with(
        &[],
        &VhdxOptions {
            size,
            block: 32 << 20,
            ..VhdxOptions::default()
        },
    );
    let bytes = built.bytes;
    assert!(bytes.len() <= 4 * MIB);
    let mut counting = Counting::new(&bytes);
    let disk = open_disk(&mut counting, bytes.len() as u64, KIND).unwrap();
    assert_eq!(disk.size, size);
    assert!(counting.read <= bytes.len() as u64, "{}", counting.read);
    let mut reader = disk.reader(Counting::new(&bytes));
    reader.seek(SeekFrom::Start(size - 4096)).unwrap();
    let mut buffer = [0xAA; 4096];
    reader.read_exact(&mut buffer).unwrap();
    assert!(buffer.iter().all(|byte| *byte == 0));
    assert_eq!(reader.get_ref().read, 0);
}

/// An image and the ranges worth corrupting in it: (offset, length).
type Fixture = (Vec<u8>, Vec<(usize, usize)>);

fn fixture() -> Fixture {
    static FIXTURE: std::sync::OnceLock<Fixture> = std::sync::OnceLock::new();
    FIXTURE.get_or_init(build_fixture).clone()
}

fn build_fixture() -> Fixture {
    let built = builder::vhdx(&mbr_disk().bytes, MIB as u32, false);
    let ranges = vec![
        (0, 16),
        (HEADER_1, 128),
        (HEADER_2, 128),
        (REGION_1, 80),
        (REGION_2, 80),
        (built.metadata, 160),
        (built.file_parameters, 24),
        (built.bat, 64),
    ];
    (built.bytes, ranges)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    #[test]
    fn corrupted_vhdx_images_never_panic(
        edits in prop::collection::vec(
            (any::<prop::sample::Index>(), any::<prop::sample::Index>(), any::<u8>()),
            1..24,
        ),
        fix in any::<bool>(),
        cut in prop::option::of(any::<prop::sample::Index>()),
    ) {
        let (mut bytes, ranges) = fixture();
        for (range, at, value) in edits {
            let (start, len) = ranges[range.index(ranges.len())];
            bytes[start + at.index(len)] = value;
        }
        if fix {
            for at in [HEADER_1, HEADER_2] {
                builder::fix_vhdx_checksum(&mut bytes, at, builder::HEADER_BYTES);
            }
            for at in [REGION_1, REGION_2] {
                builder::fix_vhdx_checksum(&mut bytes, at, builder::REGION_BYTES);
            }
        }
        if let Some(cut) = cut {
            bytes.truncate(cut.index(bytes.len()));
        }
        check_bounded(&bytes, KIND);
    }
}

#![allow(clippy::cast_possible_truncation)]

use std::io::Cursor;

use proptest::prelude::*;

use super::superblock::{INCOMPAT_64BIT, INCOMPAT_EXTENTS};
use super::*;
use crate::archive::fat::Region;
use crate::archive::vdisk::test_fixtures as fixtures;
use crate::archive::vdisk::{Category, FileSystem, Recognised, identify};

/// The ext2, ext3 and ext4 volumes of the `ext-mbr.img` fixture (at 1, 3 and
/// 6 MiB; 2, 3 and 3 MiB long) and its ext4 volume with inline data.
fn volumes() -> [Vec<u8>; 4] {
    let disk = fixtures::vdisk("ext-mbr.img");
    let mib = 1 << 20;
    let at = |start: usize, len: usize| disk[start * mib..(start + len) * mib].to_vec();
    [at(1, 2), at(3, 3), at(6, 3), at(9, 1)]
}

/// The volumes of the GPT disks `ext-features.img` (`meta_bg`, `bigalloc`,
/// `casefold`, `ea_inode`, block maps, `large_dir`, `mmp` and verity, 4 KiB
/// blocks, inline data, revision 0) and `ext-journal.img` (journals to
/// replay with `csum_v3`, `csum_v2` and without checksums).
fn feature_volumes() -> Vec<Vec<u8>> {
    let mut volumes = Vec::new();
    for name in ["ext-features.img", "ext-journal.img"] {
        let disk = fixtures::vdisk(name);
        for entry in disk[1024..1024 + 128 * 128].as_chunks::<128>().0 {
            if entry[..16].iter().all(|byte| *byte == 0) {
                continue;
            }
            let first = u64::from_le_bytes(entry[32..40].try_into().unwrap()) as usize;
            let last = u64::from_le_bytes(entry[40..48].try_into().unwrap()) as usize;
            volumes.push(disk[first * 512..(last + 1) * 512].to_vec());
        }
    }
    volumes
}

fn limits() -> ScanLimits {
    ScanLimits {
        max_entries: 1000,
        max_depth: 32,
    }
}

/// Opens `data` as a volume of `len` bytes (shorter data: reads past it fail).
fn open_as(data: &[u8], len: u64) -> Result<Arc<dyn VolumeFs>, DiskError> {
    ExtDriver.open(&mut Cursor::new(data), len)
}

fn open(volume: &[u8]) -> Result<Arc<dyn VolumeFs>, DiskError> {
    open_as(volume, volume.len() as u64)
}

fn scan(
    fs: &dyn VolumeFs,
    volume: &[u8],
    limits: ScanLimits,
) -> Result<Vec<VolumeEntry>, DiskError> {
    let mut entries = Vec::new();
    fs.scan(
        &mut Cursor::new(volume),
        limits,
        &CancelToken::default(),
        &mut |entry| {
            entries.push(entry);
            Ok(())
        },
    )?;
    Ok(entries)
}

fn reason(error: DiskError) -> String {
    match error {
        DiskError::Invalid(reason) | DiskError::Unsupported(reason) => reason.into_owned(),
        DiskError::Refused(refusal) => refusal.message,
        other => panic!("expected a reason, got {other:?}"),
    }
}

/// A volume whose superblock (1 MiB, 1 KiB blocks) passes the checks.
fn superblock() -> Vec<u8> {
    let mut volume = vec![0_u8; 4096];
    let sb = &mut volume[1024..2048];
    sb[0x00..0x04].copy_from_slice(&256_u32.to_le_bytes());
    sb[0x04..0x08].copy_from_slice(&1024_u32.to_le_bytes());
    sb[0x14..0x18].copy_from_slice(&1_u32.to_le_bytes());
    sb[0x20..0x24].copy_from_slice(&8192_u32.to_le_bytes());
    sb[0x28..0x2C].copy_from_slice(&256_u32.to_le_bytes());
    sb[0x38..0x3A].copy_from_slice(&0xEF53_u16.to_le_bytes());
    sb[0x4C..0x50].copy_from_slice(&1_u32.to_le_bytes());
    sb[0x54..0x58].copy_from_slice(&11_u32.to_le_bytes());
    sb[0x58..0x5A].copy_from_slice(&256_u16.to_le_bytes());
    sb[0x60..0x64].copy_from_slice(&(INCOMPAT_FILETYPE | INCOMPAT_EXTENTS).to_le_bytes());
    volume
}

fn check(volume: &[u8], len: u64) -> Result<(), String> {
    check_superblock(&volume[1024..2048], len).map_err(reason)
}

#[test]
fn ext_volumes_are_named_by_their_features() {
    let [ext2, ext3, ext4, inline] = volumes();
    for (volume, name) in [
        (ext2, "ext2"),
        (ext3, "ext3"),
        (ext4, "ext4"),
        (inline, "ext4"),
    ] {
        let len = volume.len() as u64;
        assert_eq!(
            identify(&mut Cursor::new(volume), Region::whole(len)).unwrap(),
            FileSystem::Readable {
                driver: &ExtDriver,
                name
            }
        );
    }
    assert_eq!(Recognised::Ext3.name(), "ext3");
}

#[test]
fn superblocks_that_do_not_fit_their_volume_are_refused() {
    let good = superblock();
    assert_eq!(check(&good, 1 << 20), Ok(()));
    // Larger than the volume, or past 2^32 blocks.
    assert!(
        check(&good, 1023 << 10)
            .unwrap_err()
            .contains("larger than its volume")
    );
    let mut huge = good.clone();
    huge[1024 + 0x150..1024 + 0x154].copy_from_slice(&1_u32.to_le_bytes());
    assert!(
        check(&huge, 1 << 20)
            .unwrap_err()
            .contains("larger than its volume")
    );
    for (at, value, expected) in [
        (0x18, 7_u32, "block size"),
        (0x20, 0, "block group geometry"),
        (0x28, 0, "block group geometry"),
        (0x28, 8193, "block group geometry"),
        (0x58, 100, "inode size"),
        (0x58, 2048, "inode size"),
    ] {
        let mut volume = good.clone();
        let field = if at == 0x58 { 2 } else { 4 };
        volume[1024 + at..1024 + at + field].copy_from_slice(&value.to_le_bytes()[..field]);
        assert!(
            check(&volume, 1 << 20).unwrap_err().contains(expected),
            "{at:#x} = {value}"
        );
    }
    // Descriptors of an odd size, or more groups than the reader keeps.
    let descriptor_size = |size: u16, blocks_per_group: u32| {
        let mut volume = good.clone();
        volume[1024 + 0x60] |= INCOMPAT_64BIT as u8;
        volume[1024 + 0xFE..1024 + 0x100].copy_from_slice(&size.to_le_bytes());
        volume[1024 + 0x20..1024 + 0x24].copy_from_slice(&blocks_per_group.to_le_bytes());
        volume
    };
    assert_eq!(check(&descriptor_size(64, 8192), 1 << 20), Ok(()));
    let mut many = good.clone();
    many[1024 + 0x04..1024 + 0x08].copy_from_slice(&(1_u32 << 30).to_le_bytes());
    many[1024 + 0x20..1024 + 0x24].copy_from_slice(&256_u32.to_le_bytes());
    for (volume, len) in [(descriptor_size(48, 8192), 1 << 20), (many, 1 << 40)] {
        assert!(
            check(&volume, len)
                .unwrap_err()
                .contains("block group table")
        );
    }
    let mut missing = good;
    missing[1024 + 0x38] = 0;
    assert!(check(&missing, 1 << 20).unwrap_err().contains("missing"));
}

#[test]
fn unsupported_features_are_named() {
    let good = superblock();
    let with = |incompat: u32| {
        let mut volume = good.clone();
        volume[1024 + 0x60..1024 + 0x64].copy_from_slice(&incompat.to_le_bytes());
        check(&volume, 1 << 20)
    };
    let base = INCOMPAT_FILETYPE | INCOMPAT_EXTENTS;
    // Everything the ext tools enable is read: recovery, meta_bg, mmp,
    // flex_bg, ea_inode, csum_seed, large_dir, inline_data, encrypt,
    // casefold.
    assert_eq!(with(base | 0x4 | 0x10 | 0x100 | 0x200 | 0x400), Ok(()));
    assert_eq!(
        with(base | 0x2000 | 0x4000 | 0x8000 | 0x1_0000 | 0x2_0000),
        Ok(())
    );
    assert_eq!(
        with(base | 0x1000 | 0x1).unwrap_err(),
        "this ext4 volume uses features that are not supported: compression, dirdata"
    );
    assert_eq!(
        with(base | 0x40_0000).unwrap_err(),
        "this ext4 volume uses features that are not supported: 0x400000"
    );
    // Folders without file types and revision 0 are read too.
    assert_eq!(with(INCOMPAT_EXTENTS), Ok(()));
    let mut revision_0 = good.clone();
    revision_0[1024 + 0x4C] = 0;
    assert_eq!(check(&revision_0, 1 << 20), Ok(()));
    // An inode count past the groups' inodes.
    let mut inodes = good;
    inodes[1024..1028].copy_from_slice(&9000_u32.to_le_bytes());
    assert!(check(&inodes, 1 << 20).unwrap_err().contains("inode count"));
}

#[test]
fn superblock_checksums_are_verified() {
    let mut good = superblock();
    good[1024 + 0x65] |= 0x04; // metadata_csum (0x400)
    good[1024 + 0x175] = 1;
    let sum = checksum::crc32c(!0, &good[1024..1024 + 0x3FC]);
    good[1024 + 0x3FC..1024 + 0x400].copy_from_slice(&sum.to_le_bytes());
    assert_eq!(check(&good, 1 << 20), Ok(()));
    let mut bad = good.clone();
    bad[1024 + 0x78] ^= 1;
    let error = check_superblock(&bad[1024..2048], 1 << 20).unwrap_err();
    let DiskError::Refused(refusal) = error else {
        panic!("{error:?}")
    };
    assert_eq!(refusal.category, Category::Damaged);
    assert_eq!(
        refusal.message,
        "the checksum of the ext superblock in block 1 does not match"
    );
    let mut other = good;
    other[1024 + 0x175] = 2;
    assert!(
        check(&other, 1 << 20)
            .unwrap_err()
            .contains("checksum type")
    );
}

#[test]
fn scans_report_parents_first_and_files_read_back() {
    let [ext2, ext3, ext4, inline] = volumes();
    for volume in [ext2, ext3, ext4, inline] {
        let fs = open(&volume).unwrap();
        let entries = scan(fs.as_ref(), &volume, limits()).unwrap();
        let mut seen = std::collections::HashSet::new();
        for entry in &entries {
            if let Some((parent, _)) = entry.path.rsplit_once('/') {
                assert!(seen.contains(parent), "{} before its folder", entry.path);
            }
            seen.insert(entry.path.clone());
        }
        let find = |path: &str| entries.iter().find(|entry| entry.path == path).unwrap();
        let readme = find("readme.txt");
        let mut data = Vec::new();
        fs.open_file(Box::new(Cursor::new(&volume[..])), readme.file, readme.size)
            .unwrap()
            .read_to_end(&mut data)
            .unwrap();
        assert_eq!(data, b"hello from mkfs.ext4\n");
        // Two interleaved streams of the same file, read in small pieces.
        let numbers = find("nested/numbers.txt");
        let open_numbers = || {
            fs.open_file(
                Box::new(Cursor::new(&volume[..])),
                numbers.file,
                numbers.size,
            )
            .unwrap()
        };
        let (mut first, mut second) = (open_numbers(), open_numbers());
        let (mut a, mut b) = (Vec::new(), Vec::new());
        let mut buffer = [0; 1000];
        loop {
            let count = first.read(&mut buffer).unwrap();
            a.extend_from_slice(&buffer[..count]);
            let other = second.read(&mut buffer[..333]).unwrap();
            b.extend_from_slice(&buffer[..other]);
            if count == 0 && other == 0 {
                break;
            }
        }
        assert_eq!(a.len() as u64, numbers.size);
        assert_eq!(a, b);
        assert!(a.starts_with(b"00001 ...."));
        // References that no scan made fail cleanly.
        for unknown in [(1 << 40, 0), (99_999, 0), (2, 0), (numbers.file.offset, 1)] {
            let unknown = FileRef {
                offset: unknown.0,
                aux: unknown.1,
            };
            let error = fs
                .open_file(Box::new(Cursor::new(&volume[..])), unknown, 10)
                .and_then(|mut reader| reader.read(&mut buffer))
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        }
    }
}

#[test]
fn scans_honour_limits_and_cancel() {
    let [_, _, ext4, _] = volumes();
    let fs = open(&ext4).unwrap();
    let deep = ScanLimits {
        max_entries: 1000,
        max_depth: 2,
    };
    assert!(reason(scan(fs.as_ref(), &ext4, deep).unwrap_err()).contains("nested too deeply"));
    // Records looked at are bounded by the entry limit.
    let few = ScanLimits {
        max_entries: 2,
        max_depth: 32,
    };
    assert!(reason(scan(fs.as_ref(), &ext4, few).unwrap_err()).contains("entry limit"));
    // An error of the visitor stops the scan and is returned.
    let mut count = 0;
    let error = fs
        .scan(
            &mut Cursor::new(&ext4[..]),
            limits(),
            &CancelToken::default(),
            &mut |_| {
                count += 1;
                Err(invalid("enough"))
            },
        )
        .unwrap_err();
    assert_eq!(reason(error), "enough");
    assert_eq!(count, 1);
    let cancel = CancelToken::default();
    cancel.cancel();
    assert!(matches!(
        fs.scan(&mut Cursor::new(&ext4[..]), limits(), &cancel, &mut |_| Ok(
            ()
        )),
        Err(DiskError::Cancelled)
    ));
    // The volume still works afterwards.
    assert!(scan(fs.as_ref(), &ext4, limits()).unwrap().len() > 10);
}

#[test]
fn volumes_that_cannot_be_read_fail_cleanly() {
    let [_, _, ext4, _] = volumes();
    // Cut: the file system is larger than the volume.
    let cut = &ext4[..ext4.len() / 2];
    assert!(reason(open(cut).unwrap_err()).contains("larger than its volume"));
    // A volume whose data ends early: an I/O error, not a crash.
    let fs = open(&ext4).unwrap();
    let error = fs
        .scan(
            &mut Cursor::new(&ext4[..4096]),
            limits(),
            &CancelToken::default(),
            &mut |_| Ok(()),
        )
        .unwrap_err();
    assert!(matches!(error, DiskError::Io(_)), "{error:?}");
}

/// Opens, scans and reads every file of a damaged volume (`data`, declared
/// `len` bytes long), and reads the extended attributes of each: errors are
/// fine, a panic or a hang is not.
fn exercise(data: &[u8], len: u64) -> Result<(), TestCaseError> {
    let Ok(fs) = open_as(data, len) else {
        return Ok(());
    };
    let mut entries = Vec::new();
    let limits = ScanLimits {
        max_entries: 2000,
        max_depth: 64,
    };
    let _ = fs.scan(
        &mut Cursor::new(data),
        limits,
        &CancelToken::default(),
        &mut |entry| {
            entries.push(entry);
            Ok(())
        },
    );
    for entry in entries
        .iter()
        .filter(|entry| entry.kind == VolumeEntryKind::File)
    {
        let _ = fs.extended(&mut Cursor::new(data), entry.file);
        let size = entry.size.min(4 << 20);
        if let Ok(reader) = fs.open_file(Box::new(Cursor::new(data)), entry.file, size) {
            let mut read = Vec::new();
            if reader.take(size).read_to_end(&mut read).is_ok() {
                prop_assert!(read.len() as u64 <= size);
            }
        }
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 96, ..ProptestConfig::default() })]

    /// Random byte flips in the metadata of the ext2, ext3, ext4 and inline
    /// data volumes (superblock, group descriptors, bitmaps, inode tables,
    /// folders, extent trees and block maps, the journal) never panic and
    /// never hang.
    #[test]
    fn damaged_volumes_never_panic(
        which in 0_usize..4,
        flips in prop::collection::vec((1024_usize..400 * 1024, any::<u8>()), 1..40),
    ) {
        let mut volume = volumes()[which].clone();
        for (at, value) in flips {
            volume[at] ^= value | 1;
        }
        exercise(&volume, volume.len() as u64)?;
    }

    /// Random byte flips anywhere in the volumes with newer features (flex
    /// and meta block groups, clusters, htree folders, extended attribute
    /// blocks and inodes, inline folders, journals to replay) never panic
    /// and never hang.
    #[test]
    fn damaged_feature_volumes_never_panic(
        which in 0_usize..13,
        flips in prop::collection::vec((1024_usize..usize::MAX, any::<u8>()), 1..40),
    ) {
        let mut volume = feature_volumes().swap_remove(which);
        // Most metadata is in the first 2 MiB; the rest of a flip's range
        // falls anywhere in the volume.
        let len = volume.len();
        for (at, value) in flips {
            let at = if at % 2 == 0 { at % (2 << 20).min(len) } else { at % len };
            volume[at.max(1024)] ^= value | 1;
        }
        exercise(&volume, volume.len() as u64)?;
    }

    /// Volumes whose data ends early (reads past the end fail) never panic.
    #[test]
    fn truncated_volumes_never_panic(which in 0_usize..4, keep in 0_usize..(3 << 20)) {
        let volume = volumes()[which].clone();
        let keep = keep.min(volume.len());
        exercise(&volume[..keep], volume.len() as u64)?;
    }
}

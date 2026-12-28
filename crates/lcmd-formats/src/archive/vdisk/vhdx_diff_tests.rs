#![allow(clippy::cast_possible_truncation)]

//! Differencing VHDX images: the parent locator, block states, reads through
//! a chain (whole blocks and single sectors from the parent), a child with a
//! log, writes that copy the parent's bytes first, interrupted writes, the
//! refusals of the parent chain, and corrupted locators, BATs and sector
//! bitmaps. The children are built by `vhdx_vmdk_builder.rs` (no tool in the
//! dev container writes them).
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use proptest::prelude::*;

use super::super::container::ContainerKind;
use super::super::device::{
    ChainEntry, Disk, DiskWriter, ImageFile, ParentDisk, ParentImage, PartitionDevice,
};
use super::super::diagnosis::{Category, ParentProblem, Refusal};
use super::super::filesystem::{FsDriver, ScanLimits};
use super::super::parent::{Resolved, assemble, child_of, resolve};
use super::super::test_fixtures as fixtures;
use super::super::vm_builder::{
    self as builder, BuiltVhdxChild, LogEntry, LogWrite, VhdxParent, set_vhdx_data_write_guid,
    vhdx_append_log_region, vhdx_data_write_guid, vhdx_differencing, vhdx_guid_text, vhdx_log,
};
use super::super::{CONTAINERS, DiskError, DiskImage, FILE_SYSTEMS, Volume};
use super::*;
use crate::archive::fat::write::{FatWriteError, FatWriter, UnsafeVolume};
use crate::archive::fat::{FatError, FatVolume, Limits, Region};
use crate::archive::writable::FileWrite;
use crate::vfs::{CancelToken, ReadSeek};

const KIND: ContainerKind = ContainerKind::VHDX;
const MB: usize = 1 << 20;
/// The base of the chains: `gpt-fat.img` (4 MiB, FAT12 at 1 MiB to 3 MiB)
/// as a dynamic VHDX made by qemu-img.
const BASE: &str = "gpt-fat-dynamic.vhdx";

/// A stand-in parent for children whose parent is not read (its
/// `DataWriteGuid`: zeros).
fn no_parent() -> Vec<u8> {
    vec![0; 0x3_0000]
}

fn open_bytes(bytes: &[u8]) -> Result<Disk, DiskError> {
    open(&mut Cursor::new(bytes), bytes.len() as u64)
}

fn id(byte: u8) -> [u8; 16] {
    [byte; 16]
}

fn sectors(count: usize, byte: u8) -> Vec<u8> {
    vec![byte; count * 512]
}

/// A parent image in memory.
#[derive(Debug)]
struct MemImage(Vec<u8>);

impl ParentImage for MemImage {
    fn open(&self) -> io::Result<Box<dyn ReadSeek + Send>> {
        Ok(Box::new(Cursor::new(self.0.clone())))
    }
}

/// `disk` with the image `parent` (whose disk is `parent_disk`, with its
/// own parent if it has one) as its parent.
fn with_parent(disk: Disk, parent: &[u8], parent_disk: Disk) -> Disk {
    disk.with_parent(ParentDisk {
        disk: Arc::new(parent_disk),
        image: Arc::new(MemImage(parent.to_vec())),
        entry: Arc::new(ChainEntry {
            format: "VHDX disk image",
            kind: "archive/vhdx",
            path: PathBuf::from("parent.vhdx"),
            file_size: parent.len() as u64,
            disk_size: 0,
            identity: None,
        }),
    })
}

/// The logical bytes of `disk` read from `image`.
fn logical(disk: &Disk, image: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    disk.reader(Cursor::new(image.to_vec()))
        .read_to_end(&mut bytes)
        .unwrap();
    bytes
}

/// The logical bytes of the base fixture.
fn base_logical(base: &[u8]) -> Vec<u8> {
    logical(&open_bytes(base).unwrap(), base)
}

/// `base` with the sectors of each level of `writes` written over it.
fn flattened(base: &[u8], writes: &[&[(usize, Vec<u8>)]]) -> Vec<u8> {
    let mut disk = base.to_vec();
    for level in writes {
        for (at, data) in *level {
            disk[*at..at + data.len()].copy_from_slice(data);
        }
    }
    disk
}

/// The writes of a middle image: sectors here and there in blocks 0, 2 and
/// 3 (outside the GPT and the files of the FAT volume), held in part.
fn mid_writes() -> Vec<(usize, Vec<u8>)> {
    vec![
        (0x8_0000, sectors(3, 0xB1)),
        (0x8_0000 + 7 * 512, sectors(1, 0xB2)),
        (0x24_0000, sectors(16, 0xB3)),
        (0x38_0000, sectors(1, 0xB4)),
    ]
}

/// The writes of a top image over the middle one (whose disk is `mid`):
/// over the middle's sectors in part (block 0), in a block the middle holds
/// in part (block 2), and the whole of block 3 (fully present: the middle's
/// bytes with its first sector changed).
fn top_writes(mid: &[u8]) -> Vec<(usize, Vec<u8>)> {
    let mut whole = mid[3 * MB..4 * MB].to_vec();
    whole[..512].fill(0xC4);
    vec![
        (0x8_0000 + 512, sectors(1, 0xC1)),
        (0x8_0000 + 9 * 512, sectors(2, 0xC2)),
        (0x28_0000, sectors(4, 0xC3)),
        (3 * MB, whole),
    ]
}

/// A two-level chain over the VHDX `base`: the middle and top images, the
/// disk of the top with its chain, and its expected bytes.
fn chain_over(base: &[u8]) -> (BuiltVhdxChild, BuiltVhdxChild, Disk, Vec<u8>) {
    let base_disk = open_bytes(base).unwrap();
    let size = base_disk.size;
    let base_bytes = logical(&base_disk, base);
    let mid = vhdx_differencing(
        size,
        MB as u32,
        id(0x22),
        &VhdxParent::of(base, "base.vhdx"),
        &mid_writes(),
        &[],
    );
    let mid_bytes = flattened(&base_bytes, &[&mid_writes()]);
    let top_writes = top_writes(&mid_bytes);
    let top = vhdx_differencing(
        size,
        MB as u32,
        id(0x33),
        &VhdxParent::of(mid.bytes(), "mid.vhdx"),
        &top_writes,
        &[],
    );
    let mid_disk = with_parent(open_bytes(mid.bytes()).unwrap(), base, base_disk);
    let top_disk = with_parent(open_bytes(top.bytes()).unwrap(), mid.bytes(), mid_disk);
    let expected = flattened(&mid_bytes, &[&top_writes]);
    (mid, top, top_disk, expected)
}

/// The BAT entry of payload block `index` of `child` as it is in `bytes`.
fn payload_entry(child: &BuiltVhdxChild, bytes: &[u8], index: usize) -> u64 {
    let at = child.built.bat_entry(index);
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

#[test]
fn differencing_vhdx_disks_name_their_parent() {
    let base = fixtures::vdisk(BASE);
    let linkage = vhdx_data_write_guid(&base);
    let parent = VhdxParent {
        locator_type: builder::VHDX_LOCATOR_TYPE.to_owned(),
        entries: vec![
            (
                "absolute_win32_path".into(),
                "\\\\?\\D:\\VMs\\Disks\\base.vhdx".into(),
            ),
            ("relative_path".into(), "..\\Disks\\base.vhdx".into()),
            ("parent_linkage".into(), vhdx_guid_text(&linkage)),
            (
                "volume_path".into(),
                "\\\\?\\Volume{26a21bda-a627-11d7-9931-806e6f6e6963}\\VMs\\base.vhdx".into(),
            ),
            // Other keys are left out.
            ("parent_linkage2".into(), vhdx_guid_text(&id(5))),
            ("other_key".into(), "/srv/elsewhere.vhdx".into()),
        ],
    };
    let child = vhdx_differencing(4 << 20, MB as u32, id(9), &parent, &[], &[]);
    let disk = open_bytes(child.bytes()).unwrap();
    let link = disk.parent_link().unwrap();
    // In the specification's order: relative, volume (its file name), absolute.
    assert_eq!(
        link.paths,
        [
            "..\\Disks\\base.vhdx",
            "base.vhdx",
            "D:\\VMs\\Disks\\base.vhdx"
        ]
    );
    assert_eq!(
        link.identities,
        [
            Identity::new("DataWriteGuid", guid_text(&linkage)),
            Identity::new("DataWriteGuid", guid_text(&id(5)))
        ]
    );
    assert_eq!(link.format, Some(ContainerKind::VHDX));
    // Every VHDX is identified by the DataWriteGuid of its current header.
    assert_eq!(
        disk.identities(),
        [Identity::new("DataWriteGuid", guid_text(&id(9)))]
    );
    assert_eq!(
        open_bytes(&base).unwrap().identities(),
        [Identity::new("DataWriteGuid", guid_text(&linkage))]
    );
    // The preview names the parent.
    let info = info(&mut Cursor::new(child.bytes()), child.bytes().len() as u64);
    assert_eq!(info.parent.as_deref(), Some("base.vhdx"));
    assert!(info.notes.contains(&"Differencing (has a parent)"));
}

#[test]
fn locator_values_are_parsed_strictly() {
    assert_eq!(
        guid_value("{83ed0ec3-24c8-49a6-a959-5e4bf1288bfb}").as_deref(),
        Some("83ED0EC3-24C8-49A6-A959-5E4BF1288BFB")
    );
    assert_eq!(
        guid_value("83ED0EC3-24C8-49A6-A959-5E4BF1288BFB").as_deref(),
        Some("83ED0EC3-24C8-49A6-A959-5E4BF1288BFB")
    );
    for bad in [
        "",
        "{}",
        "{83ed0ec3-24c8-49a6-a959-5e4bf1288bf}",
        "{83ed0ec3-24c8-49a6-a959-5e4bf1288bfbb}",
        "{83ed0ec324c8-49a6-a959-5e4bf1288bfb0}",
        "{83ed0ec3-24c8-49a6-a959-5e4bf1288bfg}",
        "{83ed0ec3-24c8-49a6-a959-5e4bf1288bfb",
        "{+3ed0ec3-24c8-49a6-a959-5e4bf1288bfb}",
    ] {
        assert_eq!(guid_value(bad), None, "{bad}");
    }
    assert_eq!(win32_path("\\\\?\\d:\\a\\b.vhdx"), "d:\\a\\b.vhdx");
    assert_eq!(
        win32_path("\\\\?\\UNC\\server\\share\\b.vhdx"),
        "\\\\server\\share\\b.vhdx"
    );
    assert_eq!(win32_path("C:\\b.vhdx"), "C:\\b.vhdx");
    assert_eq!(win32_path("\\\\?\\é"), "é");
    assert_eq!(
        file_name("\\\\?\\Volume{x}\\a\\b.vhdx").as_deref(),
        Some("b.vhdx")
    );
    assert_eq!(file_name("\\\\?\\Volume{x}\\"), None);
    // Sector runs: bit 0 of byte 0 is the first sector.
    let bits = [0b0000_0110_u8, 0xFF, 0xFF, 0];
    assert_eq!(sector_run(&bits, 0, 32 * 512, 512), (512, false));
    assert_eq!(
        sector_run(&bits, 512 + 7, 32 * 512, 512),
        (2 * 512 - 7, true)
    );
    assert_eq!(sector_run(&bits, 3 * 512, 32 * 512, 512), (5 * 512, false));
    assert_eq!(sector_run(&bits, 8 * 512, 32 * 512, 512), (16 * 512, true));
    assert_eq!(
        sector_run(&bits, 30 * 4096, 32 * 4096, 4096),
        (2 * 4096, false)
    );
}

/// The item of a parent locator with `count` entries at `entries`
/// (key offset, value offset, key length, value length) over `tail`.
fn raw_locator(kind: &str, count: u16, entries: &[(u32, u32, u16, u16)], tail: &[u8]) -> Vec<u8> {
    let mut item = vec![0; 20];
    item[..16].copy_from_slice(&VhdxParent::of(&no_parent(), "x").item()[..16]);
    if kind != builder::VHDX_LOCATOR_TYPE {
        item[..16].copy_from_slice(&[0xAB; 16]);
    }
    item[18..20].copy_from_slice(&count.to_le_bytes());
    for (key, value, key_len, value_len) in entries {
        item.extend_from_slice(&key.to_le_bytes());
        item.extend_from_slice(&value.to_le_bytes());
        item.extend_from_slice(&key_len.to_le_bytes());
        item.extend_from_slice(&value_len.to_le_bytes());
    }
    item.extend_from_slice(tail);
    item
}

fn utf16(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

#[test]
fn malformed_parent_locators_are_refused() {
    let linkage = "{83ed0ec3-24c8-49a6-a959-5e4bf1288bfb}";
    let good = VhdxParent {
        locator_type: builder::VHDX_LOCATOR_TYPE.to_owned(),
        entries: vec![
            ("parent_linkage".into(), linkage.into()),
            ("relative_path".into(), "base.vhdx".into()),
        ],
    };
    let link = parent_link(&good.item()).unwrap();
    assert_eq!(link.paths, ["base.vhdx"]);
    let message = |item: &[u8]| parent_link(item).map(|_| ()).unwrap_err().to_string();
    // Too short, too many entries for the item, entries outside it.
    assert_eq!(message(&[0; 19]), "the VHDX parent locator is damaged");
    let mut many = good.item();
    many[18..20].copy_from_slice(&200_u16.to_le_bytes());
    assert_eq!(message(&many), "the VHDX parent locator is damaged");
    let mut huge = good.item();
    huge[18..20].copy_from_slice(&u16::MAX.to_le_bytes());
    assert_eq!(message(&huge), "the VHDX parent locator is damaged");
    let key = utf16("parent_linkage");
    let value = utf16(linkage);
    let key_len = u16::try_from(key.len()).unwrap();
    let value_len = u16::try_from(value.len()).unwrap();
    let tail: Vec<u8> = [key.clone(), value.clone()].concat();
    let value_at = 32 + u32::from(key_len);
    for entry in [
        (0, value_at, key_len, value_len),
        (32, 0, key_len, value_len),
        (32, value_at, 0, value_len),
        (32, value_at, key_len, 0),
        (32, value_at, key_len, value_len + 2),
        (u32::MAX, value_at, key_len, value_len),
        (32, u32::MAX - 1, key_len, value_len),
    ] {
        let item = raw_locator(builder::VHDX_LOCATOR_TYPE, 1, &[entry], &tail);
        assert_eq!(
            message(&item),
            "the VHDX parent locator is damaged",
            "{entry:?}"
        );
    }
    let item = raw_locator(
        builder::VHDX_LOCATOR_TYPE,
        1,
        &[(32, value_at, key_len, value_len)],
        &tail,
    );
    parent_link(&item).unwrap();
    // Keys are unique.
    let mut twice = good.clone();
    twice
        .entries
        .push(("relative_path".into(), "other.vhdx".into()));
    assert_eq!(message(&twice.item()), "the VHDX parent locator is damaged");
    // parent_linkage is required and must be a GUID.
    for linkage in [
        None,
        Some("83ed0ec3"),
        Some("{83ed0ec3-24c8-49a6-a959-5e4bf1288bfb"),
    ] {
        let mut parent = good.clone();
        parent.entries.retain(|(key, _)| key != "parent_linkage");
        parent
            .entries
            .extend(linkage.map(|value| ("parent_linkage".into(), value.into())));
        assert_eq!(
            message(&parent.item()),
            "the VHDX parent locator does not identify the parent image",
            "{linkage:?}"
        );
    }
    // Text that is not text is left out: an odd length, a NUL inside,
    // invalid UTF-16; NULs at the end are not part of it.
    let path_key = utf16("relative_path");
    for (path, expected) in [
        (vec![b'a', 0, b'b'], None),
        (utf16("a\0b.vhdx"), None),
        (vec![0x00, 0xD8, b'a', 0], None),
        (utf16("b.vhdx\0\0"), Some("b.vhdx")),
    ] {
        let tail: Vec<u8> = [key.clone(), value.clone(), path_key.clone(), path.clone()].concat();
        let item = raw_locator(
            builder::VHDX_LOCATOR_TYPE,
            2,
            &[
                (44, 44 + u32::from(key_len), key_len, value_len),
                (
                    44 + u32::from(key_len) + u32::from(value_len),
                    44 + u32::from(key_len)
                        + u32::from(value_len)
                        + u32::try_from(path_key.len()).unwrap(),
                    u16::try_from(path_key.len()).unwrap(),
                    u16::try_from(path.len()).unwrap(),
                ),
            ],
            &tail,
        );
        let link = parent_link(&item).unwrap();
        assert_eq!(link.paths, expected.into_iter().collect::<Vec<_>>());
    }
    // Another locator type: a refusal that names it.
    let other = raw_locator("other", 0, &[], &[]);
    match parent_link(&other) {
        Err(DiskError::Refused(refusal)) => {
            assert_eq!(refusal.category, Category::Features);
            assert_eq!(refusal.items[0].name, "LocatorType");
            assert_eq!(
                refusal.items[0].value.as_deref(),
                Some("ABABABAB-ABAB-ABAB-ABAB-ABABABABABAB")
            );
        }
        other => panic!("{other:?}"),
    }
    // In an image: a locator outside the metadata region, none at all.
    let child = vhdx_differencing(4 << 20, MB as u32, id(9), &good, &[], &[]);
    let entry = child.built.metadata + 32 + 3 * 32;
    let mut outside = child.bytes().to_vec();
    outside[entry + 20..entry + 24].copy_from_slice(&(MB as u32).to_le_bytes());
    assert_eq!(
        open_bytes(&outside).unwrap_err().to_string(),
        "VHDX metadata lies outside its region"
    );
    let mut none = child.bytes().to_vec();
    none[child.built.metadata + 10] = 3;
    assert_eq!(
        open_bytes(&none).unwrap_err().to_string(),
        "the VHDX image has no parent locator"
    );
    let mut wrong_type = child.bytes().to_vec();
    wrong_type[child.locator] ^= 1;
    assert!(matches!(
        open_bytes(&wrong_type),
        Err(DiskError::Refused(_))
    ));
}

#[test]
fn block_states_read_as_the_specification_says() {
    // A parent of 8 MiB of 0x5A; the child's blocks: 0 NOT_PRESENT, 1 ZERO,
    // 2 UNDEFINED, 3 UNMAPPED, 4 fully present, 5 and 7 partly present (7
    // in its last sector only).
    let size = 8 * MB;
    let parent = vec![0x5A; size];
    let whole: Vec<u8> = (0..MB).map(|i| u8::try_from(i % 251).unwrap()).collect();
    let writes = vec![
        (4 * MB, whole.clone()),
        (5 * MB + 512, sectors(2, 0x11)),
        (5 * MB + 4096, sectors(9, 0x12)),
        (size - 512, sectors(1, 0x13)),
    ];
    let child = vhdx_differencing(
        size as u64,
        MB as u32,
        id(1),
        &VhdxParent::of(&no_parent(), "parent.vhdx"),
        &writes,
        &[(1, ZERO), (2, UNDEFINED), (3, UNMAPPED)],
    );
    assert_eq!(payload_entry(&child, child.bytes(), 4) & 7, FULLY_PRESENT);
    assert_eq!(
        payload_entry(&child, child.bytes(), 5) & 7,
        PARTIALLY_PRESENT
    );
    let disk = with_parent(
        open_bytes(child.bytes()).unwrap(),
        &parent,
        Disk::raw(size as u64),
    );
    let mut expected = flattened(&parent, &[&writes]);
    expected[MB..4 * MB].fill(0);
    assert_eq!(logical(&disk, child.bytes()), expected);
    // The extents: the parent, zeros, the image, runs of sectors.
    let mut mem = Mem::new(child.bytes().to_vec());
    let mut files = super::super::device::OneFile(&mut mem);
    let map = disk.map();
    let extent =
        |offset: usize, files: &mut dyn FileAccess| map.extent(offset as u64, files).unwrap();
    assert_eq!(extent(100, &mut files).backing, Backing::Parent);
    for block in 1..4 {
        assert_eq!(extent(block * MB, &mut files).backing, Backing::Zero);
    }
    assert!(matches!(
        extent(4 * MB, &mut files).backing,
        Backing::Image { .. }
    ));
    assert_eq!(
        extent(5 * MB, &mut files),
        Extent {
            len: 512,
            backing: Backing::Parent
        }
    );
    assert_eq!(extent(5 * MB + 512, &mut files).len, 1024);
    assert_eq!(extent(5 * MB + 1024, &mut files).len, 512);
    // Without its sector bitmap block, a partly present block is damaged.
    let mut no_bitmap = child.bytes().to_vec();
    let at = child.bitmap_entry(0);
    no_bitmap[at..at + 8].fill(0);
    assert_eq!(
        open_bytes(&no_bitmap).unwrap_err().to_string(),
        "a partly present VHDX block has no sector bitmap"
    );
    // A sector bitmap block over a payload block, or in the headers.
    let mut over = child.bytes().to_vec();
    let block_mb = (child.built.blocks[4] / MB) as u64;
    over[at..at + 8].copy_from_slice(&((block_mb << 20) | SB_PRESENT).to_le_bytes());
    assert_eq!(
        open_bytes(&over).unwrap_err().to_string(),
        "a VHDX sector bitmap block overlaps another block"
    );
    let mut headers = child.bytes().to_vec();
    headers[at..at + 8].copy_from_slice(&SB_PRESENT.to_le_bytes());
    assert_eq!(
        open_bytes(&headers).unwrap_err().to_string(),
        "a disk image block overlaps the image headers"
    );
    // Reserved sector bitmap states.
    let mut reserved = child.bytes().to_vec();
    reserved[at] = (reserved[at] & !7) | 3;
    assert_eq!(
        open_bytes(&reserved).unwrap_err().to_string(),
        "the VHDX block table is damaged"
    );
    // The BAT must hold the last chunk's sector bitmap entry.
    let mut short = child.bytes().to_vec();
    let region = builder::REGION_1 + 16 + 24;
    short[region..region + 4].copy_from_slice(&(8_u32 * 8).to_le_bytes());
    let mut short_built = child.built.clone();
    short_built.bytes = short;
    short_built.fix_checksums();
    assert_eq!(
        open_bytes(&short_built.bytes).unwrap_err().to_string(),
        "the VHDX block table is smaller than the disk"
    );
}

#[test]
fn two_level_chains_read_like_the_flattened_disk() {
    let base = fixtures::vdisk(BASE);
    let (_, top, disk, expected) = chain_over(&base);
    assert_eq!(logical(&disk, top.bytes()), expected);
    assert_ne!(expected, base_logical(&base));
    // Reads in pieces that cross runs of sectors of every level.
    let size = expected.len();
    let mut reader = disk.reader(Cursor::new(top.bytes().to_vec()));
    for (start, len) in [
        (0x8_0000 - 100, 3000),
        (0x8_0000 + 1000, 7000),
        (0x24_0000 - 10, 0x1_0000),
        (3 * MB - 700, 1400),
        (size - 700, 700),
    ] {
        reader.seek(SeekFrom::Start(start as u64)).unwrap();
        let mut piece = vec![0; len];
        reader.read_exact(&mut piece).unwrap();
        assert_eq!(piece, expected[start..start + len], "at {start}");
    }
    // The FAT volume lists through the chain.
    let (image, _) =
        DiskImage::from_disk(Cursor::new(top.bytes().to_vec()), KIND, disk, FILE_SYSTEMS).unwrap();
    assert!(image.volumes.iter().any(|volume| {
        volume
            .file_system
            .name()
            .is_some_and(|fs| fs.starts_with("FAT"))
    }));
}

/// An image file in memory.
#[derive(Clone, Default)]
struct Mem(Arc<Mutex<Cursor<Vec<u8>>>>);

impl Mem {
    fn new(bytes: Vec<u8>) -> Self {
        Self(Arc::new(Mutex::new(Cursor::new(bytes))))
    }

    fn contents(&self) -> Vec<u8> {
        self.0.lock().unwrap().get_ref().clone()
    }
}

impl Read for Mem {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.0.lock().unwrap().read(buffer)
    }
}

impl Seek for Mem {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.0.lock().unwrap().seek(from)
    }
}

impl Write for Mem {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl ImageFile for Mem {
    fn sync(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Writes `changes` through a writer of `disk` over the image `bytes`;
/// returns the image afterwards and what the writer reads.
fn write_changes(disk: &Disk, bytes: &[u8], changes: &[(usize, &[u8])]) -> (Vec<u8>, Vec<u8>) {
    let file = Mem::new(bytes.to_vec());
    let mut writer = DiskWriter::open(Box::new(file.clone()), bytes.len() as u64, disk).unwrap();
    // Before any change, the writer reads the disk as the reader does.
    let mut unchanged = Vec::new();
    writer.read_to_end(&mut unchanged).unwrap();
    assert_eq!(unchanged, logical(disk, bytes), "read before writing");
    for (at, data) in changes {
        writer.seek(SeekFrom::Start(*at as u64)).unwrap();
        writer.write_all(data).unwrap();
    }
    writer.sync().unwrap();
    let mut all = Vec::new();
    writer.seek(SeekFrom::Start(0)).unwrap();
    writer.read_to_end(&mut all).unwrap();
    let after = file.contents();
    let map = writer.snapshot().unwrap();
    assert_eq!(logical(&disk.with_map(map), &after), all, "snapshot");
    (after, all)
}

#[test]
fn writes_copy_the_parent_first_and_change_only_the_child() {
    let base = fixtures::vdisk(BASE);
    let (_, top, disk, before) = chain_over(&base);
    // Into block 0, which the top holds in part (sectors from the middle
    // image and the base around them), block 1 (the top does not hold it,
    // nor does the middle), block 2 (held in part by the top and the
    // middle) and block 3 (fully present).
    let changes: [(usize, &[u8]); 4] = [
        (0x8_0000 + 5 * 512 + 10, b"in place"),
        (MB + 700, b"new block over the base"),
        (0x24_0000 + 100, b"in place over the middle"),
        (3 * MB + 5000, b"fully present"),
    ];
    let (after, all) = write_changes(&disk, top.bytes(), &changes);
    let mut expected = before.clone();
    for (at, data) in changes {
        expected[at..at + data.len()].copy_from_slice(data);
    }
    assert_eq!(all, expected, "read through the writer");
    // Opened again: every block is fully present and holds the disk's bytes
    // (the parents' where nothing was written), the sector bitmap block is
    // unchanged, and the DataWriteGuid is new.
    let reopened = open_bytes(&after)
        .unwrap()
        .with_parent(disk.parent().unwrap().clone());
    assert_eq!(logical(&reopened, &after), expected, "reopened");
    for index in 0..4 {
        let entry = payload_entry(&top, &after, index);
        assert_eq!(entry & 7, FULLY_PRESENT, "block {index}");
        let data = usize::try_from(entry >> 20).unwrap() * MB;
        assert!(
            after[data..data + MB] == expected[index * MB..(index + 1) * MB],
            "block {index} holds the disk's bytes"
        );
    }
    let bitmap = top.bitmaps[0];
    assert_eq!(after[bitmap..bitmap + MB], top.bytes()[bitmap..bitmap + MB]);
    assert_ne!(vhdx_data_write_guid(&after), id(0x33));
    assert_eq!(
        reopened.identities(),
        [Identity::new(
            "DataWriteGuid",
            guid_text(&vhdx_data_write_guid(&after))
        )]
    );
    // One block was added.
    assert_eq!(after.len(), top.bytes().len() + MB);
}

#[test]
fn new_blocks_over_zero_states_get_zeros_not_the_parents_bytes() {
    let size = 4 * MB;
    let parent = vec![0x5A; size];
    let child = vhdx_differencing(
        size as u64,
        MB as u32,
        id(1),
        &VhdxParent::of(&no_parent(), "parent.vhdx"),
        &[],
        &[(1, ZERO), (2, UNMAPPED)],
    );
    let disk = with_parent(
        open_bytes(child.bytes()).unwrap(),
        &parent,
        Disk::raw(size as u64),
    );
    let changes: [(usize, &[u8]); 3] = [(10, b"zero"), (MB + 10, b"one"), (2 * MB + 10, b"two")];
    let (after, all) = write_changes(&disk, child.bytes(), &changes);
    let mut expected = parent.clone();
    expected[MB..3 * MB].fill(0);
    for (at, data) in changes {
        expected[at..at + data.len()].copy_from_slice(data);
    }
    assert_eq!(all, expected);
    let reopened = with_parent(open_bytes(&after).unwrap(), &parent, Disk::raw(size as u64));
    assert_eq!(logical(&reopened, &after), expected);
    assert_eq!(after.len(), child.bytes().len() + 3 * MB);
}

#[test]
fn writers_need_the_parent() {
    let child = vhdx_differencing(
        4 << 20,
        MB as u32,
        id(2),
        &VhdxParent::of(&no_parent(), "base.vhdx"),
        &[(0, sectors(1, 1))],
        &[],
    );
    let disk = open_bytes(child.bytes()).unwrap();
    let error = DiskWriter::open(
        Box::new(Mem::new(child.bytes().to_vec())),
        child.bytes().len() as u64,
        &disk,
    )
    .unwrap_err();
    assert!(error.to_string().contains("parent image"), "{error}");
}

/// The 4 KiB sectors in which `after` differs from `before` (as long), as
/// log writes.
fn log_writes(before: &[u8], after: &[u8]) -> Vec<LogWrite> {
    assert_eq!(before.len(), after.len());
    (0..before.len() / 4096)
        .filter(|sector| {
            before[sector * 4096..(sector + 1) * 4096] != after[sector * 4096..(sector + 1) * 4096]
        })
        .map(|sector| LogWrite::Data {
            offset: (sector * 4096) as u64,
            sector: after[sector * 4096..(sector + 1) * 4096].to_vec(),
        })
        .collect()
}

#[test]
fn a_child_with_a_log_reads_and_is_written_in_its_logged_state() {
    let base = fixtures::vdisk(BASE);
    let base_disk = open_bytes(&base).unwrap();
    let base_bytes = logical(&base_disk, &base);
    let parent = VhdxParent::of(&base, "base.vhdx");
    let size = base_disk.size;
    // The log holds more sectors of the partly present block 0 (data and
    // bits) and turns block 2's state to ZERO.
    let first = vec![(0x8_0000, sectors(2, 0xD1))];
    let logged = vec![
        (0x8_0000, sectors(2, 0xD1)),
        (0x8_0000 + 4096, sectors(3, 0xD2)),
    ];
    let clean = vhdx_differencing(size, MB as u32, id(4), &parent, &first, &[]);
    let target = vhdx_differencing(size, MB as u32, id(4), &parent, &logged, &[(2, ZERO)]);
    let mut writes = log_writes(clean.bytes(), target.bytes());
    assert!(writes.len() >= 3, "data, bits and the BAT entry");
    // The headers are not logged (the log names them as they are).
    writes.retain(|write| matches!(write, LogWrite::Data { offset, .. } if *offset >= MB as u64));
    let mut bytes = clean.bytes().to_vec();
    vhdx_append_log_region(&mut bytes, MB);
    let len = bytes.len() as u64;
    let entry = LogEntry {
        writes,
        flushed: len,
        last: len,
        torn: false,
    };
    vhdx_log(&mut bytes, id(0x77), 0, 1, &[entry]);
    let mut expected = flattened(&base_bytes, &[&logged]);
    expected[2 * MB..3 * MB].fill(0);
    let disk = with_parent(open_bytes(&bytes).unwrap(), &base, base_disk.clone());
    assert_eq!(logical(&disk, &bytes), expected, "read in the logged state");
    // Writing replays the log first.
    let changes: [(usize, &[u8]); 2] = [(0x8_0000 + 8192, b"after the log"), (MB, b"new")];
    let (after, all) = write_changes(&disk, &bytes, &changes);
    for (at, data) in changes {
        expected[at..at + data.len()].copy_from_slice(data);
    }
    assert_eq!(all, expected);
    for at in [builder::HEADER_1, builder::HEADER_2] {
        assert_eq!(&after[at + 48..at + 64], &[0; 16], "log empty");
    }
    let reopened = with_parent(open_bytes(&after).unwrap(), &base, base_disk);
    assert_eq!(logical(&reopened, &after), expected, "reopened");
}

/// Writes the files of a chain into `dir`: `base.vhdx`, `mid.vhdx` (naming
/// its parent by a relative path) and `top.vhdx` (by a volume path and a
/// Windows absolute path whose file names are `mid.vhdx`); returns the
/// expected disk of the top.
fn chain_files(dir: &Path) -> Vec<u8> {
    let base = fixtures::vdisk(BASE);
    let (mid, _, _, _) = chain_over(&base);
    let mid_bytes = flattened(&base_logical(&base), &[&mid_writes()]);
    let top_writes = top_writes(&mid_bytes);
    let mut parent = VhdxParent::of(mid.bytes(), "renamed.vhdx");
    parent.entries.retain(|(key, _)| key == "parent_linkage");
    parent.entries.push((
        "volume_path".into(),
        "\\\\?\\Volume{26a21bda-a627-11d7-9931-806e6f6e6963}\\VMs\\mid.vhdx".into(),
    ));
    parent.entries.push((
        "absolute_win32_path".into(),
        "\\\\?\\D:\\VMs\\mid.vhdx".into(),
    ));
    let size = open_bytes(&base).unwrap().size;
    let top = vhdx_differencing(size, MB as u32, id(0x33), &parent, &top_writes, &[]);
    std::fs::write(dir.join("base.vhdx"), &base).unwrap();
    std::fs::write(dir.join("mid.vhdx"), mid.bytes()).unwrap();
    std::fs::write(dir.join("top.vhdx"), top.bytes()).unwrap();
    flattened(&mid_bytes, &[&top_writes])
}

fn open_file(path: &Path) -> Disk {
    open_bytes(&std::fs::read(path).unwrap()).unwrap()
}

fn resolved(path: &Path) -> Result<Vec<Resolved>, DiskError> {
    resolve(
        &open_file(path),
        Some(path),
        CONTAINERS,
        &CancelToken::default(),
    )
}

fn refused(result: Result<Vec<Resolved>, DiskError>) -> Refusal {
    match result {
        Err(DiskError::Refused(refusal)) => *refusal,
        Err(other) => panic!("not a refusal: {other}"),
        Ok(_) => panic!("opened"),
    }
}

#[test]
fn chains_of_files_resolve_and_read_like_the_flattened_disk() {
    let dir = tempfile::tempdir().unwrap();
    let expected = chain_files(dir.path());
    let top = dir.path().join("top.vhdx");
    let chain = resolved(&top).unwrap();
    let paths: Vec<&Path> = chain.iter().map(|found| found.path.as_path()).collect();
    assert_eq!(
        paths,
        [dir.path().join("mid.vhdx"), dir.path().join("base.vhdx")]
    );
    let disk = assemble(open_file(&top), chain);
    assert_eq!(logical(&disk, &std::fs::read(&top).unwrap()), expected);
    // Writing the base or the middle would break its child.
    let cancel = CancelToken::default();
    assert_eq!(
        child_of(&dir.path().join("base.vhdx"), CONTAINERS, &cancel).unwrap(),
        Some(dir.path().join("mid.vhdx"))
    );
    assert_eq!(child_of(&top, CONTAINERS, &cancel).unwrap(), None);
}

#[test]
fn a_missing_parent_lists_the_stored_paths_and_those_tried() {
    let dir = tempfile::tempdir().unwrap();
    chain_files(dir.path());
    std::fs::remove_file(dir.path().join("base.vhdx")).unwrap();
    let refusal = refused(resolved(&dir.path().join("mid.vhdx")));
    assert_eq!(
        refusal.category,
        Category::ParentImage(ParentProblem::Missing)
    );
    assert!(refusal.message.contains("base.vhdx"), "{}", refusal.message);
    let items: Vec<String> = refusal
        .items
        .iter()
        .map(|item| format!("{}: {}", item.name, item.value.clone().unwrap_or_default()))
        .collect();
    for expected in [
        "stored reference: .\\base.vhdx".to_owned(),
        format!(
            "tried: {}: not found",
            dir.path().join("base.vhdx").display()
        ),
        "expected format: archive/vhdx".to_owned(),
    ] {
        assert!(items.contains(&expected), "{expected} in {items:#?}");
    }
    assert!(
        items
            .iter()
            .any(|item| item.starts_with("expected identity: DataWriteGuid "))
    );
}

#[test]
fn a_child_naming_no_parent_path_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let mut parent = VhdxParent::of(&no_parent(), "x");
    parent.entries.retain(|(key, _)| key == "parent_linkage");
    let child = vhdx_differencing(1 << 20, MB as u32, id(2), &parent, &[], &[]);
    let path = dir.path().join("orphan.vhdx");
    std::fs::write(&path, child.bytes()).unwrap();
    assert_eq!(
        open_file(&path).parent_link().unwrap().paths,
        Vec::<String>::new()
    );
    let refusal = refused(resolved(&path));
    assert_eq!(
        refusal.category,
        Category::ParentImage(ParentProblem::Missing)
    );
    assert_eq!(
        refusal.message,
        "This differencing image does not name its parent image"
    );
}

#[test]
fn a_parent_with_another_data_write_guid_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    chain_files(dir.path());
    let path = dir.path().join("base.vhdx");
    let mut base = std::fs::read(&path).unwrap();
    // As if the base was written after the snapshot.
    set_vhdx_data_write_guid(&mut base, id(0x77));
    std::fs::write(&path, &base).unwrap();
    let refusal = refused(resolved(&dir.path().join("top.vhdx")));
    assert_eq!(
        refusal.category,
        Category::ParentImage(ParentProblem::Changed)
    );
    assert!(
        refusal.message.contains(&guid_text(&id(0x77))),
        "{}",
        refusal.message
    );
    // Neither parent_linkage nor parent_linkage2 matches.
    let mut parent = VhdxParent::of(&no_parent(), "base.vhdx");
    parent
        .entries
        .push(("parent_linkage2".into(), vhdx_guid_text(&id(0x78))));
    let child = vhdx_differencing(4 << 20, MB as u32, id(2), &parent, &[], &[]);
    std::fs::write(dir.path().join("second.vhdx"), child.bytes()).unwrap();
    let refusal = refused(resolved(&dir.path().join("second.vhdx")));
    assert_eq!(
        refusal.category,
        Category::ParentImage(ParentProblem::Changed)
    );
}

#[test]
fn a_parent_with_only_the_second_linkage_is_the_parent() {
    let dir = tempfile::tempdir().unwrap();
    chain_files(dir.path());
    let path = dir.path().join("base.vhdx");
    let mut base = std::fs::read(&path).unwrap();
    set_vhdx_data_write_guid(&mut base, id(0x77));
    std::fs::write(&path, &base).unwrap();
    // parent_linkage names the old DataWriteGuid, parent_linkage2 the new one.
    let mut parent = VhdxParent::of(&no_parent(), "base.vhdx");
    parent
        .entries
        .push(("parent_linkage2".into(), vhdx_guid_text(&id(0x77))));
    let child = vhdx_differencing(4 << 20, MB as u32, id(2), &parent, &[], &[]);
    std::fs::write(dir.path().join("second.vhdx"), child.bytes()).unwrap();
    let found = resolved(&dir.path().join("second.vhdx")).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].path, path);
}

#[test]
fn loops_of_differencing_vhdx_images_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    // a.vhdx's parent is b.vhdx and b.vhdx's parent is a.vhdx (each by the
    // other's DataWriteGuid).
    let parent = |name: &str, guid: u8| VhdxParent {
        locator_type: builder::VHDX_LOCATOR_TYPE.to_owned(),
        entries: vec![
            ("parent_linkage".into(), vhdx_guid_text(&id(guid))),
            ("relative_path".into(), name.into()),
        ],
    };
    let a = vhdx_differencing(
        1 << 20,
        MB as u32,
        id(0xA),
        &parent("b.vhdx", 0xB),
        &[],
        &[],
    );
    let b = vhdx_differencing(
        1 << 20,
        MB as u32,
        id(0xB),
        &parent("a.vhdx", 0xA),
        &[],
        &[],
    );
    std::fs::write(dir.path().join("a.vhdx"), a.bytes()).unwrap();
    std::fs::write(dir.path().join("b.vhdx"), b.bytes()).unwrap();
    let refusal = refused(resolved(&dir.path().join("a.vhdx")));
    assert_eq!(refusal.category, Category::ParentImage(ParentProblem::Loop));
}

/// An image in memory whose writes (and syncs) fail once `budget` of them
/// were made (the failing write stores the whole sectors of its first half:
/// a torn write), like `write_tests.rs`.
#[derive(Clone)]
struct Failing {
    data: Arc<Mutex<Cursor<Vec<u8>>>>,
    budget: Arc<Mutex<usize>>,
    made: Arc<AtomicUsize>,
    torn: Arc<Mutex<bool>>,
}

impl Failing {
    fn new(bytes: Vec<u8>, budget: usize) -> Self {
        Self {
            data: Arc::new(Mutex::new(Cursor::new(bytes))),
            budget: Arc::new(Mutex::new(budget)),
            made: Arc::new(AtomicUsize::new(0)),
            torn: Arc::new(Mutex::new(false)),
        }
    }

    fn contents(&self) -> Vec<u8> {
        self.data.lock().unwrap().get_ref().clone()
    }

    fn spend(&self) -> bool {
        self.made.fetch_add(1, Ordering::SeqCst);
        let mut budget = self.budget.lock().unwrap();
        match budget.checked_sub(1) {
            Some(left) => {
                *budget = left;
                true
            }
            None => false,
        }
    }
}

impl Read for Failing {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.data.lock().unwrap().read(buffer)
    }
}

impl Seek for Failing {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.data.lock().unwrap().seek(from)
    }
}

impl Write for Failing {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if self.spend() {
            return self.data.lock().unwrap().write(buffer);
        }
        let mut torn = self.torn.lock().unwrap();
        if !*torn {
            *torn = true;
            let mut data = self.data.lock().unwrap();
            let start = data.position();
            let half = start + buffer.len() as u64 / 2;
            let end = half - half % 512;
            if end > start {
                data.write_all(&buffer[..usize::try_from(end - start).unwrap()])?;
            }
        }
        Err(io::Error::other("interrupted"))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl ImageFile for Failing {
    fn sync(&mut self) -> io::Result<()> {
        if self.spend() {
            Ok(())
        } else {
            Err(io::Error::other("interrupted"))
        }
    }
}

/// The disk image of the child `bytes` over the base VHDX `base`, and its
/// FAT volume.
fn fat_volume(bytes: &[u8], base: &[u8]) -> (DiskImage, Volume) {
    let disk = with_parent(open_bytes(bytes).unwrap(), base, open_bytes(base).unwrap());
    let (image, _) =
        DiskImage::from_disk(Cursor::new(bytes.to_vec()), KIND, disk, FILE_SYSTEMS).unwrap();
    let volume = image
        .volumes
        .iter()
        .find(|volume| {
            volume
                .file_system
                .name()
                .is_some_and(|fs| fs.starts_with("FAT"))
        })
        .unwrap()
        .clone();
    (image, volume)
}

/// On the child `bytes` over `base`, written through `file`: creates a
/// folder, writes a file of `size` bytes into it, deletes `README.TXT`,
/// renames the folder and syncs. The first error ends it.
fn change(file: &Failing, bytes: &[u8], base: &[u8], size: usize) -> Result<(), String> {
    let (image, volume) = fat_volume(bytes, base);
    let disk = DiskWriter::open(Box::new(file.clone()), bytes.len() as u64, &image.disk)
        .map_err(|error| error.to_string())?;
    let device = PartitionDevice::new(Arc::new(Mutex::new(disk)), volume.region)
        .map_err(|error| error.to_string())?;
    let mut writer = super::super::fat_fs::FatDriver
        .open_writer(
            Box::new(device),
            volume.region.len,
            ScanLimits {
                max_entries: 10_000,
                max_depth: 32,
            },
            &CancelToken::default(),
        )
        .map_err(|error| error.to_string())?;
    let now = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let data: Vec<u8> = (0..size).map(|i| u8::try_from(i % 251).unwrap()).collect();
    writer
        .create_dir("Folder", now)
        .map_err(|e| e.to_string())?;
    writer
        .write_file(
            "Folder/data with a long name.bin",
            &mut data.as_slice(),
            Some(size as u64),
            FileWrite {
                now,
                overwrite: false,
            },
            &CancelToken::default(),
        )
        .map_err(|e| e.to_string())?;
    writer
        .remove_file("README.TXT")
        .map_err(|e| e.to_string())?;
    writer
        .rename("Folder", "Renamed")
        .map_err(|e| e.to_string())?;
    writer.sync().map_err(|e| e.to_string())
}

/// The FAT volume of the child `bytes` over `base` reads and is safe to
/// change: the clusters lost (`Some`), or `None` when the writer refuses it
/// because its FAT copies differ (an update interrupted between them).
fn assert_fat_safe(bytes: &[u8], base: &[u8], label: &str) -> Option<u64> {
    let (image, volume) = fat_volume(bytes, base);
    let mut disk = image.disk.reader(Cursor::new(bytes.to_vec()));
    let mut partition = vec![0; usize::try_from(volume.region.len).unwrap()];
    disk.seek(SeekFrom::Start(volume.region.offset)).unwrap();
    disk.read_exact(&mut partition).unwrap();
    let cancel = CancelToken::default();
    let region = Region::whole(volume.region.len);
    let mut reader = Cursor::new(partition);
    let fat = FatVolume::open(&mut reader, region, false)
        .unwrap_or_else(|error| panic!("{label}: {error}"));
    fat.scan(&mut reader, Limits::default(), &cancel, &mut |_| {
        Ok::<(), FatError>(())
    })
    .unwrap_or_else(|error| panic!("{label}: {error}"));
    match FatWriter::open(reader, region, false, Limits::default(), &cancel) {
        Ok(mut writer) => Some(u64::from(
            writer
                .check(&cancel)
                .unwrap_or_else(|error| panic!("{label}: {error}"))
                .lost,
        )),
        Err(FatWriteError::Unsafe(UnsafeVolume::FatCopiesDiffer)) => None,
        Err(error) => panic!("{label}: {error}"),
    }
}

#[test]
fn interrupted_writes_leave_differencing_vhdx_images_sound() {
    let base = fixtures::vdisk(BASE);
    let base_bytes = base_logical(&base);
    // The child holds copies of some sectors of its parent (the start of the
    // partition with its FATs, and sectors here and there), so blocks it
    // has hold the disk in part.
    let start = MB;
    let copies: Vec<(usize, Vec<u8>)> = [(start, 12), (start + 40 * 512, 3), (start + 0x1_2000, 1)]
        .into_iter()
        .map(|(at, count)| (at, base_bytes[at..at + count * 512].to_vec()))
        .collect();
    let child = vhdx_differencing(
        base_bytes.len() as u64,
        MB as u32,
        id(2),
        &VhdxParent::of(&base, "base.vhdx"),
        &copies,
        &[],
    );
    let original = child.bytes().to_vec();
    assert_eq!(assert_fat_safe(&original, &base, "original"), Some(0));
    let unlimited = Failing::new(original.clone(), usize::MAX);
    change(&unlimited, &original, &base, 1_100_000).unwrap();
    let complete = unlimited.contents();
    let total = unlimited.made.load(Ordering::SeqCst);
    assert!(complete.len() > original.len(), "new blocks");
    assert_eq!(assert_fat_safe(&complete, &base, "complete"), Some(0));
    assert!(total > 10, "{total} writes");
    for budget in 0..total {
        let label = format!("interrupted after {budget} of {total} writes");
        let file = Failing::new(original.clone(), budget);
        assert!(
            change(&file, &original, &base, 1_100_000).is_err(),
            "{label}"
        );
        let bytes = file.contents();
        // Opens (headers, BAT entries pointing into the file, sector bitmap
        // blocks of partly present blocks) and its volume is sound.
        open_bytes(&bytes).unwrap_or_else(|error| panic!("{label}: {error}"));
        assert_fat_safe(&bytes, &base, &label);
    }
}

/// Opens `bytes` as a VHDX and, when it opens, reads its disk (at most
/// 4 MiB) over a small parent: no panic, bounded.
fn check_bounded(bytes: &[u8]) {
    let _ = info(&mut Cursor::new(bytes), bytes.len() as u64);
    let Ok(disk) = open_bytes(bytes) else {
        return;
    };
    let disk = if disk.parent_link().is_some() {
        with_parent(disk, &[0x5A; 4096], Disk::raw(4096))
    } else {
        disk
    };
    let mut reader = disk.reader(Cursor::new(bytes.to_vec()));
    let mut sink = vec![0; 65536];
    let mut total = 0_u64;
    while total < 4 << 20 {
        match reader.read(&mut sink) {
            Ok(0) | Err(_) => break,
            Ok(count) => total += count as u64,
        }
    }
    assert!(total <= disk.size);
}

/// An image and the ranges worth corrupting in it: (offset, length).
type Fixture = (Vec<u8>, Vec<(usize, usize)>);

/// A small child and the ranges worth corrupting in it: the locator item,
/// the metadata table, the BAT entries, the sector bitmap bits in use.
fn corruption_fixture() -> Fixture {
    static FIXTURE: std::sync::OnceLock<Fixture> = std::sync::OnceLock::new();
    FIXTURE
        .get_or_init(|| {
            let mut parent = VhdxParent::of(&no_parent(), "base.vhdx");
            parent
                .entries
                .push(("absolute_win32_path".into(), "\\\\?\\C:\\base.vhdx".into()));
            parent.entries.push((
                "volume_path".into(),
                "\\\\?\\Volume{26a21bda-a627-11d7-9931-806e6f6e6963}\\base.vhdx".into(),
            ));
            let child = vhdx_differencing(
                3 << 20,
                MB as u32,
                id(3),
                &parent,
                &[
                    (0, sectors(2, 1)),
                    (4096 + 1024, sectors(1, 2)),
                    (MB, sectors(9, 3)),
                ],
                &[(2, ZERO)],
            );
            let ranges = vec![
                (child.locator, child.locator_len),
                (child.built.metadata, 32 + 4 * 32),
                (child.built.bat, 8 * 4),
                (child.bitmap_entry(0), 8),
                (child.bitmaps[0], 512),
            ];
            (child.bytes().to_vec(), ranges)
        })
        .clone()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn corrupted_differencing_locators_bats_and_bitmaps_never_panic(
        edits in prop::collection::vec(
            (any::<prop::sample::Index>(), any::<prop::sample::Index>(), any::<u8>()),
            1..24,
        ),
        cut in prop::option::of(any::<prop::sample::Index>()),
    ) {
        let (mut bytes, ranges) = corruption_fixture();
        for (range, at, value) in edits {
            let (start, length) = ranges[range.index(ranges.len())];
            bytes[start + at.index(length)] = value;
        }
        if let Some(cut) = cut {
            bytes.truncate(cut.index(bytes.len()));
        }
        check_bounded(&bytes);
    }
}

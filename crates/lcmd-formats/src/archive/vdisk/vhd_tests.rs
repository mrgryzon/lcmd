//! Differencing VHDs (disk type 4): parent fields and locators, reads
//! through a chain (whole blocks and single sectors from the parent), writes
//! that copy the parent's bytes first, interrupted writes, the refusals of
//! the parent chain, and corrupted headers and locators.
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
use super::super::test_builder::{
    self as builder, BuiltVhdChild, VhdParent, set_vhd_unique_id, utf16le, vhd_differencing,
    vhd_unique_id,
};
use super::super::test_fixtures as fixtures;
use super::super::{CONTAINERS, DiskError, DiskImage, FILE_SYSTEMS, Volume};
use super::*;
use crate::archive::fat::write::{FatWriteError, FatWriter, UnsafeVolume};
use crate::archive::fat::{FatError, FatVolume, Limits, Region};
use crate::archive::writable::FileWrite;
use crate::vfs::{CancelToken, ReadSeek};

const KIND: ContainerKind = ContainerKind::VHD;
const BLOCK: usize = 64 << 10;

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
            format: "VHD disk image",
            kind: "archive/vhd",
            path: PathBuf::from("parent.vhd"),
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

/// The writes of a middle image of a disk of `size` bytes: sectors here and
/// there in blocks it holds in part, the last sector of the disk.
fn mid_writes(size: usize) -> Vec<(usize, Vec<u8>)> {
    vec![
        (0x1_0000, sectors(3, 0xB1)),
        (0x1_0000 + 7 * 512, sectors(1, 0xB2)),
        (0x2_3000, sectors(16, 0xB3)),
        (size - 512, sectors(1, 0xB4)),
    ]
}

/// The writes of a top image: over the middle's sectors in part, and in a
/// block of its own.
fn top_writes() -> Vec<(usize, Vec<u8>)> {
    vec![
        (0x1_0000 + 512, sectors(1, 0xC1)),
        (0x1_0000 + 9 * 512, sectors(2, 0xC2)),
        (0x5_0000, sectors(4, 0xC3)),
    ]
}

/// A two-level chain over the VHD `base`: the middle and top images and the
/// disk of the top with its chain.
fn chain_over(base: &[u8], block: usize) -> (BuiltVhdChild, BuiltVhdChild, Disk) {
    let base_disk = open_bytes(base).unwrap();
    let size = base_disk.size;
    let mid = vhd_differencing(
        size,
        block,
        id(0x22),
        &VhdParent::of(base, "base.vhd"),
        &mid_writes(usize::try_from(size).unwrap()),
    );
    let top = vhd_differencing(
        size,
        block,
        id(0x33),
        &VhdParent::of(&mid.bytes, "mid.vhd"),
        &top_writes(),
    );
    let mid_disk = with_parent(open_bytes(&mid.bytes).unwrap(), base, base_disk);
    let top_disk = with_parent(open_bytes(&top.bytes).unwrap(), &mid.bytes, mid_disk);
    (mid, top, top_disk)
}

#[test]
fn differencing_disks_name_their_parent() {
    let base = fixtures::vdisk("mbr-fat.vhd");
    let mut parent = VhdParent::of(&base, "base.vhd");
    parent.time_stamp = 1000;
    parent.locators = vec![
        (*b"W2ru", utf16le(".\\Disks\\base.vhd\0\0")),
        (*b"W2ku", utf16le("C:\\VMs\\Disks\\base.vhd")),
        // NUL inside: left out.
        (*b"W2ku", utf16le("C:\\evil\0.vhd")),
        // Deprecated 8-bit and UTF-16 forms, a Mac URL, an alias record and
        // an unknown platform.
        (*b"Wi2r", b"..\\old.vhd".to_vec()),
        (*b"Wi2k", utf16le("D:\\old.vhd")),
        (
            *b"MacX",
            b"file://localhost/Users/me/My%20Disk.vhd".to_vec(),
        ),
        (*b"Mac ", vec![1, 2, 3]),
        (*b"Lnx ", b"/srv/other.vhd".to_vec()),
    ];
    let child = vhd_differencing(4 << 20, BLOCK, id(9), &parent, &[]);
    let disk = open_bytes(&child.bytes).unwrap();
    let link = disk.parent_link().unwrap();
    assert_eq!(
        link.paths,
        [
            ".\\Disks\\base.vhd",
            "C:\\VMs\\Disks\\base.vhd",
            "..\\old.vhd",
            "D:\\old.vhd",
            "/Users/me/My Disk.vhd",
            "base.vhd",
        ]
    );
    let parent_id = vhd_unique_id(&base);
    assert_eq!(
        link.identities,
        [Identity::new("UUID", guid_text(&parent_id))]
    );
    assert_eq!(link.format, Some(ContainerKind::VHD));
    assert_eq!(
        disk.parent_modified(),
        Some(UNIX_EPOCH + Duration::from_secs(EPOCH_2000 + 1000))
    );
    // The child is identified by its own Unique ID; so is every VHD.
    assert_eq!(
        disk.identities(),
        [Identity::new("UUID", guid_text(&id(9)))]
    );
    assert_eq!(
        open_bytes(&base).unwrap().identities(),
        [Identity::new("UUID", guid_text(&parent_id))]
    );
    // The preview names the parent.
    let info = info(&mut Cursor::new(&child.bytes), child.bytes.len() as u64);
    assert_eq!(info.variant.as_deref(), Some("Differencing"));
    assert_eq!(info.parent.as_deref(), Some("base.vhd"));
}

#[test]
fn malformed_parent_locators_are_refused() {
    let base = fixtures::vdisk("mbr-fat.vhd");
    let parent = VhdParent::of(&base, "base.vhd");
    let built = vhd_differencing(4 << 20, BLOCK, id(9), &parent, &[(0, sectors(1, 1))]);
    let edit = |change: &dyn Fn(&mut [u8])| {
        let mut bytes = built.bytes.clone();
        let header = &mut bytes[built.header..built.header + 1024];
        change(header);
        builder::fix_vhd_checksum(header, 36);
        open_bytes(&bytes)
            .map(|_| ())
            .map_err(|error| error.to_string())
    };
    let len = built.bytes.len() as u64;
    let entry = 576;
    // Data past the end of the block data (into the footer), and far out.
    for offset in [len - 512 - 2, len, u64::MAX - 1] {
        let error = edit(&|header| {
            header[entry + 16..entry + 24].copy_from_slice(&offset.to_be_bytes());
        })
        .unwrap_err();
        assert!(error.contains("parent locator lies outside"), "{error}");
    }
    let error = edit(&|header| {
        header[entry + 8..entry + 12].copy_from_slice(&(1_u32 << 20).to_be_bytes());
    })
    .unwrap_err();
    assert!(error.contains("parent locator is too large"), "{error}");
    // Locator data in a block: writing the block would overwrite it.
    let block = u64::try_from(built.blocks[0].unwrap()).unwrap();
    let error = edit(&|header| {
        header[entry + 16..entry + 24].copy_from_slice(&block.to_be_bytes());
    })
    .unwrap_err();
    assert!(error.contains("overlaps the image headers"), "{error}");
    // An empty or unused entry is left out.
    edit(&|header| header[entry + 8..entry + 12].fill(0)).unwrap();
    edit(&|header| header[entry..entry + 4].fill(0)).unwrap();
}

#[test]
fn two_level_chains_read_like_the_flattened_disk() {
    for (name, block) in [("mbr-fat.vhd", BLOCK), ("fat16-fixed.vhd", 2 << 20)] {
        let base = fixtures::vdisk(name);
        let base_logical = logical(&open_bytes(&base).unwrap(), &base);
        let (_, top, disk) = chain_over(&base, block);
        let size = base_logical.len();
        let expected = flattened(&base_logical, &[&mid_writes(size), &top_writes()]);
        assert_eq!(logical(&disk, &top.bytes), expected, "{name}");
        // Reads in pieces that cross runs of sectors of every level.
        let mut reader = disk.reader(Cursor::new(top.bytes.clone()));
        for (start, len) in [
            (0x1_0000 - 100, 3000),
            (0x1_0000 + 1000, 7000),
            (size - 700, 700),
        ] {
            reader.seek(SeekFrom::Start(start as u64)).unwrap();
            let mut piece = vec![0; len];
            reader.read_exact(&mut piece).unwrap();
            assert_eq!(piece, expected[start..start + len], "{name} at {start}");
        }
        // The FAT volume lists through the chain.
        let (image, _) =
            DiskImage::from_disk(Cursor::new(top.bytes.clone()), KIND, disk, FILE_SYSTEMS).unwrap();
        assert!(
            image.volumes.iter().any(|volume| volume
                .file_system
                .name()
                .is_some_and(|fs| fs.starts_with("FAT"))),
            "{name}"
        );
    }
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

fn be32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap())
}

/// Where the sector bitmap of block `index` of the differencing image
/// `bytes` (table at `table`) starts, if the block is there.
fn block_at(bytes: &[u8], table: usize, index: usize) -> Option<usize> {
    let entry = be32_at(bytes, table + index * 4);
    (entry != u32::MAX).then(|| entry as usize * 512)
}

/// The sector bitmap of block `index` (64 KiB blocks: 16 bytes of bits).
fn bitmap_of(bytes: &[u8], table: usize, index: usize) -> Option<Vec<u8>> {
    block_at(bytes, table, index).map(|at| bytes[at..at + 16].to_vec())
}

#[test]
fn writes_copy_the_parent_first_and_change_only_the_child() {
    let base = fixtures::vdisk("mbr-fat.vhd");
    let (_, top, disk) = chain_over(&base, BLOCK);
    let before = logical(&disk, &top.bytes);
    let file = Mem::new(top.bytes.clone());
    let mut writer =
        DiskWriter::open(Box::new(file.clone()), top.bytes.len() as u64, &disk).unwrap();
    // Into block 1, which the top holds in part (sectors from the middle
    // image and the base around them), and into blocks 2 (the middle holds
    // it in part) and 3 (only the base has it), which the top does not hold.
    let changes: [(usize, &[u8]); 3] = [
        (0x1_0000 + 5 * 512 + 10, b"in place"),
        (0x2_3000 + 100, b"new block over the middle"),
        (0x3_0000 + 700, b"new block over the base"),
    ];
    for (at, data) in changes {
        writer.seek(SeekFrom::Start(at as u64)).unwrap();
        writer.write_all(data).unwrap();
    }
    writer.sync().unwrap();
    let mut expected = before.clone();
    for (at, data) in changes {
        expected[at..at + data.len()].copy_from_slice(data);
    }
    let mut all = Vec::new();
    writer.seek(SeekFrom::Start(0)).unwrap();
    writer.read_to_end(&mut all).unwrap();
    assert_eq!(all, expected, "read through the writer");
    let after = file.contents();
    let map = writer.snapshot().unwrap();
    assert_eq!(logical(&disk.with_map(map), &after), expected, "snapshot");
    // Opened again: the new blocks and the sectors the top did not hold
    // have the bytes read before (the parents'), and every bit of their
    // bitmaps is set.
    let reopened = open_bytes(&after)
        .unwrap()
        .with_parent(disk.parent().unwrap().clone());
    assert_eq!(logical(&reopened, &after), expected, "reopened");
    for index in [1, 2, 3] {
        let bitmap = bitmap_of(&after, top.table, index).unwrap();
        assert!(bitmap.iter().all(|byte| *byte == 0xFF), "block {index}");
        let data = block_at(&after, top.table, index).unwrap() + 512;
        assert!(
            after[data..data + BLOCK] == expected[index * BLOCK..(index + 1) * BLOCK],
            "block {index} holds the disk's bytes"
        );
    }
    // A block not written keeps its bitmap; two blocks were added (the
    // parents are not even open for writing).
    assert_eq!(
        bitmap_of(&after, top.table, 5),
        bitmap_of(&top.bytes, top.table, 5)
    );
    assert_eq!(after.len(), top.bytes.len() + 2 * (512 + BLOCK));
}

#[test]
fn writers_need_the_parent() {
    let base = fixtures::vdisk("mbr-fat.vhd");
    let child = vhd_differencing(
        4 << 20,
        BLOCK,
        id(2),
        &VhdParent::of(&base, "base.vhd"),
        &[(0, sectors(1, 1))],
    );
    let disk = open_bytes(&child.bytes).unwrap();
    let error = DiskWriter::open(
        Box::new(Mem::new(child.bytes.clone())),
        child.bytes.len() as u64,
        &disk,
    )
    .unwrap_err();
    assert!(error.to_string().contains("parent image"), "{error}");
}

/// Writes the files of a chain into `dir`: `base.vhd`, `mid.vhd` (naming
/// its parent by a relative locator) and `top.vhd` (by an absolute one,
/// under another name); returns the base.
fn chain_files(dir: &Path) -> Vec<u8> {
    let base = fixtures::vdisk("mbr-fat.vhd");
    let size = open_bytes(&base).unwrap().size;
    let mid = vhd_differencing(
        size,
        BLOCK,
        id(0x22),
        &VhdParent::of(&base, "base.vhd"),
        &mid_writes(usize::try_from(size).unwrap()),
    );
    let mut parent = VhdParent::of(&mid.bytes, "renamed.vhd");
    parent.locators = vec![(*b"W2ku", utf16le(dir.join("mid.vhd").to_str().unwrap()))];
    let top = vhd_differencing(size, BLOCK, id(0x33), &parent, &top_writes());
    std::fs::write(dir.join("base.vhd"), &base).unwrap();
    std::fs::write(dir.join("mid.vhd"), &mid.bytes).unwrap();
    std::fs::write(dir.join("top.vhd"), &top.bytes).unwrap();
    base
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
    let base = chain_files(dir.path());
    let top = dir.path().join("top.vhd");
    let chain = resolved(&top).unwrap();
    let paths: Vec<&Path> = chain.iter().map(|found| found.path.as_path()).collect();
    assert_eq!(
        paths,
        [dir.path().join("mid.vhd"), dir.path().join("base.vhd")]
    );
    assert!(chain.iter().all(|found| found.notes.is_empty()));
    let disk = assemble(open_file(&top), chain);
    let base_logical = logical(&open_bytes(&base).unwrap(), &base);
    let size = base_logical.len();
    let expected = flattened(&base_logical, &[&mid_writes(size), &top_writes()]);
    assert_eq!(logical(&disk, &std::fs::read(&top).unwrap()), expected);
    // Writing the base or the middle would break its child.
    let cancel = CancelToken::default();
    assert_eq!(
        child_of(&dir.path().join("base.vhd"), CONTAINERS, &cancel).unwrap(),
        Some(dir.path().join("mid.vhd"))
    );
    assert_eq!(child_of(&top, CONTAINERS, &cancel).unwrap(), None);
}

#[test]
fn a_missing_parent_lists_the_stored_paths_and_those_tried() {
    let dir = tempfile::tempdir().unwrap();
    chain_files(dir.path());
    std::fs::remove_file(dir.path().join("base.vhd")).unwrap();
    let refusal = refused(resolved(&dir.path().join("mid.vhd")));
    assert_eq!(
        refusal.category,
        Category::ParentImage(ParentProblem::Missing)
    );
    assert!(refusal.message.contains("base.vhd"), "{}", refusal.message);
    let items: Vec<String> = refusal
        .items
        .iter()
        .map(|item| format!("{}: {}", item.name, item.value.clone().unwrap_or_default()))
        .collect();
    for expected in [
        "stored reference: .\\base.vhd".to_owned(),
        "stored reference: base.vhd".to_owned(),
        format!(
            "tried: {}: not found",
            dir.path().join("base.vhd").display()
        ),
    ] {
        assert!(items.contains(&expected), "{expected} in {items:#?}");
    }
    assert!(
        items
            .iter()
            .any(|item| item.starts_with("expected identity: UUID "))
    );
}

#[test]
fn a_child_naming_no_parent_says_so() {
    let dir = tempfile::tempdir().unwrap();
    // No locators and no parent name; NUL-only locator data counts as none.
    let parent = VhdParent {
        id: id(1),
        time_stamp: 0,
        name: String::new(),
        locators: vec![(*b"W2ru", vec![0; 8])],
    };
    let child = vhd_differencing(1 << 20, BLOCK, id(2), &parent, &[]);
    let path = dir.path().join("orphan.vhd");
    std::fs::write(&path, &child.bytes).unwrap();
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
fn a_parent_with_another_unique_id_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mut base = chain_files(dir.path());
    set_vhd_unique_id(&mut base, id(0x77));
    std::fs::write(dir.path().join("base.vhd"), &base).unwrap();
    let refusal = refused(resolved(&dir.path().join("top.vhd")));
    assert_eq!(
        refusal.category,
        Category::ParentImage(ParentProblem::Changed)
    );
    assert!(
        refusal.message.contains(&guid_text(&id(0x77))),
        "{}",
        refusal.message
    );
}

#[test]
fn loops_of_differencing_vhds_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    // a.vhd's parent is b.vhd and b.vhd's parent is a.vhd (each by the
    // other's Unique ID).
    let parent = |name: &str, unique: u8| VhdParent {
        id: id(unique),
        time_stamp: 0,
        name: name.to_owned(),
        locators: Vec::new(),
    };
    let a = vhd_differencing(1 << 20, BLOCK, id(0xA), &parent("b.vhd", 0xB), &[]);
    let b = vhd_differencing(1 << 20, BLOCK, id(0xB), &parent("a.vhd", 0xA), &[]);
    std::fs::write(dir.path().join("a.vhd"), &a.bytes).unwrap();
    std::fs::write(dir.path().join("b.vhd"), &b.bytes).unwrap();
    let refusal = refused(resolved(&dir.path().join("a.vhd")));
    assert_eq!(refusal.category, Category::ParentImage(ParentProblem::Loop));
}

#[test]
fn a_parent_modified_at_another_time_is_noted() {
    let dir = tempfile::tempdir().unwrap();
    let base = fixtures::vdisk("mbr-fat.vhd");
    let stamp = 800_000_000_u32;
    let mut parent = VhdParent::of(&base, "base.vhd");
    parent.time_stamp = stamp;
    let child = vhd_differencing(4 << 20, BLOCK, id(2), &parent, &[]);
    let base_path = dir.path().join("base.vhd");
    std::fs::write(&base_path, &base).unwrap();
    std::fs::write(dir.path().join("child.vhd"), &child.bytes).unwrap();
    let set_modified = |time| {
        std::fs::File::options()
            .write(true)
            .open(&base_path)
            .unwrap()
            .set_modified(time)
            .unwrap();
    };
    let stamped = UNIX_EPOCH + Duration::from_secs(EPOCH_2000 + u64::from(stamp));
    // The same second: nothing to note.
    set_modified(stamped + Duration::from_millis(300));
    let chain = resolved(&dir.path().join("child.vhd")).unwrap();
    assert!(chain[0].notes.is_empty(), "{:?}", chain[0].notes);
    set_modified(stamped + Duration::from_secs(3600));
    let chain = resolved(&dir.path().join("child.vhd")).unwrap();
    assert_eq!(chain.len(), 1, "opened all the same");
    let notes: Vec<(&str, String)> = chain[0]
        .notes
        .iter()
        .map(|fact| (fact.label, fact.value.clone()))
        .collect();
    assert_eq!(
        notes,
        [(
            "Parent time stamp",
            format!(
                "The parent image {} was modified at 2025-05-08 07:13:20 UTC, not at 2025-05-08 06:13:20 UTC as its child image says; it may have changed after the snapshot",
                base_path.display()
            )
        )]
    );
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

/// The disk image of the child `bytes` over the base VHD `base`, and its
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

/// Every block table entry of the child `bytes` (built: table at 1536)
/// points to a whole block (bitmap and data) before the footer at its end.
fn assert_entries_sound(bytes: &[u8], label: &str) {
    let count = be32_at(bytes, 512 + 28) as usize;
    let block = be32_at(bytes, 512 + 32) as usize;
    let footer = bytes.len() - 512;
    assert!(is_footer(&bytes[footer..]), "{label}: no footer at the end");
    for index in 0..count {
        if let Some(at) = block_at(bytes, 1536, index) {
            assert!(
                at + 512 + block <= footer,
                "{label}: block {index} is not written"
            );
        }
    }
}

#[test]
fn interrupted_writes_leave_differencing_vhds_sound() {
    let base = fixtures::vdisk("mbr-fat.vhd");
    let base_logical = logical(&open_bytes(&base).unwrap(), &base);
    // The child holds copies of some sectors of its parent (the start of the
    // partition with its FATs, and sectors here and there), so blocks it
    // has hold the disk in part.
    let start = 1 << 20;
    let copies: Vec<(usize, Vec<u8>)> = [(start, 12), (start + 40 * 512, 3), (start + 0x1_2000, 1)]
        .into_iter()
        .map(|(at, count)| (at, base_logical[at..at + count * 512].to_vec()))
        .collect();
    let child = vhd_differencing(
        base_logical.len() as u64,
        BLOCK,
        id(2),
        &VhdParent::of(&base, "base.vhd"),
        &copies,
    );
    let original = child.bytes;
    assert_eq!(assert_fat_safe(&original, &base, "original"), Some(0));
    let unlimited = Failing::new(original.clone(), usize::MAX);
    change(&unlimited, &original, &base, 200_000).unwrap();
    let complete = unlimited.contents();
    let total = unlimited.made.load(Ordering::SeqCst);
    assert!(complete.len() > original.len(), "new blocks");
    assert_entries_sound(&complete, "complete");
    assert_eq!(assert_fat_safe(&complete, &base, "complete"), Some(0));
    assert!(total > 10, "{total} writes");
    for budget in 0..total {
        let label = format!("interrupted after {budget} of {total} writes");
        let file = Failing::new(original.clone(), budget);
        assert!(change(&file, &original, &base, 200_000).is_err(), "{label}");
        let bytes = file.contents();
        assert_entries_sound(&bytes, &label);
        assert_fat_safe(&bytes, &base, &label);
    }
}

/// Opens `bytes` as a VHD and, when it opens, reads its disk (at most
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

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn corrupted_differencing_headers_and_locators_never_panic(
        edits in prop::collection::vec(
            (0_usize..4, any::<prop::sample::Index>(), any::<u8>()),
            1..24,
        ),
        cut in prop::option::of(any::<prop::sample::Index>()),
    ) {
        let base = builder::vhd_fixed(&vec![0x5A; 256 << 10]);
        let mut parent = VhdParent::of(&base, "base.vhd");
        parent.locators.push((*b"W2ku", utf16le("/srv/disks/base.vhd")));
        parent.locators.push((*b"MacX", b"file:///srv/disks/base.vhd".to_vec()));
        let built = vhd_differencing(
            256 << 10,
            4096,
            id(3),
            &parent,
            &[(0, sectors(2, 1)), (4096 + 1024, sectors(1, 2)), (0x2_0000, sectors(9, 3))],
        );
        let mut bytes = built.bytes.clone();
        let len = bytes.len();
        // The parent fields and locator entries of the header, the locators'
        // data and the blocks, a block's sector bitmap, and the footer.
        let bitmap = built.blocks[0].unwrap() - 512;
        let ranges = [
            (built.header + 40, 1024 - 40),
            (built.locators[0], len - 512 - built.locators[0]),
            (bitmap, 512),
            (len - 512, 512),
        ];
        for (range, at, value) in edits {
            let (start, length) = ranges[range];
            bytes[start + at.index(length)] = value;
        }
        // Checksums kept right, so that parsing goes past them.
        builder::fix_vhd_checksum(&mut bytes[built.header..built.header + 1024], 36);
        builder::fix_vhd_checksum(&mut bytes[len - 512..], 64);
        if let Some(cut) = cut {
            bytes.truncate(cut.index(bytes.len()));
        }
        check_bounded(&bytes);
    }
}

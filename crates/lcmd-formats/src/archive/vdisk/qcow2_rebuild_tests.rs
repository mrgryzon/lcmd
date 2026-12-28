//! The refcount rebuild of QCOW2 images with the dirty bit: the qemu-made
//! dirty fixtures (stale refcounts, with and without internal snapshots) and
//! dirty copies of the other writable fixtures with their refcount blocks
//! wiped (every refcount order, compressed clusters, zero clusters,
//! subclusters with a snapshot) take a write and are then consistent without
//! leaks (`support/qcow2_check.rs`, like `qemu-img check`), clean, and read
//! as before plus the write; damaged tables (cycles, L2 tables and clusters
//! shared within the current disk, overflowing refcounts, tables and
//! clusters past the end of the file, wrong or missing COPIED flags) refuse
//! the writer before anything is written.
//!
//! Set `LCMD_KEEP_IMAGES=DIR` to keep the rebuilt images in `DIR` (to check
//! them with `qemu-img check`).
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::sync::{Arc, Mutex, PoisonError};

use super::super::device::{Disk, DiskWriter, ImageFile, WriteSupport};
use super::super::qcow2::{self, COPIED, OFFSET_MASK};
use super::super::test_fixtures;
use super::super::{DiskError, be32, be64};
use super::*;

#[path = "../../../tests/support/qcow2_check.rs"]
mod qcow2_check;

/// An image in memory that stays readable after the writer took it.
#[derive(Clone)]
struct Mem(Arc<Mutex<Cursor<Vec<u8>>>>);

impl Mem {
    fn new(bytes: Vec<u8>) -> Self {
        Self(Arc::new(Mutex::new(Cursor::new(bytes))))
    }

    fn contents(&self) -> Vec<u8> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_ref()
            .clone()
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

fn disk(bytes: &[u8]) -> Disk {
    qcow2::open(&mut Cursor::new(bytes), bytes.len() as u64, None).unwrap()
}

fn read_disk(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    disk(bytes)
        .reader(Cursor::new(bytes.to_vec()))
        .read_to_end(&mut out)
        .unwrap();
    out
}

fn dirty_bit(bytes: &[u8]) -> bool {
    be64(bytes, 72) & DIRTY != 0
}

fn set_be64(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_be_bytes());
}

fn cluster(bytes: &[u8]) -> usize {
    1 << be32(bytes, 20)
}

fn field(bytes: &[u8], at: usize) -> usize {
    usize::try_from(be64(bytes, at)).unwrap()
}

/// `bytes` with the dirty bit and its refcount blocks filled with `fill`
/// (stale refcounts).
fn dirty_and_stale(mut bytes: Vec<u8>, fill: u8) -> Vec<u8> {
    bytes[79] |= 1;
    let size = cluster(&bytes);
    let table = field(&bytes, 48);
    let entries = be32(&bytes, 56) as usize * size / 8;
    for slot in 0..entries {
        let block = field(&bytes, table + slot * 8);
        if block != 0 {
            bytes[block..block + size].fill(fill);
        }
    }
    bytes
}

/// The rebuild plan of `bytes`.
fn planned(bytes: &[u8]) -> Result<Rebuild, DiskError> {
    let mut source = Cursor::new(bytes);
    let layout = qcow2::layout(&mut source, bytes.len() as u64)?;
    plan(&mut source, bytes.len() as u64, &layout)
}

/// Opens a writer on `bytes` and writes `data` at disk byte `offset`: the
/// image afterwards, or the writer's error.
fn write(bytes: &[u8], offset: u64, data: &[u8]) -> Result<Vec<u8>, DiskError> {
    let opened = disk(bytes);
    let image = Mem::new(bytes.to_vec());
    let mut writer = DiskWriter::open(Box::new(image.clone()), bytes.len() as u64, &opened)?;
    writer.seek(SeekFrom::Start(offset))?;
    writer.write_all(data)?;
    writer.sync()?;
    drop(writer);
    Ok(image.contents())
}

/// Writes into `bytes` (dirty) and checks the result: clean, consistent
/// without leaks, the disk as before but for the write, the header as
/// before but for the refcount table, the dirty bit and the autoclear bits.
fn assert_rebuilt(name: &str, bytes: &[u8]) -> Vec<u8> {
    assert!(dirty_bit(bytes), "{name}");
    let before = read_disk(bytes);
    let data: Vec<u8> = (0..100_000_u32).map(|n| (n % 253) as u8).collect();
    let offset = 300_000;
    let after = write(bytes, offset, &data).unwrap_or_else(|error| panic!("{name}: {error}"));
    assert!(!dirty_bit(&after), "{name}: still dirty");
    assert_eq!(
        qcow2_check::check(&after),
        qcow2_check::Check::default(),
        "{name}"
    );
    let mut expected = before;
    let start = usize::try_from(offset).unwrap();
    expected[start..start + data.len()].copy_from_slice(&data);
    assert!(read_disk(&after) == expected, "{name}: disk contents");
    let header = |bytes: &[u8]| {
        let mut header = bytes[..104].to_vec();
        header[48..60].fill(0);
        header[79] &= !1;
        header[88..96].fill(0);
        header
    };
    assert_eq!(header(&after), header(bytes), "{name}: header");
    // For checks with `qemu-img check`.
    if let Some(dir) = std::env::var_os("LCMD_KEEP_IMAGES") {
        std::fs::create_dir_all(&dir).unwrap();
        let file = format!("rebuilt-{}", name.replace(" (", "-").replace(')', ""));
        std::fs::write(std::path::Path::new(&dir).join(file), &after).unwrap();
    }
    after
}

#[test]
fn qemu_made_dirty_images_get_exact_refcounts_before_the_first_write() {
    for name in ["qcow2-dirty.qcow2", "qcow2-dirty-snapshots.qcow2"] {
        let bytes = test_fixtures::vdisk(name);
        // Like `qemu-img check`, the check finds the stale refcounts.
        assert!(!qcow2_check::check(&bytes).errors.is_empty(), "{name}");
        let after = assert_rebuilt(name, &bytes);
        // The new structures lie after the old end of the image.
        assert!(be64(&after, 48) >= bytes.len() as u64, "{name}");
        // A second writer takes the image as a clean one.
        let again = write(&after, 2_000_000, &vec![0x42; 70_000]).unwrap();
        assert_eq!(
            qcow2_check::check(&again),
            qcow2_check::Check::default(),
            "{name}: again"
        );
    }
}

/// Every refcount order there is a fixture of (1, 16 and 64 bits),
/// compressed clusters, zero clusters, 512-byte clusters, subclusters (also
/// with a snapshot) and several snapshots: dirty copies whose refcount
/// blocks are all zeros or all ones.
#[test]
fn stale_refcounts_of_every_kind_are_rebuilt() {
    for name in [
        "qcow2-v3.qcow2",
        "qcow2-lazy.qcow2",
        "qcow2-refcount1.qcow2",
        "qcow2-refcount64.qcow2",
        "qcow2-512.qcow2",
        "qcow2-deflate.qcow2",
        "qcow2-zstd.qcow2",
        "qcow2-zero.qcow2",
        "qcow2-gpt.qcow2",
        "qcow2-snapshot.qcow2",
        "qcow2-snapshots.qcow2",
        "qcow2-subclusters.qcow2",
        "qcow2-subclusters-snapshot.qcow2",
        "qcow2-internal.qcow2",
    ] {
        for fill in [0, 0xFF] {
            let bytes = dirty_and_stale(test_fixtures::vdisk(name), fill);
            assert_rebuilt(&format!("{name} ({fill:#x})"), &bytes);
        }
    }
}

/// The first L1 entry and its L2 table of `bytes`.
fn first_l2(bytes: &[u8]) -> (usize, usize) {
    let l1 = field(bytes, 40);
    let l2 = usize::try_from(be64(bytes, l1) & OFFSET_MASK).unwrap();
    assert_ne!(l2, 0);
    (l1, l2)
}

/// The first allocated standard entry of the L2 table at `l2`.
fn first_data_entry(bytes: &[u8], l2: usize) -> usize {
    (0..cluster(bytes) / 8)
        .map(|index| l2 + index * 8)
        .find(|&entry| be64(bytes, entry) & OFFSET_MASK != 0)
        .unwrap()
}

/// Clears the COPIED flags of the L1 entry at `l1` and of every entry of
/// the L2 table at `l2`.
fn clear_copied(bytes: &mut [u8], l1: usize, l2: usize) {
    set_be64(bytes, l1, be64(bytes, l1) & !COPIED);
    for index in 0..cluster(bytes) / 8 {
        let entry = l2 + index * 8;
        set_be64(bytes, entry, be64(bytes, entry) & !COPIED);
    }
}

/// Asserts that a writer refuses `bytes` with an invalid-image error before
/// anything is written.
fn assert_refused(label: &str, bytes: &[u8]) {
    let opened = disk(bytes);
    let image = Mem::new(bytes.to_vec());
    let error = DiskWriter::open(Box::new(image.clone()), bytes.len() as u64, &opened)
        .map(|_| ())
        .unwrap_err();
    assert!(matches!(error, DiskError::Invalid(_)), "{label}: {error:?}");
    assert!(image.contents() == bytes, "{label}: changed");
}

#[test]
fn cycles_and_tables_used_twice_refuse_the_rebuild() {
    let good = dirty_and_stale(test_fixtures::vdisk("qcow2-v3.qcow2"), 0);
    let size = cluster(&good);
    let (l1, l2) = first_l2(&good);
    let l1_cluster = (l1 / size * size) as u64;
    let entry = first_data_entry(&good, l2);
    // An L2 entry pointing back to its own table, or to the L1 table.
    for (label, host) in [
        ("its own L2 table", l2 as u64),
        ("the L1 table", l1_cluster),
    ] {
        let mut bytes = good.clone();
        set_be64(&mut bytes, entry, COPIED | host);
        assert_refused(label, &bytes);
    }
    // Two data entries of one cluster.
    let mut bytes = good.clone();
    let other = (entry + 8..l2 + size)
        .step_by(8)
        .find(|&other| be64(&good, other) & OFFSET_MASK == 0)
        .unwrap();
    set_be64(&mut bytes, other, be64(&good, entry));
    assert_refused("a data cluster twice, both COPIED", &bytes);
    // An L1 entry pointing to the L1 table (the L1 table as an L2 table),
    // past the entries the disk needs (the reader never looks there; the
    // rebuild reads all `l1_size` of them).
    let mut bytes = good.clone();
    let entries = be32(&good, 36);
    bytes[36..40].copy_from_slice(&(entries + 1).to_be_bytes());
    set_be64(&mut bytes, l1 + entries as usize * 8, COPIED | l1_cluster);
    assert_refused("an L2 table that is the L1 table", &bytes);
    // A snapshot whose L1 table is the active one.
    let mut bytes = dirty_and_stale(test_fixtures::vdisk("qcow2-snapshot.qcow2"), 0);
    let entry = field(&bytes, 64);
    let active = be64(&bytes, 40);
    set_be64(&mut bytes, entry, active);
    assert_refused("a snapshot sharing the active L1 table", &bytes);
}

/// `bytes` (without snapshots) with an internal snapshot of its current
/// state appended, as `qemu-img snapshot -c` would make it: the snapshot
/// table and a copy of the L1 table in new clusters at the end, and the
/// COPIED flags of the current state's L1 and L2 tables cleared (everything
/// is shared now). The refcounts are left as they were.
fn with_snapshot(mut bytes: Vec<u8>) -> Vec<u8> {
    let size = cluster(&bytes);
    let l1 = field(&bytes, 40);
    let entries = be32(&bytes, 36) as usize;
    bytes.resize(bytes.len().next_multiple_of(size), 0);
    let table = bytes.len();
    let copy = table + size;
    bytes.resize(copy + (entries * 8).next_multiple_of(size), 0);
    for slot in 0..entries {
        let entry = be64(&bytes, l1 + slot * 8);
        let l2 = usize::try_from(entry & OFFSET_MASK).unwrap();
        set_be64(&mut bytes, l1 + slot * 8, entry & !COPIED);
        set_be64(&mut bytes, copy + slot * 8, entry & OFFSET_MASK);
        if l2 != 0 {
            clear_copied(&mut bytes, l1 + slot * 8, l2);
        }
    }
    // One entry: the L1 table, ID "1", name "s", the version 3 extra data
    // (the VM state size, 0, and the disk size).
    set_be64(&mut bytes, table, copy as u64);
    bytes[table + 8..table + 12].copy_from_slice(&u32::try_from(entries).unwrap().to_be_bytes());
    bytes[table + 12..table + 16].copy_from_slice(&[0, 1, 0, 1]);
    bytes[table + 36..table + 40].copy_from_slice(&16_u32.to_be_bytes());
    let disk_size = be64(&bytes, 24);
    set_be64(&mut bytes, table + 48, disk_size);
    bytes[table + 56] = b'1';
    bytes[table + 57] = b's';
    bytes[60..64].copy_from_slice(&1_u32.to_be_bytes());
    set_be64(&mut bytes, 64, table as u64);
    bytes
}

#[test]
fn l2_tables_shared_with_snapshots_are_counted_once_per_l1_entry() {
    let bytes = dirty_and_stale(with_snapshot(test_fixtures::vdisk("qcow2-v3.qcow2")), 0);
    let size = cluster(&bytes);
    let (_, l2) = first_l2(&bytes);
    let rebuild = planned(&bytes).unwrap();
    assert_eq!(rebuild.counts[l2 / size], 2);
    let data = usize::try_from(be64(&bytes, first_data_entry(&bytes, l2)) & OFFSET_MASK).unwrap();
    assert_eq!(rebuild.counts[data / size], 2);
    let before = read_disk(&bytes);
    let after = assert_rebuilt("a snapshot added by hand", &bytes);
    // The snapshot keeps the disk as it was.
    let mut snapshot = after.clone();
    let table = field(&after, 64);
    snapshot[40..48].copy_from_slice(&after[table..table + 8]);
    snapshot[60..64].fill(0);
    assert!(read_disk(&snapshot) == before);
}

/// Two entries of the current disk's L1 table that share an L2 table, or two
/// L2 entries mapping one cluster, would leave the other user without its
/// COPIED flag after a copy-on-write (an error for `qemu-img check`): the
/// writer is refused, with or without the flags.
#[test]
fn tables_and_clusters_shared_within_the_current_disk_refuse_the_rebuild() {
    // A sparse 4 GiB disk with 4 KiB clusters has free L1 entries.
    let good = dirty_and_stale(test_fixtures::vdisk("fat32-4g.qcow2"), 0);
    let (l1, l2) = first_l2(&good);
    let free = (1..be32(&good, 36) as usize)
        .map(|slot| l1 + slot * 8)
        .find(|&slot| be64(&good, slot) == 0)
        .unwrap();
    let mut bytes = good.clone();
    set_be64(&mut bytes, free, COPIED | l2 as u64);
    assert_refused("an L2 table shared, with COPIED flags", &bytes);
    clear_copied(&mut bytes, l1, l2);
    assert_refused("an L2 table shared, without COPIED flags", &bytes);
    // One data cluster in two L2 entries, without COPIED flags.
    let mut bytes = good.clone();
    let entry = first_data_entry(&good, l2);
    let other = (entry + 8..l2 + cluster(&good))
        .step_by(8)
        .find(|&other| be64(&good, other) & OFFSET_MASK == 0)
        .unwrap();
    let host = be64(&good, entry) & !COPIED;
    set_be64(&mut bytes, entry, host);
    set_be64(&mut bytes, other, host);
    assert_refused("a data cluster mapped twice", &bytes);
}

/// A cluster of the disk's own (one user) without its COPIED flag is
/// refused too: `qemu-img check` reports it.
#[test]
fn missing_copied_flags_refuse_the_rebuild() {
    let good = dirty_and_stale(test_fixtures::vdisk("qcow2-dirty.qcow2"), 0);
    let (l1, l2) = first_l2(&good);
    let entry = first_data_entry(&good, l2);
    let mut bytes = good.clone();
    set_be64(&mut bytes, entry, be64(&good, entry) & !COPIED);
    assert_refused("a data cluster", &bytes);
    let mut bytes = good.clone();
    set_be64(&mut bytes, l1, be64(&good, l1) & !COPIED);
    assert_refused("an L2 table", &bytes);
}

#[test]
fn refcounts_that_overflow_their_width_refuse_the_rebuild() {
    // 1-bit refcounts: the clusters shared with a snapshot have two users,
    // which one bit cannot count.
    let bytes = dirty_and_stale(
        with_snapshot(test_fixtures::vdisk("qcow2-refcount1.qcow2")),
        0,
    );
    assert!(matches!(planned(&bytes), Err(DiskError::Invalid(_))));
    assert_refused("1-bit refcounts of 2", &bytes);
    // 64-bit ones count them.
    let bytes = dirty_and_stale(
        with_snapshot(test_fixtures::vdisk("qcow2-refcount64.qcow2")),
        0,
    );
    assert_rebuilt("64-bit refcounts of 2", &bytes);
}

#[test]
fn tables_and_clusters_past_the_end_of_the_file_refuse_the_rebuild() {
    let good = test_fixtures::vdisk("qcow2-dirty.qcow2");
    let len = good.len() as u64;
    let size = cluster(&good) as u64;
    let (l1, l2) = first_l2(&good);
    let entry = first_data_entry(&good, l2);
    // A data cluster past the end.
    let mut bytes = good.clone();
    set_be64(&mut bytes, entry, COPIED | len.next_multiple_of(size));
    assert_refused("data past the end", &bytes);
    // Compressed sectors past the end.
    let mut bytes = good.clone();
    let x = 62 - (be32(&good, 20) - 8);
    set_be64(&mut bytes, entry, (1 << 62) | (200 << x) | (len - 512));
    assert_refused("compressed sectors past the end", &bytes);
    // A misaligned data cluster.
    let mut bytes = good.clone();
    set_be64(&mut bytes, entry, COPIED | (size + 512));
    assert_refused("misaligned", &bytes);
    // Reserved bits.
    let mut bytes = good.clone();
    set_be64(&mut bytes, entry, be64(&good, entry) | 0x2);
    assert_refused("reserved bits", &bytes);
    // An L1 table whose header size reaches past the end.
    let mut bytes = good.clone();
    let entries = u32::try_from((len - l1 as u64) / 8 + 1).unwrap();
    bytes[36..40].copy_from_slice(&entries.to_be_bytes());
    assert_refused("L1 table past the end", &bytes);
}

#[test]
fn copied_flags_of_shared_clusters_refuse_the_rebuild() {
    // qcow2-dirty-snapshots.qcow2: clusters shared with the snapshots have
    // no COPIED flag; one that had it would be written in place, changing a
    // snapshot.
    let good = test_fixtures::vdisk("qcow2-dirty-snapshots.qcow2");
    let size = cluster(&good);
    let (_, l2) = first_l2(&good);
    let rebuild = planned(&good).unwrap();
    let entry = (0..size / 8)
        .map(|index| l2 + index * 8)
        .find(|&entry| {
            let host = usize::try_from(be64(&good, entry) & OFFSET_MASK).unwrap();
            host != 0 && rebuild.counts[host / size] > 1
        })
        .unwrap();
    let mut bytes = good.clone();
    set_be64(&mut bytes, entry, be64(&good, entry) | COPIED);
    assert_refused("a shared cluster marked COPIED", &bytes);
}

#[test]
fn dirty_images_too_large_to_count_are_read_only_with_the_reason() {
    let bytes = test_fixtures::vdisk("qcow2-dirty.qcow2");
    let layout = qcow2::layout(&mut Cursor::new(&bytes), bytes.len() as u64).unwrap();
    let huge = MAX_REBUILD_CLUSTERS * layout.cluster() + 1;
    assert!(matches!(
        qcow2::write_support(&layout, huge),
        WriteSupport::ReadOnly(qcow2::DIRTY_WRITE_MESSAGE)
    ));
    assert!(matches!(
        qcow2::write_support(&layout, bytes.len() as u64),
        WriteSupport::Writable(_)
    ));
    // The corrupt bit still refuses the image.
    let mut corrupt = bytes.clone();
    corrupt[79] |= 2;
    let error = qcow2::open(&mut Cursor::new(&corrupt), corrupt.len() as u64, None).unwrap_err();
    assert!(error.to_string().contains("corrupt"), "{error}");
}

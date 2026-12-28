//! Writing into disk images below the archive layer: interrupted writes (a
//! failing image file at every point of an operation) leave QCOW2 images
//! consistent except for leaks, the block tables of dynamic VHD, VDI, VHDX
//! and sparse VMDK images without entries to unwritten data, and their FAT
//! volume readable (the FAT
//! writer refuses a volume whose FAT copies an interruption left different), writes
//! stay inside their partition, read-only containers say why, and damaged
//! images never make the writer panic. Split raw images take the same bytes
//! as the disk they were split from, in place in their parts, also when
//! interrupted.
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use proptest::prelude::*;

use super::device::{
    Disk, DiskWriter, ImageFile, ImageFiles, PartitionDevice, SplitMap, WriteSupport, open_split,
};
use super::filesystem::{FsDriver, ScanLimits, VolumeWriter};
use super::test_fixtures as fixtures;
use super::vm_builder;
use super::{DiskError, DiskImage, Volume, probe};
use crate::archive::fat::write::{FatWriteError, FatWriter, UnsafeVolume};
use crate::archive::fat::{FatError, FatVolume, Limits, Region};
use crate::archive::writable::FileWrite;
use crate::vfs::CancelToken;

#[path = "../../../tests/support/qcow2_check.rs"]
mod qcow2_check;

/// An image in memory whose writes (and syncs) fail once `budget` of them
/// were made: the failing write stores the whole sectors of its first half
/// (a torn write; disks write single sectors atomically), and everything
/// after it fails.
#[derive(Clone)]
struct Failing {
    data: Arc<Mutex<Cursor<Vec<u8>>>>,
    budget: Arc<Mutex<usize>>,
    made: Arc<AtomicUsize>,
    torn: Arc<AtomicBool>,
}

impl Failing {
    fn new(bytes: Vec<u8>, budget: usize) -> Self {
        Self {
            data: Arc::new(Mutex::new(Cursor::new(bytes))),
            budget: Arc::new(Mutex::new(budget)),
            made: Arc::new(AtomicUsize::new(0)),
            torn: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Another image file of the same disk (a part of a split image),
    /// holding `bytes`, that spends the same budget: the first write that
    /// fails in any of them is torn, and nothing is written after it.
    fn sharing(&self, bytes: Vec<u8>) -> Self {
        Self {
            data: Arc::new(Mutex::new(Cursor::new(bytes))),
            budget: self.budget.clone(),
            made: self.made.clone(),
            torn: self.torn.clone(),
        }
    }

    fn contents(&self) -> Vec<u8> {
        self.data.lock().unwrap().get_ref().clone()
    }

    /// Takes one write from the budget: `false` when it is spent.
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

fn interrupted() -> io::Error {
    io::Error::other("interrupted")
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
        // Torn: the whole sectors of the first half of the first failing
        // write land, then nothing more.
        if !self.torn.swap(true, Ordering::SeqCst) {
            let mut data = self.data.lock().unwrap();
            let start = data.position();
            let half = start + buffer.len() as u64 / 2;
            let end = half - half % 512;
            if end > start {
                let len = usize::try_from(end - start).unwrap();
                data.write_all(&buffer[..len])?;
            }
        }
        Err(interrupted())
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
            Err(interrupted())
        }
    }
}

/// The opened image and its first FAT volume.
fn open(bytes: &[u8]) -> (DiskImage, Volume) {
    let kind = probe(
        &bytes[..1024],
        &bytes[bytes.len() - 512..],
        bytes.len() as u64,
    )
    .unwrap();
    let (image, _) =
        DiskImage::open(Cursor::new(bytes.to_vec()), bytes.len() as u64, kind).unwrap();
    let volume = image
        .volumes
        .iter()
        .find(|volume| {
            volume
                .file_system
                .name()
                .is_some_and(|name| name.starts_with("FAT"))
        })
        .unwrap()
        .clone();
    (image, volume)
}

fn fat_writer(
    file: Failing,
    bytes_len: u64,
    image: &DiskImage,
    volume: &Volume,
) -> Result<Box<dyn VolumeWriter>, String> {
    fat_writer_on(file, bytes_len, &image.disk, volume)
}

/// [`fat_writer`] on `disk` (as read from `file` of `bytes_len` bytes).
fn fat_writer_on(
    file: Failing,
    bytes_len: u64,
    disk: &Disk,
    volume: &Volume,
) -> Result<Box<dyn VolumeWriter>, String> {
    let disk = DiskWriter::open(Box::new(file), bytes_len, disk).map_err(|e| e.to_string())?;
    let device = PartitionDevice::new(Arc::new(Mutex::new(disk)), volume.region)
        .map_err(|e| e.to_string())?;
    super::fat_fs::FatDriver
        .open_writer(
            Box::new(device),
            volume.region.len,
            ScanLimits {
                max_entries: 10_000,
                max_depth: 32,
            },
            &CancelToken::default(),
        )
        .map_err(|error| error.to_string())
}

/// Creates a folder, writes a file of `size` bytes into it, deletes
/// `README.TXT`, renames the folder and syncs: the first error ends it.
fn change(writer: &mut dyn VolumeWriter, size: usize) -> Result<(), String> {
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

/// The volume of `bytes` is readable, and the FAT writer either finds it
/// safe to change (returning how many clusters were lost) or refuses it
/// because the FAT copies differ (`None`): an update of the FAT interrupted
/// between its copies, which the writer notices instead of changing it.
fn assert_fat_safe(bytes: &[u8], label: &str) -> Option<u64> {
    let (image, volume) = open(bytes);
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

/// The disks of the internal snapshots of the QCOW2 image `bytes`, read
/// through lcmd: the header pointed to each snapshot's L1 table (without
/// snapshots, so nothing else changes).
fn snapshot_disks(bytes: &[u8]) -> Vec<Vec<u8>> {
    let mut disks = Vec::new();
    if !bytes.starts_with(b"QFI\xfb") {
        return disks;
    }
    let mut at = usize::try_from(be64(bytes, 64)).unwrap();
    for _ in 0..be32(bytes, 60) {
        let mut patched = bytes.to_vec();
        // The L1 table's size and offset, and no snapshots.
        patched[36..40].copy_from_slice(&bytes[at + 8..at + 12]);
        patched[40..48].copy_from_slice(&bytes[at..at + 8]);
        patched[60..64].fill(0);
        let (image, _) = open(&patched);
        let mut disk = Vec::new();
        image
            .disk
            .reader(Cursor::new(patched))
            .read_to_end(&mut disk)
            .unwrap();
        disks.push(disk);
        let id = usize::from(u16::from_be_bytes([bytes[at + 12], bytes[at + 13]]));
        let name = usize::from(u16::from_be_bytes([bytes[at + 14], bytes[at + 15]]));
        let extra = be32(bytes, at + 36) as usize;
        at = (at + 40 + extra + id + name).next_multiple_of(8);
    }
    disks
}

/// Runs the change with every possible number of successful writes before
/// the image fails, checking the image after each.
fn interrupt_everywhere(name: &str, size: usize, step: usize) {
    interrupt_image(name, &fixtures::vdisk(name), size, step, true);
}

/// [`interrupt_everywhere`] for the image `original`; `grows`: the change
/// needs new blocks.
fn interrupt_image(name: &str, original: &[u8], size: usize, step: usize, grows: bool) {
    interrupt_at(name, original, size, grows, |total| {
        (0..total).step_by(step).collect()
    });
}

/// The image `original` after the change with `size` bytes, interrupted
/// after `budget` writes (or not, with `usize::MAX`), and how many writes it
/// made.
fn changed(original: &[u8], size: usize, budget: usize) -> (Vec<u8>, Result<(), String>, usize) {
    let (image, volume) = open(original);
    let file = Failing::new(original.to_vec(), budget);
    let result = fat_writer(file.clone(), original.len() as u64, &image, &volume)
        .and_then(|mut writer| change(writer.as_mut(), size));
    (file.contents(), result, file.made.load(Ordering::SeqCst))
}

/// Runs the change on the image `original` with the numbers of successful
/// writes before the image fails that `budgets` picks from the total,
/// checking the image after each: consistent but for leaks (QCOW2),
/// snapshots unchanged, block tables sound (VHD, VDI, VHDX, VMDK; `grows`:
/// the change needs new blocks), the FAT volume safe to change.
fn interrupt_at(
    name: &str,
    original: &[u8],
    size: usize,
    grows: bool,
    budgets: impl FnOnce(usize) -> Vec<usize>,
) {
    let original = original.to_vec();
    let snapshots = snapshot_disks(&original);
    // Unlimited: how many writes the change makes.
    let (complete, result, total) = changed(&original, size, usize::MAX);
    result.unwrap();
    let qcow2 = complete.starts_with(b"QFI\xfb");
    // The dirty bit: the refcounts are rebuilt before the first change.
    let dirty = qcow2 && original[79] & 1 == 1;
    if qcow2 {
        assert_eq!(complete[79] & 1, 0, "{name}: complete, still dirty");
        let check = qcow2_check::check(&complete);
        assert_eq!(check, qcow2_check::Check::default(), "{name}: complete");
        assert!(
            snapshot_disks(&complete) == snapshots,
            "{name}: complete, the snapshots changed"
        );
    }
    let tables = check_block_table(&complete, &format!("{name}: complete"));
    if let Some((before, _)) = check_block_table(&original, name) {
        let (after, unreferenced) = tables.unwrap();
        if grows {
            assert!(after > before, "{name}: no new block ({before} → {after})");
        } else {
            assert_eq!(after, before, "{name}: written in place");
        }
        assert!(
            !unreferenced,
            "{name}: complete, but a block is not counted"
        );
    }
    assert_eq!(
        assert_fat_safe(&complete, name),
        Some(0),
        "{name}: complete"
    );
    assert!(total > 10, "{name}: {total} writes");
    for budget in budgets(total) {
        let label = format!("{name}: interrupted after {budget} of {total} writes");
        let (bytes, result, _) = changed(&original, size, budget);
        assert!(result.is_err(), "{label}");
        if dirty && bytes[48..60] == original[48..60] {
            // Before the header points to the new refcounts: the image as it
            // was (dirty, its refcounts to be rebuilt again) but for the
            // autoclear bits, unused clusters after its end.
            let mut expected = original.clone();
            expected[88..96].copy_from_slice(&bytes[88..96]);
            assert!(bytes[..original.len()] == expected[..], "{label}: changed");
        } else if qcow2 {
            let check = qcow2_check::check(&bytes);
            assert!(check.errors.is_empty(), "{label}: {check:?}");
            assert!(
                snapshot_disks(&bytes) == snapshots,
                "{label}: the snapshots changed"
            );
        }
        check_block_table(&bytes, &label);
        assert_fat_safe(&bytes, &label);
    }
}

fn be32(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn be64(bytes: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(bytes[at..at + 8].try_into().unwrap())
}

fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn le64(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

const MIB: u64 = 1 << 20;
const VHDX_HEADERS: [usize; 2] = [64 << 10, 128 << 10];

/// The valid VHDX headers of `bytes` (signature and CRC-32C): (slot,
/// sequence number, header).
fn vhdx_headers(bytes: &[u8]) -> Vec<(usize, u64, Vec<u8>)> {
    VHDX_HEADERS
        .iter()
        .enumerate()
        .filter_map(|(slot, &at)| {
            let mut header = bytes[at..at + 4096].to_vec();
            let stored = le32(&header, 4);
            header[4..8].fill(0);
            let valid = header.starts_with(b"head") && vm_builder::crc32c(&header) == stored;
            header[4..8].copy_from_slice(&stored.to_le_bytes());
            valid.then(|| (slot, le64(&header, 8), header))
        })
        .collect()
}

/// The block size, BAT and metadata region of a VHDX image (from its first
/// region table).
fn vhdx_layout(bytes: &[u8]) -> (u64, (u64, u64), (u64, u64)) {
    let table = 192 << 10;
    assert_eq!(&bytes[table..table + 4], b"regi");
    let mut bat = None;
    let mut metadata = None;
    for index in 0..le32(bytes, table + 8) as usize {
        let entry = table + 16 + index * 32;
        let region = (le64(bytes, entry + 16), u64::from(le32(bytes, entry + 24)));
        // The first bytes of the BAT and metadata region GUIDs.
        match le32(bytes, entry) {
            0x2DC2_7766 => bat = Some(region),
            0x8B7C_A206 => metadata = Some(region),
            _ => {}
        }
    }
    let metadata = metadata.unwrap();
    let at = usize::try_from(metadata.0).unwrap();
    let count = usize::from(u16::from_le_bytes([bytes[at + 10], bytes[at + 11]]));
    let block = (0..count)
        .map(|index| at + 32 + index * 32)
        .find(|entry| le32(bytes, *entry) == 0xCAA1_6737)
        .map(|entry| u64::from(le32(bytes, at + le32(bytes, entry + 16) as usize)))
        .unwrap();
    (block, bat.unwrap(), metadata)
}

/// Checks the block table of a dynamic VHD, VDI, VHDX or sparse VMDK image
/// (`None` for other images) as an interruption may leave it: every entry
/// refers to a whole block inside the image, after the headers and the
/// table, and no two to the same bytes; a VHD ends with its footer or (cut
/// off while a block was appended) with no footer at all, its copy at the
/// start intact; a VDI's count of allocated blocks is above every block
/// number in use; a VHDX has a valid header with an empty log (or one whose
/// log replays to such an image: its logged state is checked); the
/// redundant grain directory and tables of a VMDK hold the primary ones'
/// entries or (not written yet) zeros. Returns the blocks in use and whether
/// the image is behind its own bookkeeping (a VDI count ahead of its map,
/// VMDK redundant tables behind the primary ones).
fn check_block_table(bytes: &[u8], label: &str) -> Option<(usize, bool)> {
    let logged = bytes
        .starts_with(b"vhdxfile")
        .then(|| super::vhdx_log::replayed(bytes))
        .flatten();
    let bytes = logged.as_deref().unwrap_or(bytes);
    let len = bytes.len() as u64;
    let mut ranges = Vec::new();
    let mut unreferenced = false;
    if bytes.starts_with(b"conectix") && be32(bytes, 60) == 3 {
        let tail = &bytes[bytes.len() - 512..];
        assert!(
            tail == &bytes[..512] || !tail.starts_with(b"conectix"),
            "{label}: the footer at the end differs from its copy"
        );
        let data_end = if tail.starts_with(b"conectix") {
            len - 512
        } else {
            len
        };
        let header = usize::try_from(be64(bytes, 16)).unwrap();
        let table = usize::try_from(be64(bytes, header + 16)).unwrap();
        let entries = be32(bytes, header + 28) as usize;
        let block = u64::from(be32(bytes, header + 32));
        let bitmap = (block / 512).div_ceil(8).next_multiple_of(512);
        let metadata_end = (table + entries * 4) as u64;
        for index in 0..entries {
            let entry = be32(bytes, table + index * 4);
            if entry == u32::MAX {
                continue;
            }
            let start = u64::from(entry) * 512;
            let end = start + bitmap + block;
            assert!(
                start >= metadata_end && end <= data_end,
                "{label}: VHD block {index} at {start}..{end} of {len}"
            );
            ranges.push((start, end));
        }
    } else if bytes.len() >= 512 && le32(bytes, 0x40) == 0xBEDA_107F {
        let map = le32(bytes, 0x154) as usize;
        let data = u64::from(le32(bytes, 0x158));
        let block = u64::from(le32(bytes, 0x178));
        let entries = le32(bytes, 0x180) as usize;
        let allocated = le32(bytes, 0x184);
        for index in 0..entries {
            let entry = le32(bytes, map + index * 4);
            if entry >= 0xFFFF_FFFE {
                continue;
            }
            assert!(
                entry < allocated,
                "{label}: VDI block {index} is number {entry} of {allocated}"
            );
            let start = data + u64::from(entry) * block;
            let end = start + block;
            assert!(end <= len, "{label}: VDI block {index} at {start}..{end}");
            ranges.push((start, end));
        }
        unreferenced = ranges.len() < allocated as usize;
    } else if bytes.starts_with(b"vhdxfile") {
        let headers = vhdx_headers(bytes);
        let (_, _, current) = headers
            .iter()
            .max_by_key(|(_, sequence, _)| *sequence)
            .unwrap_or_else(|| panic!("{label}: no valid VHDX header"));
        assert!(
            logged.is_some() || current[48..64].iter().all(|byte| *byte == 0),
            "{label}"
        );
        let (block, bat, metadata) = vhdx_layout(bytes);
        for index in 0..usize::try_from(bat.1 / 8).unwrap() {
            let entry = le64(bytes, usize::try_from(bat.0).unwrap() + index * 8);
            match entry & 7 {
                0..=3 => continue,
                6 => {}
                state => panic!("{label}: VHDX BAT entry {index} in state {state}"),
            }
            let start = (entry >> 20) * MIB;
            let end = start + block;
            assert!(
                start >= MIB && end <= len,
                "{label}: VHDX block {index} at {start}..{end} of {len}"
            );
            for (at, size) in [bat, metadata] {
                assert!(
                    end <= at || start >= at + size,
                    "{label}: VHDX block {index} overlaps a region"
                );
            }
            ranges.push((start, end));
        }
    } else if bytes.starts_with(b"KDMV") && le32(bytes, 8) & (1 << 16) == 0 {
        // Compressed (streamOptimized) images: `vmdk_write_tests.rs`.
        let flags = le32(bytes, 8);
        let capacity = le64(bytes, 12);
        let grain = le64(bytes, 20) * 512;
        let gt_entries = le32(bytes, 44) as usize;
        let rgd = (flags & 2 != 0 && le64(bytes, 48) != 0)
            .then(|| usize::try_from(le64(bytes, 48) * 512).unwrap());
        let gd = usize::try_from(le64(bytes, 56) * 512).unwrap();
        let overhead = le64(bytes, 64) * 512;
        let tables =
            usize::try_from((capacity * 512).div_ceil(grain).div_ceil(gt_entries as u64)).unwrap();
        let gt_bytes = gt_entries as u64 * 4;
        let zero_grain = |entry: u32| entry == 0 || (entry == 1 && flags & 4 != 0);
        let mut grains = 0;
        for table in 0..tables {
            let primary = le32(bytes, gd + table * 4);
            let copy = rgd.map_or(0, |rgd| le32(bytes, rgd + table * 4));
            if primary == 0 {
                assert!(
                    copy == 0,
                    "{label}: VMDK redundant table {table} without a primary one"
                );
                continue;
            }
            for sector in [primary, copy].into_iter().filter(|sector| *sector != 0) {
                let start = u64::from(sector) * 512;
                assert!(start + gt_bytes <= len, "{label}: VMDK grain table {table}");
                ranges.push((start, start + gt_bytes));
            }
            if rgd.is_some() && copy == 0 {
                unreferenced = true;
            }
            for index in 0..gt_entries {
                let entry = le32(bytes, primary as usize * 512 + index * 4);
                if copy != 0 {
                    let redundant = le32(bytes, copy as usize * 512 + index * 4);
                    assert!(
                        redundant == entry || redundant == 0,
                        "{label}: VMDK grain {index} of table {table}: {entry} / {redundant}"
                    );
                    unreferenced |= redundant != entry;
                }
                if zero_grain(entry) {
                    continue;
                }
                let start = u64::from(entry) * 512;
                let end = start + grain;
                assert!(
                    start >= overhead && end <= len,
                    "{label}: VMDK grain {index} of table {table} at {start}..{end} of {len}"
                );
                ranges.push((start, end));
                grains += 1;
            }
        }
        ranges.sort_unstable();
        for pair in ranges.windows(2) {
            assert!(
                pair[0].1 <= pair[1].0,
                "{label}: VMDK data overlaps: {pair:?}"
            );
        }
        return Some((grains, unreferenced));
    } else {
        return None;
    }
    ranges.sort_unstable();
    for pair in ranges.windows(2) {
        assert!(pair[0].1 <= pair[1].0, "{label}: blocks overlap: {pair:?}");
    }
    Some((ranges.len(), unreferenced))
}

#[test]
fn interrupted_writes_leave_dynamic_vhds_without_entries_to_unwritten_blocks() {
    // 1.2 MB reach past the first 2 MiB block, which is all qemu-img stored.
    interrupt_everywhere("qcow2-mbr.vhd", 1_200_000, 1);
}

#[test]
fn interrupted_writes_leave_vdi_images_without_entries_to_unwritten_blocks() {
    // 1.2 MB reach the third 1 MiB block, which qemu-img left out.
    interrupt_everywhere("qcow2-mbr.vdi", 1_200_000, 1);
}

#[test]
fn interrupted_writes_leave_vhdx_images_without_entries_to_unwritten_blocks() {
    // 1.2 MB reach the third 1 MiB block, which qemu-img left out.
    interrupt_everywhere("qcow2-mbr.vhdx", 1_200_000, 1);
    // A fixed image: written in place, its headers updated first.
    interrupt_image(
        "gpt-fat-fixed.vhdx",
        &fixtures::vdisk("gpt-fat-fixed.vhdx"),
        200_000,
        1,
        false,
    );
}

/// A VHDX image with a log to replay: interrupted while the log is
/// replayed, while the headers are cleared and while the change is written,
/// it opens (replaying the log again where it is still there) with sound
/// block tables and a FAT volume that is safe to change.
#[test]
fn interrupted_writes_into_vhdx_images_with_a_log_replay_it_first() {
    for (name, logged, grows) in super::vhdx_log::tests::logged_images() {
        interrupt_image(name, &logged, 1_200_000, 1, grows);
    }
}

#[test]
fn interrupted_writes_leave_sparse_vmdk_images_without_entries_to_unwritten_grains() {
    // New 64 KiB grains, entered into the grain table and its redundant copy.
    interrupt_everywhere("qcow2-mbr.vmdk", 300_000, 1);
    // New grain tables (and redundant ones) for the new grains.
    interrupt_image("small-tables.vmdk", &small_tables_vmdk(), 150_000, 1, true);
}

/// `qcow2-mbr.img` as a sparse VMDK extent with 4 KiB grains, grain tables of
/// 16 entries (64 KiB of disk each; those without grains left out: directory
/// entry 0) and a redundant grain directory and tables after the grains.
fn small_tables_vmdk() -> Vec<u8> {
    let disk = fixtures::vdisk("qcow2-mbr.img");
    let descriptor = vm_builder::vmdk_descriptor(
        "monolithicSparse",
        "ffffffff",
        &["RW 8192 SPARSE \"small-tables.vmdk\""],
    );
    let built = vm_builder::vmdk_sparse(
        &disk,
        &vm_builder::VmdkOptions {
            grain: 8,
            gt_entries: 16,
            descriptor: Some(&descriptor),
            ..vm_builder::VmdkOptions::default()
        },
    );
    let mut bytes = built.bytes;
    let tables = built.gts.len();
    let gd = built.gd;
    let mut left_out = 0;
    for table in 0..tables {
        let at = le32(&bytes, gd + table * 4) as usize * 512;
        if bytes[at..at + 64].iter().all(|byte| *byte == 0) {
            bytes[gd + table * 4..gd + table * 4 + 4].fill(0);
            left_out += 1;
        }
    }
    assert!(left_out > 10 && left_out < tables, "{left_out} of {tables}");
    let rgd = bytes.len();
    bytes.resize(rgd + (tables * 4).div_ceil(512) * 512, 0);
    for table in 0..tables {
        let primary = le32(&bytes, gd + table * 4) as usize * 512;
        if primary == 0 {
            continue;
        }
        let copy = bytes.len();
        let entries = bytes[primary..primary + 512].to_vec();
        bytes.extend_from_slice(&entries);
        let sector = u32::try_from(copy / 512).unwrap();
        bytes[rgd + table * 4..rgd + table * 4 + 4].copy_from_slice(&sector.to_le_bytes());
    }
    bytes[48..56].copy_from_slice(&(rgd as u64 / 512).to_le_bytes());
    assert!(!check_block_table(&bytes, "small tables").unwrap().1);
    bytes
}

/// Before the first change, both VHDX headers get new `FileWriteGuid` and
/// `DataWriteGuid` values and the next sequence numbers: the header that is
/// not current first. Opening a writer, and later writes, change nothing.
#[test]
fn vhdx_headers_get_new_write_guids_before_the_first_change() {
    for name in ["qcow2-mbr.vhdx", "gpt-fat-fixed.vhdx"] {
        let bytes = fixtures::vdisk(name);
        let before = vhdx_headers(&bytes);
        let (current, sequence, header) = before
            .iter()
            .max_by_key(|(_, sequence, _)| *sequence)
            .cloned()
            .unwrap();
        let (image, _) = open(&bytes);
        let file = Failing::new(bytes.clone(), usize::MAX);
        let mut disk =
            DiskWriter::open(Box::new(file.clone()), bytes.len() as u64, &image.disk).unwrap();
        assert!(file.contents() == bytes, "{name}: opening writes nothing");
        disk.seek(SeekFrom::Start(disk.size() - 5)).unwrap();
        disk.write_all(b"tail!").unwrap();
        disk.sync().unwrap();
        let after = vhdx_headers(&file.contents());
        assert_eq!(after.len(), 2, "{name}: both headers valid");
        for (slot, number, written) in &after {
            let expected = if *slot == current {
                sequence + 2
            } else {
                sequence + 1
            };
            assert_eq!(*number, expected, "{name}: header {slot}");
            assert_ne!(written[16..32], header[16..32], "{name}: FileWriteGuid");
            assert_ne!(written[32..48], header[32..48], "{name}: DataWriteGuid");
            assert_eq!(written[16..48], after[0].2[16..48], "{name}: same GUIDs");
            // Version 4 GUIDs.
            assert_eq!(written[23] >> 4, 4, "{name}");
            // The log GUID, versions and log location stay.
            assert_eq!(written[48..], header[48..], "{name}");
        }
        // Later writes leave the headers alone.
        let written = file.contents();
        disk.seek(SeekFrom::Start(0)).unwrap();
        disk.write_all(b"again").unwrap();
        disk.sync().unwrap();
        let later = file.contents();
        assert!(later[..256 << 10] == written[..256 << 10], "{name}");
        // A new reader reads what was written.
        let (image, _) = open(&later);
        let mut all = Vec::new();
        image
            .disk
            .reader(Cursor::new(later.clone()))
            .read_to_end(&mut all)
            .unwrap();
        assert_eq!(&all[..5], b"again", "{name}");
        assert_eq!(&all[all.len() - 5..], b"tail!", "{name}");
    }
}

/// New VMDK grains go to the end of the file, aligned to the grain size; the
/// grain table and its redundant copy get the entry, the descriptor a new
/// content ID (and nothing else changes in it). A grain table that did not
/// exist is made, in both directories; zero grains are replaced.
#[test]
fn sparse_vmdk_grains_and_grain_tables_are_appended() {
    let bytes = fixtures::vdisk("qcow2-mbr.vmdk");
    let (image, _) = open(&bytes);
    let file = Failing::new(bytes.clone(), usize::MAX);
    let mut disk =
        DiskWriter::open(Box::new(file.clone()), bytes.len() as u64, &image.disk).unwrap();
    disk.seek(SeekFrom::Start(disk.size() - 5)).unwrap();
    disk.write_all(b"tail!").unwrap();
    disk.sync().unwrap();
    let after = file.contents();
    assert_eq!(after.len(), bytes.len() + (64 << 10));
    assert_eq!(&after[after.len() - 5..], b"tail!");
    let (grains, behind) = check_block_table(&after, "tail").unwrap();
    assert_eq!(grains, check_block_table(&bytes, "before").unwrap().0 + 1);
    assert!(!behind, "the redundant table has the new entry");
    // The descriptor: only the eight digits of the CID changed.
    let text = |bytes: &[u8]| String::from_utf8_lossy(&bytes[512..1024]).into_owned();
    let (old, new) = (text(&bytes), text(&after));
    let cid = old.find("CID=").unwrap() + 4;
    assert_ne!(old[cid..cid + 8], new[cid..cid + 8]);
    assert!(
        new[cid..cid + 8]
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    );
    assert_eq!(old[..cid], new[..cid]);
    assert_eq!(old[cid + 8..], new[cid + 8..]);
    // The rest of the descriptor (20 sectors from sector 1).
    assert_eq!(bytes[1024..21 * 512], after[1024..21 * 512]);
    // Read back by a new reader, and the snapshot of the writer.
    let mut source = fixtures::vdisk("qcow2-mbr.img");
    let end = source.len();
    source[end - 5..].copy_from_slice(b"tail!");
    let (image, _) = open(&after);
    let mut all = Vec::new();
    image
        .disk
        .reader(Cursor::new(after.clone()))
        .read_to_end(&mut all)
        .unwrap();
    assert!(all == source, "reads like the raw disk");
    let mut all = Vec::new();
    image
        .disk
        .with_map(disk.snapshot().unwrap())
        .reader(Cursor::new(after))
        .read_to_end(&mut all)
        .unwrap();
    assert!(all == source, "the snapshot reads the same");

    // Grain tables that do not exist yet.
    let bytes = small_tables_vmdk();
    let (image, _) = open(&bytes);
    let gd = usize::try_from(le64(&bytes, 56) * 512).unwrap();
    let rgd = usize::try_from(le64(&bytes, 48) * 512).unwrap();
    let last = 63;
    assert_eq!(le32(&bytes, gd + last * 4), 0);
    let file = Failing::new(bytes.clone(), usize::MAX);
    let mut disk =
        DiskWriter::open(Box::new(file.clone()), bytes.len() as u64, &image.disk).unwrap();
    disk.seek(SeekFrom::Start(disk.size() - 5)).unwrap();
    disk.write_all(b"tail!").unwrap();
    disk.sync().unwrap();
    let after = file.contents();
    let primary = le32(&after, gd + last * 4) as usize * 512;
    let copy = le32(&after, rgd + last * 4) as usize * 512;
    assert!(primary >= bytes.len() && copy >= bytes.len() && primary != copy);
    assert_eq!(after[primary..primary + 64], after[copy..copy + 64]);
    let grain = le32(&after, primary + 15 * 4) as usize * 512;
    assert_eq!(grain % 4096, 0, "aligned to the grain size");
    assert_eq!(&after[grain + 4091..grain + 4096], b"tail!");
    assert!(!check_block_table(&after, "new table").unwrap().1);

    // Zero grains (entry 1) get a grain of their own.
    let disk_bytes = fixtures::vdisk("qcow2-mbr.img");
    let bytes = vm_builder::vmdk_sparse(
        &disk_bytes,
        &vm_builder::VmdkOptions {
            version: 2,
            zero_grains: true,
            ..vm_builder::VmdkOptions::default()
        },
    )
    .bytes;
    let (image, _) = open(&bytes);
    let file = Failing::new(bytes.clone(), usize::MAX);
    let mut disk =
        DiskWriter::open(Box::new(file.clone()), bytes.len() as u64, &image.disk).unwrap();
    disk.seek(SeekFrom::Start(disk.size() - 5)).unwrap();
    disk.write_all(b"tail!").unwrap();
    disk.sync().unwrap();
    let after = file.contents();
    assert!(after.len() > bytes.len());
    let (image, _) = open(&after);
    let mut all = Vec::new();
    image
        .disk
        .reader(Cursor::new(after))
        .read_to_end(&mut all)
        .unwrap();
    let mut source = disk_bytes;
    let end = source.len();
    source[end - 5..].copy_from_slice(b"tail!");
    assert!(all == source);
}

#[test]
fn interrupted_writes_leave_qcow2_images_consistent_but_for_leaks() {
    interrupt_everywhere("qcow2-v3.qcow2", 150_000, 1);
}

#[test]
fn interrupted_writes_with_small_clusters_and_compressed_clusters() {
    // Many L2 tables and refcount blocks.
    interrupt_everywhere("qcow2-512.qcow2", 40_000, 3);
    // Compressed clusters replaced.
    interrupt_everywhere("qcow2-deflate.qcow2", 70_000, 1);
}

#[test]
fn interrupted_writes_leave_qcow2_snapshots_unchanged() {
    // The L2 table and every cluster shared with a snapshot.
    interrupt_everywhere("qcow2-snapshot.qcow2", 150_000, 1);
    // Clusters shared with two snapshots, one, or none.
    interrupt_everywhere("qcow2-snapshots.qcow2", 150_000, 1);
}

/// The dirty QCOW2 fixtures (stale refcounts, one with snapshots) and a dirty
/// copy of `qcow2-subclusters-snapshot.qcow2` with its refcount blocks
/// wiped: interrupted while their refcounts are rebuilt (at every write and
/// sync: before the header points to the new ones the image is as it was)
/// and while the change is written.
#[test]
fn interrupted_writes_into_dirty_qcow2_images_rebuild_their_refcounts_first() {
    interrupt_everywhere("qcow2-dirty.qcow2", 150_000, 1);
    interrupt_everywhere("qcow2-dirty-snapshots.qcow2", 150_000, 1);
    let name = "qcow2-subclusters-snapshot.qcow2";
    let mut bytes = fixtures::vdisk(name);
    bytes[79] |= 1;
    let cluster = 1_usize << be32(&bytes, 20);
    let table = usize::try_from(be64(&bytes, 48)).unwrap();
    for slot in 0..cluster / 8 {
        let block = usize::try_from(be64(&bytes, table + slot * 8)).unwrap();
        if block != 0 {
            bytes[block..block + cluster].fill(0);
        }
    }
    interrupt_image(name, &bytes, 150_000, 1, true);
}

#[test]
fn interrupted_writes_with_subclusters() {
    interrupt_everywhere("qcow2-subclusters.qcow2", 150_000, 1);
    interrupt_everywhere("qcow2-subclusters-snapshot.qcow2", 150_000, 1);
}

/// The 64-bit refcounts of 512-byte clusters fill the refcount table (one
/// cluster: 2 MiB of image) of `qcow2-refcount64.qcow2`: the change moves it.
/// Interrupted at every write around the move (found by bisection: the first
/// budget after which the header points elsewhere) and at a sample of the
/// others.
#[test]
fn interrupted_refcount_table_moves_leave_qcow2_images_consistent() {
    const NAME: &str = "qcow2-refcount64.qcow2";
    const SIZE: usize = 2_500_000;
    let original = fixtures::vdisk(NAME);
    interrupt_at(NAME, &original, SIZE, true, |total| {
        let moved = |budget: usize| changed(&original, SIZE, budget).0[48..60] != original[48..60];
        let (mut low, mut high) = (0, total);
        while low < high {
            let middle = usize::midpoint(low, high);
            if moved(middle) {
                high = middle;
            } else {
                low = middle + 1;
            }
        }
        assert!(low < total, "the refcount table never moved");
        let mut budgets: Vec<usize> = (low.saturating_sub(40)..(low + 40).min(total)).collect();
        budgets.extend((0..total).step_by(total / 40));
        budgets
    });
}

#[path = "vmdk_write_tests.rs"]
mod vmdk_writes;

#[test]
fn interrupted_writes_leave_raw_disks_safe_to_change() {
    interrupt_everywhere("qcow2-mbr.img", 150_000, 1);
}

/// The later parts of a split image in memory (image files 1 and up).
#[derive(Clone)]
struct MemoryParts(Vec<Failing>);

impl std::fmt::Debug for MemoryParts {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "MemoryParts({})", self.0.len())
    }
}

impl MemoryParts {
    fn part(&self, file: u32) -> io::Result<Failing> {
        usize::try_from(file)
            .ok()
            .and_then(|file| file.checked_sub(1))
            .and_then(|index| self.0.get(index))
            .cloned()
            .ok_or_else(|| io::Error::other("no such part"))
    }
}

impl ImageFiles for MemoryParts {
    fn open(&self, file: u32) -> io::Result<Box<dyn crate::vfs::ReadSeek + Send>> {
        Ok(Box::new(self.part(file)?))
    }

    fn open_writable(&self, file: u32) -> io::Result<Box<dyn ImageFile>> {
        Ok(Box::new(self.part(file)?))
    }
}

/// `original` split into parts of `part` bytes after the FAT change with
/// `size` bytes, interrupted after `budget` writes (or not, with
/// `usize::MAX`): the parts joined, their sizes, the result and how many
/// writes it made.
fn split_changed(
    original: &[u8],
    part: usize,
    size: usize,
    budget: usize,
) -> (Vec<u8>, Vec<usize>, Result<(), String>, usize) {
    let (_, volume) = open(original);
    let first = Failing::new(original[..part].to_vec(), budget);
    let later: Vec<Failing> = original[part..]
        .chunks(part)
        .map(|bytes| first.sharing(bytes.to_vec()))
        .collect();
    let disk = Disk::new(
        original.len() as u64,
        Arc::new(SplitMap {
            part_bytes: part as u64,
        }),
    )
    .with_files(Arc::new(MemoryParts(later.clone())))
    .writable(WriteSupport::Writable(open_split));
    let result = fat_writer_on(first.clone(), part as u64, &disk, &volume)
        .and_then(|mut writer| change(writer.as_mut(), size));
    let parts: Vec<Vec<u8>> = std::iter::once(&first)
        .chain(&later)
        .map(Failing::contents)
        .collect();
    (
        parts.concat(),
        parts.iter().map(Vec::len).collect(),
        result,
        first.made.load(Ordering::SeqCst),
    )
}

/// The sizes of the parts of `len` bytes cut into parts of `part` bytes.
fn part_sizes(len: usize, part: usize) -> Vec<usize> {
    (0..len.div_ceil(part))
        .map(|index| part.min(len - index * part))
        .collect()
}

#[test]
fn split_raw_images_take_the_same_bytes_as_their_source() {
    let original = fixtures::vdisk("gpt-fat.img");
    let (unsplit, result, _) = changed(&original, 150_000, usize::MAX);
    result.unwrap();
    // Parts of 1 MiB (as `split -b 1M`; the FAT partition spans two), of a
    // size that is no multiple of a sector, and many small ones (more than
    // a writer keeps open).
    for part in [1 << 20, 1_000_000, 65_537] {
        let (bytes, sizes, result, _) = split_changed(&original, part, 150_000, usize::MAX);
        result.unwrap();
        assert_eq!(
            sizes,
            part_sizes(original.len(), part),
            "{part}: no part grows"
        );
        let differs = bytes.iter().zip(&unsplit).position(|(a, b)| a != b);
        assert_eq!(differs, None, "{part}: differs from the unsplit image");
        assert_eq!(bytes.len(), unsplit.len());
    }
}

#[test]
fn interrupted_writes_leave_split_raw_images_safe_to_change() {
    let original = fixtures::vdisk("gpt-fat.img");
    for part in [1 << 20, 1_000_000] {
        let (complete, _, result, total) = split_changed(&original, part, 150_000, usize::MAX);
        result.unwrap();
        assert_eq!(assert_fat_safe(&complete, "complete"), Some(0));
        assert!(total > 10, "{part}: {total} writes");
        for budget in 0..total {
            let label =
                format!("parts of {part} bytes: interrupted after {budget} of {total} writes");
            let (bytes, sizes, result, _) = split_changed(&original, part, 150_000, budget);
            assert!(result.is_err(), "{label}");
            assert_eq!(sizes, part_sizes(original.len(), part), "{label}");
            assert_fat_safe(&bytes, &label);
        }
    }
}

#[test]
fn partition_devices_never_write_outside_their_partition() {
    let original = fixtures::vdisk("qcow2-mbr.img");
    let (image, volume) = open(&original);
    let file = Failing::new(original.clone(), usize::MAX);
    let disk =
        DiskWriter::open(Box::new(file.clone()), original.len() as u64, &image.disk).unwrap();
    let shared = Arc::new(Mutex::new(disk));
    let mut device = PartitionDevice::new(shared.clone(), volume.region).unwrap();
    // Past the end, and across it: refused before anything is written.
    device.seek(SeekFrom::Start(volume.region.len)).unwrap();
    assert!(device.write(b"x").is_err());
    let mut device = PartitionDevice::new(shared, volume.region).unwrap();
    device.seek(SeekFrom::End(-2)).unwrap();
    assert_eq!(
        device.write(b"abcd").unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );
    // A partition past the end of the disk cannot be opened.
    let disk =
        DiskWriter::open(Box::new(file.clone()), original.len() as u64, &image.disk).unwrap();
    let beyond = Region {
        offset: volume.region.offset,
        len: original.len() as u64,
    };
    assert!(PartitionDevice::new(Arc::new(Mutex::new(disk)), beyond).is_err());
    assert_eq!(file.contents(), original);
    // Reads stop at the end of the partition.
    let disk = DiskWriter::open(Box::new(file), original.len() as u64, &image.disk).unwrap();
    let mut device = PartitionDevice::new(Arc::new(Mutex::new(disk)), volume.region).unwrap();
    device.seek(SeekFrom::End(-3)).unwrap();
    let mut tail = Vec::new();
    device.read_to_end(&mut tail).unwrap();
    assert_eq!(tail.len(), 3);
}

#[test]
fn fixed_vhds_keep_their_footer() {
    let original = fixtures::vdisk("fat16-fixed.vhd");
    let (image, _) = open(&original);
    let len = original.len() as u64;
    let file = Failing::new(original.clone(), usize::MAX);
    let mut disk = DiskWriter::open(Box::new(file.clone()), len, &image.disk).unwrap();
    assert_eq!(disk.size(), len - 512);
    disk.seek(SeekFrom::Start(disk.size() - 4)).unwrap();
    disk.write_all(b"last").unwrap();
    assert!(disk.write(b"!").is_err(), "past the end of the disk");
    let bytes = file.contents();
    assert_eq!(&bytes[bytes.len() - 516..bytes.len() - 512], b"last");
    assert_eq!(bytes[bytes.len() - 512..], original[original.len() - 512..]);
}

#[test]
fn containers_that_cannot_be_written_say_why() {
    // A descriptor without extent files (a ZERO extent).
    let text = vm_builder::vmdk_descriptor("monolithicFlat", "ffffffff", &["RW 8192 ZERO"]);
    let disk = super::open_disk(
        &mut Cursor::new(text.as_bytes()),
        text.len() as u64,
        super::ContainerKind::VMDK,
    )
    .unwrap();
    let error = DiskWriter::open(
        Box::new(Failing::new(text.as_bytes().to_vec(), 0)),
        text.len() as u64,
        &disk,
    )
    .unwrap_err();
    assert!(
        matches!(&error, DiskError::Unsupported(reason) if reason == super::vmdk::EXTENT_ACCESS_WRITE_MESSAGE),
        "{error}"
    );
}

/// QCOW2 images whose refcount table is missing or overlaps the L1 table are
/// read-only; a damaged refcount table entry refuses the writer.
#[test]
fn damaged_refcount_tables_refuse_writing() {
    let original = fixtures::vdisk("qcow2-v3.qcow2");
    let be64 = |bytes: &[u8], at: usize| u64::from_be_bytes(bytes[at..at + 8].try_into().unwrap());
    // No refcount table.
    let mut bytes = original.clone();
    bytes[56..60].copy_from_slice(&0_u32.to_be_bytes());
    let (image, _) = open(&bytes);
    assert!(matches!(
        image.disk.write_support(),
        super::WriteSupport::ReadOnly(super::qcow2::REFCOUNT_WRITE_MESSAGE)
    ));
    // A refcount block entry pointing into the header.
    let mut bytes = original.clone();
    let table = usize::try_from(be64(&bytes, 48)).unwrap();
    bytes[table..table + 8].copy_from_slice(&512_u64.to_be_bytes());
    let (image, _) = open(&bytes);
    let error = DiskWriter::open(
        Box::new(Failing::new(bytes.clone(), usize::MAX)),
        bytes.len() as u64,
        &image.disk,
    )
    .unwrap_err();
    assert!(matches!(error, DiskError::Invalid(_)), "{error}");
}

/// A writer that fills the refcount table (one cluster of 64 entries, 64-bit
/// refcounts in 512-byte blocks: 2 MiB of image) moves it to a larger one at
/// the end of the image, frees the old one and leaves the image consistent
/// without leaks.
#[test]
fn a_full_refcount_table_moves_to_a_larger_one() {
    let bytes = fixtures::vdisk("qcow2-refcount64.qcow2");
    let (after, result, _) = changed(&bytes, 2_500_000, usize::MAX);
    result.unwrap();
    assert_eq!(be32(&bytes, 56), 1);
    assert!(be32(&after, 56) > 1, "{} clusters", be32(&after, 56));
    assert!(be64(&after, 48) > be64(&bytes, 48));
    assert!(after.len() > 2 << 20);
    assert_eq!(qcow2_check::check(&after), qcow2_check::Check::default());
    assert_eq!(assert_fat_safe(&after, "moved refcount table"), Some(0));
    // A second writer takes the moved table and grows the image further.
    let (image, volume) = open(&after);
    let file = Failing::new(after.clone(), usize::MAX);
    let mut writer = fat_writer(file.clone(), after.len() as u64, &image, &volume).unwrap();
    let data = vec![7; 300_000];
    let write = FileWrite {
        now: UNIX_EPOCH,
        overwrite: false,
    };
    writer
        .write_file(
            "again.bin",
            &mut data.as_slice(),
            None,
            write,
            &CancelToken::default(),
        )
        .unwrap();
    writer.sync().unwrap();
    drop(writer);
    let again = file.contents();
    assert!(again.len() > after.len());
    assert_eq!(qcow2_check::check(&again), qcow2_check::Check::default());
    assert_eq!(assert_fat_safe(&again, "written again"), Some(0));
}

/// The L2 entry of the cluster at disk offset `offset` of the QCOW2 image
/// `bytes` with extended L2 entries: its offset in the image, the entry and
/// its subcluster bitmap.
fn extended_entry(bytes: &[u8], offset: u64) -> (usize, u64, u64) {
    let cluster = 1_u64 << be32(bytes, 20);
    let entries = cluster / 16;
    let l1 = usize::try_from(be64(bytes, 40)).unwrap();
    let slot = usize::try_from(offset / cluster / entries).unwrap();
    let l2 = be64(bytes, l1 + slot * 8) & 0x00FF_FFFF_FFFF_FE00;
    let at = usize::try_from(l2 + offset / cluster % entries * 16).unwrap();
    (at, be64(bytes, at), be64(bytes, at + 8))
}

/// A write into a subcluster that is not allocated, in a cluster with
/// allocated ones (qemu-img stores only those), lands in place: the
/// subclusters that were not allocated become zeros, every one is marked
/// allocated, and the disk reads like the raw disk with the write.
#[test]
fn writes_into_unallocated_subclusters_keep_the_cluster() {
    let bytes = fixtures::vdisk("qcow2-subclusters.qcow2");
    let raw = fixtures::vdisk("qcow2-mbr.img");
    let cluster = 1_u64 << be32(&bytes, 20);
    let sub = cluster / 32;
    // A cluster of the disk's own with allocated and unallocated subclusters,
    // the first unallocated one after an allocated one.
    let (offset, at, entry) = (0..raw.len() as u64 / cluster)
        .find_map(|index| {
            let (at, entry, bitmap) = extended_entry(&bytes, index * cluster);
            let allocated = bitmap & 0xFFFF_FFFF;
            let first = (allocated != 0 && allocated != 0xFFFF_FFFF && entry >> 63 == 1)
                .then(|| {
                    (1..32).find(|bit| allocated >> bit & 1 == 0 && allocated >> (bit - 1) & 1 == 1)
                })
                .flatten()?;
            Some((index * cluster + first * sub, at, entry))
        })
        .expect("a partly allocated cluster");
    let (image, _) = open(&bytes);
    let file = Failing::new(bytes.clone(), usize::MAX);
    let mut disk =
        DiskWriter::open(Box::new(file.clone()), bytes.len() as u64, &image.disk).unwrap();
    disk.seek(SeekFrom::Start(offset + 100)).unwrap();
    disk.write_all(b"subcluster").unwrap();
    disk.sync().unwrap();
    let after = file.contents();
    assert_eq!(be64(&after, at), entry, "the cluster stays where it was");
    assert_eq!(
        be64(&after, at + 8),
        0xFFFF_FFFF,
        "every subcluster allocated"
    );
    assert_eq!(qcow2_check::check(&after), qcow2_check::Check::default());
    let mut expected = raw;
    let offset = usize::try_from(offset).unwrap();
    expected[offset + 100..offset + 110].copy_from_slice(b"subcluster");
    let (image, _) = open(&after);
    let mut all = Vec::new();
    image
        .disk
        .reader(Cursor::new(after))
        .read_to_end(&mut all)
        .unwrap();
    assert!(all == expected, "reads like the raw disk with the write");
}

/// Before the first write into a block of a dynamic VHD, the sectors its
/// bitmap marks as not stored (zeros to a VHD reader) are zeroed and the
/// whole bitmap is set; blocks of the test builder and new blocks have every
/// bit set already.
#[test]
fn dynamic_vhds_set_the_sector_bitmap_of_written_blocks() {
    let mut bytes = fixtures::vdisk("qcow2-mbr.vhd");
    let (image, _) = open(&bytes);
    let header = usize::try_from(be64(&bytes, 16)).unwrap();
    let table = usize::try_from(be64(&bytes, header + 16)).unwrap();
    let bitmap = be32(&bytes, table) as usize * 512;
    let data = bitmap + 512;
    assert!(bytes[bitmap..data].iter().all(|byte| *byte == 0xFF));
    // Sectors 8 to 15 (an unused stretch before the partition): not stored,
    // with leftovers in them that a VHD reader never shows.
    bytes[bitmap + 1] = 0;
    bytes[data + 8 * 512..data + 16 * 512].fill(0xAA);
    let file = Failing::new(bytes.clone(), usize::MAX);
    let mut disk =
        DiskWriter::open(Box::new(file.clone()), bytes.len() as u64, &image.disk).unwrap();
    disk.seek(SeekFrom::Start(100 * 512)).unwrap();
    disk.write_all(b"written").unwrap();
    disk.sync().unwrap();
    let after = file.contents();
    assert_eq!(after.len(), bytes.len(), "no new block");
    assert!(after[bitmap..data].iter().all(|byte| *byte == 0xFF));
    assert!(
        after[data + 8 * 512..data + 16 * 512]
            .iter()
            .all(|byte| *byte == 0)
    );
    assert_eq!(&after[data + 100 * 512..data + 100 * 512 + 7], b"written");
    // Everything else is as it was.
    let mut expected = bytes;
    expected[bitmap + 1] = 0xFF;
    expected[data + 8 * 512..data + 16 * 512].fill(0);
    expected[data + 100 * 512..data + 100 * 512 + 7].copy_from_slice(b"written");
    assert!(after == expected);
}

/// New blocks of a dynamic VHD go where the footer was, the footer after
/// them; new VDI blocks get the next block number and the header counts them.
#[test]
fn new_blocks_are_appended_and_counted() {
    for name in ["qcow2-mbr.vhd", "qcow2-mbr.vdi"] {
        let bytes = fixtures::vdisk(name);
        let (image, _) = open(&bytes);
        let file = Failing::new(bytes.clone(), usize::MAX);
        let mut disk =
            DiskWriter::open(Box::new(file.clone()), bytes.len() as u64, &image.disk).unwrap();
        // The last bytes of the disk lie in a block qemu-img left out.
        disk.seek(SeekFrom::Start(disk.size() - 5)).unwrap();
        disk.write_all(b"tail!").unwrap();
        disk.sync().unwrap();
        let after = file.contents();
        let (blocks, unreferenced) = check_block_table(&after, name).unwrap();
        assert_eq!(
            blocks,
            check_block_table(&bytes, name).unwrap().0 + 1,
            "{name}"
        );
        assert!(!unreferenced, "{name}");
        if bytes.starts_with(b"conectix") {
            // 2 MiB of data and its 512-byte bitmap where the footer was.
            assert_eq!(after.len(), bytes.len() + (2 << 20) + 512, "{name}");
            assert_eq!(after[after.len() - 512..], bytes[..512], "{name}");
            assert_eq!(&after[after.len() - 517..after.len() - 512], b"tail!");
        } else {
            assert_eq!(after.len(), bytes.len() + (1 << 20), "{name}");
            assert_eq!(le32(&after, 0x184), le32(&bytes, 0x184) + 1, "{name}");
            assert_eq!(&after[after.len() - 5..], b"tail!");
        }
        // Read back by a new reader, and the snapshot of the writer.
        let (image, _) = open(&after);
        let mut reader = image.disk.reader(Cursor::new(after.clone()));
        let mut all = Vec::new();
        reader.read_to_end(&mut all).unwrap();
        assert_eq!(&all[all.len() - 5..], b"tail!", "{name}");
        let mut source = fixtures::vdisk("qcow2-mbr.img");
        let end = source.len();
        source[end - 5..].copy_from_slice(b"tail!");
        assert!(all == source, "{name}: reads like the raw disk");
        let snapshot = image.disk.with_map(disk.snapshot().unwrap());
        let mut all = Vec::new();
        snapshot
            .reader(Cursor::new(after))
            .read_to_end(&mut all)
            .unwrap();
        assert!(all == source, "{name}: the snapshot reads the same");
    }
}

/// A VDI header that counts more blocks than the image holds would put the
/// next block far past its end: the writer refuses it, writing nothing.
#[test]
fn vdi_counts_past_the_end_of_the_image_refuse_the_writer() {
    let mut bytes = fixtures::vdisk("qcow2-mbr.vdi");
    let (image, _) = open(&bytes);
    bytes[0x184..0x188].copy_from_slice(&0xFFFF_0000_u32.to_le_bytes());
    let file = Failing::new(bytes.clone(), usize::MAX);
    let error =
        DiskWriter::open(Box::new(file.clone()), bytes.len() as u64, &image.disk).unwrap_err();
    assert!(error.to_string().contains("counts more blocks"), "{error}");
    assert!(file.contents() == bytes);
}

/// Writes into a damaged dynamic VHD or VDI image (bytes flipped in its
/// metadata) never panic or allocate by a declared size.
fn damaged_image_never_panics(name: &str, edits: &[(bool, usize, u8)]) {
    let mut bytes = fixtures::vdisk(name);
    for &(tail, at, value) in edits {
        let len = bytes.len();
        let at = if tail { len - 1 - at % 1024 } else { at % len };
        bytes[at] = value;
    }
    let len = bytes.len() as u64;
    let Some(kind) = probe(&bytes[..1024], &bytes[bytes.len() - 512..], len) else {
        return;
    };
    let Ok((image, _)) = DiskImage::open(Cursor::new(bytes.clone()), len, kind) else {
        return;
    };
    let Some(volume) = image
        .volumes
        .iter()
        .find(|volume| volume.driver().is_some())
    else {
        return;
    };
    let file = Failing::new(bytes, usize::MAX);
    if let Ok(mut writer) = fat_writer(file, len, &image, volume) {
        let _ = change(writer.as_mut(), 1_100_000);
    }
}

/// Writes into an image `name` damaged at `edits` (an area of `areas`, an
/// offset in it, a byte) never panic or allocate by a declared size.
fn damaged_areas_never_panic(name: &str, areas: &[(usize, usize)], edits: &[(usize, usize, u8)]) {
    let mut bytes = fixtures::vdisk(name);
    for &(area, at, value) in edits {
        let (start, len) = areas[area % areas.len()];
        bytes[start + at % len] = value;
    }
    let len = bytes.len() as u64;
    let Some(kind) = probe(&bytes[..1024], &bytes[bytes.len() - 512..], len) else {
        return;
    };
    let Ok((image, _)) = DiskImage::open(Cursor::new(bytes.clone()), len, kind) else {
        return;
    };
    let Some(volume) = image
        .volumes
        .iter()
        .find(|volume| volume.driver().is_some())
    else {
        return;
    };
    let file = Failing::new(bytes, usize::MAX);
    if let Ok(mut writer) = fat_writer(file, len, &image, volume) {
        let _ = change(writer.as_mut(), 300_000);
    }
}

/// The headers, region tables, BAT and metadata of `qcow2-mbr.vhdx`.
fn vhdx_areas() -> Vec<(usize, usize)> {
    let bytes = fixtures::vdisk("qcow2-mbr.vhdx");
    let (_, bat, metadata) = vhdx_layout(&bytes);
    let at = |value: u64| usize::try_from(value).unwrap();
    vec![
        (64 << 10, 128),
        (128 << 10, 128),
        (192 << 10, 128),
        (256 << 10, 128),
        (at(bat.0), 64),
        (at(metadata.0), 256),
        (at(metadata.0) + (64 << 10), 64),
    ]
}

/// The header, descriptor, grain directories and the grain table of
/// `qcow2-mbr.vmdk`.
fn vmdk_areas() -> Vec<(usize, usize)> {
    let bytes = fixtures::vdisk("qcow2-mbr.vmdk");
    let sector = |at: usize| usize::try_from(le64(&bytes, at) * 512).unwrap();
    let table = le32(&bytes, sector(56)) as usize * 512;
    vec![
        (0, 128),
        (512, 512),
        (sector(48), 8),
        (sector(56), 8),
        (table, 2048),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Damaged VHDX images never make the writer panic.
    #[test]
    fn damaged_vhdx_images_never_panic_the_writer(
        edits in prop::collection::vec((0_usize..16, any::<usize>(), any::<u8>()), 1..12),
    ) {
        damaged_areas_never_panic("qcow2-mbr.vhdx", &vhdx_areas(), &edits);
    }

    /// Damaged sparse VMDK images never make the writer panic.
    #[test]
    fn damaged_vmdk_images_never_panic_the_writer(
        edits in prop::collection::vec((0_usize..16, any::<usize>(), any::<u8>()), 1..12),
    ) {
        damaged_areas_never_panic("qcow2-mbr.vmdk", &vmdk_areas(), &edits);
    }

    /// Damaged dynamic VHDs never make the writer panic.
    #[test]
    fn damaged_dynamic_vhds_never_panic_the_writer(
        edits in prop::collection::vec((any::<bool>(), 0_usize..0xC00, any::<u8>()), 1..16),
    ) {
        damaged_image_never_panics("qcow2-mbr.vhd", &edits);
    }

    /// Damaged VDI images never make the writer panic.
    #[test]
    fn damaged_vdi_images_never_panic_the_writer(
        edits in prop::collection::vec((any::<bool>(), 0_usize..0x600, any::<u8>()), 1..16),
    ) {
        damaged_image_never_panics("qcow2-mbr.vdi", &edits);
    }

    /// Damaged QCOW2 images (also with snapshots and subclusters) never make
    /// opening a writer, or writing, panic or allocate by a declared size.
    #[test]
    fn damaged_qcow2_images_never_panic_the_writer(
        name in prop::sample::select(vec![
            "qcow2-v3.qcow2",
            "qcow2-snapshots.qcow2",
            "qcow2-subclusters-snapshot.qcow2",
            "qcow2-dirty-snapshots.qcow2",
        ]),
        edits in prop::collection::vec((0_usize..0x3_0000, any::<u8>()), 1..24),
    ) {
        let mut bytes = fixtures::vdisk(name);
        for (at, value) in edits {
            let at = at % bytes.len();
            bytes[at] = value;
        }
        let len = bytes.len() as u64;
        let Some(kind) = probe(&bytes[..1024], &bytes[bytes.len() - 512..], len) else {
            return Ok(());
        };
        let Ok((image, _)) = DiskImage::open(Cursor::new(bytes.clone()), len, kind) else {
            return Ok(());
        };
        let Some(volume) = image.volumes.iter().find(|volume| volume.driver().is_some()) else {
            return Ok(());
        };
        let file = Failing::new(bytes, usize::MAX);
        if let Ok(mut writer) = fat_writer(file, len, &image, volume) {
            let _ = change(writer.as_mut(), 20_000);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(12))]

    /// Damaged QCOW2 images whose refcount table the write moves never make
    /// the writer panic.
    #[test]
    fn damaged_qcow2_images_never_panic_moving_the_refcount_table(
        edits in prop::collection::vec((0_usize..0x1_0000, any::<u8>()), 1..8),
    ) {
        let mut bytes = fixtures::vdisk("qcow2-refcount64.qcow2");
        for (at, value) in edits {
            let at = at % bytes.len();
            bytes[at] = value;
        }
        let len = bytes.len() as u64;
        let Some(kind) = probe(&bytes[..1024], &bytes[bytes.len() - 512..], len) else {
            return Ok(());
        };
        let Ok((image, _)) = DiskImage::open(Cursor::new(bytes.clone()), len, kind) else {
            return Ok(());
        };
        let Some(volume) = image.volumes.iter().find(|volume| volume.driver().is_some()) else {
            return Ok(());
        };
        let file = Failing::new(bytes, usize::MAX);
        if let Ok(mut writer) = fat_writer(file, len, &image, volume) {
            let _ = change(writer.as_mut(), 2_100_000);
        }
    }
}

#[path = "crypt_write_tests.rs"]
mod crypt_write;

//! `ESXi` snapshot extents of delta VMDKs: vmfsSparse (`COWD`, the snapshots
//! of VMFS 5 and older, `name-000001-delta.vmdk`) and seSparse (VMFS 6,
//! `name-000001-sesparse.vmdk`). Their descriptors (createType `vmfsSparse`
//! or `seSparse`, extents `VMFSSPARSE` or `SESPARSE`) always name a parent,
//! so they read through the parent links of `vmdk.rs` and `parent.rs`. They
//! are read-only.
//!
//! There is no public specification: the layouts below are those qemu's
//! `block/vmdk.c` reads (studied for the format only; no code is taken from
//! it). All fields are little-endian; offsets and sizes are in 512-byte
//! sectors.
//!
//! - **vmfsSparse:** a 2048-byte header: magic `COWD`, version (1), flags,
//!   capacity (32 bits), grain size, grain directory sector, its entry
//!   count, then fields not needed for reading (the next free sector, the
//!   parent's file name and generation). The grain directory holds the
//!   32-bit sector of each grain table (0: none), a grain table 4096 32-bit
//!   grain sectors (0: unallocated). There are no zero grains. It is read as
//!   a hosted sparse extent ([`Sparse`]) whose grains must lie past the
//!   header and the grain directory.
//! - **seSparse:** a constant header in sector 0 (magic `0xcafebabe`,
//!   version `0x0000000200000001`, capacity, grain size 8, grain table size
//!   64, flags 0, four reserved fields 0, then offset and size of the
//!   volatile header, journal header, journal, grain directory, grain
//!   tables, free bitmap, backmap and grain area; the rest zeros) and a
//!   volatile header (magic `0xcafecafe`, free grain table number, next
//!   transaction number, replay-journal flag: an image whose journal still
//!   needs replaying is refused). A grain directory entry is 0 (no table) or
//!   `0x10000000` in its upper 32 bits and the number of a 32 KiB table in
//!   the grain table area in its lower ones. A grain table entry is 64 bits
//!   whose top four tell the state of the 4 KiB grain: 0 unallocated (the
//!   whole entry 0: the parent's bytes), 1 unmapped and 2 zero (both read as
//!   zeros), 3 allocated with the grain's number in the grain area split in
//!   two (its low 12 bits in bits 48 to 59, the rest in bits 0 to 47).
//!
//! Hostile input: capacities, directory and table sizes and every offset
//! are checked with checked arithmetic against the file size and against
//! each other (the grain directory, grain tables and grain area must not
//! overlap, nor lie in the headers), directories are read only as far as
//! the disk needs them (at most [`MAX_BLOCKS`] entries) and only after
//! their end was checked to lie inside the file, and grain tables are read
//! on demand (a few cached).
use std::collections::VecDeque;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, Mutex};

use super::device::{Backing, Extent, FileAccess};
use super::vmdk::{GT_CACHE, MAX_GRAIN_BYTES, SECTOR, Sparse, directory};
use super::{DiskError, MAX_BLOCKS, invalid, le32, le64, read_at};

/// The magic of a vmfsSparse extent.
pub(super) const COWD_MAGIC: &[u8; 4] = b"COWD";
/// The size of its header: grain tables and grains lie after it.
const COWD_HEADER: u64 = 2048;
/// Entries of a vmfsSparse grain table.
const COWD_GT_ENTRIES: u32 = 4096;
/// The magic of a seSparse constant header, and of its volatile header.
const CONST_MAGIC: u64 = 0xCAFE_BABE;
const VOLATILE_MAGIC: u64 = 0xCAFE_CAFE;
/// The only seSparse version there is.
const SE_VERSION: u64 = 0x0000_0002_0000_0001;
/// seSparse grains: 8 sectors (4 KiB).
const SE_GRAIN_SECTORS: u64 = 8;
const SE_GRAIN: u64 = SE_GRAIN_SECTORS * SECTOR;
/// seSparse grain tables: 64 sectors of 4096 entries.
const SE_GT_SECTORS: u64 = 64;
const SE_GT_BYTES: u64 = SE_GT_SECTORS * SECTOR;
/// The same as a `usize` (32 KiB).
const SE_GT_LEN: usize = 32 * 1024;
const SE_GT_ENTRIES: u64 = SE_GT_BYTES / 8;
/// The upper 32 bits of a grain directory entry that names a table.
const SE_GD_TABLE: u64 = 0x1000_0000;
/// The states of a seSparse grain (the top four bits of its entry).
const SE_UNALLOCATED: u64 = 0;
const SE_UNMAPPED: u64 = 1;
const SE_ZERO: u64 = 2;
const SE_ALLOCATED: u64 = 3;

/// Why a seSparse image whose journal still needs replaying is refused.
pub const JOURNAL_MESSAGE: &str =
    // Translators: ESXi is VMware's hypervisor, seSparse the name of the
    // format of its snapshot disks: keep both as they are.
    crate::n_!(
        "this ESXi snapshot disk (seSparse) was not closed cleanly: changes in its journal still have to be written back by ESXi"
    );

/// Whether `head` starts like an `ESXi` snapshot extent (opened by itself,
/// without its descriptor).
pub(super) fn is_extent(head: &[u8]) -> bool {
    head.starts_with(COWD_MAGIC) || head.get(..8).is_some_and(|raw| le64(raw, 0) == CONST_MAGIC)
}

/// Checks the vmfsSparse header of `reader` (`len` bytes, image file
/// `file`) and reads its grain directory: the extent as a hosted sparse one.
pub(super) fn vmfs_sparse<R: Read + Seek + ?Sized>(
    reader: &mut R,
    len: u64,
    file: u32,
) -> Result<Sparse, DiskError> {
    let mut bytes = [0; 512];
    read_at(reader, len, 0, &mut bytes)?;
    if &bytes[..4] != COWD_MAGIC {
        return Err(invalid(crate::n_!("not a vmfsSparse extent")));
    }
    if le32(&bytes, 4) != 1 {
        return Err(invalid(crate::n_!("unsupported vmfsSparse version")));
    }
    let capacity = u64::from(le32(&bytes, 12));
    let grain = u64::from(le32(&bytes, 16));
    let gd_sector = u64::from(le32(&bytes, 20));
    let gd_entries = u64::from(le32(&bytes, 24));
    if !grain.is_power_of_two() || grain * SECTOR > MAX_GRAIN_BYTES {
        return Err(invalid(crate::n_!("unsupported vmfsSparse grain size")));
    }
    // At most 2^32 sectors in grains of at least one: at most 2^20 tables.
    let tables = capacity
        .div_ceil(grain)
        .div_ceil(u64::from(COWD_GT_ENTRIES));
    if gd_entries < tables {
        return Err(invalid(crate::n_!(
            "the vmfsSparse grain directory is too small for the disk"
        )));
    }
    if gd_sector * SECTOR < COWD_HEADER {
        return Err(invalid(crate::n_!(
            "the vmfsSparse grain directory overlaps its header"
        )));
    }
    let gd = directory(reader, len, gd_sector, tables, COWD_GT_ENTRIES)?;
    // Inside the file (checked by `directory`): no overflow.
    let metadata_end = gd_sector * SECTOR + tables * 4;
    if gd
        .iter()
        .any(|sector| *sector != 0 && u64::from(*sector) * SECTOR < metadata_end)
    {
        return Err(invalid(crate::n_!(
            "a VMDK grain table overlaps the grain directory"
        )));
    }
    Ok(Sparse {
        file,
        file_len: len,
        capacity_bytes: capacity * SECTOR,
        grain_bytes: grain * SECTOR,
        gt_entries: COWD_GT_ENTRIES,
        gd: Arc::from(gd),
        compressed: false,
        zero_grains: false,
        unallocated: Backing::Zero,
        data_from: metadata_end,
    })
}

/// Grain tables by their byte offset, the most recent first.
type TableCache = VecDeque<(u64, Arc<[u64]>)>;

/// A checked seSparse extent: where its grain tables and grains are.
#[derive(Debug)]
pub(super) struct SeSparse {
    /// The image file it is in.
    file: u32,
    file_len: u64,
    pub capacity_bytes: u64,
    /// The byte offset of each grain table (0: none, its grains are
    /// unallocated), each checked to lie inside the file and the grain
    /// table area.
    gd: Arc<[u64]>,
    /// The byte offset of the grain area.
    grains_at: u64,
    /// How unallocated grains read: the parent's bytes, or zeros for an
    /// image without a parent.
    pub unallocated: Backing,
    /// Grain tables read, the most recent first.
    cache: Mutex<TableCache>,
}

/// A region of a seSparse extent from its sector offset and size: its byte
/// range, after sector 0 (the constant header).
fn region(at: u64, size: u64) -> Result<(u64, u64), DiskError> {
    let bad = || invalid(crate::n_!("the seSparse header is damaged"));
    let start = at.checked_mul(SECTOR).filter(|_| at > 0).ok_or_else(bad)?;
    let end = at
        .checked_add(size)
        .and_then(|end| end.checked_mul(SECTOR))
        .ok_or_else(bad)?;
    Ok((start, end))
}

fn overlaps(a: (u64, u64), b: (u64, u64)) -> bool {
    a.0 < b.1 && b.0 < a.1
}

/// Checks the seSparse headers of `reader` (`len` bytes, image file `file`)
/// and reads its grain directory.
pub(super) fn se_sparse<R: Read + Seek + ?Sized>(
    reader: &mut R,
    len: u64,
    file: u32,
) -> Result<SeSparse, DiskError> {
    let mut bytes = [0; 512];
    read_at(reader, len, 0, &mut bytes)?;
    let field = |index: usize| le64(&bytes, index * 8);
    if field(0) != CONST_MAGIC {
        return Err(invalid(crate::n_!("not a seSparse extent")));
    }
    if field(1) != SE_VERSION {
        return Err(invalid(crate::n_!("unsupported seSparse version")));
    }
    if field(3) != SE_GRAIN_SECTORS {
        return Err(invalid(crate::n_!("unsupported seSparse grain size")));
    }
    if field(4) != SE_GT_SECTORS {
        return Err(invalid(crate::n_!("unsupported seSparse grain table size")));
    }
    // Flags, the reserved fields and the padding after the last field.
    if (5..10).any(|index| field(index) != 0) || bytes[26 * 8..].iter().any(|byte| *byte != 0) {
        return Err(invalid(crate::n_!("unsupported seSparse header flags")));
    }
    let capacity_bytes = field(2)
        .checked_mul(SECTOR)
        .ok_or(invalid(crate::n_!("the VMDK disk is too large")))?;
    let volatile = region(field(10), 1)?;
    let mut volatile_bytes = [0; 512];
    read_at(reader, len, volatile.0, &mut volatile_bytes)?;
    if le64(&volatile_bytes, 0) != VOLATILE_MAGIC {
        return Err(invalid(crate::n_!(
            "the seSparse volatile header is damaged"
        )));
    }
    if le64(&volatile_bytes, 24) != 0 {
        return Err(invalid(JOURNAL_MESSAGE));
    }
    let directory_area = region(field(16), field(17))?;
    let table_area = region(field(18), field(19))?;
    let grains_at = region(field(24), 0)?.0;
    if overlaps(directory_area, table_area)
        || [directory_area, table_area]
            .iter()
            .any(|region| overlaps(*region, volatile) || region.1 > grains_at)
    {
        return Err(invalid(crate::n_!(
            "the seSparse grain directory, grain tables and grains overlap"
        )));
    }
    let tables = field(2).div_ceil(SE_GRAIN_SECTORS).div_ceil(SE_GT_ENTRIES);
    if tables > MAX_BLOCKS {
        return Err(invalid(crate::n_!(
            "the disk image block table is too large"
        )));
    }
    // At most MAX_BLOCKS entries of 8 bytes: no overflow.
    let gd_bytes = tables * 8;
    if gd_bytes > directory_area.1 - directory_area.0 {
        return Err(invalid(crate::n_!(
            "the seSparse grain directory is too small for the disk"
        )));
    }
    if directory_area
        .0
        .checked_add(gd_bytes)
        .is_none_or(|end| end > len)
    {
        return Err(invalid(crate::n_!(
            "the VMDK grain directory lies outside the image"
        )));
    }
    let slots = (table_area.1 - table_area.0) / SE_GT_BYTES;
    // Fits: the directory lies inside the file (checked above).
    let tables = usize::try_from(tables)
        .map_err(|_| invalid(crate::n_!("the disk image block table is too large")))?;
    let mut gd = Vec::with_capacity(tables);
    let mut chunk = vec![0; super::TABLE_CHUNK];
    while gd.len() < tables {
        let count = (tables - gd.len()).min(super::TABLE_CHUNK / 8);
        let raw = &mut chunk[..count * 8];
        read_at(reader, len, directory_area.0 + gd.len() as u64 * 8, raw)?;
        for entry in raw.as_chunks::<8>().0 {
            let entry = u64::from_le_bytes(*entry);
            if entry == 0 {
                gd.push(0);
                continue;
            }
            if entry >> 32 != SE_GD_TABLE {
                return Err(invalid(crate::n_!(
                    "a seSparse grain directory entry is damaged"
                )));
            }
            let slot = entry & 0xFFFF_FFFF;
            if slot >= slots {
                return Err(invalid(crate::n_!(
                    "a VMDK grain table lies outside the grain table area"
                )));
            }
            // Inside the grain table area, which ends before the grain area.
            let at = table_area.0 + slot * SE_GT_BYTES;
            if at + SE_GT_BYTES > len {
                return Err(invalid(crate::n_!(
                    "a VMDK grain table lies outside the image"
                )));
            }
            gd.push(at);
        }
    }
    Ok(SeSparse {
        file,
        file_len: len,
        capacity_bytes,
        gd: Arc::from(gd),
        grains_at,
        unallocated: Backing::Zero,
        cache: Mutex::new(VecDeque::new()),
    })
}

fn damaged(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, crate::i18n::gettext(message))
}

/// What a seSparse grain table entry says.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Grain {
    Unallocated,
    /// Zero or unmapped.
    Zero,
    /// The grain's number in the grain area.
    Data(u64),
}

fn grain(entry: u64) -> io::Result<Grain> {
    match entry >> 60 {
        SE_UNALLOCATED if entry == 0 => Ok(Grain::Unallocated),
        SE_UNMAPPED | SE_ZERO => Ok(Grain::Zero),
        SE_ALLOCATED => Ok(Grain::Data(
            ((entry & 0x0FFF_0000_0000_0000) >> 48) | ((entry & 0x0000_FFFF_FFFF_FFFF) << 12),
        )),
        _ => Err(damaged(crate::n_!(
            "a seSparse grain table entry is damaged"
        ))),
    }
}

impl SeSparse {
    fn cache(&self) -> io::Result<std::sync::MutexGuard<'_, TableCache>> {
        self.cache
            .lock()
            .map_err(|_| io::Error::other("disk image cache poisoned"))
    }

    /// The grain table at byte `at` of the image file (checked to lie inside
    /// it when the directory was read).
    fn table(&self, at: u64, files: &mut dyn FileAccess) -> io::Result<Arc<[u64]>> {
        {
            let mut cache = self.cache()?;
            if let Some(entry) = cache
                .iter()
                .position(|(seen, _)| *seen == at)
                .and_then(|index| cache.remove(index))
            {
                let entries = Arc::clone(&entry.1);
                cache.push_front(entry);
                return Ok(entries);
            }
        }
        let mut bytes = vec![0; SE_GT_LEN];
        let file = files.file(self.file)?;
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut bytes)?;
        let entries: Arc<[u64]> = bytes
            .as_chunks::<8>()
            .0
            .iter()
            .map(|raw| u64::from_le_bytes(*raw))
            .collect();
        let mut cache = self.cache()?;
        cache.push_front((at, Arc::clone(&entries)));
        cache.truncate(GT_CACHE);
        Ok(entries)
    }

    /// The extent at byte `within` of this extent: a run of grains of one
    /// kind in one grain table (unallocated, zeros, or grains that follow
    /// each other in the grain area).
    pub(super) fn extent(&self, within: u64, files: &mut dyn FileAccess) -> io::Result<Extent> {
        let number = within / SE_GRAIN;
        let in_grain = within % SE_GRAIN;
        let table = number / SE_GT_ENTRIES;
        let first = number % SE_GT_ENTRIES;
        let at = usize::try_from(table)
            .ok()
            .and_then(|table| self.gd.get(table))
            .copied()
            .ok_or_else(|| damaged(crate::n_!("a VMDK grain lies outside the grain directory")))?;
        if at == 0 {
            // The whole grain table is unallocated.
            return Ok(Extent {
                len: (SE_GT_ENTRIES - first) * SE_GRAIN - in_grain,
                backing: self.unallocated,
            });
        }
        let entries = self.table(at, files)?;
        let entry = |index: u64| {
            usize::try_from(index)
                .ok()
                .and_then(|index| entries.get(index))
                .copied()
                .unwrap_or(0)
        };
        let kind = grain(entry(first))?;
        let mut run = 1;
        while first + run < SE_GT_ENTRIES {
            let next = grain(entry(first + run))?;
            let follows = match (kind, next) {
                (Grain::Data(start), Grain::Data(next)) => start.checked_add(run) == Some(next),
                _ => kind == next,
            };
            if !follows {
                break;
            }
            run += 1;
        }
        let len = run * SE_GRAIN - in_grain;
        let backing = match kind {
            Grain::Unallocated => self.unallocated,
            Grain::Zero => Backing::Zero,
            Grain::Data(index) => {
                // The run as far as the extent uses it must lie in the file.
                let needed = len.min(self.capacity_bytes.saturating_sub(within));
                let offset = index
                    .checked_mul(SE_GRAIN)
                    .and_then(|start| start.checked_add(self.grains_at))
                    .and_then(|start| start.checked_add(in_grain));
                match offset {
                    Some(offset)
                        if offset
                            .checked_add(needed)
                            .is_some_and(|end| end <= self.file_len) =>
                    {
                        Backing::Image {
                            file: self.file,
                            offset,
                        }
                    }
                    _ => return Err(damaged(crate::n_!("a VMDK grain lies outside the image"))),
                }
            }
        };
        Ok(Extent { len, backing })
    }
}

#[cfg(test)]
#[path = "vmdk_esx_tests.rs"]
mod tests;

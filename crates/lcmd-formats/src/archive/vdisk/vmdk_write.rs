//! Writing into a hosted sparse VMDK extent opened as the image
//! (monolithicSparse), or into one sparse extent of a descriptor
//! (twoGbMaxExtentSparse, through `vmdk_extent_write.rs`, which changes the
//! descriptor's `CID` instead): [`VmdkWriter`], an [`AppendFormat`] (see
//! [`super::append`]).
//!
//! - Before the first change, the content ID (`CID`) of the embedded
//!   descriptor gets a new random value in place (eight hex digits, one
//!   sector), as qemu and `VMware` do on the first write: a delta disk made
//!   from this image records the old one as its `parentCID` and so notices
//!   that its parent changed. Nothing else of the descriptor changes (the
//!   `parentCID` of a delta image stays: its parent did not change), and the
//!   `uncleanShutdown` byte of the header is left alone (qemu does not set it
//!   either; lcmd's writes are crash-safe by their order).
//! - A grain the extent has is written in place.
//! - A grain the extent does not have (grain table entry 0, or a zero grain)
//!   gets a new grain at the end of the file, aligned to the grain size
//!   (where qemu puts them), zeroed. In a delta image (a parent link), a
//!   grain with entry 0 or without a grain table reads through the parent:
//!   its new grain gets the parent's bytes first (`append.rs`); a zero grain
//!   stays zeros. When its grain table does not exist (grain directory
//!   entry 0), a zeroed table is appended first, and with a redundant grain
//!   directory a zeroed redundant table too (qemu cannot write such grains).
//! - On commit (after the new grains and tables are synced), the grain table
//!   entries are written into the grain table and then into the redundant
//!   one, as qemu does, and synced; then the grain directory entries of new
//!   tables, primary and redundant, and synced. An interruption leaves at
//!   worst grains and tables nothing refers to, or a redundant table that
//!   lacks the newest entries of the primary one (which readers use),
//!   never an entry that points to unwritten data.
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, SeekFrom};
use std::sync::Arc;

use crate::i18n::gettext;
use crate::vfs::ReadSeek;

use super::append::{AppendFormat, AppendMap, random, write_zeros};
use super::device::{Backing, BlockMap, Disk, FileAccess, ImageFile, OneFile, WritableMap};
use super::vmdk::{
    FLAG_COMPRESSED, FLAG_MARKERS, FLAG_REDUNDANT, GD_AT_END, GT_CACHE, MAX_DESCRIPTOR_BYTES, Part,
    SECTOR, Sparse, Storage, VmdkMap, directory, header, sparse,
};
use super::{DiskError, invalid, read_at};

/// The grain table entry of a zero grain (with the zero grain flag).
const ZERO_GRAIN: u32 = 1;

pub(super) fn damaged(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, crate::i18n::gettext(message))
}

/// Opens the writable map of the sparse VMDK extent `image` of `len` bytes
/// (its `disk` opened for reading before): see [`VmdkWriter`].
pub(super) fn open(
    image: &mut dyn ReadSeek,
    len: u64,
    disk: &Disk,
) -> Result<Arc<dyn WritableMap>, DiskError> {
    let unallocated = if disk.parent_link().is_some() {
        Backing::Parent
    } else {
        Backing::Zero
    };
    let writer = writer(image, len, disk.size, unallocated, true)?;
    Ok(Arc::new(AppendMap::new(writer)))
}

/// The [`VmdkWriter`] of the uncompressed sparse extent `image` of `len`
/// bytes, of `capacity` bytes as read before, whose unallocated grains read
/// as `unallocated`; `cid`: the image is the disk (monolithicSparse), whose
/// embedded descriptor's `CID` changes before the first change.
pub(super) fn writer(
    image: &mut dyn ReadSeek,
    len: u64,
    capacity: u64,
    unallocated: Backing,
    cid: bool,
) -> Result<VmdkWriter, DiskError> {
    let mut bytes = [0; 512];
    read_at(image, len, 0, &mut bytes)?;
    let raw = header(&bytes)?;
    if raw.flags & (FLAG_COMPRESSED | FLAG_MARKERS) != 0 || raw.gd_at == GD_AT_END {
        return Err(invalid(crate::n_!("the VMDK image changed")));
    }
    let (mut extent, header) = sparse(image, len, 0)?;
    extent.unallocated = unallocated;
    if extent.capacity_bytes != capacity {
        return Err(invalid(crate::n_!("the VMDK image changed")));
    }
    let tables = extent.gd.len() as u64;
    let directory_bytes = tables * 4;
    let span = |sector: u64| {
        let start = sector * SECTOR;
        (start, start + directory_bytes)
    };
    // Checked to lie inside the image by `directory`.
    let mut reserved = vec![(0, SECTOR), span(header.gd_at)];
    let redundant = if header.flags & FLAG_REDUNDANT != 0 && header.rgd_at != 0 {
        let entries = directory(image, len, header.rgd_at, tables, extent.gt_entries)?;
        reserved.push(span(header.rgd_at));
        Some((header.rgd_at * SECTOR, entries))
    } else {
        None
    };
    // Grain tables are written into: none may cover the header or a
    // directory.
    let gt_bytes = u64::from(extent.gt_entries) * 4;
    if !tables_fit(&extent.gd, gt_bytes, &reserved)
        || redundant
            .as_ref()
            .is_some_and(|(_, rgd)| !tables_fit(rgd, gt_bytes, &reserved))
    {
        return Err(invalid(crate::n_!(
            "a VMDK grain table overlaps the image headers"
        )));
    }
    let cid_at = if cid {
        embedded_cid(image, len, header.descriptor_at, header.descriptor_sectors)
    } else {
        None
    };
    if header.descriptor_at != 0 {
        let start = header.descriptor_at.saturating_mul(SECTOR);
        let bytes = header.descriptor_sectors.saturating_mul(SECTOR);
        reserved.push((start, start.saturating_add(bytes)));
    }
    let gd = extent.gd.to_vec();
    Ok(VmdkWriter {
        gd_at: header.gd_at * SECTOR,
        gd,
        redundant,
        gd_dirty: BTreeSet::new(),
        tables: BTreeMap::new(),
        reserved,
        cid_at,
        end: len,
        extent,
    })
}

/// Whether none of the grain tables at the sectors `entries` (`gt_bytes`
/// long) overlaps a `reserved` range.
pub(super) fn tables_fit(entries: &[u32], gt_bytes: u64, reserved: &[(u64, u64)]) -> bool {
    entries.iter().filter(|sector| **sector != 0).all(|sector| {
        let start = u64::from(*sector) * SECTOR;
        let table = (start, start + gt_bytes);
        !reserved.iter().any(|area| super::overlaps(*area, table))
    })
}

/// Where the eight hex digits of the `CID=` line of the descriptor embedded
/// at sector `at` (`sectors` long) are, if it has one of that form.
pub(super) fn embedded_cid(
    image: &mut dyn ReadSeek,
    len: u64,
    at: u64,
    sectors: u64,
) -> Option<u64> {
    let start = at.checked_mul(SECTOR).filter(|_| at != 0)?;
    let bytes = sectors
        .checked_mul(SECTOR)
        .filter(|bytes| *bytes > 0 && *bytes <= MAX_DESCRIPTOR_BYTES)?;
    let mut text = vec![0; usize::try_from(bytes).ok()?];
    read_at(image, len, start, &mut text).ok()?;
    let end = text
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(text.len());
    start.checked_add(cid_in(&text[..end])?)
}

/// Where in descriptor `text` the eight hex digits of its `CID=` line are,
/// if it has one of that form (the first `CID` line, as the descriptor is
/// read).
pub(super) fn cid_in(text: &[u8]) -> Option<u64> {
    let mut line_start = 0;
    for line in text.split(|byte| *byte == b'\n') {
        let at = line_start;
        line_start += line.len() + 1;
        let Some(value) = line.strip_prefix(b"CID=") else {
            continue;
        };
        let digits = value.get(..8)?;
        let rest = &value[8..];
        if digits.iter().all(u8::is_ascii_hexdigit) && rest.iter().all(u8::is_ascii_whitespace) {
            return Some(at as u64 + 4);
        }
        return None;
    }
    None
}

/// Writes a new random content ID at `at` of `image` (the eight hex digits
/// [`cid_in`] found) and syncs it.
pub(super) fn write_cid(image: &mut dyn ImageFile, at: u64) -> io::Result<()> {
    let cid = loop {
        let cid = u32::from_le_bytes(random()?);
        // ffffffff and fffffffe mean "no parent" and "invalid".
        if cid < 0xFFFF_FFFE {
            break cid;
        }
    };
    image.seek(SeekFrom::Start(at))?;
    image.write_all(format!("{cid:08x}").as_bytes())?;
    image.sync()
}

/// A grain table loaded for writing, with the entries changed since the last
/// commit.
#[derive(Debug)]
struct Table {
    entries: Vec<u32>,
    dirty: BTreeSet<usize>,
}

/// Writing into a sparse VMDK extent (see the module documentation).
#[derive(Debug)]
pub(super) struct VmdkWriter {
    extent: Sparse,
    /// Where the grain directory is, and its entries as written so far.
    gd_at: u64,
    gd: Vec<u32>,
    /// Where the redundant grain directory is, and its entries.
    redundant: Option<(u64, Vec<u32>)>,
    /// Directory entries of new grain tables, not written yet.
    gd_dirty: BTreeSet<usize>,
    /// Grain tables loaded: those with changed entries, and a few more.
    tables: BTreeMap<u32, Table>,
    /// Ranges no grain may overlap: the header, the descriptor, the
    /// directories.
    reserved: Vec<(u64, u64)>,
    /// Where the hex digits of the descriptor's `CID=` are.
    cid_at: Option<u64>,
    /// The end of the file as written so far.
    end: u64,
}

impl VmdkWriter {
    /// The extent as written so far, in image file `file`.
    pub(super) fn sparse(&self, file: u32) -> Sparse {
        Sparse {
            file,
            file_len: self.end,
            gd: Arc::from(self.gd.as_slice()),
            ..self.extent.clone()
        }
    }

    fn entries(&self) -> u64 {
        u64::from(self.extent.gt_entries)
    }

    /// The table number of grain `index` and the entry in it.
    fn position(&self, index: u64) -> io::Result<(u32, usize)> {
        let table = u32::try_from(index / self.entries())
            .ok()
            .filter(|table| (*table as usize) < self.gd.len())
            .ok_or_else(|| damaged(crate::n_!("a VMDK grain lies outside the grain directory")))?;
        // Below `gt_entries` (at most 4096).
        let entry = usize::try_from(index % self.entries()).unwrap_or(0);
        Ok((table, entry))
    }

    /// Loads grain table `table` (its directory entry is not 0).
    fn load(&mut self, table: u32, files: &mut dyn FileAccess) -> io::Result<&mut Table> {
        if !self.tables.contains_key(&table) {
            if self.tables.len() >= GT_CACHE {
                self.tables.retain(|_, loaded| !loaded.dirty.is_empty());
            }
            let sector = self.gd[table as usize];
            // Checked against the file size when the directory was read.
            let mut bytes = vec![0; self.extent.gt_entries as usize * 4];
            let file = files.file(0)?;
            file.seek(SeekFrom::Start(u64::from(sector) * SECTOR))?;
            file.read_exact(&mut bytes)?;
            let entries = bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|raw| u32::from_le_bytes(*raw))
                .collect();
            self.tables.insert(
                table,
                Table {
                    entries,
                    dirty: BTreeSet::new(),
                },
            );
        }
        self.tables
            .get_mut(&table)
            .ok_or_else(|| damaged(crate::n_!("a VMDK grain table is missing")))
    }

    /// Appends a zeroed grain table; returns its sector.
    fn append_table(&mut self, image: &mut dyn ImageFile) -> io::Result<u32> {
        let len = (self.entries() * 4).div_ceil(SECTOR) * SECTOR;
        let at = self.end.div_ceil(SECTOR) * SECTOR;
        let sector = u32::try_from(at / SECTOR).map_err(|_| full())?;
        write_zeros(image, at, len)?;
        self.end = at + len;
        Ok(sector)
    }
}

/// Writes the entries `dirty` of `entries` into the table at `at`, runs of
/// neighbours at once.
pub(super) fn write_entries(
    image: &mut dyn ImageFile,
    at: u64,
    entries: &[u32],
    dirty: &BTreeSet<usize>,
) -> io::Result<()> {
    let dirty: Vec<usize> = dirty.iter().copied().collect();
    let mut start = 0;
    while start < dirty.len() {
        let mut end = start + 1;
        while end < dirty.len() && dirty[end] == dirty[end - 1] + 1 {
            end += 1;
        }
        let bytes: Vec<u8> = dirty[start..end]
            .iter()
            .flat_map(|index| entries[*index].to_le_bytes())
            .collect();
        image.seek(SeekFrom::Start(at + dirty[start] as u64 * 4))?;
        image.write_all(&bytes)?;
        start = end;
    }
    Ok(())
}

impl AppendFormat for VmdkWriter {
    fn block_bytes(&self) -> u64 {
        self.extent.grain_bytes
    }

    fn absent(&self) -> Backing {
        self.extent.unallocated
    }

    fn absent_at(&mut self, index: u64, files: &mut dyn FileAccess) -> io::Result<Backing> {
        let (table, entry) = self.position(index)?;
        if self.extent.unallocated == Backing::Zero || self.gd[table as usize] == 0 {
            return Ok(self.extent.unallocated);
        }
        let zero_grains = self.extent.zero_grains;
        let sector = self.load(table, files)?.entries[entry];
        Ok(if sector == ZERO_GRAIN && zero_grains {
            Backing::Zero
        } else {
            self.extent.unallocated
        })
    }

    fn begin(&mut self, image: &mut dyn ImageFile) -> io::Result<()> {
        match self.cid_at {
            Some(at) => write_cid(image, at),
            None => Ok(()),
        }
    }

    fn lookup(&mut self, index: u64, files: &mut dyn FileAccess) -> io::Result<Option<u64>> {
        let (table, entry) = self.position(index)?;
        if self.gd[table as usize] == 0 {
            return Ok(None);
        }
        let zero_grains = self.extent.zero_grains;
        let sector = self.load(table, files)?.entries[entry];
        if sector == 0 || (sector == ZERO_GRAIN && zero_grains) {
            return Ok(None);
        }
        let at = u64::from(sector) * SECTOR;
        let grain = self.extent.grain_bytes;
        // The grain as far as the disk uses it.
        let used = grain.min(
            self.extent
                .capacity_bytes
                .saturating_sub(index.saturating_mul(grain)),
        );
        let range = (at, at.saturating_add(used.max(1)));
        if range.1 > self.end
            || self
                .reserved
                .iter()
                .any(|area| super::overlaps(*area, range))
        {
            return Err(damaged(crate::n_!(
                "a VMDK grain lies outside the image data"
            )));
        }
        Ok(Some(at))
    }

    fn append(&mut self, index: u64, image: &mut dyn ImageFile) -> io::Result<u64> {
        let (table, entry) = self.position(index)?;
        let slot = table as usize;
        if self.gd[slot] == 0 {
            // A new table (and its redundant copy), zeroed.
            let sector = self.append_table(image)?;
            if self.redundant.is_some() {
                let copy = self.append_table(image)?;
                if let Some((_, rgd)) = &mut self.redundant {
                    rgd[slot] = copy;
                }
            }
            self.gd[slot] = sector;
            self.gd_dirty.insert(slot);
            self.tables.insert(
                table,
                Table {
                    entries: vec![0; self.extent.gt_entries as usize],
                    dirty: BTreeSet::new(),
                },
            );
        }
        let grain = self.extent.grain_bytes;
        let at = self
            .end
            .div_ceil(grain)
            .checked_mul(grain)
            .ok_or_else(full)?;
        let end = at.checked_add(grain).ok_or_else(full)?;
        let sector = u32::try_from(at / SECTOR).map_err(|_| full())?;
        write_zeros(image, at, grain)?;
        self.end = end;
        let loaded = self.load(table, &mut OneFile(&mut *image))?;
        loaded.entries[entry] = sector;
        loaded.dirty.insert(entry);
        Ok(at)
    }

    fn commit(&mut self, image: &mut dyn ImageFile) -> io::Result<()> {
        let mut written = false;
        for (table, loaded) in &mut self.tables {
            if loaded.dirty.is_empty() {
                continue;
            }
            let slot = *table as usize;
            let primary = u64::from(self.gd[slot]) * SECTOR;
            write_entries(image, primary, &loaded.entries, &loaded.dirty)?;
            if let Some((_, rgd)) = &self.redundant
                && rgd[slot] != 0
            {
                let copy = u64::from(rgd[slot]) * SECTOR;
                write_entries(image, copy, &loaded.entries, &loaded.dirty)?;
            }
            loaded.dirty.clear();
            written = true;
        }
        if written {
            image.sync()?;
        }
        if !self.gd_dirty.is_empty() {
            let dirty = std::mem::take(&mut self.gd_dirty);
            write_entries(image, self.gd_at, &self.gd, &dirty)?;
            if let Some((at, rgd)) = &self.redundant {
                write_entries(image, *at, rgd, &dirty)?;
            }
            image.sync()?;
        }
        if self.tables.len() > GT_CACHE {
            self.tables.clear();
        }
        Ok(())
    }

    fn snapshot(&self) -> Arc<dyn BlockMap> {
        Arc::new(VmdkMap::new(vec![Part {
            start: 0,
            len: self.extent.capacity_bytes,
            storage: Storage::Sparse(self.sparse(0)),
        }]))
    }
}

pub(super) fn full() -> io::Error {
    io::Error::new(
        io::ErrorKind::StorageFull,
        // Translators: VMDK is a disk image format.
        gettext("The VMDK image cannot grow any more"),
    )
}

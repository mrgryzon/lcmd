//! Writing into a compressed VMDK image (streamOptimized: a hosted sparse
//! extent opened as the image whose grains are deflated, each after a grain
//! marker): [`StreamWriter`].
//!
//! Compressed grains cannot be changed in place. A grain that is written is
//! decoded into a staging buffer in memory first (at most
//! [`MAX_STAGED_BYTES`] and [`MAX_STAGED_GRAINS`]; image file [`STAGING`] of
//! the writer, through [`WritableMap::files`]), where the writes land and
//! where reads of the disk find it. On commit (and when the buffer is full), every staged grain
//! is compressed (zlib, as qemu and `VMware` write them) and appended after a
//! grain marker (its first sector and compressed size); the grains it
//! replaces become garbage, as with `VMware`'s own tools.
//!
//! Before the first change, the content ID (`CID`) of the embedded
//! descriptor gets a new random value in place, as for monolithicSparse
//! images (`vmdk_write.rs`).
//!
//! Two layouts, by where the header says the grain directory is:
//!
//! - **In the header** (as qemu-img writes these images, the grain tables
//!   next to it): the new grains (and new grain tables, zeroed but for their
//!   entries, each after a grain table marker) are appended at the end of
//!   the file and synced; then the entries of the existing grain tables are
//!   written in place, primary and redundant, and synced; then the grain
//!   directory entries of new tables, and synced. An interruption leaves at
//!   worst grains nothing refers to.
//! - **At the end** (`gdOffset` is `GD_AT_END`, as `VMware` writes them:
//!   the grain tables after grain table markers, the grain directory after a
//!   grain directory marker, then a footer marker, the footer (a copy of the
//!   header with the directory's place) and the end-of-stream marker, which
//!   readers find from the end of the file): the header is first pointed to
//!   the current grain directory and synced, so readers no longer depend on
//!   the end of the file; then the new grains, a grain table marker and a
//!   whole new copy of every grain table that changed, a grain directory
//!   marker and a new grain directory, a footer marker, the new footer and
//!   an end-of-stream marker are written where the old footer marker was
//!   (replacing the old footer and end-of-stream marker) and synced; then
//!   the header gets `GD_AT_END` again (one sector) and is synced. An
//!   interruption leaves the image as it was before the commit, at worst
//!   with its header pointing to its grain directory (a valid image of the
//!   first layout, which the next writer writes as such), never one whose
//!   end does not hold a footer while the header says it does.
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::i18n::gettext;
use crate::vfs::ReadSeek;

use super::device::{
    Backing, BlockMap, Disk, Extent, FileAccess, ImageFile, ImageFiles, MAX_STORED_CHUNK_BYTES,
    OneFile, ParentBytes, WritableMap, decode,
};
use super::vmdk::{
    FLAG_COMPRESSED, FLAG_MARKERS, FLAG_REDUNDANT, GD_AT_END, Part, SECTOR, Sparse, Storage,
    VmdkMap, directory, header, sparse, unallocated,
};
use super::vmdk_write::{damaged, embedded_cid, full, tables_fit, write_cid};
use super::{DiskError, invalid, le32, read_at};

/// The image file number of the staging buffer of grains being written.
pub(super) const STAGING: u32 = 1;
/// Most bytes of grains staged before they are compressed and appended.
pub(super) const MAX_STAGED_BYTES: u64 = 32 * 1024 * 1024;
/// Most grains staged before they are appended (each may need a copy of its
/// grain table of up to 16 KiB on commit: small grains do not make that
/// unbounded).
const MAX_STAGED_GRAINS: usize = 1024;
/// The marker types of metadata (a marker of size 0).
const MARKER_GT: u32 = 1;
const MARKER_GD: u32 = 2;
const MARKER_FOOTER: u32 = 3;
/// Bytes of the footer marker, the footer and the end-of-stream marker.
const TAIL: u64 = 3 * SECTOR;
/// [`TAIL`] as a length.
const TAIL_LEN: usize = 3 * 512;

/// Opens the writable map of the compressed VMDK image `image` of `len`
/// bytes (its `disk` opened for reading before): see [`StreamWriter`].
pub(super) fn open(
    image: &mut dyn ReadSeek,
    len: u64,
    disk: &Disk,
) -> Result<Arc<dyn WritableMap>, DiskError> {
    let image_changed = || invalid(crate::n_!("the VMDK image changed"));
    let mut first = [0; 512];
    read_at(image, len, 0, &mut first)?;
    let raw = header(&first)?;
    let flags = FLAG_COMPRESSED | FLAG_MARKERS;
    if raw.flags & flags != flags {
        return Err(image_changed());
    }
    let (mut extent, header) = sparse(image, len, 0)?;
    extent.unallocated = unallocated(disk.parent_link().is_some());
    if extent.capacity_bytes != disk.size {
        return Err(image_changed());
    }
    let tables = extent.gd.len() as u64;
    let gt_bytes = u64::from(extent.gt_entries) * 4;
    let layout = if raw.gd_at == GD_AT_END {
        let bad_footer = || invalid(crate::n_!("the VMDK footer is damaged"));
        let tail_at = len
            .checked_sub(TAIL)
            .filter(|at| len.is_multiple_of(SECTOR) && *at >= SECTOR)
            .ok_or_else(bad_footer)?;
        let mut tail = [0; TAIL_LEN];
        read_at(image, len, tail_at, &mut tail)?;
        let marker_ok = le32(&tail, 8) == 0 && le32(&tail, 12) == MARKER_FOOTER;
        let end_ok = tail[1024..1040].iter().all(|byte| *byte == 0);
        // The grain directory and tables lie before the old tail, which is
        // overwritten.
        let gd_end = header
            .gd_at
            .saturating_mul(SECTOR)
            .saturating_add(tables * 4);
        let tables_ok = extent
            .gd
            .iter()
            .filter(|sector| **sector != 0)
            .all(|sector| {
                u64::from(*sector)
                    .saturating_mul(SECTOR)
                    .saturating_add(gt_bytes)
                    <= tail_at
            });
        if !marker_ok || !end_ok || gd_end > tail_at || !tables_ok {
            return Err(bad_footer());
        }
        let mut footer = [0; 512];
        footer.copy_from_slice(&tail[512..1024]);
        Layout::Footer(Box::new(Ends {
            header: first,
            footer,
        }))
    } else {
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
        if header.descriptor_at != 0 {
            let start = header.descriptor_at.saturating_mul(SECTOR);
            let bytes = header.descriptor_sectors.saturating_mul(SECTOR);
            reserved.push((start, start.saturating_add(bytes)));
        }
        // Grain table entries are written in place: no table may cover the
        // header, the descriptor or a directory.
        if !tables_fit(&extent.gd, gt_bytes, &reserved)
            || redundant
                .as_ref()
                .is_some_and(|(_, rgd)| !tables_fit(rgd, gt_bytes, &reserved))
        {
            return Err(invalid(crate::n_!(
                "a VMDK grain table overlaps the image headers"
            )));
        }
        Layout::Header {
            gd_at: header.gd_at * SECTOR,
            redundant,
        }
    };
    let cid_at = embedded_cid(image, len, header.descriptor_at, header.descriptor_sectors);
    let gd = extent.gd.to_vec();
    let current = current_map(&extent);
    Ok(Arc::new(StreamWriter {
        staging: Arc::new(Mutex::new(Vec::new())),
        state: Mutex::new(State {
            extent,
            gd,
            layout,
            current,
            staged: BTreeMap::new(),
            end: len,
            cid_at,
            begun: false,
            failed: false,
        }),
    }))
}

/// The map of the disk as `extent` says.
fn current_map(extent: &Sparse) -> Arc<VmdkMap> {
    Arc::new(VmdkMap::new(vec![Part {
        start: 0,
        len: extent.capacity_bytes,
        storage: Storage::Sparse(extent.clone()),
    }]))
}

/// Where the grain directory is.
#[derive(Debug)]
enum Layout {
    /// At this byte, as the header says; the redundant one (its place and
    /// entries) when there is one.
    Header {
        gd_at: u64,
        redundant: Option<(u64, Vec<u32>)>,
    },
    /// At the end (`GD_AT_END`).
    Footer(Box<Ends>),
}

/// The header as it is in the file (`GD_AT_END`) and the footer (whose
/// `gdOffset` says where the directory is) of an image whose grain directory
/// is at the end.
#[derive(Debug)]
struct Ends {
    header: [u8; 512],
    footer: [u8; 512],
}

/// Grains appended: the bytes, and each grain's number and sector.
type Packed = (Vec<u8>, Vec<(u64, u32)>);

/// Writing into a streamOptimized VMDK image (see the module documentation).
#[derive(Debug)]
pub(super) struct StreamWriter {
    /// The staged grains, one after the other.
    staging: Arc<Mutex<Vec<u8>>>,
    state: Mutex<State>,
}

#[derive(Debug)]
struct State {
    /// The extent as committed (its directory and file length).
    extent: Sparse,
    /// The grain directory as committed.
    gd: Vec<u32>,
    layout: Layout,
    /// The map of the disk as committed.
    current: Arc<VmdkMap>,
    /// The staged grains: grain number and slot in the staging buffer.
    staged: BTreeMap<u64, u64>,
    /// The end of the file as written so far.
    end: u64,
    /// Where the hex digits of the descriptor's `CID=` are.
    cid_at: Option<u64>,
    begun: bool,
    /// A write failed: nothing more is written.
    failed: bool,
}

/// A marker sector of metadata: `value` (a sector count), size 0, `kind`.
fn marker(value: u64, kind: u32) -> [u8; 512] {
    let mut sector = [0; 512];
    sector[..8].copy_from_slice(&value.to_le_bytes());
    sector[12..16].copy_from_slice(&kind.to_le_bytes());
    sector
}

/// Pads `bytes` with zeros to whole sectors.
fn pad(bytes: &mut Vec<u8>) {
    let len = bytes.len().div_ceil(512) * 512;
    bytes.resize(len, 0);
}

/// The bytes of a grain table (or directory) of `entries`, padded to whole
/// sectors.
fn table_bytes(entries: &[u32]) -> Vec<u8> {
    let mut bytes: Vec<u8> = entries
        .iter()
        .flat_map(|entry| entry.to_le_bytes())
        .collect();
    pad(&mut bytes);
    bytes
}

/// `data` compressed as a grain (zlib).
fn compress(data: &[u8]) -> io::Result<Vec<u8>> {
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(data)?;
    let packed = encoder.finish()?;
    if packed.is_empty() || packed.len() as u64 > MAX_STORED_CHUNK_BYTES {
        return Err(damaged(crate::n_!(
            "a compressed disk image block has a bad size"
        )));
    }
    Ok(packed)
}

/// The sector of byte `at` of the file.
fn sector_of(at: u64) -> io::Result<u32> {
    u32::try_from(at / SECTOR).map_err(|_| full())
}

impl State {
    fn grain(&self) -> u64 {
        self.extent.grain_bytes
    }

    /// The bytes of grain `index` as the disk reads them now (committed):
    /// decoded, zeros, or the parent's (past the end of the disk: zeros).
    fn read_grain(
        &self,
        index: u64,
        image: &mut dyn ImageFile,
        parent: &mut dyn ParentBytes,
    ) -> io::Result<Vec<u8>> {
        let grain = self.grain();
        // At most MAX_GRAIN_BYTES (checked when the header was read).
        let mut bytes = vec![0; usize::try_from(grain).unwrap_or(0)];
        let start = index
            .checked_mul(grain)
            .ok_or_else(|| damaged(crate::n_!("bad disk image block")))?;
        let end = start.saturating_add(grain).min(self.extent.capacity_bytes);
        let mut position = start;
        while position < end {
            let extent = self.current.extent(position, &mut OneFile(&mut *image))?;
            let mut count = extent.len.min(end - position);
            if count == 0 {
                return Err(damaged(crate::n_!("empty disk image extent")));
            }
            let from = usize::try_from(position - start).unwrap_or(usize::MAX);
            match extent.backing {
                Backing::Zero => {}
                Backing::Parent => {
                    let to = from.saturating_add(usize::try_from(count).unwrap_or(usize::MAX));
                    let target = bytes
                        .get_mut(from..to)
                        .ok_or_else(|| damaged(crate::n_!("bad disk image block")))?;
                    parent.read_parent(position, target)?;
                }
                Backing::Compressed { chunk, within } => {
                    let data = decode(chunk, &mut OneFile(&mut *image))?;
                    count = count.min(chunk.decoded.saturating_sub(within));
                    let within = usize::try_from(within).unwrap_or(usize::MAX);
                    let len = usize::try_from(count).unwrap_or(usize::MAX);
                    let source = within
                        .checked_add(len)
                        .and_then(|end| data.get(within..end));
                    let target = from
                        .checked_add(len)
                        .and_then(|end| bytes.get_mut(from..end));
                    match (source, target) {
                        (Some(source), Some(target)) if len > 0 => target.copy_from_slice(source),
                        _ => {
                            return Err(damaged(crate::n_!(
                                "a compressed disk image block is damaged"
                            )));
                        }
                    }
                }
                Backing::Image { .. } => {
                    return Err(damaged(crate::n_!(
                        "a compressed VMDK image has an uncompressed grain"
                    )));
                }
            }
            position += count;
        }
        Ok(bytes)
    }

    /// The staged grains, compressed, each after its grain marker, as they
    /// are appended at `at`: the bytes and each grain's number and sector.
    fn packed_grains(&self, staging: &[u8], at: u64) -> io::Result<Packed> {
        let grain = self.grain();
        let grain_sectors = grain / SECTOR;
        let mut bytes = Vec::new();
        let mut placed = Vec::with_capacity(self.staged.len());
        for (&index, &slot) in &self.staged {
            let start = usize::try_from(slot * grain).unwrap_or(usize::MAX);
            let data = start
                .checked_add(usize::try_from(grain).unwrap_or(usize::MAX))
                .and_then(|end| staging.get(start..end))
                .ok_or_else(|| damaged(crate::n_!("bad disk image block")))?;
            let packed = compress(data)?;
            let sector = sector_of(at + bytes.len() as u64)?;
            bytes.extend_from_slice(&index.saturating_mul(grain_sectors).to_le_bytes());
            // At most MAX_STORED_CHUNK_BYTES (checked by `compress`).
            bytes.extend_from_slice(&u32::try_from(packed.len()).unwrap_or(0).to_le_bytes());
            bytes.extend_from_slice(&packed);
            pad(&mut bytes);
            placed.push((index, sector));
        }
        Ok((bytes, placed))
    }

    /// The table number of grain `index` and its entry in it.
    fn position(&self, index: u64) -> io::Result<(usize, usize)> {
        let entries = u64::from(self.extent.gt_entries);
        let table = usize::try_from(index / entries)
            .ok()
            .filter(|table| *table < self.gd.len())
            .ok_or_else(|| damaged(crate::n_!("a VMDK grain lies outside the grain directory")))?;
        // Below `gt_entries` (at most 4096).
        let entry = usize::try_from(index % entries).unwrap_or(0);
        Ok((table, entry))
    }

    /// Reads grain table `table` (its directory entry is not 0).
    fn load_table(&self, table: usize, image: &mut dyn ImageFile) -> io::Result<Vec<u32>> {
        let sector = self.gd[table];
        // Checked against the file size when the directory was read.
        let mut bytes = vec![0; self.extent.gt_entries as usize * 4];
        image.seek(SeekFrom::Start(u64::from(sector) * SECTOR))?;
        image.read_exact(&mut bytes)?;
        Ok(bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|raw| u32::from_le_bytes(*raw))
            .collect())
    }

    /// Appends the staged grains in the layout with the directory in the
    /// header (see the module documentation).
    fn commit_in_header(&mut self, staging: &[u8], image: &mut dyn ImageFile) -> io::Result<()> {
        let Layout::Header { gd_at, redundant } = &mut self.layout else {
            return Err(damaged(crate::n_!("bad disk image block table")));
        };
        let (gd_at, redundant_gd) = (*gd_at, redundant.as_ref().map(|(at, _)| *at));
        let at = self.end.div_ceil(SECTOR) * SECTOR;
        let (mut bytes, placed) = self.packed_grains(staging, at)?;
        // Entries by table.
        let mut changes: BTreeMap<usize, BTreeMap<usize, u32>> = BTreeMap::new();
        for &(index, sector) in &placed {
            let (table, entry) = self.position(index)?;
            changes.entry(table).or_default().insert(entry, sector);
        }
        let gt_sectors = (u64::from(self.extent.gt_entries) * 4).div_ceil(SECTOR);
        // New tables (and their redundant copies), with their entries.
        let mut new_tables = BTreeMap::new();
        for (&table, entries) in &changes {
            if self.gd[table] != 0 {
                continue;
            }
            let mut full_table = vec![0; self.extent.gt_entries as usize];
            for (&entry, &sector) in entries {
                full_table[entry] = sector;
            }
            let content = table_bytes(&full_table);
            let mut copies = [0; 2];
            for copy in copies
                .iter_mut()
                .take(1 + usize::from(redundant_gd.is_some()))
            {
                bytes.extend_from_slice(&marker(gt_sectors, MARKER_GT));
                *copy = sector_of(at + bytes.len() as u64)?;
                bytes.extend_from_slice(&content);
            }
            new_tables.insert(table, copies);
        }
        image.seek(SeekFrom::Start(at))?;
        image.write_all(&bytes)?;
        image.sync()?;
        self.end = at + bytes.len() as u64;
        // Entries of the tables there were, primary then redundant.
        let mut written = false;
        for (&table, entries) in &changes {
            if new_tables.contains_key(&table) {
                continue;
            }
            let mut targets = vec![u64::from(self.gd[table]) * SECTOR];
            if let Layout::Header {
                redundant: Some((_, rgd)),
                ..
            } = &self.layout
                && rgd[table] != 0
            {
                targets.push(u64::from(rgd[table]) * SECTOR);
            }
            for target in targets {
                write_runs(image, target, entries)?;
            }
            written = true;
        }
        if written {
            image.sync()?;
        }
        if !new_tables.is_empty() {
            let primary: BTreeMap<usize, u32> = new_tables
                .iter()
                .map(|(table, copies)| (*table, copies[0]))
                .collect();
            write_runs(image, gd_at, &primary)?;
            if let Some(rgd_at) = redundant_gd {
                let copies: BTreeMap<usize, u32> = new_tables
                    .iter()
                    .map(|(table, copies)| (*table, copies[1]))
                    .collect();
                write_runs(image, rgd_at, &copies)?;
                if let Layout::Header {
                    redundant: Some((_, rgd)),
                    ..
                } = &mut self.layout
                {
                    for (table, sector) in copies {
                        rgd[table] = sector;
                    }
                }
            }
            image.sync()?;
            for (table, sector) in primary {
                self.gd[table] = sector;
            }
        }
        Ok(())
    }

    /// Appends the staged grains in the layout with the directory at the end
    /// (see the module documentation).
    fn commit_at_end(&mut self, staging: &[u8], image: &mut dyn ImageFile) -> io::Result<()> {
        let Layout::Footer(ends) = &self.layout else {
            return Err(damaged(crate::n_!("bad disk image block table")));
        };
        let (header, old_footer) = (ends.header, ends.footer);
        let mut footer = old_footer;
        // The old footer marker, footer and end-of-stream marker are replaced.
        let at = self
            .end
            .checked_sub(TAIL)
            .ok_or_else(|| damaged(crate::n_!("the VMDK footer is damaged")))?;
        let (mut bytes, placed) = self.packed_grains(staging, at)?;
        let mut changes: BTreeMap<usize, Vec<(usize, u32)>> = BTreeMap::new();
        for &(index, sector) in &placed {
            let (table, entry) = self.position(index)?;
            changes.entry(table).or_default().push((entry, sector));
        }
        let gt_sectors = (u64::from(self.extent.gt_entries) * 4).div_ceil(SECTOR);
        let mut gd = self.gd.clone();
        for (&table, entries) in &changes {
            let mut full_table = if self.gd[table] == 0 {
                vec![0; self.extent.gt_entries as usize]
            } else {
                self.load_table(table, image)?
            };
            for &(entry, sector) in entries {
                full_table[entry] = sector;
            }
            bytes.extend_from_slice(&marker(gt_sectors, MARKER_GT));
            gd[table] = sector_of(at + bytes.len() as u64)?;
            bytes.extend_from_slice(&table_bytes(&full_table));
        }
        let directory_sectors = (gd.len() as u64 * 4).div_ceil(SECTOR).max(1);
        bytes.extend_from_slice(&marker(directory_sectors, MARKER_GD));
        let gd_sector = at + bytes.len() as u64;
        let mut directory = table_bytes(&gd);
        directory.resize(usize::try_from(directory_sectors * SECTOR).unwrap_or(0), 0);
        bytes.extend_from_slice(&directory);
        bytes.extend_from_slice(&marker(1, MARKER_FOOTER));
        let gd_sector = u64::from(sector_of(gd_sector)?);
        footer[56..64].copy_from_slice(&gd_sector.to_le_bytes());
        if footer[48..56] != [0; 8] {
            // The redundant directory: the same one (no copies are kept).
            footer[48..56].copy_from_slice(&gd_sector.to_le_bytes());
        }
        bytes.extend_from_slice(&footer);
        bytes.extend_from_slice(&[0; 512]);
        // 1. The header points to the directory there is.
        let mut pointed = header;
        pointed[56..64].copy_from_slice(&old_footer[56..64]);
        image.seek(SeekFrom::Start(0))?;
        image.write_all(&pointed)?;
        image.sync()?;
        // 2. The grains, tables, directory and the new tail.
        image.seek(SeekFrom::Start(at))?;
        image.write_all(&bytes)?;
        image.sync()?;
        // 3. The header says the directory is at the end again.
        image.seek(SeekFrom::Start(0))?;
        image.write_all(&header)?;
        image.sync()?;
        self.end = at + bytes.len() as u64;
        self.gd = gd;
        self.layout = Layout::Footer(Box::new(Ends { header, footer }));
        Ok(())
    }

    /// Appends the staged grains and makes the tables refer to them.
    fn commit(&mut self, staging: &mut Vec<u8>, image: &mut dyn ImageFile) -> io::Result<()> {
        if self.staged.is_empty() {
            return Ok(());
        }
        match self.layout {
            Layout::Header { .. } => self.commit_in_header(staging, image)?,
            Layout::Footer(_) => self.commit_at_end(staging, image)?,
        }
        self.staged.clear();
        staging.clear();
        self.extent.gd = Arc::from(self.gd.as_slice());
        self.extent.file_len = self.end;
        self.current = current_map(&self.extent);
        Ok(())
    }
}

/// Writes `entries` (index, value) of the table at `at`, runs of neighbours
/// at once.
fn write_runs(
    image: &mut dyn ImageFile,
    at: u64,
    entries: &BTreeMap<usize, u32>,
) -> io::Result<()> {
    let indexes: BTreeSet<usize> = entries.keys().copied().collect();
    let mut start = None;
    let mut bytes = Vec::new();
    let mut previous = None;
    for index in indexes {
        if previous.is_some_and(|previous: usize| previous + 1 != index) {
            if let Some(first) = start {
                image.seek(SeekFrom::Start(at + first as u64 * 4))?;
                image.write_all(&bytes)?;
            }
            bytes.clear();
            start = None;
        }
        start.get_or_insert(index);
        bytes.extend_from_slice(&entries[&index].to_le_bytes());
        previous = Some(index);
    }
    if let Some(first) = start {
        image.seek(SeekFrom::Start(at + first as u64 * 4))?;
        image.write_all(&bytes)?;
    }
    Ok(())
}

fn failed() -> io::Error {
    io::Error::other(gettext("an earlier write to the disk image failed"))
}

impl StreamWriter {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn staging(&self) -> MutexGuard<'_, Vec<u8>> {
        self.staging.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `step` on the state unless an earlier step failed; a failure
    /// stops every later one.
    fn guarded<T>(&self, step: impl FnOnce(&mut State) -> io::Result<T>) -> io::Result<T> {
        let mut state = self.state();
        if state.failed {
            return Err(failed());
        }
        let result = step(&mut state);
        if result.is_err() {
            state.failed = true;
        }
        result
    }

    /// The extent of staged grain `slot` from byte `within` of it.
    fn staged(grain: u64, slot: u64, within: u64) -> io::Result<Extent> {
        let offset = slot
            .checked_mul(grain)
            .and_then(|start| start.checked_add(within))
            .ok_or_else(|| damaged(crate::n_!("bad disk image block")))?;
        Ok(Extent {
            len: grain - within,
            backing: Backing::Image {
                file: STAGING,
                offset,
            },
        })
    }
}

impl BlockMap for StreamWriter {
    fn extent(&self, offset: u64, files: &mut dyn FileAccess) -> io::Result<Extent> {
        let state = self.state();
        let grain = state.grain();
        let index = offset / grain;
        if let Some(&slot) = state.staged.get(&index) {
            return Self::staged(grain, slot, offset % grain);
        }
        let mut found = state.current.extent(offset, files)?;
        // Not into a staged grain.
        if let Some((&next, _)) = state.staged.range(index + 1..).next() {
            found.len = found.len.min(next.saturating_mul(grain) - offset);
        }
        Ok(found)
    }
}

impl WritableMap for StreamWriter {
    fn allocate(
        &self,
        offset: u64,
        image: &mut dyn ImageFile,
        parent: &mut dyn ParentBytes,
    ) -> io::Result<Extent> {
        self.guarded(|state| {
            if !state.begun {
                if let Some(at) = state.cid_at {
                    write_cid(image, at)?;
                }
                state.begun = true;
            }
            let grain = state.grain();
            let index = offset / grain;
            if let Some(&slot) = state.staged.get(&index) {
                return Self::staged(grain, slot, offset % grain);
            }
            if state.staged.len() >= MAX_STAGED_GRAINS
                || (state.staged.len() as u64 + 1).saturating_mul(grain) > MAX_STAGED_BYTES
            {
                state.commit(&mut self.staging(), image)?;
            }
            let bytes = state.read_grain(index, image, parent)?;
            let slot = state.staged.len() as u64;
            self.staging().extend_from_slice(&bytes);
            state.staged.insert(index, slot);
            Self::staged(grain, slot, offset % grain)
        })
    }

    fn commit(&self, image: &mut dyn ImageFile) -> io::Result<()> {
        self.guarded(|state| state.commit(&mut self.staging(), image))
    }

    fn snapshot(&self) -> Option<Arc<dyn BlockMap>> {
        Some(self.state().current.clone())
    }

    fn files(&self) -> Option<Arc<dyn ImageFiles>> {
        Some(Arc::new(StagingFiles(self.staging.clone())))
    }
}

/// The image files of a [`StreamWriter`]: the staging buffer as file
/// [`STAGING`].
#[derive(Debug)]
struct StagingFiles(Arc<Mutex<Vec<u8>>>);

impl StagingFiles {
    fn buffer(&self, file: u32) -> io::Result<StagingFile> {
        if file == STAGING {
            Ok(StagingFile {
                data: self.0.clone(),
                position: 0,
            })
        } else {
            Err(damaged(crate::n_!(
                "the disk image refers to a file it does not have"
            )))
        }
    }
}

impl ImageFiles for StagingFiles {
    fn open(&self, file: u32) -> io::Result<Box<dyn ReadSeek + Send>> {
        Ok(Box::new(self.buffer(file)?))
    }

    fn open_writable(&self, file: u32) -> io::Result<Box<dyn ImageFile>> {
        Ok(Box::new(self.buffer(file)?))
    }
}

/// The staging buffer opened: written only within the grains staged.
#[derive(Debug)]
struct StagingFile {
    data: Arc<Mutex<Vec<u8>>>,
    position: u64,
}

impl StagingFile {
    fn data(&self) -> MutexGuard<'_, Vec<u8>> {
        self.data.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Read for StagingFile {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let data = self.data();
        let start = usize::try_from(self.position).unwrap_or(usize::MAX);
        let Some(source) = data.get(start..) else {
            return Ok(0);
        };
        let count = source.len().min(buffer.len());
        buffer[..count].copy_from_slice(&source[..count]);
        drop(data);
        self.position += count as u64;
        Ok(count)
    }
}

impl Seek for StagingFile {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let len = self.data().len() as u64;
        let target = match from {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => len.checked_add_signed(delta),
        };
        self.position =
            target.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid seek"))?;
        Ok(self.position)
    }
}

impl Write for StagingFile {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let mut data = self.data();
        let start = usize::try_from(self.position).unwrap_or(usize::MAX);
        let target = start
            .checked_add(buffer.len())
            .and_then(|end| data.get_mut(start..end))
            .ok_or_else(|| damaged(crate::n_!("a disk image block lies outside the image")))?;
        target.copy_from_slice(buffer);
        drop(data);
        self.position += buffer.len() as u64;
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl ImageFile for StagingFile {
    fn sync(&mut self) -> io::Result<()> {
        Ok(())
    }
}

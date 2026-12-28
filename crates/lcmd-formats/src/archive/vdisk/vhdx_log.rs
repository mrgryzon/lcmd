//! The log of VHDX images ([MS-VHDX] section 2.3): metadata updates (BAT,
//! metadata region) are written to a ring buffer of log entries, flushed,
//! and only then applied in place. An image whose header has a non-zero
//! `LogGuid` was not closed cleanly: its log may hold updates that never
//! reached their place, and it must be replayed before anything else of the
//! file is read.
//!
//! # Reading
//!
//! [`replay`] finds the active sequence of the log as section 2.3.3 says
//! ([`Log::active`]: the newest run of valid entries with consecutive
//! sequence numbers whose head names a tail inside it) and applies its
//! descriptors, in order, to an [`Overlay`] in memory: 4 KiB data sectors and
//! zeroed ranges over the file offsets they target, nothing written to the
//! image. Everything of the image after the headers is then read through it:
//! the region tables, metadata and BAT through [`OverlayReader`], the payload
//! through [`OverlayMap`] (logged sectors are image file
//! [`OVERLAY_FILE`] of the disk, served by [`OverlayFiles`]). A torn or
//! damaged entry fails its checks (signatures, sequence numbers in every
//! descriptor and data sector, the CRC-32C over the whole entry) and ends the
//! sequence before it, so the update it held is ignored, as the
//! specification wants.
//!
//! # Writing
//!
//! [`ReplayFirst`] wraps the writable map of an image with a log: until the
//! first change it reads through the overlay; before the first change it
//! writes the overlay into the file (extending it to the size the log
//! asks for) and syncs. Only then does the VHDX writer update both headers
//! with a zero `LogGuid` (and new write GUIDs, the non-current header first),
//! so an interruption at any step leaves either the log, which replays to the
//! same bytes again, or a header that says the log is empty over a file that
//! holds the logged state.
//!
//! # Hostile input
//!
//! The log lies inside the image and is at most [`Limits::log_bytes`]; an
//! entry is at most the log. Validating entries reads at most
//! [`Limits::scan_factor`] times the log (each entry once: results are
//! kept), so a log that claims long overlapping entries at every 4 KiB cannot
//! make the scan quadratic. The overlay keeps at most
//! [`Limits::overlay_bytes`]; a log with more is refused through
//! [`super::diagnosis`] ([`LOG_MESSAGE`]). Logged writes may not touch the
//! file identifier, the headers or the log itself, and may extend the file by
//! at most [`Limits::growth`]. Opening a container takes no cancel token:
//! these bounds keep the scan short instead.
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Bound;
use std::sync::{Arc, Mutex, PoisonError};

use super::append::write_zeros;
use super::device::{
    Backing, BlockMap, Extent, FileAccess, ImageFile, ImageFiles, ParentBytes, WritableMap,
};
use super::diagnosis::{Item, Refusal};
use super::vhdx::{LOG_MESSAGE, crc32c_continue};
use super::{DiskError, invalid, le32, le64, read_at};
use crate::vfs::ReadSeek;

/// Log entries are made of 4 KiB sectors, and every logged write is aligned
/// to them.
const SECTOR: u64 = 4096;
const SECTOR_BYTES: usize = 4096;
const MIB: u64 = 1 << 20;
/// The entry header at the start of the first descriptor sector.
const ENTRY_HEADER: u64 = 64;
const DESCRIPTOR: u64 = 32;
/// The file identifier and both headers: never written through the log.
const PROTECTED: (u64, u64) = (0, 192 * 1024);
/// The image file the logged sectors are, for readers of the disk.
pub(super) const OVERLAY_FILE: u32 = 1;
/// What a run of the overlay costs besides its data, for the bound.
const RUN_COST: u64 = 64;

/// The bounds of replaying a log.
#[derive(Clone, Copy, Debug)]
pub(super) struct Limits {
    /// The largest log region replayed.
    pub log_bytes: u64,
    /// The most memory the overlay may take.
    pub overlay_bytes: u64,
    /// How far the log may extend the file.
    pub growth: u64,
    /// Validating entries reads at most this many times the log (plus 1 MiB).
    pub scan_factor: u64,
}

pub(super) const LIMITS: Limits = Limits {
    log_bytes: 256 * MIB,
    overlay_bytes: 64 * MIB,
    growth: 4 << 30,
    scan_factor: 4,
};

/// A valid log entry: where it starts in the log and what its header says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
    at: u64,
    len: u64,
    sequence: u64,
    tail: u64,
    descriptors: u64,
    flushed: u64,
    last: u64,
}

impl Entry {
    /// Sectors of descriptors (the first one starts with the entry header).
    fn descriptor_sectors(&self) -> u64 {
        (ENTRY_HEADER + self.descriptors * DESCRIPTOR).div_ceil(SECTOR)
    }
}

/// Where descriptor `index` of an entry is: its sector and the offset in it
/// (descriptors never straddle sectors: 64 and 4096 are multiples of 32).
fn descriptor_place(index: u64) -> (u64, usize) {
    let byte = ENTRY_HEADER + index * DESCRIPTOR;
    // Below 4096.
    let within = usize::try_from(byte % SECTOR).unwrap_or(0);
    (byte / SECTOR, within)
}

fn damaged_log() -> DiskError {
    invalid(crate::n_!("the VHDX log is damaged"))
}

/// The log region of an image and the entries read from it.
struct Log<'a, R: ?Sized> {
    reader: &'a mut R,
    image_len: u64,
    /// Where the log starts in the image, and its length (a multiple of 1 MiB).
    offset: u64,
    len: u64,
    guid: [u8; 16],
    /// Bytes validation may still read.
    budget: u64,
    /// Entries validated so far, by their offset in the log.
    seen: HashMap<u64, Option<Entry>>,
}

impl<R: Read + Seek + ?Sized> Log<'_, R> {
    /// Reads sector `index` of the entry at log offset `at` (the log is a
    /// ring: sectors past its end continue at its start).
    fn sector(
        &mut self,
        at: u64,
        index: u64,
        buffer: &mut [u8; SECTOR_BYTES],
    ) -> Result<(), DiskError> {
        // `at` is below the log length and `index` below the sectors of an
        // entry, which is at most the log: no overflow.
        let within = index
            .checked_mul(SECTOR)
            .and_then(|bytes| bytes.checked_add(at))
            .map(|bytes| bytes % self.len)
            .ok_or_else(damaged_log)?;
        let offset = self.offset.checked_add(within).ok_or_else(damaged_log)?;
        read_at(self.reader, self.image_len, offset, buffer)
    }

    /// The valid entry at log offset `at`, if one starts there.
    fn entry(&mut self, at: u64) -> Result<Option<Entry>, DiskError> {
        if let Some(entry) = self.seen.get(&at) {
            return Ok(*entry);
        }
        let entry = self.validate(at)?;
        self.seen.insert(at, entry);
        Ok(entry)
    }

    /// Takes a sector from the reading budget.
    fn spend(&mut self) -> Result<(), DiskError> {
        self.budget = self.budget.checked_sub(SECTOR).ok_or_else(damaged_log)?;
        Ok(())
    }

    /// Checks the entry at log offset `at`: the header fields, every
    /// descriptor and data sector (signatures and sequence numbers) and the
    /// CRC-32C over the whole entry.
    fn validate(&mut self, at: u64) -> Result<Option<Entry>, DiskError> {
        let mut sector = [0; SECTOR_BYTES];
        self.spend()?;
        self.sector(at, 0, &mut sector)?;
        if &sector[..4] != b"loge" {
            return Ok(None);
        }
        let stored = le32(&sector, 4);
        let entry = Entry {
            at,
            len: u64::from(le32(&sector, 8)),
            tail: u64::from(le32(&sector, 12)),
            sequence: le64(&sector, 16),
            descriptors: u64::from(le32(&sector, 24)),
            flushed: le64(&sector, 48),
            last: le64(&sector, 56),
        };
        let header_valid = entry.len >= SECTOR
            && entry.len.is_multiple_of(SECTOR)
            && entry.len <= self.len
            && entry.tail.is_multiple_of(SECTOR)
            && entry.tail < self.len
            && entry.sequence != 0
            && le32(&sector, 28) == 0
            && sector[32..48] == self.guid
            && entry.flushed.is_multiple_of(MIB)
            && entry.last.is_multiple_of(MIB);
        let sectors = entry.len / SECTOR;
        let descriptor_sectors = entry.descriptor_sectors();
        if !header_valid || descriptor_sectors > sectors {
            return Ok(None);
        }
        let high = entry.sequence >> 32;
        let low = entry.sequence & 0xFFFF_FFFF;
        let mut data_sectors = 0_u64;
        sector[4..8].fill(0);
        let mut crc = crc32c_continue(!0, &sector);
        for index in 0..sectors {
            if index > 0 {
                self.spend()?;
                self.sector(at, index, &mut sector)?;
                crc = crc32c_continue(crc, &sector);
            }
            if index < descriptor_sectors {
                let first = if index == 0 {
                    0
                } else {
                    (index * SECTOR - ENTRY_HEADER) / DESCRIPTOR
                };
                let end = ((index + 1) * SECTOR - ENTRY_HEADER) / DESCRIPTOR;
                for descriptor in first..end.min(entry.descriptors) {
                    let (_, within) = descriptor_place(descriptor);
                    let bytes = &sector[within..within + 32];
                    if le64(bytes, 24) != entry.sequence || !le64(bytes, 16).is_multiple_of(SECTOR)
                    {
                        return Ok(None);
                    }
                    match &bytes[..4] {
                        b"desc" => data_sectors += 1,
                        b"zero" if le32(bytes, 4) == 0 && le64(bytes, 8).is_multiple_of(SECTOR) => {
                        }
                        _ => return Ok(None),
                    }
                }
                if index + 1 == descriptor_sectors && descriptor_sectors + data_sectors > sectors {
                    return Ok(None);
                }
            } else if index < descriptor_sectors + data_sectors
                && (&sector[..4] != b"data"
                    || u64::from(le32(&sector, 4)) != high
                    || u64::from(le32(&sector, SECTOR_BYTES - 4)) != low)
            {
                return Ok(None);
            }
        }
        Ok((!crc == stored).then_some(entry))
    }

    /// The active sequence (section 2.3.3): the valid sequence with the
    /// highest sequence number, from the tail its head names to its head.
    fn active(&mut self) -> Result<Option<Vec<Entry>>, DiskError> {
        let mut candidate: Option<Vec<Entry>> = None;
        let mut tail = 0;
        let mut old_tail = 0;
        loop {
            let mut sequence: Vec<Entry> = Vec::new();
            let mut head = tail;
            while let Some(entry) = self.entry(head)? {
                if let Some(last) = sequence.last()
                    && last.sequence.checked_add(1) != Some(entry.sequence)
                {
                    break;
                }
                sequence.push(entry);
                head = (head + entry.len) % self.len;
            }
            let start = sequence
                .last()
                .and_then(|head| sequence.iter().position(|entry| entry.at == head.tail));
            if let Some(start) = start {
                let newer = candidate.as_ref().is_none_or(|candidate| {
                    candidate.last().is_none_or(|old| {
                        sequence
                            .last()
                            .is_some_and(|new| new.sequence > old.sequence)
                    })
                });
                if newer {
                    candidate = Some(sequence[start..].to_vec());
                }
                tail = head;
            } else {
                tail = (tail + SECTOR) % self.len;
            }
            // Wrapped around (or back where it started): every offset was
            // looked at.
            if tail <= old_tail {
                return Ok(candidate);
            }
            old_tail = tail;
        }
    }
}

/// Where the bytes of a run of the overlay come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Zero,
    /// Offset into [`Overlay::data`] (a whole 4 KiB sector).
    Data(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Run {
    end: u64,
    source: Source,
}

/// The logged state of an image: the runs of file bytes the log replaces
/// (non-overlapping, 4 KiB aligned; data runs are one sector each) over the
/// file as it is.
#[derive(PartialEq, Eq)]
pub(super) struct Overlay {
    runs: BTreeMap<u64, Run>,
    data: Arc<[u8]>,
    /// The length of the file as it is.
    image_len: u64,
    /// The length of the file once the log is replayed.
    file_len: u64,
}

impl fmt::Debug for Overlay {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Overlay")
            .field("runs", &self.runs.len())
            .field("data", &self.data.len())
            .field("image_len", &self.image_len)
            .field("file_len", &self.file_len)
            .finish()
    }
}

/// What a file offset reads as in the logged state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    /// The file as it is.
    File,
    Zero,
    /// Offset into [`Overlay::data`].
    Data(u64),
}

impl Overlay {
    /// The length of the file once the log is replayed.
    pub(super) fn file_len(&self) -> u64 {
        self.file_len
    }

    /// What file byte `at` reads as, and for how many bytes from there on
    /// (at least one).
    fn place(&self, at: u64) -> (Place, u64) {
        if let Some((&start, run)) = self.runs.range(..=at).next_back()
            && run.end > at
        {
            let place = match run.source {
                Source::Zero => Place::Zero,
                Source::Data(data) => Place::Data(data + (at - start)),
            };
            return (place, run.end - at);
        }
        let next = self
            .runs
            .range((Bound::Excluded(at), Bound::Unbounded))
            .next()
            .map_or(u64::MAX, |(start, _)| *start);
        if at >= self.image_len {
            // Past the end of the file as it is: the replay extends it.
            (Place::Zero, next - at)
        } else {
            (Place::File, next.min(self.image_len) - at)
        }
    }

    /// Writes the logged state into `image` (the file the overlay was made
    /// from): extends it, writes every run and syncs.
    pub(super) fn write_into(&self, image: &mut dyn ImageFile) -> io::Result<()> {
        if self.file_len > self.image_len {
            write_zeros(image, self.image_len, self.file_len - self.image_len)?;
        }
        for (&start, run) in &self.runs {
            match run.source {
                Source::Zero => write_zeros(image, start, run.end - start)?,
                Source::Data(data) => {
                    let data = usize::try_from(data)
                        .ok()
                        .and_then(|data| self.data.get(data..data.checked_add(SECTOR_BYTES)?))
                        .ok_or_else(|| {
                            io::Error::new(io::ErrorKind::InvalidData, "bad VHDX log overlay")
                        })?;
                    image.seek(SeekFrom::Start(start))?;
                    image.write_all(data)?;
                }
            }
        }
        image.sync()
    }
}

/// Builds an [`Overlay`] from descriptors in log order, within the bound.
struct Builder {
    runs: BTreeMap<u64, Run>,
    data: Vec<u8>,
    /// Data sectors no longer used, for reuse.
    free: Vec<u64>,
    limit: u64,
}

impl Builder {
    /// Inserts `source` over `[start, end)` (4 KiB aligned): runs it covers
    /// are replaced, zero runs it cuts are trimmed.
    fn insert(&mut self, start: u64, end: u64, source: Source) {
        let overlapping: Vec<u64> = self
            .runs
            .range(..end)
            .rev()
            .take_while(|(_, run)| run.end > start)
            .map(|(at, _)| *at)
            .collect();
        for at in overlapping {
            let Some(run) = self.runs.remove(&at) else {
                continue;
            };
            match run.source {
                // Data runs are single aligned sectors: inside the new run.
                Source::Data(data) => self.free.push(data),
                Source::Zero => {
                    if at < start {
                        self.runs.insert(
                            at,
                            Run {
                                end: start,
                                source: Source::Zero,
                            },
                        );
                    }
                    if run.end > end {
                        self.runs.insert(
                            end,
                            Run {
                                end: run.end,
                                source: Source::Zero,
                            },
                        );
                    }
                }
            }
        }
        self.runs.insert(start, Run { end, source });
    }

    /// Stores a logged sector; refused past the bound.
    fn sector(&mut self, bytes: &[u8; SECTOR_BYTES]) -> Result<Source, DiskError> {
        let at = if let Some(at) = self.free.pop() {
            let start = usize::try_from(at).map_err(|_| damaged_log())?;
            self.data[start..start + SECTOR_BYTES].copy_from_slice(bytes);
            at
        } else {
            let at = self.data.len() as u64;
            self.check(SECTOR)?;
            self.data.extend_from_slice(bytes);
            at
        };
        Ok(Source::Data(at))
    }

    /// Refuses the log when the overlay, grown by `more` bytes and a few
    /// runs, would pass the bound.
    fn check(&self, more: u64) -> Result<(), DiskError> {
        let runs = (self.runs.len() as u64)
            .saturating_add(2)
            .saturating_mul(RUN_COST);
        let total = (self.data.len() as u64)
            .saturating_add(more)
            .saturating_add(runs);
        if total > self.limit {
            return Err(Refusal::features(
                crate::i18n::gettext(LOG_MESSAGE),
                vec![Item::new(
                    "log overlay",
                    format!("more than {} MiB", self.limit / MIB),
                )],
            )
            .into());
        }
        Ok(())
    }
}

/// The log of the VHDX image `reader` of `len` bytes whose current header is
/// `header`, replayed in memory: `None` when the log is empty (`LogGuid`
/// zero). Refused when the log is damaged beyond a valid sequence, when the
/// file is shorter than the log says, and past the [`Limits`].
pub(super) fn replay<R: Read + Seek + ?Sized>(
    reader: &mut R,
    len: u64,
    header: &[u8],
    limits: &Limits,
) -> Result<Option<Overlay>, DiskError> {
    let mut guid = [0; 16];
    guid.copy_from_slice(&header[48..64]);
    if guid == [0; 16] {
        return Ok(None);
    }
    if super::le16(header, 64) != 0 {
        return Err(invalid(crate::n_!("unsupported VHDX log version")));
    }
    let log_len = u64::from(le32(header, 68));
    let log_offset = le64(header, 72);
    if log_len == 0
        || !log_len.is_multiple_of(MIB)
        || !log_offset.is_multiple_of(MIB)
        || log_offset < MIB
        || log_offset.checked_add(log_len).is_none_or(|end| end > len)
    {
        return Err(invalid(crate::n_!("the VHDX log lies outside the image")));
    }
    if log_len > limits.log_bytes {
        return Err(Refusal::features(
            crate::i18n::gettext(LOG_MESSAGE),
            vec![Item::new("LogLength", format!("{log_len}"))],
        )
        .into());
    }
    let mut log = Log {
        reader,
        image_len: len,
        offset: log_offset,
        len: log_len,
        guid,
        budget: log_len
            .saturating_mul(limits.scan_factor)
            .saturating_add(MIB),
        seen: HashMap::new(),
    };
    let Some(entries) = log.active()? else {
        return Err(invalid(crate::n_!("the VHDX log has no valid entries")));
    };
    let Some(head) = entries.last().copied() else {
        return Err(invalid(crate::n_!("the VHDX log has no valid entries")));
    };
    if head.flushed > len {
        return Err(invalid(crate::n_!(
            "the VHDX image is shorter than its log says; it was cut off"
        )));
    }
    let mut builder = Builder {
        runs: BTreeMap::new(),
        data: Vec::new(),
        free: Vec::new(),
        limit: limits.overlay_bytes,
    };
    let log_region = (log_offset, log_offset + log_len);
    let mut file_len = len.max(head.last);
    let mut sector = [0; SECTOR_BYTES];
    let mut data = [0; SECTOR_BYTES];
    for entry in &entries {
        let descriptor_sectors = entry.descriptor_sectors();
        // The sector in `sector` now.
        let mut loaded = None;
        let mut data_index = 0_u64;
        // Writes may reach as far as the file or this entry says.
        let reach = len.max(entry.last);
        for descriptor in 0..entry.descriptors {
            let (index, within) = descriptor_place(descriptor);
            if loaded != Some(index) {
                log.sector(entry.at, index, &mut sector)?;
                loaded = Some(index);
            }
            let bytes = &sector[within..within + 32];
            let file_offset = le64(bytes, 16);
            let (end, source) = if &bytes[..4] == b"desc" {
                let mut leading = [0; 8];
                leading.copy_from_slice(&bytes[8..16]);
                let mut trailing = [0; 4];
                trailing.copy_from_slice(&bytes[4..8]);
                log.sector(entry.at, descriptor_sectors + data_index, &mut data)?;
                data_index += 1;
                data[..8].copy_from_slice(&leading);
                data[SECTOR_BYTES - 4..].copy_from_slice(&trailing);
                (file_offset.checked_add(SECTOR), Some(&data))
            } else {
                (file_offset.checked_add(le64(bytes, 8)), None)
            };
            let Some(end) = end else {
                return Err(far_past());
            };
            if end == file_offset {
                continue;
            }
            if super::overlaps(PROTECTED, (file_offset, end))
                || super::overlaps(log_region, (file_offset, end))
            {
                return Err(invalid(crate::n_!(
                    "the VHDX log writes over the image headers or over itself"
                )));
            }
            if end > reach || end - len.min(end) > limits.growth {
                return Err(far_past());
            }
            builder.check(0)?;
            let source = match source {
                Some(bytes) => builder.sector(bytes)?,
                None => Source::Zero,
            };
            builder.insert(file_offset, end, source);
            file_len = file_len.max(end);
        }
    }
    if file_len - len > limits.growth {
        return Err(far_past());
    }
    builder.check(0)?;
    Ok(Some(Overlay {
        runs: builder.runs,
        data: Arc::from(builder.data),
        image_len: len,
        file_len,
    }))
}

fn far_past() -> DiskError {
    invalid(crate::n_!(
        "the VHDX log writes far past the end of the image"
    ))
}

/// `Read + Seek` over the file in its logged state: `len` is
/// [`Overlay::file_len`].
pub(super) struct OverlayReader<'a, R: ?Sized> {
    inner: &'a mut R,
    overlay: &'a Overlay,
    position: u64,
}

impl<'a, R: ?Sized> OverlayReader<'a, R> {
    pub(super) fn new(inner: &'a mut R, overlay: &'a Overlay) -> Self {
        Self {
            inner,
            overlay,
            position: 0,
        }
    }
}

impl<R: Read + Seek + ?Sized> Read for OverlayReader<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let end = self.overlay.file_len;
        if buffer.is_empty() || self.position >= end {
            return Ok(0);
        }
        let (place, len) = self.overlay.place(self.position);
        let len = (buffer.len() as u64).min(len).min(end - self.position);
        let len = usize::try_from(len).unwrap_or(buffer.len());
        let buffer = &mut buffer[..len];
        let count = match place {
            Place::File => {
                self.inner.seek(SeekFrom::Start(self.position))?;
                self.inner.read(buffer)?
            }
            Place::Zero => {
                buffer.fill(0);
                len
            }
            Place::Data(data) => {
                let bytes = usize::try_from(data)
                    .ok()
                    .and_then(|data| self.overlay.data.get(data..data.checked_add(len)?))
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidData, "bad VHDX log overlay")
                    })?;
                buffer.copy_from_slice(bytes);
                len
            }
        };
        self.position += count as u64;
        Ok(count)
    }
}

impl<R: ?Sized> Seek for OverlayReader<'_, R> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let target = match from {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => self.overlay.file_len.checked_add_signed(delta),
        };
        self.position =
            target.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid seek"))?;
        Ok(self.position)
    }
}

/// `extent` (of a map over the file as it is) over the logged state.
fn remap(overlay: &Overlay, extent: Extent) -> Extent {
    let Backing::Image { file: 0, offset } = extent.backing else {
        return extent;
    };
    let (place, len) = overlay.place(offset);
    let backing = match place {
        Place::File => extent.backing,
        Place::Zero => Backing::Zero,
        Place::Data(data) => Backing::Image {
            file: OVERLAY_FILE,
            offset: data,
        },
    };
    Extent {
        len: extent.len.min(len),
        backing,
    }
}

/// The map `inner` of a disk over the file in its logged state; the logged
/// sectors are image file [`OVERLAY_FILE`] ([`OverlayFiles`]).
#[derive(Debug)]
pub(super) struct OverlayMap {
    pub inner: Arc<dyn BlockMap>,
    pub overlay: Arc<Overlay>,
}

impl BlockMap for OverlayMap {
    fn extent(&self, offset: u64, files: &mut dyn FileAccess) -> io::Result<Extent> {
        Ok(remap(&self.overlay, self.inner.extent(offset, files)?))
    }
}

/// Serves the logged sectors of an [`Overlay`] as image file
/// [`OVERLAY_FILE`].
#[derive(Debug)]
pub(super) struct OverlayFiles(pub Arc<Overlay>);

impl ImageFiles for OverlayFiles {
    fn open(&self, file: u32) -> io::Result<Box<dyn ReadSeek + Send>> {
        if file != OVERLAY_FILE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                crate::i18n::gettext("the disk image refers to a file it does not have"),
            ));
        }
        Ok(Box::new(io::Cursor::new(self.0.data.clone())))
    }
}

/// A writable map `map` over a file with a log to replay: reads through the
/// overlay until the first change, which first writes the overlay into the
/// file and syncs (see the module documentation).
#[derive(Debug)]
pub(super) struct ReplayFirst<M> {
    map: M,
    pending: Mutex<Option<Arc<Overlay>>>,
}

impl<M> ReplayFirst<M> {
    pub(super) fn new(map: M, overlay: Arc<Overlay>) -> Self {
        Self {
            map,
            pending: Mutex::new(Some(overlay)),
        }
    }

    fn pending(&self) -> Option<Arc<Overlay>> {
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl<M: WritableMap> BlockMap for ReplayFirst<M> {
    fn extent(&self, offset: u64, files: &mut dyn FileAccess) -> io::Result<Extent> {
        let extent = self.map.extent(offset, files)?;
        Ok(match self.pending() {
            Some(overlay) => remap(&overlay, extent),
            None => extent,
        })
    }
}

impl<M: WritableMap> WritableMap for ReplayFirst<M> {
    fn allocate(
        &self,
        offset: u64,
        image: &mut dyn ImageFile,
        parent: &mut dyn ParentBytes,
    ) -> io::Result<Extent> {
        {
            let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(overlay) = pending.as_ref() {
                overlay.write_into(image)?;
                *pending = None;
            }
        }
        self.map.allocate(offset, image, parent)
    }

    fn commit(&self, image: &mut dyn ImageFile) -> io::Result<()> {
        self.map.commit(image)
    }

    fn snapshot(&self) -> Option<Arc<dyn BlockMap>> {
        let snapshot = self.map.snapshot()?;
        Some(match self.pending() {
            Some(overlay) => Arc::new(OverlayMap {
                inner: snapshot,
                overlay,
            }),
            None => snapshot,
        })
    }
}

/// The file `bytes` (a VHDX image) in its logged state, for tests: `None`
/// when its log is empty.
#[cfg(test)]
pub(super) fn replayed(bytes: &[u8]) -> Option<Vec<u8>> {
    let len = bytes.len() as u64;
    let mut cursor = io::Cursor::new(bytes);
    let (_, header) = super::vhdx::current_header(&mut cursor, len).ok()?;
    let overlay = replay(&mut cursor, len, &header, &LIMITS).ok()??;
    let mut out = Vec::new();
    OverlayReader::new(&mut cursor, &overlay)
        .read_to_end(&mut out)
        .ok()?;
    Some(out)
}

#[cfg(test)]
#[path = "vhdx_log_tests.rs"]
pub(super) mod tests;

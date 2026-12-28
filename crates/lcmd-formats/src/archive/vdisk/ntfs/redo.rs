//! The redo operations of the NTFS log, applied to an [`Overlay`] of the
//! volume (nothing is written to it), as ntfs-3g's `ntfsrecover` applies
//! them; and [`Patched`], the volume seen through the overlay.
//!
//! A log record names where it acts by the clusters it lists (`lcn_list`):
//! the operation sees them as one buffer. Operations on a file record find it
//! in that buffer (at `cluster_index` sectors when records are smaller than
//! clusters), skip it when its LSN says the change is on the disk already,
//! apply the update sequence, change it, give it the record's LSN and a new
//! update sequence number and check that it still parses. Operations on raw
//! clusters (bitmaps, non-resident values) change the bytes in place.
//!
//! What the volume reader never reads is not replayed: index blocks
//! (`INDX`, the operations on index allocations) and the tables of the log
//! itself (dumps, open attributes). An operation that is not known, or whose
//! undo operation is not the one it goes with, stops the replay.
//!
//! The overlay holds whole sectors (512 bytes), at most [`MAX_OVERLAY`]
//! bytes; every offset, length and count of a log record is checked against
//! the record, the buffer its clusters make and the volume.
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::Arc;

use crate::i18n::{Fill, gettext};

use super::super::{DiskError, invalid, le16, le32, le64};
use super::FILE_NAME;
use super::boot::Geometry;
use super::logfile::LogRecord;
use super::record::FileRecord;
use super::runs::decode_runs;
use super::volume::Volume;

/// The unit of the overlay and of update sequences.
pub(crate) const SECTOR: u64 = 512;
/// The most bytes the overlay holds.
pub(crate) const MAX_OVERLAY: u64 = 64 << 20;
/// The most bytes of a bitmap one log record changes.
const MAX_BITMAP: u64 = 1 << 20;

/// Operations (ntfs-3g's `ntfsrecover.h`).
pub(crate) const NOOP: u16 = 0;
pub(crate) const COMPENSATION: u16 = 1;
const INITIALIZE_FILE_RECORD: u16 = 2;
const DEALLOCATE_FILE_RECORD: u16 = 3;
const WRITE_END_OF_FILE_RECORD: u16 = 4;
const CREATE_ATTRIBUTE: u16 = 5;
const DELETE_ATTRIBUTE: u16 = 6;
const UPDATE_RESIDENT_VALUE: u16 = 7;
const UPDATE_NON_RESIDENT_VALUE: u16 = 8;
const UPDATE_MAPPING_PAIRS: u16 = 9;
const SET_NEW_ATTRIBUTE_SIZES: u16 = 11;
const ADD_INDEX_ENTRY_ROOT: u16 = 12;
const DELETE_INDEX_ENTRY_ROOT: u16 = 13;
const ADD_INDEX_ENTRY_ALLOCATION: u16 = 14;
const DELETE_INDEX_ENTRY_ALLOCATION: u16 = 15;
const WRITE_END_OF_INDEX_BUFFER: u16 = 16;
const SET_INDEX_ENTRY_VCN_ROOT: u16 = 17;
const SET_INDEX_ENTRY_VCN_ALLOCATION: u16 = 18;
const UPDATE_FILE_NAME_ROOT: u16 = 19;
const UPDATE_FILE_NAME_ALLOCATION: u16 = 20;
const SET_BITS: u16 = 21;
const CLEAR_BITS: u16 = 22;
pub(crate) const FORGET_TRANSACTION: u16 = 27;
pub(crate) const OPEN_NON_RESIDENT_ATTRIBUTE: u16 = 28;
pub(crate) const OPEN_ATTRIBUTE_TABLE_DUMP: u16 = 29;
const ATTRIBUTE_NAMES_DUMP: u16 = 30;
const DIRTY_PAGE_TABLE_DUMP: u16 = 31;
const TRANSACTION_TABLE_DUMP: u16 = 32;
const TRIM_FILE_RECORD: u16 = 37;
/// One past the last operation.
pub(crate) const OPERATIONS: u16 = 38;

/// The names of the operations, for messages.
const NAMES: [&str; OPERATIONS as usize] = [
    "Noop",
    "CompensationLogRecord",
    "InitializeFileRecordSegment",
    "DeallocateFileRecordSegment",
    "WriteEndOfFileRecordSegment",
    "CreateAttribute",
    "DeleteAttribute",
    "UpdateResidentValue",
    "UpdateNonResidentValue",
    "UpdateMappingPairs",
    "DeleteDirtyClusters",
    "SetNewAttributeSizes",
    "AddIndexEntryRoot",
    "DeleteIndexEntryRoot",
    "AddIndexEntryAllocation",
    "DeleteIndexEntryAllocation",
    "WriteEndOfIndexBuffer",
    "SetIndexEntryVcnRoot",
    "SetIndexEntryVcnAllocation",
    "UpdateFileNameRoot",
    "UpdateFileNameAllocation",
    "SetBitsInNonResidentBitMap",
    "ClearBitsInNonResidentBitMap",
    "HotFix",
    "EndTopLevelAction",
    "PrepareTransaction",
    "CommitTransaction",
    "ForgetTransaction",
    "OpenNonResidentAttribute",
    "OpenAttributeTableDump",
    "AttributeNamesDump",
    "DirtyPageTableDump",
    "TransactionTableDump",
    "UpdateRecordDataRoot",
    "UpdateRecordDataAllocation",
    "Operation35",
    "Operation36",
    "Operation37",
];

/// `attribute_flags`: the record acts on a file record, on an index block.
const ACTS_ON_MFT: u16 = 0x0002;
const ACTS_ON_INDX: u16 = 0x0008;
/// `log_record_flags` of Windows 10, which make `attribute_flags` reliable.
const RECORD_DELETING: u16 = 0x0002;
const RECORD_ADDING: u16 = 0x0004;

/// File record header fields.
const RECORD_LSN: usize = 0x08;
const LINK_COUNT: usize = 0x12;
const RECORD_FLAGS: usize = 0x16;
const BYTES_IN_USE: usize = 0x18;
const NEXT_INSTANCE: usize = 0x28;
const IN_USE: u16 = 0x0001;
/// Attribute types the operations look at.
const DATA_TYPE: u32 = 0x80;
const INDEX_ROOT: u32 = 0x90;
const INDEX_ALLOCATION: u32 = 0xA0;
const END: u32 = 0xFFFF_FFFF;
/// The attribute header of a resident attribute (type to value offset).
const RESIDENT_HEADER: usize = 0x18;
/// Where `allocated_size` lies in a non-resident attribute header.
const ALLOCATED_SIZE: usize = 0x28;
/// Where the file name length lies in an index entry (its key, a
/// `$FILE_NAME`, starts at 0x10; the length at 0x40 of it).
const ENTRY_NAME_LENGTH: usize = 0x50;

fn damaged() -> DiskError {
    invalid(crate::n_!(
        "an NTFS log record does not fit what it changes"
    ))
}

/// The changes the replay made: whole sectors of the volume, by offset.
#[derive(Debug, Default)]
pub(crate) struct Overlay {
    sectors: BTreeMap<u64, Box<[u8]>>,
}

impl Overlay {
    /// An overlay of `sectors` (for tests).
    #[cfg(test)]
    pub(crate) fn from_sectors(sectors: impl IntoIterator<Item = (u64, Vec<u8>)>) -> Self {
        Self {
            sectors: sectors
                .into_iter()
                .map(|(at, data)| (at, data.into_boxed_slice()))
                .collect(),
        }
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.sectors.is_empty()
    }

    /// The sector at `at` (a multiple of [`SECTOR`]), if the replay changed it.
    fn sector(&self, at: u64) -> Option<&[u8]> {
        self.sectors.get(&at).map(AsRef::as_ref)
    }

    /// The first changed sector at or after `at`.
    fn next(&self, at: u64) -> Option<u64> {
        self.sectors.range(at..).next().map(|(&start, _)| start)
    }

    /// The changed sectors (for tests).
    #[cfg(test)]
    pub(crate) fn sectors(&self) -> impl Iterator<Item = (u64, &[u8])> {
        self.sectors.iter().map(|(&at, data)| (at, data.as_ref()))
    }
}

/// A volume seen through an [`Overlay`]: reads of changed sectors come from
/// it, every other byte from the volume.
pub(crate) struct Patched<R> {
    inner: R,
    overlay: Arc<Overlay>,
    position: u64,
}

impl<R> Patched<R> {
    pub(crate) fn new(inner: R, overlay: Arc<Overlay>) -> Self {
        Self {
            inner,
            overlay,
            position: 0,
        }
    }
}

impl<R: Read + Seek> Read for Patched<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        let sector = self.position - self.position % SECTOR;
        if let Some(data) = self.overlay.sector(sector) {
            // Below `SECTOR`: fits in usize.
            let from = usize::try_from(self.position - sector).unwrap_or(0);
            let count = buffer.len().min(data.len() - from);
            buffer[..count].copy_from_slice(&data[from..from + count]);
            self.position += count as u64;
            return Ok(count);
        }
        // Up to the next changed sector.
        let count = self
            .overlay
            .next(sector + SECTOR)
            .and_then(|next| usize::try_from(next - self.position).ok())
            .map_or(buffer.len(), |room| room.min(buffer.len()));
        self.inner.seek(SeekFrom::Start(self.position))?;
        let read = self.inner.read(&mut buffer[..count])?;
        self.position += read as u64;
        Ok(read)
    }
}

impl<R: Seek> Seek for Patched<R> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.position = match to {
            SeekFrom::Start(at) => at,
            SeekFrom::Current(delta) => {
                self.position.checked_add_signed(delta).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "seek before the start")
                })?
            }
            SeekFrom::End(_) => self.inner.seek(to)?,
        };
        Ok(self.position)
    }
}

/// Where a log record acts.
enum Kind {
    /// A file record of the master file table.
    FileRecord,
    /// An index block (not read by the volume reader: not replayed).
    IndexBlock,
    /// Raw clusters.
    Raw,
    /// Nothing on the volume.
    Nothing,
}

/// Applies redo operations to an overlay of the volume.
pub(crate) struct Replayer {
    geometry: Geometry,
    len: u64,
    overlay: Overlay,
    /// The LSN of the last record of the log (a file record with a later
    /// LSN has a stale one).
    latest: u64,
    /// Attribute types of the open attribute table, by key.
    table: HashMap<u16, u32>,
}

impl Replayer {
    /// A replay on a volume of `len` bytes with `geometry`, whose log ends at
    /// `latest`, with the open attribute table `table`.
    pub(crate) fn new(geometry: Geometry, len: u64, latest: u64, table: HashMap<u16, u32>) -> Self {
        Self {
            geometry,
            len,
            overlay: Overlay::default(),
            latest,
            table,
        }
    }

    pub(crate) fn finish(self) -> Overlay {
        self.overlay
    }

    /// Copies the bytes at `at` of the volume, as the replay left them, into
    /// `out`.
    fn read(
        &self,
        volume: &mut Volume<'_>,
        mut at: u64,
        mut out: &mut [u8],
    ) -> Result<(), DiskError> {
        while !out.is_empty() {
            let sector = at - at % SECTOR;
            // Below `SECTOR`: fits in usize.
            let from = usize::try_from(at - sector).unwrap_or(0);
            let count = out.len().min(usize::try_from(SECTOR).unwrap_or(512) - from);
            if let Some(data) = self.overlay.sector(sector) {
                out[..count].copy_from_slice(&data[from..from + count]);
            } else {
                volume.read_into(at, &mut out[..count])?;
            }
            out = &mut out[count..];
            at += count as u64;
        }
        Ok(())
    }

    /// Puts `data` at `at` of the volume into the overlay.
    fn write(
        &mut self,
        volume: &mut Volume<'_>,
        mut at: u64,
        mut data: &[u8],
    ) -> Result<(), DiskError> {
        while !data.is_empty() {
            let sector = at - at % SECTOR;
            let from = usize::try_from(at - sector).unwrap_or(0);
            let count = data
                .len()
                .min(usize::try_from(SECTOR).unwrap_or(512) - from);
            if !self.overlay.sectors.contains_key(&sector) {
                if (self.overlay.sectors.len() as u64 + 1) * SECTOR > MAX_OVERLAY {
                    return Err(invalid(crate::n_!(
                        "the NTFS log holds more changes than can be replayed in memory"
                    )));
                }
                let mut whole = vec![0; usize::try_from(SECTOR).unwrap_or(512)];
                volume.read_into(sector, &mut whole)?;
                self.overlay
                    .sectors
                    .insert(sector, whole.into_boxed_slice());
            }
            if let Some(stored) = self.overlay.sectors.get_mut(&sector) {
                stored[from..from + count].copy_from_slice(&data[..count]);
            }
            data = &data[count..];
            at += count as u64;
        }
        Ok(())
    }

    /// The bytes of the volume at `offset` of the buffer the clusters of
    /// `record` make, and how many follow in the same cluster.
    fn locate(&self, record: &LogRecord<'_>, offset: u64) -> Result<(u64, u64), DiskError> {
        let cluster = self.geometry.cluster_size;
        let index = offset / cluster;
        let lcn = u16::try_from(index)
            .ok()
            .and_then(|index| record.lcn(index))
            .ok_or_else(damaged)?;
        let lcn = u64::try_from(lcn).map_err(|_| damaged())?;
        let at = lcn
            .checked_mul(cluster)
            .and_then(|start| start.checked_add(offset % cluster))
            .ok_or_else(damaged)?;
        let room = cluster - offset % cluster;
        if at.checked_add(room).is_none_or(|end| end > self.len) {
            return Err(damaged());
        }
        Ok((at, room))
    }

    /// The bytes of the buffer of `record`'s clusters from `start`.
    fn read_buffer(
        &self,
        volume: &mut Volume<'_>,
        record: &LogRecord<'_>,
        start: u64,
        out: &mut [u8],
    ) -> Result<(), DiskError> {
        let mut done = 0;
        while done < out.len() {
            let (at, room) = self.locate(record, start + done as u64)?;
            let count =
                usize::try_from(room).map_or(out.len() - done, |room| room.min(out.len() - done));
            self.read(volume, at, &mut out[done..done + count])?;
            done += count;
        }
        Ok(())
    }

    fn write_buffer(
        &mut self,
        volume: &mut Volume<'_>,
        record: &LogRecord<'_>,
        start: u64,
        data: &[u8],
    ) -> Result<(), DiskError> {
        let mut done = 0;
        while done < data.len() {
            let (at, room) = self.locate(record, start + done as u64)?;
            let count =
                usize::try_from(room).map_or(data.len() - done, |room| room.min(data.len() - done));
            self.write(volume, at, &data[done..done + count])?;
            done += count;
        }
        Ok(())
    }

    /// The bytes the clusters of `record` make.
    fn buffer_len(&self, record: &LogRecord<'_>) -> u64 {
        u64::from(record.lcn_count()) * self.geometry.cluster_size
    }

    /// Applies the redo operation of the committed `record`.
    pub(crate) fn apply(
        &mut self,
        volume: &mut Volume<'_>,
        record: &LogRecord<'_>,
    ) -> Result<(), DiskError> {
        let redo = record.redo_operation();
        let undo = record.undo_operation();
        let pairs = |allowed: &[u16]| allowed.contains(&undo);
        let known = match redo {
            NOOP
            | FORGET_TRANSACTION
            | ATTRIBUTE_NAMES_DUMP
            | OPEN_ATTRIBUTE_TABLE_DUMP
            | DIRTY_PAGE_TABLE_DUMP
            | TRANSACTION_TABLE_DUMP
            | UPDATE_NON_RESIDENT_VALUE => true,
            COMPENSATION
            | INITIALIZE_FILE_RECORD
            | OPEN_NON_RESIDENT_ATTRIBUTE
            | TRIM_FILE_RECORD => undo == NOOP,
            DEALLOCATE_FILE_RECORD => pairs(&[INITIALIZE_FILE_RECORD, COMPENSATION]),
            CREATE_ATTRIBUTE => pairs(&[DELETE_ATTRIBUTE, COMPENSATION]),
            DELETE_ATTRIBUTE => pairs(&[CREATE_ATTRIBUTE, COMPENSATION]),
            ADD_INDEX_ENTRY_ROOT => undo == DELETE_INDEX_ENTRY_ROOT,
            DELETE_INDEX_ENTRY_ROOT => pairs(&[ADD_INDEX_ENTRY_ROOT, COMPENSATION]),
            ADD_INDEX_ENTRY_ALLOCATION => undo == DELETE_INDEX_ENTRY_ALLOCATION,
            DELETE_INDEX_ENTRY_ALLOCATION => pairs(&[ADD_INDEX_ENTRY_ALLOCATION, COMPENSATION]),
            SET_BITS => undo == CLEAR_BITS,
            CLEAR_BITS => pairs(&[SET_BITS, COMPENSATION]),
            WRITE_END_OF_FILE_RECORD | UPDATE_MAPPING_PAIRS | SET_INDEX_ENTRY_VCN_ROOT => {
                undo == redo
            }
            UPDATE_RESIDENT_VALUE
            | SET_NEW_ATTRIBUTE_SIZES
            | UPDATE_FILE_NAME_ROOT
            | UPDATE_FILE_NAME_ALLOCATION
            | SET_INDEX_ENTRY_VCN_ALLOCATION
            | WRITE_END_OF_INDEX_BUFFER => pairs(&[redo, COMPENSATION]),
            _ => false,
        };
        if !known {
            return Err(unknown(redo, undo));
        }
        match self.kind(record)? {
            Kind::Nothing | Kind::IndexBlock => Ok(()),
            Kind::Raw => self.apply_raw(volume, record),
            Kind::FileRecord => self.apply_file_record(volume, record),
        }
    }

    /// Where `record` acts.
    fn kind(&self, record: &LogRecord<'_>) -> Result<Kind, DiskError> {
        Ok(match record.redo_operation() {
            INITIALIZE_FILE_RECORD
            | DEALLOCATE_FILE_RECORD
            | WRITE_END_OF_FILE_RECORD
            | CREATE_ATTRIBUTE
            | DELETE_ATTRIBUTE
            | UPDATE_RESIDENT_VALUE
            | UPDATE_MAPPING_PAIRS
            | SET_NEW_ATTRIBUTE_SIZES
            | ADD_INDEX_ENTRY_ROOT
            | DELETE_INDEX_ENTRY_ROOT
            | SET_INDEX_ENTRY_VCN_ROOT
            | UPDATE_FILE_NAME_ROOT
            | TRIM_FILE_RECORD => Kind::FileRecord,
            ADD_INDEX_ENTRY_ALLOCATION
            | DELETE_INDEX_ENTRY_ALLOCATION
            | WRITE_END_OF_INDEX_BUFFER
            | SET_INDEX_ENTRY_VCN_ALLOCATION
            | UPDATE_FILE_NAME_ALLOCATION => Kind::IndexBlock,
            SET_BITS | CLEAR_BITS => Kind::Raw,
            UPDATE_NON_RESIDENT_VALUE => self.non_resident_kind(record)?,
            _ => Kind::Nothing,
        })
    }

    /// Where an `UpdateNonResidentValue` acts: Windows 10 says it in the
    /// record's flags, older ones through the type of the attribute it names
    /// in the open attribute table; without either, a record that does not
    /// start a file record or an index block acts on raw clusters.
    fn non_resident_kind(&self, record: &LogRecord<'_>) -> Result<Kind, DiskError> {
        let flags = record.attribute_flags();
        if record.record_flags() & (RECORD_DELETING | RECORD_ADDING) != 0 {
            return if flags & ACTS_ON_INDX != 0 {
                Ok(Kind::IndexBlock)
            } else if flags & ACTS_ON_MFT != 0 {
                Err(damaged())
            } else {
                Ok(Kind::Raw)
            };
        }
        match self.table.get(&record.target_attribute()) {
            Some(&INDEX_ALLOCATION) => Ok(Kind::IndexBlock),
            Some(&kind) if kind != 0 => Ok(Kind::Raw),
            _ => {
                let starts = record
                    .redo()
                    .and_then(|data| data.get(..4))
                    .is_some_and(|magic| magic == b"FILE" || magic == b"INDX");
                if record.record_offset() != 0
                    || (record.attribute_offset() == 0 && record.redo_length() >= 4 && !starts)
                {
                    Ok(Kind::Raw)
                } else {
                    Err(invalid(crate::n_!(
                        "an NTFS log record names an attribute the log does not open"
                    )))
                }
            }
        }
    }

    /// Bitmap and non-resident value changes on raw clusters.
    fn apply_raw(
        &mut self,
        volume: &mut Volume<'_>,
        record: &LogRecord<'_>,
    ) -> Result<(), DiskError> {
        if record.attribute_flags() & (ACTS_ON_MFT | ACTS_ON_INDX) != 0 {
            return Err(damaged());
        }
        let size = self.buffer_len(record);
        if record.redo_operation() == UPDATE_NON_RESIDENT_VALUE {
            let target = record.target();
            let length = usize::from(record.redo_length());
            if target + length as u64 > size {
                return Err(damaged());
            }
            // Sometimes there is no redo data: zeros.
            let data = record
                .redo()
                .map_or_else(|| vec![0; length], <[u8]>::to_vec);
            let mut old = vec![0; length];
            self.read_buffer(volume, record, target, &mut old)?;
            if old != data {
                self.write_buffer(volume, record, target, &data)?;
            }
            return Ok(());
        }
        let data = record
            .redo()
            .filter(|data| data.len() >= 8)
            .ok_or_else(damaged)?;
        let first = u64::from(le32(data, 0));
        let count = u64::from(le32(data, 4));
        let end = first + count;
        if end > size.saturating_mul(8) {
            return Err(damaged());
        }
        if count == 0 {
            return Ok(());
        }
        let start = first / 8;
        let bytes = (end - 1) / 8 + 1 - start;
        // Windows changes a bitmap a page or so at a time.
        if bytes > MAX_BITMAP {
            return Err(damaged());
        }
        // At most `MAX_BITMAP`: fits in usize.
        let mut bits = vec![0; usize::try_from(bytes).unwrap_or(0)];
        self.read_buffer(volume, record, start, &mut bits)?;
        let set = record.redo_operation() == SET_BITS;
        for bit in first..end {
            let byte = usize::try_from(bit / 8 - start).unwrap_or(0);
            let mask = 1 << (bit % 8);
            if set {
                bits[byte] |= mask;
            } else {
                bits[byte] &= !mask;
            }
        }
        self.write_buffer(volume, record, start, &bits)
    }

    /// Changes to a file record.
    fn apply_file_record(
        &mut self,
        volume: &mut Volume<'_>,
        record: &LogRecord<'_>,
    ) -> Result<(), DiskError> {
        let Geometry {
            cluster_size,
            record_size,
        } = self.geometry;
        let buffer = self.buffer_len(record);
        if record_size > buffer {
            return Err(damaged());
        }
        let start = if record_size < cluster_size {
            u64::from(record.cluster_index()) * SECTOR
        } else {
            0
        };
        if start + record_size > buffer {
            return Err(damaged());
        }
        // A record: at most 32 KiB.
        let mut raw = vec![0; usize::try_from(record_size).unwrap_or(0)];
        self.read_buffer(volume, record, start, &mut raw)?;
        let mut file = match unprotect(&raw) {
            Some(file) => {
                let lsn = le64(&file, RECORD_LSN);
                // On the disk already (unless the LSN is stale: past the log).
                if lsn.wrapping_sub(record.lsn()).cast_signed() >= 0
                    && lsn.wrapping_sub(self.latest).cast_signed() <= 0
                {
                    return Ok(());
                }
                file
            }
            // A record the log writes whole needs no old one.
            None if record.redo_operation() == INITIALIZE_FILE_RECORD
                && whole_record(record, raw.len()) =>
            {
                vec![0; raw.len()]
            }
            None => {
                return Err(invalid(crate::n_!(
                    "an NTFS log record changes a damaged file record"
                )));
            }
        };
        let before = file.clone();
        change(&mut file, record, cluster_size)?;
        if file == before {
            return Ok(());
        }
        file[RECORD_LSN..RECORD_LSN + 8].copy_from_slice(&record.lsn().to_le_bytes());
        protect(&mut file)?;
        if FileRecord::parse(&file, cluster_size, self.len).is_err() {
            return Err(invalid(crate::n_!(
                "the NTFS log leaves a file record damaged"
            )));
        }
        self.write_buffer(volume, record, start, &file)
    }
}

/// The error of an operation the replay does not know.
fn unknown(redo: u16, undo: u16) -> DiskError {
    let name = |operation: u16| {
        NAMES
            .get(usize::from(operation))
            .map_or_else(|| format!("{operation}"), |name| (*name).to_owned())
    };
    DiskError::Unsupported(Cow::Owned(
        // Translators: {redo} and {undo} are names of NTFS log operations
        // (such as UpdateResidentValue).
        gettext("the NTFS log holds an operation that is not replayed ({redo}, undone by {undo})")
            .fill(&[("redo", &name(redo)), ("undo", &name(undo))]),
    ))
}

/// The file record `raw` (as stored) with its update sequence applied, if it
/// is one.
fn unprotect(raw: &[u8]) -> Option<Vec<u8>> {
    if raw.get(..4) != Some(b"FILE") {
        return None;
    }
    let (offset, count) = update_sequence(raw)?;
    let mut record = raw.to_vec();
    let number = [raw[offset], raw[offset + 1]];
    for sector in 1..count {
        let at = sector * 512 - 2;
        if record[at..at + 2] != number {
            return None;
        }
        record[at..at + 2].copy_from_slice(&raw[offset + 2 * sector..offset + 2 * sector + 2]);
    }
    Some(record)
}

/// Where the update sequence array of `record` lies and its entries, if it
/// fits the record: one entry for the number, one for each sector.
fn update_sequence(record: &[u8]) -> Option<(usize, usize)> {
    let offset = usize::from(le16(record, 4));
    let count = usize::from(le16(record, 6));
    (count >= 2 && (count - 1) * 512 == record.len() && offset + 2 * count <= record.len())
        .then_some((offset, count))
}

/// Protects the file record `record` with a new update sequence number, as
/// ntfs-3g writes it (the next number, skipping 0 and 0xFFFF).
fn protect(record: &mut [u8]) -> Result<(), DiskError> {
    let (offset, count) = update_sequence(record).ok_or_else(damaged)?;
    let mut number = le16(record, offset).wrapping_add(1);
    if number == 0 || number == 0xFFFF {
        number = 1;
    }
    record[offset..offset + 2].copy_from_slice(&number.to_le_bytes());
    for sector in 1..count {
        let at = sector * 512 - 2;
        let saved = [record[at], record[at + 1]];
        record[offset + 2 * sector..offset + 2 * sector + 2].copy_from_slice(&saved);
        record[at..at + 2].copy_from_slice(&number.to_le_bytes());
    }
    Ok(())
}

/// Whether `record` writes a whole file record of `size` bytes (its header,
/// attributes and end marker), so the old one is not needed.
fn whole_record(record: &LogRecord<'_>, size: usize) -> bool {
    let Some(data) = record.redo() else {
        return false;
    };
    if record.record_offset() != 0
        || record.attribute_offset() != 0
        || data.get(..4) != Some(b"FILE")
        || data.len() > size
        || data.len() < BYTES_IN_USE + 4
    {
        return false;
    }
    let mut at = usize::from(le16(data, 0x14));
    // Each attribute takes at least a header: bounded by the data.
    while at + 4 <= data.len() {
        let kind = le32(data, at);
        if kind == END {
            return true;
        }
        if !valid_type(kind) || at + 8 > data.len() {
            return false;
        }
        let length = le32(data, at + 4) as usize;
        if length < RESIDENT_HEADER {
            return false;
        }
        at += length;
    }
    false
}

/// Whether `kind` is an attribute type of NTFS 3 (or the end marker).
fn valid_type(kind: u32) -> bool {
    kind == END || (kind.is_multiple_of(0x10) && (0x10..=0x100).contains(&kind))
}

/// The range `start..start + length` of a record of `size` bytes.
fn span(start: usize, length: usize, size: usize) -> Result<std::ops::Range<usize>, DiskError> {
    let end = start.checked_add(length).ok_or_else(damaged)?;
    if end > size {
        return Err(damaged());
    }
    Ok(start..end)
}

/// Moves the bytes of `record` from `from` on to `to` (the bytes at the end
/// that nothing moves onto keep what they held).
fn move_tail(record: &mut [u8], from: usize, to: usize) -> Result<(), DiskError> {
    let size = record.len();
    if from > size || to > size {
        return Err(damaged());
    }
    if to > from {
        record.copy_within(from..size - (to - from), to);
    } else {
        record.copy_within(from..size, to);
    }
    Ok(())
}

/// Adds `delta` to the 32-bit field at `at`.
fn add32(record: &mut [u8], at: usize, delta: i64) -> Result<(), DiskError> {
    let field = span(at, 4, record.len())?;
    let value = i64::from(le32(record, at))
        .checked_add(delta)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(damaged)?;
    record[field].copy_from_slice(&value.to_le_bytes());
    Ok(())
}

/// Adds `delta` to the 16-bit field at `at` (wrapping, as NTFS counts).
fn add16(record: &mut [u8], at: usize, delta: u16) {
    let value = le16(record, at).wrapping_add(delta);
    record[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

/// An attribute header of `record` at `at`: its type and length, inside the
/// record.
fn attribute(record: &[u8], at: usize) -> Result<(u32, usize), DiskError> {
    span(at, RESIDENT_HEADER, record.len())?;
    let kind = le32(record, at);
    let length = le32(record, at + 4) as usize;
    span(at, length, record.len())?;
    Ok((kind, length))
}

fn aligned8(value: usize) -> bool {
    value.is_multiple_of(8)
}

fn align8(value: usize) -> usize {
    value.div_ceil(8) * 8
}

/// Applies the redo operation of `log` to the file record `record`
/// (unprotected).
fn change(record: &mut [u8], log: &LogRecord<'_>, cluster: u64) -> Result<(), DiskError> {
    let size = record.len();
    let offset = usize::from(log.record_offset());
    let target = offset + usize::from(log.attribute_offset());
    let redo = log.redo();
    let undo = log.undo();
    let redo_length = usize::from(log.redo_length());
    let undo_length = usize::from(log.undo_length());
    let delta = i64::from(log.redo_length()) - i64::from(log.undo_length());
    let compensation = log.undo_operation() == COMPENSATION;
    let data = || redo.ok_or_else(damaged);
    match log.redo_operation() {
        INITIALIZE_FILE_RECORD => {
            let data = data()?;
            let range = span(target, data.len(), size)?;
            record[range].copy_from_slice(data);
            add_flag(record, IN_USE, true);
        }
        DEALLOCATE_FILE_RECORD => {
            let range = span(target, undo_length, size)?;
            if undo_length > 0 {
                record[range].copy_from_slice(undo.ok_or_else(damaged)?);
            }
            add_flag(record, IN_USE, false);
        }
        WRITE_END_OF_FILE_RECORD => {
            let data = data()?;
            if redo_length == undo_length {
                let range = span(target, redo_length, size)?;
                record[range].copy_from_slice(data);
                return Ok(());
            }
            if !aligned8(redo_length) || !aligned8(undo_length) || data.is_empty() {
                return Err(damaged());
            }
            span(target, redo_length.max(undo_length), size)?;
            if record[target..target + redo_length] == *data {
                return Ok(());
            }
            if redo_length > undo_length {
                move_tail(record, target, target + (redo_length - undo_length))?;
                record[target..target + redo_length].copy_from_slice(data);
            } else {
                // The end is cut (the redo data is what stays).
                move_tail(record, target + (undo_length - redo_length), target)?;
            }
            add32(record, BYTES_IN_USE, delta)?;
        }
        CREATE_ATTRIBUTE => {
            let data = data()?;
            if undo_length != 0 || !aligned8(redo_length) || redo_length < RESIDENT_HEADER {
                return Err(damaged());
            }
            // The attribute the new one goes before (or the end marker).
            span(offset, 4, size)?;
            let kind = le32(record, offset);
            let new_kind = le32(data, 0);
            if !valid_type(kind) || kind < new_kind {
                return Err(damaged());
            }
            span(target, redo_length, size)?;
            if record[target..target + redo_length] == *data {
                return Ok(());
            }
            move_tail(record, target, target + redo_length)?;
            record[target..target + redo_length].copy_from_slice(data);
            add32(record, BYTES_IN_USE, delta)?;
            if le16(data, 0x0E) == le16(record, NEXT_INSTANCE) {
                add16(record, NEXT_INSTANCE, 1);
            }
            if new_kind == FILE_NAME {
                add16(record, LINK_COUNT, 1);
            }
        }
        DELETE_ATTRIBUTE => {
            let undo = undo.ok_or_else(damaged)?;
            if redo_length != 0 || !aligned8(undo_length) {
                return Err(damaged());
            }
            span(target, undo_length, size)?;
            let (kind, _) = attribute(record, offset)?;
            // The value of a data attribute is not always in the undo data.
            let compared = if kind == DATA_TYPE {
                usize::from(le16(record, offset + 0x14))
            } else {
                undo_length
            };
            if compared > undo_length {
                return Err(damaged());
            }
            if record[target..target + compared] != undo[..compared] {
                return Ok(());
            }
            if kind == FILE_NAME {
                add16(record, LINK_COUNT, u16::MAX);
            }
            move_tail(record, target + undo_length, target)?;
            add32(record, BYTES_IN_USE, delta)?;
        }
        UPDATE_RESIDENT_VALUE => update_resident(record, log)?,
        UPDATE_MAPPING_PAIRS => {
            let data = data()?;
            let (kind, length) = attribute(record, offset)?;
            if !valid_type(kind) || kind == END || record[offset + 8] == 0 || delta % 8 != 0 {
                return Err(damaged());
            }
            span(target, redo_length.max(undo_length), size)?;
            if record[target..target + redo_length] == *data {
                return Ok(());
            }
            move_tail(record, target + undo_length, target + redo_length)?;
            record[target..target + redo_length].copy_from_slice(data);
            add32(record, offset + 4, delta)?;
            add32(record, BYTES_IN_USE, delta)?;
            let length = (length + redo_length)
                .checked_sub(undo_length)
                .ok_or_else(damaged)?;
            highest_vcn(record, offset, length, cluster)?;
        }
        SET_NEW_ATTRIBUTE_SIZES => {
            change_resident(record, offset, target + ALLOCATED_SIZE, data()?)?;
        }
        ADD_INDEX_ENTRY_ROOT => {
            let data = data()?;
            let header = index_header(record, offset)?;
            if !aligned8(redo_length) {
                return Err(damaged());
            }
            span(target, redo_length, size)?;
            if record[target..target + redo_length] == *data {
                return Ok(());
            }
            move_tail(record, target, target + redo_length)?;
            record[target..target + redo_length].copy_from_slice(data);
            resize_index(record, offset, header, delta)?;
        }
        DELETE_INDEX_ENTRY_ROOT => {
            let header = index_header(record, offset)?;
            if !aligned8(undo_length) {
                return Err(damaged());
            }
            span(target, undo_length, size)?;
            if !compensation && record[target..target + undo_length] != *undo.ok_or_else(damaged)? {
                return Ok(());
            }
            move_tail(record, target + undo_length, target)?;
            resize_index(record, offset, header, delta)?;
        }
        SET_INDEX_ENTRY_VCN_ROOT => {
            if redo_length != 8 {
                return Err(damaged());
            }
            span(target, 10, size)?;
            let at = (target + usize::from(le16(record, target + 8)))
                .checked_sub(8)
                .ok_or_else(damaged)?;
            change_expected(record, offset, at, data()?, undo)?;
        }
        UPDATE_FILE_NAME_ROOT => {
            let at = (target + ENTRY_NAME_LENGTH)
                .checked_sub(redo_length)
                .ok_or_else(damaged)?;
            if compensation {
                change_resident(record, offset, at, data()?)?;
            } else {
                change_expected(record, offset, at, data()?, undo)?;
            }
        }
        TRIM_FILE_RECORD => {
            // Zeros the end of the record (only when it reaches the end).
            if target + redo_length == size {
                record[target..].fill(0);
            }
        }
        _ => return Err(damaged()),
    }
    Ok(())
}

/// Sets or clears `flag` in the record header flags.
fn add_flag(record: &mut [u8], flag: u16, set: bool) {
    let flags = le16(record, RECORD_FLAGS);
    let flags = if set { flags | flag } else { flags & !flag };
    record[RECORD_FLAGS..RECORD_FLAGS + 2].copy_from_slice(&flags.to_le_bytes());
}

/// `UpdateResidentValue`: new bytes for the value of a resident attribute,
/// from `attribute_offset` to its end; a value that grows or shrinks moves
/// the attributes after it.
fn update_resident(record: &mut [u8], log: &LogRecord<'_>) -> Result<(), DiskError> {
    let size = record.len();
    let offset = usize::from(log.record_offset());
    let target = offset + usize::from(log.attribute_offset());
    let new = usize::from(log.redo_length());
    let old = usize::from(log.undo_length());
    // Sometimes there is no redo data: zeros.
    let data = log.redo().map_or_else(|| vec![0; new], <[u8]>::to_vec);
    if new == old {
        let range = span(target, new, size)?;
        record[range].copy_from_slice(&data);
        return Ok(());
    }
    attribute(record, offset)?;
    let value_offset = usize::from(le16(record, offset + 0x14));
    let grown = align8(value_offset + new);
    let kept = align8(value_offset + old);
    span(target, new.max(old), size)?;
    let value_length = le32(record, offset + 0x10) as usize;
    if new > old {
        if value_length == new && record[target..target + new] == *data {
            return Ok(());
        }
        move_tail(record, target, target + (grown - kept))?;
    } else {
        if new > 0 && record[target..target + new] == *data {
            return Ok(());
        }
        if new > 0 {
            move_tail(record, target + old, target + new)?;
        } else {
            move_tail(record, target + (kept - grown), target)?;
        }
    }
    record[target..target + new].copy_from_slice(&data);
    let resize = i64::try_from(grown).map_err(|_| damaged())?
        - i64::try_from(kept).map_err(|_| damaged())?;
    add32(
        record,
        offset + 0x10,
        i64::from(log.redo_length()) - i64::from(log.undo_length()),
    )?;
    add32(record, offset + 4, resize)?;
    add32(record, BYTES_IN_USE, resize)
}

/// Copies `data` to `at`, inside the attribute at `offset`.
fn change_resident(
    record: &mut [u8],
    offset: usize,
    at: usize,
    data: &[u8],
) -> Result<(), DiskError> {
    let (_, length) = attribute(record, offset)?;
    if !aligned8(data.len()) || at + data.len() > offset + length {
        return Err(damaged());
    }
    record[at..at + data.len()].copy_from_slice(data);
    Ok(())
}

/// Copies `data` to `at` of the index root at `offset` when the bytes there
/// are the undo data `expected`.
fn change_expected(
    record: &mut [u8],
    offset: usize,
    at: usize,
    data: &[u8],
    expected: Option<&[u8]>,
) -> Result<(), DiskError> {
    let (kind, _) = attribute(record, offset)?;
    let range = span(at, data.len(), record.len())?;
    if kind != INDEX_ROOT || !aligned8(data.len()) {
        return Err(damaged());
    }
    let expected = expected.and_then(|expected| expected.get(..data.len()));
    if expected == Some(&record[range.clone()]) {
        record[range].copy_from_slice(data);
    }
    Ok(())
}

/// Where the index header of the index root at `offset` lies.
fn index_header(record: &[u8], offset: usize) -> Result<usize, DiskError> {
    let (kind, _) = attribute(record, offset)?;
    if kind != INDEX_ROOT {
        return Err(damaged());
    }
    let header = offset + usize::from(le16(record, offset + 0x14)) + 0x10;
    span(header, 12, record.len())?;
    Ok(header)
}

/// Grows (or shrinks) the index root at `offset` and its record by `delta`.
fn resize_index(
    record: &mut [u8],
    offset: usize,
    header: usize,
    delta: i64,
) -> Result<(), DiskError> {
    add32(record, offset + 0x10, delta)?;
    add32(record, offset + 4, delta)?;
    add32(record, BYTES_IN_USE, delta)?;
    add32(record, header + 4, delta)?;
    add32(record, header + 8, delta)
}

/// Sets the highest VCN of the non-resident attribute at `offset` (`length`
/// bytes) from its data runs, which must fit its allocated size.
fn highest_vcn(
    record: &mut [u8],
    offset: usize,
    length: usize,
    cluster: u64,
) -> Result<(), DiskError> {
    span(offset, length.max(0x40), record.len())?;
    let runs_at = usize::from(le16(record, offset + 0x20));
    if runs_at > length {
        return Err(damaged());
    }
    // Whether the runs lie inside the volume is left to the reader.
    let runs = decode_runs(
        &record[offset + runs_at..offset + length],
        cluster,
        u64::MAX,
    )
    .map_err(|_| damaged())?;
    let mut clusters = 0_u64;
    for (count, _) in runs {
        clusters = clusters.checked_add(count).ok_or_else(damaged)?;
    }
    let lowest = le64(record, offset + 0x10);
    if lowest == 0 {
        let allocated = le64(record, offset + ALLOCATED_SIZE);
        // The runs may not map more than the allocated size.
        if clusters > allocated.div_ceil(cluster) {
            return Err(damaged());
        }
    }
    let highest = lowest.wrapping_add(clusters).wrapping_sub(1);
    record[offset + 0x18..offset + 0x20].copy_from_slice(&highest.to_le_bytes());
    Ok(())
}

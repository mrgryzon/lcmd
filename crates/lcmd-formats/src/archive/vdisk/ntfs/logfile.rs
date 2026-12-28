//! The NTFS log (`$LogFile`, file record 2), replayed in memory when the
//! volume was not unmounted cleanly: a crash or a power cut, a hibernated
//! Windows or its fast startup. Nothing is written to the volume: the changes
//! go into an [`Overlay`] that the reader lays over it ([`super::Patched`]).
//!
//! There is no public specification; the layout and the replay follow what
//! ntfs-3g's `ntfsrecover` reads and does (its source and ntfs-3g's
//! `logfile.h` document it):
//!
//! - two restart pages (`RSTR`, at 0 and at the system page size) hold the
//!   restart area: the current LSN, whether the log is clean, the log's
//!   geometry (page size, the bits of an LSN that count laps) and the client
//!   `NTFS` with the LSN the replay starts from (`oldest_lsn`). The newer of
//!   the two that pass the checks counts. A log wiped out (all 0xFF, as
//!   ntfs-3g and mkntfs leave it), reset by chkdsk (`CHKD`) or marked clean
//!   needs nothing;
//! - log pages (`RCRD`, from page 4 for version 1.1, page 34 for 2.0) hold
//!   log records one after the other, a record running on into the next pages
//!   when it does not fit (each page with its update sequence array and
//!   header). The page being written lies in a tail page before the first
//!   log page (pages 2 and 3 for 1.1, 2 to 33 for 2.0) and is read from there
//!   when it is newer than its own place. An LSN is a byte offset in the log
//!   (in 8-byte units) and a lap counter;
//! - the records from `oldest_lsn` are read in order (the next record's LSN
//!   follows from where the last one ended) until a record is not the one
//!   expected: the end of the log. Records of a transaction that a
//!   `ForgetTransaction` record ends later are committed; their redo
//!   operations are applied in order ([`super::redo`]), skipping file records
//!   whose LSN says they hold the change already. Records of transactions
//!   that did not end are left out.
//!
//! Version 1.1 (Windows 7 and older, and every Windows on a clean shutdown)
//! and 2.0 (Windows 8 and later while the volume is mounted) are read. A log
//! that does not fit what is checked (damaged pages, records past the log,
//! a record that does not fit its page or the log, a walk longer than one lap
//! of the log, more than [`MAX_RECORDS`] records, an unknown operation, more
//! changes than [`super::redo::MAX_OVERLAY`]) is not replayed at all: the
//! volume is read as it is on the disk, and the note says why.
use std::collections::HashMap;

use crate::i18n::{Fill, gettext};

use super::super::{DiskError, invalid, le16, le32, le64};
use super::DATA;
use super::redo::{
    FORGET_TRANSACTION, OPEN_ATTRIBUTE_TABLE_DUMP, OPEN_NON_RESIDENT_ATTRIBUTE, OPERATIONS,
    Overlay, Replayer,
};
use super::runs::{Extent, append_extents, decode_runs};
use super::volume::{MftMap, Volume};

/// The file record of `$LogFile`.
const LOG_RECORD: u64 = 2;
/// The largest log (ntfs-3g's `MaxLogFileSize`).
const MAX_LOG: u64 = 1 << 32;
/// Page sizes accepted.
const MIN_PAGE: u32 = 512;
const MAX_PAGE: u32 = 64 * 1024;
/// The log record header (to `redo_operation`).
const HEADER: usize = 0x30;
/// The fields of a standard record (to `lcn_list`).
const STANDARD_FIELDS: usize = 0x50;
/// The largest log record.
const MAX_RECORD: usize = 64 * 1024;
/// The most log records read.
pub(crate) const MAX_RECORDS: usize = 1 << 20;
/// Record types.
const STANDARD: u32 = 1;
const CHECKPOINT: u32 = 2;
/// Restart area flags.
const RESTART_CLEAN: u16 = 0x0002;
const NO_CLIENT: u16 = 0xFFFF;
/// A log client record.
const CLIENT_LEN: usize = 0xA0;
/// The restart area without its client array.
const RESTART_AREA_LEN: usize = 0x30;
/// The words of a restart page header that hold its update sequence: the
/// array may not start before the `usn` field.
const RESTART_USA_START: usize = 0x1E;

/// What became of the log of a volume.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LogState {
    /// Nothing to replay: the volume was unmounted cleanly (or the log was
    /// reset).
    Clean,
    /// Replayed: `actions` committed records were applied.
    Replayed { actions: usize },
    /// Not replayed (the reason, translated): the volume is read as it is on
    /// the disk.
    Ignored(String),
}

fn damaged() -> DiskError {
    invalid(crate::n_!("the NTFS log is damaged"))
}

/// One log record (its header checked to fit, and for a standard record the
/// fields to `lcn_list` and the list itself).
pub(crate) struct LogRecord<'r> {
    bytes: &'r [u8],
}

impl<'r> LogRecord<'r> {
    /// The record `bytes` (header and client data), if its fields fit it.
    fn parse(bytes: &'r [u8]) -> Result<Self, DiskError> {
        let record = Self { bytes };
        match record.kind() {
            CHECKPOINT => {}
            STANDARD => {
                if bytes.len() < STANDARD_FIELDS
                    || record.redo_operation() >= OPERATIONS
                    || record.undo_operation() >= OPERATIONS
                    || record.transaction() == 0
                    || HEADER + 8 * usize::from(record.lcn_count()) + 0x20 > bytes.len()
                {
                    return Err(damaged());
                }
            }
            _ => return Err(damaged()),
        }
        Ok(record)
    }

    pub(crate) fn lsn(&self) -> u64 {
        le64(self.bytes, 0)
    }

    fn kind(&self) -> u32 {
        le32(self.bytes, 0x20)
    }

    fn transaction(&self) -> u32 {
        le32(self.bytes, 0x24)
    }

    /// `log_record_flags`.
    pub(crate) fn record_flags(&self) -> u16 {
        le16(self.bytes, 0x28)
    }

    pub(crate) fn redo_operation(&self) -> u16 {
        le16(self.bytes, 0x30)
    }

    pub(crate) fn undo_operation(&self) -> u16 {
        le16(self.bytes, 0x32)
    }

    pub(crate) fn redo_length(&self) -> u16 {
        le16(self.bytes, 0x36)
    }

    pub(crate) fn undo_length(&self) -> u16 {
        le16(self.bytes, 0x3A)
    }

    pub(crate) fn target_attribute(&self) -> u16 {
        le16(self.bytes, 0x3C)
    }

    pub(crate) fn lcn_count(&self) -> u16 {
        le16(self.bytes, 0x3E)
    }

    pub(crate) fn record_offset(&self) -> u16 {
        le16(self.bytes, 0x40)
    }

    pub(crate) fn attribute_offset(&self) -> u16 {
        le16(self.bytes, 0x42)
    }

    /// Where the operation acts in the buffer of its clusters.
    pub(crate) fn target(&self) -> u64 {
        u64::from(self.record_offset()) + u64::from(self.attribute_offset())
    }

    pub(crate) fn cluster_index(&self) -> u16 {
        le16(self.bytes, 0x44)
    }

    pub(crate) fn attribute_flags(&self) -> u16 {
        le16(self.bytes, 0x46)
    }

    /// The cluster `index` of the list.
    pub(crate) fn lcn(&self, index: u16) -> Option<i64> {
        if index >= self.lcn_count() {
            return None;
        }
        let at = STANDARD_FIELDS + 8 * usize::from(index);
        // Checked by `parse`: inside the record.
        Some(le64(self.bytes, at).cast_signed())
    }

    /// The `length` bytes at `offset` of the data (counted as ntfsrecover
    /// does: from 0x30 when the record lists clusters, else from 0x28), if
    /// they lie inside the record.
    fn data(&self, offset: u16, length: u16) -> Option<&'r [u8]> {
        let base = if self.lcn_count() > 0 { 0x30 } else { 0x28 };
        let start = base + usize::from(offset);
        self.bytes.get(start..start + usize::from(length))
    }

    /// The redo data, if it lies inside the record.
    pub(crate) fn redo(&self) -> Option<&'r [u8]> {
        self.data(le16(self.bytes, 0x34), self.redo_length())
    }

    /// The undo data, if it lies inside the record.
    pub(crate) fn undo(&self) -> Option<&'r [u8]> {
        self.data(le16(self.bytes, 0x38), self.undo_length())
    }
}

/// What a restart page says.
#[derive(Clone, Copy, Debug)]
struct Restart {
    major: i16,
    minor: i16,
    page_size: u32,
    current_lsn: u64,
    clean: bool,
    sequence_bits: u32,
    file_size: u64,
    data_offset: u16,
    oldest_lsn: u64,
}

/// What a restart page is.
enum RestartPage {
    Valid(Restart),
    /// Never written, wiped out (ntfs-3g) or reset by chkdsk.
    Empty,
    Damaged,
}

/// Applies the update sequence of the page `page` (as stored): `false` when
/// it does not fit the page or a sector does not end in its number.
fn fix_page(page: &mut [u8], usa_start: usize) -> bool {
    let offset = usize::from(le16(page, 4));
    let count = usize::from(le16(page, 6));
    let sectors = page.len() / 512;
    if count != sectors + 1 || offset < usa_start || offset + 2 * count > page.len() {
        return false;
    }
    let number = [page[offset], page[offset + 1]];
    for sector in 1..count {
        let at = sector * 512 - 2;
        if page[at..at + 2] != number {
            return false;
        }
        let from = offset + 2 * sector;
        let saved = [page[from], page[from + 1]];
        page[at..at + 2].copy_from_slice(&saved);
    }
    true
}

/// The restart page at `at` of the log (`size` bytes, mapped by `extents`).
fn read_restart(
    volume: &mut Volume<'_>,
    extents: &[Extent],
    size: u64,
    at: u64,
) -> Result<RestartPage, DiskError> {
    let mut head = [0_u8; 512];
    if at + 512 > size || !volume.read_mapped(extents, at, &mut head)? {
        return Ok(RestartPage::Damaged);
    }
    match &head[..4] {
        b"RSTR" => {}
        b"CHKD" | [0xFF, 0xFF, 0xFF, 0xFF] | [0, 0, 0, 0] => return Ok(RestartPage::Empty),
        _ => return Ok(RestartPage::Damaged),
    }
    let system_page = le32(&head, 0x10);
    let page_size = le32(&head, 0x14);
    if [system_page, page_size]
        .iter()
        .any(|size| !size.is_power_of_two() || !(MIN_PAGE..=MAX_PAGE).contains(size))
        || u64::from(system_page) > size
    {
        return Ok(RestartPage::Damaged);
    }
    // At most 64 KiB.
    let mut page = vec![0; system_page as usize];
    if !volume.read_mapped(extents, at, &mut page)? || !fix_page(&mut page, RESTART_USA_START) {
        return Ok(RestartPage::Damaged);
    }
    Ok(parse_restart(&page, page_size).map_or(RestartPage::Damaged, RestartPage::Valid))
}

/// The restart area of the restart page `page` (fixed up), if it passes the
/// checks of ntfs-3g and fits the page: the area after the update sequence
/// array, in the first sector, its client array after it and inside the
/// page, the client lists inside the array, an LSN geometry that fits the
/// log size, a record header and page data offset the reader knows.
fn parse_restart(page: &[u8], page_size: u32) -> Option<Restart> {
    let usa_end = usize::from(le16(page, 4)) + 2 * usize::from(le16(page, 6));
    let area = usize::from(le16(page, 0x18));
    if !area.is_multiple_of(8) || area < usa_end || area + RESTART_AREA_LEN > 510 {
        return None;
    }
    let restart = &page[area..];
    let clients = usize::from(le16(restart, 8));
    let free = le16(restart, 10);
    let in_use = le16(restart, 12);
    let flags = le16(restart, 14);
    let sequence_bits = le32(restart, 16);
    let area_len = usize::from(le16(restart, 20));
    let client_array = usize::from(le16(restart, 22));
    let file_size = le64(restart, 24);
    let header_len = le16(restart, 36);
    let data_offset = le16(restart, 38);
    let array_end = client_array + clients * CLIENT_LEN;
    if !client_array.is_multiple_of(8)
        || client_array < RESTART_AREA_LEN
        || area + client_array > 510
        || array_end > area_len
        || area + area_len > page.len()
        || clients == 0
        || (free != NO_CLIENT && usize::from(free) >= clients)
        || (in_use != NO_CLIENT && usize::from(in_use) >= clients)
    {
        return None;
    }
    if file_size == 0
        || file_size > MAX_LOG
        || sequence_bits != 67 - (64 - file_size.leading_zeros())
        || usize::from(header_len) != HEADER
        || !data_offset.is_multiple_of(8)
        || u32::from(data_offset) + 0x30 >= page_size
    {
        return None;
    }
    let clean = flags & RESTART_CLEAN != 0 || in_use == NO_CLIENT;
    // The first client in use (the only one: NTFS).
    let oldest_lsn = if in_use == NO_CLIENT {
        0
    } else {
        let client = area + client_array + usize::from(in_use) * CLIENT_LEN;
        le64(page, client)
    };
    Some(Restart {
        major: le16(page, 0x1C).cast_signed(),
        minor: le16(page, 0x1A).cast_signed(),
        page_size,
        current_lsn: le64(restart, 0),
        clean,
        sequence_bits,
        file_size,
        data_offset,
        oldest_lsn,
    })
}

/// A log page: its bytes (fixed up) and the newest LSN it holds.
struct Page {
    bytes: Vec<u8>,
    newest: u64,
}

/// Whether `a` is a later LSN than `b` (LSNs wrap: compared as ntfsrecover
/// does).
fn later(a: u64, b: u64) -> bool {
    a.wrapping_sub(b).cast_signed() > 0
}

/// The log, read page by page.
struct Log {
    extents: Vec<Extent>,
    restart: Restart,
    page_size: u64,
    /// The pages of the log and the first log page.
    pages: u64,
    first: u64,
    /// The bits of an LSN that hold the offset (in 8-byte units).
    offset_bits: u32,
    /// Pages read from a tail page instead of their own place.
    redirect: HashMap<u64, u64>,
}

impl Log {
    /// The physical page `number`, if it is a log page: `RCRD` with a valid
    /// update sequence.
    fn read_page(&self, volume: &mut Volume<'_>, number: u64) -> Result<Option<Page>, DiskError> {
        // At most 64 KiB.
        let mut bytes = vec![0; usize::try_from(self.page_size).unwrap_or(0)];
        if !volume.read_mapped(&self.extents, number * self.page_size, &mut bytes)? {
            return Err(damaged());
        }
        if &bytes[..4] != b"RCRD" || !fix_page(&mut bytes, 0x28) {
            return Ok(None);
        }
        let last_end = le64(&bytes, 0x20);
        // In the tail pages of version 1.1 the field holds the page's place.
        let tail = self.restart.major < 2 && number < self.first;
        let last = if tail { last_end } else { le64(&bytes, 8) };
        let newest = if later(last, last_end) {
            last
        } else {
            last_end
        };
        Ok(Some(Page { bytes, newest }))
    }

    /// The log page `number`, read from the tail page that holds a newer copy
    /// of it, if one does.
    fn page(&self, volume: &mut Volume<'_>, number: u64) -> Result<Option<Page>, DiskError> {
        let physical = self.redirect.get(&number).copied().unwrap_or(number);
        self.read_page(volume, physical)
    }

    /// The offset in the log of `lsn`.
    fn offset(&self, lsn: u64) -> u64 {
        (lsn & ((1 << self.offset_bits) - 1)) << 3
    }

    /// The lap of `lsn`.
    fn lap(&self, lsn: u64) -> u64 {
        lsn >> self.offset_bits
    }

    fn lsn(&self, lap: u64, offset: u64) -> Result<u64, DiskError> {
        if lap >> (64 - self.offset_bits) != 0 {
            return Err(damaged());
        }
        Ok(lap << self.offset_bits | offset >> 3)
    }

    /// Finds the tail pages that hold newer copies of log pages.
    fn find_tails(&mut self, volume: &mut Volume<'_>) -> Result<(), DiskError> {
        if self.restart.major < 2 {
            // Pages 2 and 3: the newer one, if its place holds an older page.
            let mut best: Option<(u64, u64)> = None;
            for tail in [2, 3] {
                if let Some(page) = self.read_page(volume, tail)?
                    && best.is_none_or(|(_, lsn)| later(page.newest, lsn))
                {
                    best = Some((tail, page.newest));
                }
            }
            if let Some((tail, lsn)) = best {
                let Some(page) = self.read_page(volume, tail)? else {
                    return Ok(());
                };
                let at = le64(&page.bytes, 8);
                let target = at / self.page_size;
                if at.is_multiple_of(self.page_size) && (self.first..self.pages).contains(&target) {
                    let own = self.read_page(volume, target)?;
                    if own.is_none_or(|own| !later(own.newest, lsn)) {
                        self.redirect.insert(target, tail);
                    }
                }
            }
            return Ok(());
        }
        // Pages 2 to 17 and 18 to 33 in pairs: the newer of each pair stands
        // for the page its last LSN lies in, if that page is older.
        let half = (self.first - 2) / 2;
        for low in 2..2 + half {
            let mut best: Option<(u64, u64)> = None;
            for tail in [low, low + half] {
                if let Some(page) = self.read_page(volume, tail)? {
                    let lsn = le64(&page.bytes, 8);
                    if best.is_none_or(|(_, best)| !later(best, lsn)) {
                        best = Some((tail, lsn));
                    }
                }
            }
            let Some((tail, lsn)) = best else {
                continue;
            };
            let target = self.offset(lsn) / self.page_size;
            if !(self.first..self.pages).contains(&target) {
                continue;
            }
            let own = self.read_page(volume, target)?;
            let replaced = self
                .redirect
                .get(&target)
                .map(|&other| self.read_page(volume, other))
                .transpose()?
                .flatten();
            if own.is_none_or(|own| later(lsn, le64(&own.bytes, 8)))
                && replaced.is_none_or(|other| !later(le64(&other.bytes, 8), lsn))
            {
                self.redirect.insert(target, tail);
            }
        }
        Ok(())
    }

    /// Reads the log records from `start` in order, giving each to `visit`,
    /// until the end of the log; the LSN of the last one.
    fn walk(
        &self,
        volume: &mut Volume<'_>,
        start: u64,
        visit: &mut dyn FnMut(&mut Volume<'_>, &LogRecord<'_>) -> Result<(), DiskError>,
    ) -> Result<u64, DiskError> {
        let data_offset = u64::from(self.restart.data_offset);
        let mut lap = self.lap(start);
        let offset = self.offset(start);
        let mut page_number = offset / self.page_size;
        let mut at = offset % self.page_size;
        if !(self.first..self.pages).contains(&page_number)
            || at < data_offset
            || !at.is_multiple_of(8)
        {
            return Err(damaged());
        }
        let mut walked = 0_u64;
        let mut last = None;
        let mut record = Vec::new();
        // The page read last (records follow one another in a page).
        let mut cache = None;
        for count in 0.. {
            if count >= MAX_RECORDS {
                return Err(invalid(crate::n_!("the NTFS log holds too many records")));
            }
            // A record header needs room in its page.
            if self.page_size - at < HEADER as u64 {
                walked += self.page_size - at + data_offset;
                (page_number, lap) = self.next_page(page_number, lap);
                at = data_offset;
            }
            let expected = self.lsn(lap, page_number * self.page_size + at)?;
            let Some(page) = self.cached(volume, page_number, &mut cache)? else {
                break;
            };
            // Below the page size (64 KiB).
            let from = usize::try_from(at).unwrap_or(0);
            let header = &page.bytes[from..from + HEADER];
            if le64(header, 0) != expected {
                break;
            }
            let length = le32(header, 0x18) as usize;
            if length == 0 {
                break;
            }
            if !length.is_multiple_of(8) || HEADER + length > MAX_RECORD {
                return Err(damaged());
            }
            record.clear();
            let first_part = (HEADER + length).min(page.bytes.len() - from);
            record.extend_from_slice(&page.bytes[from..from + first_part]);
            let mut next = (page_number, lap, at + first_part as u64);
            // The rest in the next pages, which must have been written after
            // the record started.
            let mut complete = true;
            while record.len() < HEADER + length {
                let (number, page_lap) = self.next_page(next.0, next.1);
                let Some(more) = self
                    .cached(volume, number, &mut cache)?
                    .filter(|more| !later(expected, more.newest))
                else {
                    complete = false;
                    break;
                };
                let from = usize::from(self.restart.data_offset);
                let part = (HEADER + length - record.len()).min(more.bytes.len() - from);
                record.extend_from_slice(&more.bytes[from..from + part]);
                walked += data_offset;
                next = (number, page_lap, (from + part) as u64);
            }
            if !complete {
                break;
            }
            walked += (HEADER + length) as u64;
            if walked > self.pages * self.page_size {
                return Err(invalid(crate::n_!("the NTFS log runs in a loop")));
            }
            visit(volume, &LogRecord::parse(&record)?)?;
            last = Some(expected);
            (page_number, lap, at) = next;
            if at == self.page_size {
                walked += data_offset;
                (page_number, lap) = self.next_page(page_number, lap);
                at = data_offset;
            }
        }
        // The record the replay starts from must be there.
        last.ok_or_else(damaged)
    }

    /// The log page `number` ([`Log::page`]), kept in `cache` for the next
    /// call.
    fn cached<'c>(
        &self,
        volume: &mut Volume<'_>,
        number: u64,
        cache: &'c mut Option<(u64, Option<Page>)>,
    ) -> Result<Option<&'c Page>, DiskError> {
        if cache.as_ref().is_none_or(|(cached, _)| *cached != number) {
            *cache = Some((number, self.page(volume, number)?));
        }
        Ok(cache.as_ref().and_then(|(_, page)| page.as_ref()))
    }

    /// The page after `number` and its lap.
    fn next_page(&self, number: u64, lap: u64) -> (u64, u64) {
        if number + 1 >= self.pages {
            (self.first, lap + 1)
        } else {
            (number + 1, lap)
        }
    }
}

/// The data runs of `$LogFile` and its size.
fn log_extents(volume: &mut Volume<'_>, mft: &MftMap) -> Result<(Vec<Extent>, u64), DiskError> {
    let geometry = volume.geometry();
    let record = mft.record(volume, LOG_RECORD)?;
    let mut extents = Vec::new();
    let mut size = None;
    for attribute in record.attributes() {
        if attribute.kind() != DATA || attribute.named().map_err(invalid)? {
            continue;
        }
        if attribute.is_resident() || attribute.lowest_vcn() != 0 {
            return Err(damaged());
        }
        let runs =
            decode_runs(attribute.runs(), geometry.cluster_size, volume.len()).map_err(invalid)?;
        append_extents(&mut extents, &runs, geometry.cluster_size, volume.len())?;
        size = Some(attribute.value_length());
        break;
    }
    let size = size.ok_or_else(damaged)?;
    Ok((extents, size))
}

/// Replays the log of the volume `volume` (whose master file table is `mft`)
/// into an overlay. A log that cannot be read or replayed gives an empty
/// overlay and says why (the volume itself may still read: an image cut
/// short before its log); only a cancel fails.
pub(crate) fn replay(
    volume: &mut Volume<'_>,
    mft: &MftMap,
) -> Result<(Overlay, LogState), DiskError> {
    match replay_log(volume, mft) {
        Ok(replayed) => Ok(replayed),
        Err(DiskError::Cancelled) => Err(DiskError::Cancelled),
        Err(error) => Ok((Overlay::default(), LogState::Ignored(error.to_string()))),
    }
}

fn replay_log(volume: &mut Volume<'_>, mft: &MftMap) -> Result<(Overlay, LogState), DiskError> {
    let (extents, size) = log_extents(volume, mft)?;
    let size = size.min(MAX_LOG);
    let first = read_restart(volume, &extents, size, 0)?;
    let second_at = match &first {
        RestartPage::Valid(_) => second_restart(volume, &extents, size)?,
        _ => 4096,
    };
    let second = read_restart(volume, &extents, size, second_at)?;
    let restart = match (first, second) {
        (RestartPage::Valid(a), RestartPage::Valid(b)) => {
            if later(b.current_lsn, a.current_lsn) {
                b
            } else {
                a
            }
        }
        (RestartPage::Valid(restart), _) | (_, RestartPage::Valid(restart)) => restart,
        (RestartPage::Empty, RestartPage::Empty) => {
            return Ok((Overlay::default(), LogState::Clean));
        }
        _ => {
            return Err(invalid(crate::n_!(
                "the restart area of the NTFS log is damaged"
            )));
        }
    };
    if restart.clean {
        return Ok((Overlay::default(), LogState::Clean));
    }
    let first_page = match (restart.major, restart.minor) {
        (1, 1) => 4,
        (2, 0) => 34,
        (major, minor) => {
            return Err(DiskError::Unsupported(std::borrow::Cow::Owned(
                // Translators: {version} is a version number such as 1.1.
                gettext("the NTFS log has version {version}, which is not replayed")
                    .fill(&[("version", &format!("{major}.{minor}"))]),
            )));
        }
    };
    let page_size = u64::from(restart.page_size);
    let pages = restart.file_size / page_size;
    if restart.file_size > size || pages <= first_page + 1 {
        return Err(damaged());
    }
    let mut log = Log {
        extents,
        restart,
        page_size,
        pages,
        first: first_page,
        offset_bits: 64 - restart.sequence_bits,
        redirect: HashMap::new(),
    };
    log.find_tails(volume)?;
    if restart.oldest_lsn == 0 {
        return Err(damaged());
    }
    // First pass: which transactions ended, and the open attribute table.
    let mut forgotten: HashMap<u32, u64> = HashMap::new();
    let mut table: HashMap<u16, u32> = HashMap::new();
    let latest = log.walk(volume, restart.oldest_lsn, &mut |_, record| {
        if record.kind() != STANDARD {
            return Ok(());
        }
        match record.redo_operation() {
            FORGET_TRANSACTION => {
                forgotten.insert(record.transaction(), record.lsn());
            }
            OPEN_NON_RESIDENT_ATTRIBUTE => {
                if let Some(kind) = record.redo().and_then(attribute_type) {
                    table.insert(record.target_attribute(), kind);
                }
            }
            OPEN_ATTRIBUTE_TABLE_DUMP => {
                if let Some(dump) = record.redo() {
                    read_table_dump(dump, &mut table);
                }
            }
            _ => {}
        }
        Ok(())
    })?;
    if later(restart.current_lsn, latest) {
        return Err(invalid(crate::n_!(
            "the NTFS log ends before its restart area"
        )));
    }
    // Second pass: the records of ended transactions, applied in order.
    let mut replayer = Replayer::new(volume.geometry(), volume.len(), latest, table);
    let mut actions = 0;
    log.walk(volume, restart.oldest_lsn, &mut |volume, record| {
        let committed = record.kind() == STANDARD
            && forgotten
                .get(&record.transaction())
                .is_some_and(|&end| !later(record.lsn(), end));
        if committed {
            replayer.apply(volume, record)?;
            actions += 1;
        }
        Ok(())
    })?;
    Ok((replayer.finish(), LogState::Replayed { actions }))
}

/// Where the second restart page lies: at the system page size the first
/// one names.
fn second_restart(
    volume: &mut Volume<'_>,
    extents: &[Extent],
    size: u64,
) -> Result<u64, DiskError> {
    let mut head = [0_u8; 512];
    if !volume.read_mapped(extents, 0, &mut head)? {
        return Ok(4096);
    }
    let system_page = le32(&head, 0x10);
    Ok(u64::from(system_page).min(size))
}

/// The attribute type of an open attribute entry (`OpenNonResidentAttribute`
/// redo data, or an entry of a table dump): 40 bytes since Windows 10, 44
/// before.
fn attribute_type(entry: &[u8]) -> Option<u32> {
    match entry.len() {
        40 => Some(le32(entry, 16)),
        44 => Some(le32(entry, 36)),
        _ => None,
    }
}

/// Adds the entries of an open attribute table dump (keyed by their offset
/// in the table).
fn read_table_dump(dump: &[u8], table: &mut HashMap<u16, u32>) {
    if dump.len() < 24 {
        return;
    }
    let step = usize::from(le16(dump, 8));
    let used = usize::from(le16(dump, 12));
    if step == 0 {
        return;
    }
    let mut at = 24;
    for _ in 0..used {
        let Some(entry) = dump.get(at..at + step) else {
            break;
        };
        if let (Some(kind), Ok(key)) = (attribute_type(entry), u16::try_from(at)) {
            table.insert(key, kind);
        }
        at += step;
    }
}

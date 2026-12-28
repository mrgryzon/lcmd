//! VHD images (Microsoft Virtual PC, Hyper-V generation 1): fixed disks (the
//! raw disk followed by a 512-byte footer), dynamic disks (a footer copy, a
//! dynamic header, a block allocation table and blocks of a sector bitmap and
//! data) and differencing disks (laid out like dynamic ones, with a parent
//! image). All fields are big-endian; the specification is Microsoft's
//! "Virtual Hard Disk Image Format Specification" v1.0.
//!
//! Differencing disks (disk type 4): the dynamic header names the parent by
//! its Unique ID (the identity checked against the parent's footer), its
//! modification time stamp (a mismatch is only noted), its file name
//! (UTF-16BE) and up to 8 parent locators, whose platform data elsewhere in
//! the image holds paths: `W2ru` (relative) and `W2ku` (absolute) in
//! UTF-16LE, the deprecated `Wi2r`/`Wi2k` and `MacX` (a `file://` URL) as
//! further hints (a `Mac` alias record is not read). The locators' data is
//! hostile: it must lie inside the image, is bounded in size, and paths with
//! NUL or invalid UTF-16 are left out; `parent.rs` checks the paths. A block
//! the image does not have reads from the parent; in a block it has, a sector
//! whose bit is clear in the block's sector bitmap reads from the parent
//! ([`DiffMap`], [`Backing::Parent`]).
//!
//! Fixed disks are written in place; dynamic and differencing disks grow by
//! appending blocks ([`VhdWriter`]).
use std::collections::VecDeque;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::i18n::gettext;
use crate::n_;
use crate::vfs::ReadSeek;

use super::append::{AppendFormat, AppendMap, EntryTable, copy_parent, write_zeros};
use super::container::{Container, ContainerInput, ContainerKind, ContainerProbe};
use super::describe::ContainerInfo;
use super::device::{
    Backing, BlockMap, Disk, Extent, FileAccess, Identity, ImageFile, ParentBytes, ParentLink,
    TableMap, WritableMap, WriteSupport,
};
use super::partition::guid_text;
use super::{BlockTable, DiskError, be32, be64, invalid, read_at, read_block_table};

/// The size of the footer (and of its copy at the start of dynamic disks).
pub(super) const FOOTER: usize = 512;
const HEADER: usize = 1024;
const COOKIE: &[u8; 8] = b"conectix";
const DYNAMIC_COOKIE: &[u8; 8] = b"cxsparse";
const FIXED: u32 = 2;
const DYNAMIC: u32 = 3;
const DIFFERENCING: u32 = 4;
/// Largest block accepted (the default is 2 MiB).
const MAX_BLOCK_BYTES: u32 = 256 * 1024 * 1024;
const SECTOR: u64 = 512;

/// Parent locator entries in the dynamic header, from byte 576 on.
const LOCATORS: usize = 8;
const LOCATOR_AT: usize = 576;
const LOCATOR_BYTES: usize = 24;
/// Largest platform data of a parent locator read (a Windows path is at most
/// 32767 UTF-16 units).
const MAX_LOCATOR_DATA: u32 = 64 * 1024;
/// The parent locator platform codes.
const W2RU: u32 = u32::from_be_bytes(*b"W2ru");
const W2KU: u32 = u32::from_be_bytes(*b"W2ku");
const WI2R: u32 = u32::from_be_bytes(*b"Wi2r");
const WI2K: u32 = u32::from_be_bytes(*b"Wi2k");
const MACX: u32 = u32::from_be_bytes(*b"MacX");
/// VHD time stamps count seconds from 2000-01-01 00:00:00 UTC.
const EPOCH_2000: u64 = 946_684_800;
/// Sector bitmaps of differencing blocks kept per map.
const BITMAP_CACHE: usize = 16;
/// The kind of the identity of a VHD image: its footer's Unique ID.
pub(super) const IDENTITY: &str = "UUID";

/// The ones' complement of the byte sum of `bytes` with the four bytes at
/// `field` (the stored checksum) left out.
fn checksum(bytes: &[u8], field: usize) -> u32 {
    let sum = bytes
        .iter()
        .enumerate()
        .filter(|(at, _)| !(field..field + 4).contains(at))
        .fold(0_u32, |sum, (_, byte)| sum.wrapping_add(u32::from(*byte)));
    !sum
}

/// Whether `bytes` (at least [`FOOTER`] of them) start with a VHD footer: the
/// cookie, version 1 and a matching checksum.
pub(super) fn is_footer(bytes: &[u8]) -> bool {
    bytes.len() >= FOOTER
        && &bytes[..8] == COOKIE
        && be32(bytes, 12) >> 16 == 1
        && be32(bytes, 64) == checksum(&bytes[..FOOTER], 64)
}

/// The footer of an image of `len` bytes: the one at its end, else (a dynamic
/// disk whose end is damaged or cut off) the copy at its start. Returns the
/// footer and whether it is the one at the end.
fn footer<R: Read + Seek + ?Sized>(
    reader: &mut R,
    len: u64,
) -> Result<([u8; FOOTER], bool), DiskError> {
    let mut footer = [0; FOOTER];
    if len >= FOOTER as u64 {
        read_at(reader, len, len - FOOTER as u64, &mut footer)?;
        if is_footer(&footer) {
            return Ok((footer, true));
        }
        read_at(reader, len, 0, &mut footer)?;
        if is_footer(&footer) && be32(&footer, 60) != FIXED {
            return Ok((footer, false));
        }
    }
    Err(invalid(crate::n_!("not a VHD image")))
}

/// What identifies a VHD image to its children: its footer's Unique ID.
fn identity(footer: &[u8; FOOTER]) -> Identity {
    let mut id = [0; 16];
    id.copy_from_slice(&footer[68..84]);
    Identity::new(IDENTITY, guid_text(&id))
}

/// The disk of the VHD image `reader` of `len` bytes.
pub(super) fn open<R: Read + Seek + ?Sized>(reader: &mut R, len: u64) -> Result<Disk, DiskError> {
    let (footer, at_end) = footer(reader, len)?;
    let size = be64(&footer, 48);
    let disk = match be32(&footer, 60) {
        FIXED => {
            if size > len - FOOTER as u64 {
                return Err(invalid(crate::n_!("the VHD disk is larger than its image")));
            }
            // Written in place, up to the footer (never touched).
            Disk::linear(size, 0)
        }
        DYNAMIC => {
            let layout = dynamic(reader, len, &footer, at_end, false)?;
            Disk::new(layout.size, Arc::new(layout.map))
                .writable(WriteSupport::Writable(open_writable))
        }
        DIFFERENCING => {
            let layout = dynamic(reader, len, &footer, at_end, true)?;
            let parent = layout
                .parent
                .ok_or_else(|| invalid(crate::n_!("the VHD dynamic header is damaged")))?;
            let mut disk = Disk::new(
                layout.size,
                Arc::new(DiffMap::new(layout.map, layout.bitmap)),
            )
            .with_parent_link(parent.link)
            .writable(WriteSupport::Writable(open_writable));
            if let Some(modified) = parent.modified {
                disk = disk.with_parent_modified(modified);
            }
            disk
        }
        _ => return Err(invalid(crate::n_!("unknown VHD disk type"))),
    };
    Ok(disk.with_identities(vec![identity(&footer)]))
}

/// The checked layout of a dynamic or differencing VHD image.
struct Dynamic {
    size: u64,
    footer: [u8; FOOTER],
    header_at: u64,
    table_at: u64,
    /// Bytes of the sector bitmap in front of each block.
    bitmap: u64,
    /// Where block data must end: the footer at the end of the image, or
    /// the end of an image whose footer at the end is damaged or cut off.
    data_end: u64,
    map: TableMap,
    /// The parent of a differencing image.
    parent: Option<ParentInfo>,
}

/// What a differencing image says about its parent.
struct ParentInfo {
    link: ParentLink,
    /// The parent time stamp: when the parent was last modified.
    modified: Option<SystemTime>,
}

fn dynamic<R: Read + Seek + ?Sized>(
    reader: &mut R,
    len: u64,
    footer: &[u8; FOOTER],
    at_end: bool,
    differencing: bool,
) -> Result<Dynamic, DiskError> {
    let size = be64(footer, 48);
    let header_at = be64(footer, 16);
    if header_at < FOOTER as u64 {
        return Err(invalid(crate::n_!(
            "the VHD dynamic header lies outside the image"
        )));
    }
    let mut header = [0; HEADER];
    read_at(reader, len, header_at, &mut header)?;
    if &header[..8] != DYNAMIC_COOKIE || be32(&header, 36) != checksum(&header, 36) {
        return Err(invalid(crate::n_!("the VHD dynamic header is damaged")));
    }
    if be32(&header, 24) >> 16 != 1 {
        return Err(invalid(crate::n_!("unsupported VHD header version")));
    }
    let table_at = be64(&header, 16);
    let declared_entries = be32(&header, 28);
    let block = be32(&header, 32);
    if !block.is_power_of_two() || !(512..=MAX_BLOCK_BYTES).contains(&block) {
        return Err(invalid(crate::n_!("unsupported VHD block size")));
    }
    let block = u64::from(block);
    // The sector bitmap in front of each block: a bit per sector, in whole sectors.
    let bitmap = (block / SECTOR).div_ceil(8).div_ceil(SECTOR) * SECTOR;
    let data_end = if at_end { len - FOOTER as u64 } else { len };
    let mut metadata = vec![
        (0, FOOTER as u64),
        (header_at, HEADER as u64),
        (data_end, len - data_end),
    ];
    let parent = if differencing {
        let (parent, locators) = parent_info(reader, len, data_end, &header)?;
        // Blocks must not overlap the locators' data (writes in place would
        // overwrite it).
        metadata.extend(locators);
        Some(parent)
    } else {
        None
    };
    let blocks = read_block_table(
        reader,
        &BlockTable {
            image_len: len,
            data_end,
            disk_size: size,
            block_bytes: block,
            table_at,
            declared_entries,
            big_endian: true,
            base: bitmap,
            stride: SECTOR,
            // The sector bitmap belongs to the block.
            lead: bitmap,
            metadata: &metadata,
            unallocated: &[u32::MAX],
        },
    )?;
    Ok(Dynamic {
        size,
        footer: *footer,
        header_at,
        table_at,
        bitmap,
        data_end,
        map: TableMap {
            block_bytes: block,
            base: bitmap,
            stride: SECTOR,
            blocks: Arc::from(blocks),
        },
        parent,
    })
}

/// The parent of the differencing image whose dynamic header is `header`
/// (block data ends at `data_end` of the image of `len` bytes), and where
/// its parent locators' data lies (offset, length).
fn parent_info<R: Read + Seek + ?Sized>(
    reader: &mut R,
    len: u64,
    data_end: u64,
    header: &[u8; HEADER],
) -> Result<(ParentInfo, Vec<(u64, u64)>), DiskError> {
    let mut id = [0; 16];
    id.copy_from_slice(&header[40..56]);
    let stamp = be32(header, 56);
    let modified =
        (stamp != 0).then(|| UNIX_EPOCH + Duration::from_secs(EPOCH_2000 + u64::from(stamp)));
    let mut paths = Vec::new();
    let mut ranges = Vec::new();
    for index in 0..LOCATORS {
        let entry = &header[LOCATOR_AT + index * LOCATOR_BYTES..][..LOCATOR_BYTES];
        let code = be32(entry, 0);
        let length = be32(entry, 8);
        let offset = be64(entry, 16);
        if code == 0 || length == 0 {
            continue;
        }
        if length > MAX_LOCATOR_DATA {
            return Err(invalid(crate::n_!("a VHD parent locator is too large")));
        }
        let length = u64::from(length);
        if offset < FOOTER as u64 || offset.checked_add(length).is_none_or(|end| end > data_end) {
            return Err(invalid(crate::n_!(
                "a VHD parent locator lies outside the image"
            )));
        }
        ranges.push((offset, length));
        if ![W2RU, W2KU, WI2R, WI2K, MACX].contains(&code) {
            // `Mac` (an alias record) and unknown platforms.
            continue;
        }
        // At most MAX_LOCATOR_DATA bytes.
        let mut data = vec![0; usize::try_from(length).unwrap_or(0)];
        read_at(reader, len, offset, &mut data)?;
        let path = match code {
            W2RU | W2KU => utf16(&data, u16::from_le_bytes),
            // Deprecated: UTF-16LE when it holds zero bytes, else 8-bit text.
            WI2R | WI2K if data.contains(&0) => utf16(&data, u16::from_le_bytes),
            WI2R | WI2K => text(&data),
            _ => file_url(&data),
        };
        paths.extend(path);
    }
    // The parent's file name (UTF-16BE, 512 bytes): last, as the least
    // precise reference.
    paths.extend(utf16(&header[64..576], u16::from_be_bytes));
    let link = ParentLink {
        paths,
        identities: vec![Identity::new(IDENTITY, guid_text(&id))],
        format: Some(ContainerKind::VHD),
    };
    Ok((ParentInfo { link, modified }, ranges))
}

/// The UTF-16 text of `bytes` (units decoded by `unit`) up to its first NUL
/// unit; `None` when it is empty, is not valid UTF-16 or has NUL units in
/// the middle (only NUL padding may follow the text).
fn utf16(bytes: &[u8], unit: fn([u8; 2]) -> u16) -> Option<String> {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| unit(*pair))
        .collect();
    let end = units
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(units.len());
    if units[end..].iter().any(|unit| *unit != 0) {
        return None;
    }
    String::from_utf16(&units[..end])
        .ok()
        .filter(|text| !text.is_empty())
}

/// The UTF-8 text of `bytes` up to NUL padding (the same rules as
/// [`utf16`]).
fn text(bytes: &[u8]) -> Option<String> {
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    if bytes[end..].iter().any(|byte| *byte != 0) {
        return None;
    }
    std::str::from_utf8(&bytes[..end])
        .ok()
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// The path of a `MacX` locator: a `file://` URL in UTF-8 (host left out,
/// `%XX` escapes decoded).
fn file_url(bytes: &[u8]) -> Option<String> {
    let url = text(bytes)?;
    let rest = url.strip_prefix("file://")?;
    let path = &rest[rest.find('/')?..];
    let mut decoded = Vec::with_capacity(path.len());
    let mut bytes = path.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let high = char::from(bytes.next()?).to_digit(16)?;
            let low = char::from(bytes.next()?).to_digit(16)?;
            decoded.push(u8::try_from(high * 16 + low).ok()?);
        } else {
            decoded.push(byte);
        }
    }
    text(&decoded)
}

/// The sector bitmaps of a differencing image's blocks, read on demand (at
/// most [`BITMAP_CACHE`] kept, each at most 64 KiB).
#[derive(Debug)]
struct Bitmaps {
    /// Bytes of each bitmap.
    bytes: u64,
    cache: Mutex<VecDeque<(u64, Arc<[u8]>)>>,
}

impl Bitmaps {
    fn new(bytes: u64) -> Self {
        Self {
            bytes,
            cache: Mutex::new(VecDeque::new()),
        }
    }

    /// The bitmap of block `index`, whose data starts at `at` of image file 0.
    fn get(&self, index: u64, at: u64, files: &mut dyn FileAccess) -> io::Result<Arc<[u8]>> {
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(found) = cache.iter().position(|(cached, _)| *cached == index)
            && let Some(entry) = cache.remove(found)
        {
            let bitmap = entry.1.clone();
            cache.push_front(entry);
            return Ok(bitmap);
        }
        let bitmap_at = at.checked_sub(self.bytes).ok_or_else(bad_block)?;
        // At most 64 KiB (blocks are at most 256 MiB).
        let mut bitmap = vec![0; usize::try_from(self.bytes).map_err(|_| bad_block())?];
        let file = files.file(0)?;
        file.seek(SeekFrom::Start(bitmap_at))?;
        file.read_exact(&mut bitmap).map_err(|error| {
            if error.kind() == io::ErrorKind::UnexpectedEof {
                bad_block()
            } else {
                error
            }
        })?;
        let bitmap: Arc<[u8]> = Arc::from(bitmap);
        cache.push_front((index, bitmap.clone()));
        cache.truncate(BITMAP_CACHE);
        Ok(bitmap)
    }

    fn clear(&self) {
        self.cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

fn bad_block() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        crate::i18n::gettext("a disk image block lies outside the image"),
    )
}

/// Whether the bitmap `bitmap` marks sector `sector` of its block as stored
/// (bit 7 of byte 0 is sector 0).
fn is_stored(bitmap: &[u8], sector: u64) -> bool {
    usize::try_from(sector / 8)
        .ok()
        .and_then(|at| bitmap.get(at))
        .is_some_and(|byte| byte & (0x80 >> (sector % 8)) != 0)
}

/// From byte `within` of a block of `block` bytes with the sector bitmap
/// `bitmap` on: how many bytes in a row are stored in the image or not, and
/// which.
fn sector_run(bitmap: &[u8], within: u64, block: u64) -> (u64, bool) {
    let sectors = block / SECTOR;
    let first = within / SECTOR;
    let stored = is_stored(bitmap, first);
    let whole = if stored { 0xFF } else { 0 };
    let mut end = first + 1;
    while end < sectors {
        // Whole bytes of the same bits at once.
        if end.is_multiple_of(8)
            && end + 8 <= sectors
            && usize::try_from(end / 8)
                .ok()
                .and_then(|at| bitmap.get(at))
                .is_some_and(|byte| *byte == whole)
        {
            end += 8;
            continue;
        }
        if is_stored(bitmap, end) != stored {
            break;
        }
        end += 1;
    }
    (end * SECTOR - within, stored)
}

/// The map of a differencing VHD: blocks the image does not have read from
/// the parent; in a block it has, sectors whose bitmap bit is clear do.
#[derive(Debug)]
struct DiffMap {
    table: TableMap,
    bitmaps: Bitmaps,
}

impl DiffMap {
    fn new(table: TableMap, bitmap: u64) -> Self {
        Self {
            table,
            bitmaps: Bitmaps::new(bitmap),
        }
    }
}

impl BlockMap for DiffMap {
    fn extent(&self, offset: u64, files: &mut dyn FileAccess) -> io::Result<Extent> {
        let block = self.table.block_bytes;
        let within = offset % block;
        let extent = self.table.extent(offset, files)?;
        let Backing::Image { offset: at, .. } = extent.backing else {
            return Ok(Extent {
                len: extent.len,
                backing: Backing::Parent,
            });
        };
        let data = at.checked_sub(within).ok_or_else(bad_block)?;
        let bitmap = self.bitmaps.get(offset / block, data, files)?;
        let (len, stored) = sector_run(&bitmap, within, block);
        Ok(Extent {
            len,
            backing: if stored {
                extent.backing
            } else {
                Backing::Parent
            },
        })
    }
}

/// Opens the writable map of the dynamic or differencing VHD image `image`
/// of `len` bytes (its `disk` opened for reading before, with its parent
/// when it is a differencing image): see [`VhdWriter`].
fn open_writable(
    image: &mut dyn ReadSeek,
    len: u64,
    disk: &Disk,
) -> Result<Arc<dyn WritableMap>, DiskError> {
    let (footer, at_end) = footer(image, len)?;
    let differencing = match be32(&footer, 60) {
        DYNAMIC => false,
        DIFFERENCING => true,
        _ => return Err(invalid(crate::n_!("the VHD image changed"))),
    };
    if differencing != disk.parent_link().is_some() {
        return Err(invalid(crate::n_!("the VHD image changed")));
    }
    if differencing && disk.parent().is_none() {
        // New blocks and sectors would get zeros instead of the parent's bytes.
        return Err(invalid(crate::n_!(
            "the parent image of this disk image is not open"
        )));
    }
    let layout = dynamic(image, len, &footer, at_end, differencing)?;
    if layout.size != disk.size
        || layout.parent.map(|parent| parent.link).as_ref() != disk.parent_link()
    {
        return Err(invalid(crate::n_!("the VHD image changed")));
    }
    // New blocks go where the footer is: nothing else may lie there.
    if layout.header_at.saturating_add(HEADER as u64) > layout.data_end {
        return Err(invalid(crate::n_!(
            "the VHD dynamic header lies outside the image"
        )));
    }
    Ok(Arc::new(AppendMap::new(VhdWriter {
        table: EntryTable::new(&layout.map, layout.table_at, true),
        size: layout.size,
        bitmap: layout.bitmap,
        footer: layout.footer,
        end: layout.data_end.div_ceil(SECTOR) * SECTOR,
        bitmaps: differencing.then(|| Bitmaps::new(layout.bitmap)),
    })))
}

/// Writing into a dynamic or differencing VHD (see [`super::append`]).
///
/// - A block the image has is written in place. Before the first write into
///   it, every sector its bitmap marks as not stored gets the bytes it read
///   so far: zeros in a dynamic disk (lcmd reads its blocks without the
///   bitmap), the parent's bytes in a differencing disk. Then the whole
///   bitmap is set and synced (as qemu does for dynamic disks): the block
///   reads the same, and every sector written later counts as stored. An
///   interruption before the bitmap is set leaves sectors that still read
///   from the parent (holding the parent's bytes or part of them); one while
///   it is set leaves bits set on sectors that hold the parent's bytes.
/// - A new block goes where block data ends (the footer at the end of the
///   image): the footer is written again after it first, then the block's
///   bitmap (every sector stored) and its zeros over the old footer, and in
///   a differencing disk the parent's bytes over them ([`AppendMap`]). Until
///   its BAT entry is written (after a sync), it is unreferenced; an image
///   cut off before the new footer is complete still opens by the footer
///   copy at its start.
///
/// The footer and the dynamic header never change (they hold no count of
/// blocks), so their checksums stay right.
#[derive(Debug)]
struct VhdWriter {
    table: EntryTable,
    /// The size of the disk.
    size: u64,
    bitmap: u64,
    footer: [u8; FOOTER],
    /// Where the next block goes (sector-aligned).
    end: u64,
    /// The sector bitmaps of a differencing disk's blocks (`None`: a
    /// dynamic disk, whose blocks read without them).
    bitmaps: Option<Bitmaps>,
}

impl AppendFormat for VhdWriter {
    fn block_bytes(&self) -> u64 {
        self.table.block_bytes
    }

    fn absent(&self) -> Backing {
        if self.bitmaps.is_some() {
            Backing::Parent
        } else {
            Backing::Zero
        }
    }

    fn lookup(&mut self, index: u64, _: &mut dyn FileAccess) -> io::Result<Option<u64>> {
        self.table.lookup(index)
    }

    fn stored(
        &mut self,
        index: u64,
        at: u64,
        within: u64,
        files: &mut dyn FileAccess,
    ) -> io::Result<(u64, bool)> {
        let block = self.table.block_bytes;
        match &self.bitmaps {
            Some(bitmaps) => Ok(sector_run(&bitmaps.get(index, at, files)?, within, block)),
            None => Ok((block - within, true)),
        }
    }

    fn prepare(
        &mut self,
        index: u64,
        at: u64,
        image: &mut dyn ImageFile,
        parent: &mut dyn ParentBytes,
    ) -> io::Result<()> {
        let bitmap_at = at
            .checked_sub(self.bitmap)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad VHD block"))?;
        // At most 64 KiB (blocks are at most 256 MiB).
        let mut bitmap = vec![0; usize::try_from(self.bitmap).unwrap_or(0)];
        image.seek(SeekFrom::Start(bitmap_at))?;
        image.read_exact(&mut bitmap)?;
        // The sectors of the block on the disk (the image holds no more of
        // the last block, when the disk ends inside it).
        let block = self.table.block_bytes;
        let start = index.checked_mul(block).ok_or_else(bad_block)?;
        let on_disk = self.size.saturating_sub(start).min(block);
        let sectors = on_disk.div_ceil(SECTOR);
        if (0..sectors).all(|sector| is_stored(&bitmap, sector)) {
            return Ok(());
        }
        // Sectors not stored read as zeros or from the parent: make them so
        // before they count.
        let mut sector = 0;
        while sector < sectors {
            if is_stored(&bitmap, sector) {
                sector += 1;
                continue;
            }
            let first = sector;
            while sector < sectors && !is_stored(&bitmap, sector) {
                sector += 1;
            }
            let end = (sector * SECTOR).min(on_disk);
            let len = end - first * SECTOR;
            if self.bitmaps.is_some() {
                copy_parent(
                    image,
                    parent,
                    at + first * SECTOR,
                    start + first * SECTOR,
                    len,
                )?;
            } else {
                write_zeros(image, at + first * SECTOR, len)?;
            }
        }
        image.sync()?;
        image.seek(SeekFrom::Start(bitmap_at))?;
        image.write_all(&vec![0xFF; bitmap.len()])?;
        image.sync()?;
        if let Some(bitmaps) = &self.bitmaps {
            bitmaps.clear();
        }
        Ok(())
    }

    fn append(&mut self, index: u64, image: &mut dyn ImageFile) -> io::Result<u64> {
        let start = self.end;
        let entry = u32::try_from(start / SECTOR)
            .ok()
            .filter(|entry| *entry != u32::MAX)
            .ok_or_else(full)?;
        let data = start + self.bitmap;
        let footer_at = data + self.table.block_bytes;
        self.table.set(index, entry)?;
        // The footer first, at the new end: the image always ends with one.
        image.seek(SeekFrom::Start(footer_at))?;
        image.write_all(&self.footer)?;
        image.seek(SeekFrom::Start(start))?;
        image.write_all(&vec![0xFF; usize::try_from(self.bitmap).unwrap_or(0)])?;
        write_zeros(image, data, self.table.block_bytes)?;
        self.end = footer_at;
        Ok(data)
    }

    fn commit(&mut self, image: &mut dyn ImageFile) -> io::Result<()> {
        if self.table.is_dirty() {
            self.table.write_dirty(image)?;
            image.sync()?;
        }
        Ok(())
    }

    fn snapshot(&self) -> Arc<dyn BlockMap> {
        match &self.bitmaps {
            Some(bitmaps) => Arc::new(DiffMap::new(
                TableMap {
                    block_bytes: self.table.block_bytes,
                    base: self.table.base,
                    stride: self.table.stride,
                    blocks: Arc::from(self.table.entries.as_slice()),
                },
                bitmaps.bytes,
            )),
            None => self.table.map(),
        }
    }
}

fn full() -> io::Error {
    io::Error::new(
        io::ErrorKind::StorageFull,
        // Translators: VHD is a disk image format.
        gettext("The VHD image cannot grow any more"),
    )
}

/// The variant, block size and parent of the VHD image, for previews.
pub(super) fn info<R: Read + Seek + ?Sized>(reader: &mut R, len: u64) -> ContainerInfo {
    let mut info = ContainerInfo::default();
    let Ok((footer, _)) = footer(reader, len) else {
        return info;
    };
    let kind = be32(&footer, 60);
    info.variant = match kind {
        FIXED => Some(n_!("Fixed")),
        DYNAMIC => Some(n_!("Dynamic")),
        DIFFERENCING => Some(n_!("Differencing")),
        _ => None,
    }
    .map(str::to_owned);
    if kind == DYNAMIC || kind == DIFFERENCING {
        let header_at = be64(&footer, 16);
        let mut block = [0; 4];
        if read_at(reader, len, header_at.saturating_add(32), &mut block).is_ok() {
            info.block_bytes = Some(u64::from(be32(&block, 0)));
        }
    }
    if kind == DIFFERENCING {
        // The parent's name: 512 bytes of UTF-16, big-endian, at 64 of the header.
        let mut name = [0; 512];
        if read_at(reader, len, be64(&footer, 16).saturating_add(64), &mut name).is_ok() {
            info.parent = utf16(&name, u16::from_be_bytes).filter(|name| !name.trim().is_empty());
        }
    }
    info
}

/// VHD images: a footer at the end (fixed disks) or its copy at the start
/// (dynamic and differencing disks).
pub(super) struct VhdContainer;

impl Container for VhdContainer {
    fn kind(&self) -> &'static str {
        "archive/vhd"
    }

    fn label(&self) -> &'static str {
        n_!("VHD disk image")
    }

    fn suffixes(&self) -> &'static [&'static str] {
        // Detected by content only: `.vhd` also names VHDL sources.
        &[".vhd"]
    }

    fn needs_tail(&self) -> bool {
        true
    }

    fn probe(&self, probe: &ContainerProbe<'_>) -> bool {
        (probe.tail.len() == FOOTER && is_footer(probe.tail)) || is_footer(probe.head)
    }

    fn open(&self, input: &mut ContainerInput<'_>) -> Result<Disk, DiskError> {
        open(input.image, input.len)
    }
}

#[cfg(test)]
#[path = "vhd_tests.rs"]
mod tests;

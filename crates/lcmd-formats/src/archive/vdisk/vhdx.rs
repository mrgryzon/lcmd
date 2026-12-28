//! VHDX images (Hyper-V generation 2 and later): fixed, dynamic and
//! differencing disks ([MS-VHDX] v1.0). The file starts with an identifier,
//! two headers (the valid one with the higher sequence number is used,
//! CRC-32C checked), two copies of a region table (CRC-32C checked) that
//! locates the block allocation table (BAT) and the metadata region (block
//! size, disk size, logical sector size, whether the disk has a parent, the
//! parent locator). The BAT holds one entry per payload block, with a sector
//! bitmap entry after every chunk of them. Images that were not closed
//! cleanly (a non-zero `LogGuid`) are read in the state their log describes,
//! replayed in memory (see [`super::vhdx_log`]). All fields are
//! little-endian.
//!
//! Every VHDX image is identified by the `DataWriteGuid` of its current
//! header ([`IDENTITY`]), which changes when its data changes (section
//! 2.2.2).
//!
//! # Differencing disks
//!
//! A disk whose file parameters set `HasParent` names its parent in the
//! Parent Locator metadata item (section 2.6.2.6): a header with the locator
//! type (only the VHDX type `B04AEFB7-D19E-4A81-B789-25B8E9445913` is
//! defined; another is refused) and key-value entries in UTF-16LE whose
//! offsets and lengths must lie inside the item ([`parent_link`]). The keys
//! read are `parent_linkage` (required), the `DataWriteGuid` the parent must
//! have (section 2.6.2.6.3; the optional `parent_linkage2`, a second value
//! written while a child is merged into its parent, is an alternative: the
//! parent may have either), and
//! the paths in the order the specification evaluates them:
//! `relative_path`, `volume_path` (only its file name: a volume GUID path
//! means nothing elsewhere) and `absolute_win32_path` (without its `\\?\`
//! prefix). `parent.rs` checks the paths and the identity.
//!
//! Payload blocks of a differencing disk read by their BAT state (section
//! 2.5.1.1, [`Kind`]): `NOT_PRESENT` from the parent; `FULLY_PRESENT` from the
//! image; `PARTIALLY_PRESENT` sector by sector, from the image where the
//! block's bits in the chunk's sector bitmap block are set and from the
//! parent where they are clear (bit 0 of byte 0 is the chunk's first sector);
//! `ZERO` as zeros. For `UNDEFINED` and `UNMAPPED` the specification gives a
//! rule "for all VHDX file types", differencing ones included: a reader may
//! return zeros (`UNDEFINED` also arbitrary data, `UNMAPPED` also the
//! block's earlier contents), never the parent's bytes as such; lcmd reads
//! both as zeros, the one choice both states allow that leaks nothing
//! (product behavior note 11).
//!
//! Dynamic, fixed and differencing images are written through
//! [`VhdxWriter`].
use std::collections::VecDeque;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, Mutex, PoisonError};

use crate::i18n::gettext;
use crate::n_;
use crate::vfs::ReadSeek;

use super::append::{AppendFormat, AppendMap, EntryTable, copy_parent, write_zeros};
use super::container::{Container, ContainerInput, ContainerKind, ContainerProbe};
use super::device::{
    Backing, BlockMap, Disk, Extent, FileAccess, Identity, ImageFile, ParentBytes, ParentLink,
    TableMap, UNALLOCATED, WritableMap, WriteSupport,
};
use super::diagnosis::{Item, Refusal};
use super::partition::guid_text;
use super::vhdx_log::{self, Overlay, OverlayFiles, OverlayMap, OverlayReader, ReplayFirst};
use super::{DiskError, MAX_BLOCKS, TABLE_CHUNK, invalid, le16, le32, le64, read_at};

const SIGNATURE: &[u8; 8] = b"vhdxfile";
const MIB: u64 = 1024 * 1024;
/// The headers, region tables and the identifier lie in the first MiB.
const HEADER_SECTION: u64 = MIB;
const HEADERS: [u64; 2] = [64 * 1024, 128 * 1024];
const HEADER_BYTES: usize = 4096;
const REGION_TABLES: [u64; 2] = [192 * 1024, 256 * 1024];
const REGION_TABLE_BYTES: usize = 64 * 1024;
const METADATA_TABLE_BYTES: usize = 64 * 1024;
/// Most entries of a region table and of the metadata table.
const MAX_TABLE_ENTRIES: u32 = 2047;
const MIN_BLOCK_BYTES: u32 = 1 << 20;
const MAX_BLOCK_BYTES: u32 = 256 << 20;
/// The largest disk the format allows (64 TiB).
const MAX_DISK_BYTES: u64 = 64 << 40;

/// A GUID in its on-disk (mixed-endian) form.
const fn guid(first: u32, second: u16, third: u16, rest: [u8; 8]) -> [u8; 16] {
    let a = first.to_le_bytes();
    let b = second.to_le_bytes();
    let c = third.to_le_bytes();
    [
        a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], rest[0], rest[1], rest[2], rest[3],
        rest[4], rest[5], rest[6], rest[7],
    ]
}

const BAT_REGION: [u8; 16] = guid(
    0x2DC2_7766,
    0xF623,
    0x4200,
    [0x9D, 0x64, 0x11, 0x5E, 0x9B, 0xFD, 0x4A, 0x08],
);
const METADATA_REGION: [u8; 16] = guid(
    0x8B7C_A206,
    0x4790,
    0x4B9A,
    [0xB8, 0xFE, 0x57, 0x5F, 0x05, 0x0F, 0x88, 0x6E],
);
const FILE_PARAMETERS: [u8; 16] = guid(
    0xCAA1_6737,
    0xFA36,
    0x4D43,
    [0xB3, 0xB6, 0x33, 0xF0, 0xAA, 0x44, 0xE7, 0x6B],
);
const VIRTUAL_DISK_SIZE: [u8; 16] = guid(
    0x2FA5_4224,
    0xCD1B,
    0x4876,
    [0xB2, 0x11, 0x5D, 0xBE, 0xD8, 0x3B, 0xF4, 0xB8],
);
const VIRTUAL_DISK_ID: [u8; 16] = guid(
    0xBECA_12AB,
    0xB2E6,
    0x4523,
    [0x93, 0xEF, 0xC3, 0x09, 0xE0, 0x00, 0xC7, 0x46],
);
const LOGICAL_SECTOR_SIZE: [u8; 16] = guid(
    0x8141_BF1D,
    0xA96F,
    0x4709,
    [0xBA, 0x47, 0xF2, 0x33, 0xA8, 0xFA, 0xAB, 0x5F],
);
const PHYSICAL_SECTOR_SIZE: [u8; 16] = guid(
    0xCDA3_48C7,
    0x445D,
    0x4471,
    [0x9C, 0xC9, 0xE9, 0x88, 0x52, 0x51, 0xC5, 0x56],
);
const PARENT_LOCATOR: [u8; 16] = guid(
    0xA8D3_5F2D,
    0xB30B,
    0x454D,
    [0xAB, 0xF7, 0xD3, 0xD8, 0x48, 0x34, 0xAB, 0x0C],
);

/// The VHDX parent locator type, the only one defined (section 2.6.2.6.3).
const VHDX_LOCATOR: [u8; 16] = guid(
    0xB04A_EFB7,
    0xD19E,
    0x4A81,
    [0xB7, 0x89, 0x25, 0xB8, 0xE9, 0x44, 0x59, 0x13],
);
/// The parent locator header (type, reserved, count) and each entry.
const LOCATOR_HEADER: usize = 20;
const LOCATOR_ENTRY: usize = 12;
/// Largest parent locator item read: five paths of the longest Windows path
/// (32767 UTF-16 units) take 320 KiB.
const MAX_LOCATOR_BYTES: u64 = 1 << 20;
/// Most key-value entries of a parent locator (five keys are defined).
const MAX_LOCATOR_ENTRIES: u16 = 256;
/// The keys of the VHDX parent locator that are read, in the order their
/// values are kept.
const LOCATOR_KEYS: [&str; 5] = [
    "parent_linkage",
    "parent_linkage2",
    "relative_path",
    "volume_path",
    "absolute_win32_path",
];
/// The kind of the identity of a VHDX image: its header's `DataWriteGuid`.
pub(super) const IDENTITY: &str = "DataWriteGuid";

/// Payload block states of BAT entries.
const NOT_PRESENT: u64 = 0;
const UNDEFINED: u64 = 1;
const ZERO: u64 = 2;
const UNMAPPED: u64 = 3;
const FULLY_PRESENT: u64 = 6;
const PARTIALLY_PRESENT: u64 = 7;
/// Sector bitmap block states of BAT entries.
const SB_NOT_PRESENT: u64 = 0;
const SB_PRESENT: u64 = 6;
/// Sector bitmap blocks are 1 MiB: 2^23 bits, one per sector of a chunk.
const SECTORS_PER_CHUNK: u64 = 1 << 23;
/// Sector bits of payload blocks kept per map (each at most 64 KiB).
const BITMAP_CACHE: usize = 16;

/// Refused for images whose log holds more writes that were never applied
/// than are replayed in memory.
pub const LOG_MESSAGE: &str = n_!(
    "the VHDX image was not closed cleanly and its log is too large to replay; open it once in Hyper-V or repair it with qemu-img check -r all"
);

/// The CRC-32C (Castagnoli) table.
const CRC32C_TABLE: [u32; 256] = {
    let mut table = [0_u32; 256];
    let mut index = 0;
    while index < 256 {
        #[allow(clippy::cast_possible_truncation)]
        let mut crc = index as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0x82F6_3B78
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[index] = crc;
        index += 1;
    }
    table
};

/// The CRC-32C (Castagnoli) of `bytes`, as VHDX headers and region tables use it.
pub(super) fn crc32c(bytes: &[u8]) -> u32 {
    !crc32c_continue(!0, bytes)
}

/// The CRC-32C state `state` continued over `bytes`: start with `!0`, and
/// the checksum is the inverted end state (log entries are checked a sector
/// at a time).
pub(super) fn crc32c_continue(state: u32, bytes: &[u8]) -> u32 {
    bytes.iter().fold(state, |crc, byte| {
        CRC32C_TABLE[usize::from(crc.to_le_bytes()[0] ^ byte)] ^ (crc >> 8)
    })
}

/// Whether the checksum at bytes 4..8 of `bytes` is the CRC-32C of `bytes` with
/// those bytes zero.
fn checksum_matches(bytes: &mut [u8]) -> bool {
    let stored = le32(bytes, 4);
    bytes[4..8].fill(0);
    let matches = crc32c(bytes) == stored;
    bytes[4..8].copy_from_slice(&stored.to_le_bytes());
    matches
}

/// The current header: the valid one (signature, checksum, version 1) with the
/// higher sequence number, and which of [`HEADERS`] it is.
pub(super) fn current_header<R: Read + Seek + ?Sized>(
    reader: &mut R,
    len: u64,
) -> Result<(usize, [u8; HEADER_BYTES]), DiskError> {
    let mut best: Option<(u64, usize, [u8; HEADER_BYTES])> = None;
    for (index, at) in HEADERS.into_iter().enumerate() {
        let mut header = [0; HEADER_BYTES];
        read_at(reader, len, at, &mut header)?;
        if &header[..4] != b"head" || !checksum_matches(&mut header) || le16(&header, 66) != 1 {
            continue;
        }
        let sequence = le64(&header, 8);
        if best.as_ref().is_none_or(|(seen, _, _)| sequence > *seen) {
            best = Some((sequence, index, header));
        }
    }
    best.map(|(_, index, header)| (index, header))
        .ok_or(invalid(crate::n_!("both VHDX headers are damaged")))
}

/// A region of the file: (offset, length).
type Range = (u64, u64);

/// The BAT and metadata regions, from the first valid region table.
fn regions<R: Read + Seek + ?Sized>(reader: &mut R, len: u64) -> Result<(Range, Range), DiskError> {
    let mut table = vec![0; REGION_TABLE_BYTES];
    for at in REGION_TABLES {
        read_at(reader, len, at, &mut table)?;
        if &table[..4] != b"regi" || !checksum_matches(&mut table) {
            continue;
        }
        let count = le32(&table, 8);
        if count > MAX_TABLE_ENTRIES {
            continue;
        }
        let mut bat = None;
        let mut metadata = None;
        for index in 0..count as usize {
            let entry = &table[16 + index * 32..16 + (index + 1) * 32];
            let offset = le64(entry, 16);
            let length = u64::from(le32(entry, 24));
            let required = le32(entry, 28) & 1 == 1;
            let slot = if entry[..16] == BAT_REGION {
                &mut bat
            } else if entry[..16] == METADATA_REGION {
                &mut metadata
            } else if required {
                return Err(invalid(crate::n_!(
                    "the VHDX image uses an unsupported region"
                )));
            } else {
                continue;
            };
            if slot.is_some() {
                return Err(invalid(crate::n_!("the VHDX region table is damaged")));
            }
            if offset < HEADER_SECTION
                || length == 0
                || offset.checked_add(length).is_none_or(|end| end > len)
            {
                return Err(invalid(crate::n_!("a VHDX region lies outside the image")));
            }
            *slot = Some((offset, length));
        }
        let (Some(bat), Some(metadata)) = (bat, metadata) else {
            return Err(invalid(crate::n_!("the VHDX region table is incomplete")));
        };
        if super::overlaps(span(bat), span(metadata)) {
            return Err(invalid(crate::n_!("the VHDX regions overlap")));
        }
        return Ok((bat, metadata));
    }
    Err(invalid(crate::n_!("both VHDX region tables are damaged")))
}

/// `(offset, length)` as `(start, end)` (checked to fit when it was read).
fn span((offset, length): Range) -> (u64, u64) {
    (offset, offset.saturating_add(length))
}

/// What the metadata region says about the disk.
struct Parameters {
    block_bytes: u32,
    has_parent: bool,
    disk_size: u64,
    logical_sector: u32,
    /// The parent locator item: its offset in the metadata region and its
    /// length (checked to lie inside the region).
    locator: Option<Range>,
}

fn parameters<R: Read + Seek + ?Sized>(
    reader: &mut R,
    len: u64,
    (region_at, region_len): Range,
) -> Result<Parameters, DiskError> {
    if region_len < METADATA_TABLE_BYTES as u64 {
        return Err(invalid(crate::n_!("the VHDX metadata region is too small")));
    }
    let mut table = vec![0; METADATA_TABLE_BYTES];
    read_at(reader, len, region_at, &mut table)?;
    if &table[..8] != b"metadata" {
        return Err(invalid(crate::n_!("the VHDX metadata table is damaged")));
    }
    let count = u32::from(le16(&table, 10));
    if count > MAX_TABLE_ENTRIES {
        return Err(invalid(crate::n_!("the VHDX metadata table is damaged")));
    }
    let mut file_parameters = None;
    let mut disk_size = None;
    let mut logical_sector = None;
    let mut locator = None;
    for index in 0..count as usize {
        let entry = &table[32 + index * 32..32 + (index + 1) * 32];
        let offset = u64::from(le32(entry, 16));
        let length = u64::from(le32(entry, 20));
        let required = le32(entry, 24) & 4 == 4;
        if entry[..16] == PARENT_LOCATOR {
            if offset < METADATA_TABLE_BYTES as u64
                || offset
                    .checked_add(length)
                    .is_none_or(|end| end > region_len)
            {
                return Err(invalid(crate::n_!("VHDX metadata lies outside its region")));
            }
            if locator.replace((offset, length)).is_some() {
                return Err(invalid(crate::n_!("the VHDX metadata table is damaged")));
            }
            continue;
        }
        let (slot, size) = if entry[..16] == FILE_PARAMETERS {
            (&mut file_parameters, 8)
        } else if entry[..16] == VIRTUAL_DISK_SIZE {
            (&mut disk_size, 8)
        } else if entry[..16] == LOGICAL_SECTOR_SIZE {
            (&mut logical_sector, 4)
        } else if entry[..16] == VIRTUAL_DISK_ID || entry[..16] == PHYSICAL_SECTOR_SIZE || !required
        {
            continue;
        } else {
            return Err(invalid(crate::n_!(
                "the VHDX image uses unsupported metadata"
            )));
        };
        if length < size
            || offset < METADATA_TABLE_BYTES as u64
            || offset
                .checked_add(length)
                .is_none_or(|end| end > region_len)
        {
            return Err(invalid(crate::n_!("VHDX metadata lies outside its region")));
        }
        let mut item = [0; 8];
        let item = &mut item[..usize::try_from(size).unwrap_or(8)];
        read_at(reader, len, region_at + offset, item)?;
        if slot.replace(le64_prefix(item)).is_some() {
            return Err(invalid(crate::n_!("the VHDX metadata table is damaged")));
        }
    }
    let (Some(file_parameters), Some(disk_size), Some(logical_sector)) =
        (file_parameters, disk_size, logical_sector)
    else {
        return Err(invalid(crate::n_!("the VHDX metadata is incomplete")));
    };
    #[allow(clippy::cast_possible_truncation)]
    Ok(Parameters {
        block_bytes: file_parameters as u32,
        has_parent: (file_parameters >> 32) & 2 == 2,
        disk_size,
        logical_sector: logical_sector as u32,
        locator,
    })
}

/// The little-endian number in the first (up to eight) bytes of `bytes`.
fn le64_prefix(bytes: &[u8]) -> u64 {
    let mut raw = [0; 8];
    raw[..bytes.len()].copy_from_slice(bytes);
    u64::from_le_bytes(raw)
}

fn bad_locator() -> DiskError {
    invalid(crate::n_!("the VHDX parent locator is damaged"))
}

/// Reads the parent locator item at `offset` of the metadata region at
/// `region_at` (`length` bytes, inside the region) of the image `reader` of
/// `len` bytes, and makes its parent link ([`parent_link`]).
fn read_parent_link<R: Read + Seek + ?Sized>(
    reader: &mut R,
    len: u64,
    region_at: u64,
    (offset, length): Range,
) -> Result<ParentLink, DiskError> {
    if length > MAX_LOCATOR_BYTES {
        return Err(invalid(crate::n_!("the VHDX parent locator is too large")));
    }
    // At most MAX_LOCATOR_BYTES.
    let mut item = vec![0; usize::try_from(length).map_err(|_| bad_locator())?];
    let at = region_at.checked_add(offset).ok_or_else(bad_locator)?;
    read_at(reader, len, at, &mut item)?;
    parent_link(&item)
}

/// The parent link of the parent locator item `item` (hostile: every count,
/// offset and length is checked against the item): the parent's
/// `DataWriteGuid`s and the stored paths (see the module documentation).
fn parent_link(item: &[u8]) -> Result<ParentLink, DiskError> {
    if item.len() < LOCATOR_HEADER {
        return Err(bad_locator());
    }
    if item[..16] != VHDX_LOCATOR {
        let mut kind = [0; 16];
        kind.copy_from_slice(&item[..16]);
        return Err(Refusal::features(
            // Translators: VHDX is a disk image format; a parent locator says
            // where the parent image of a differencing image is.
            gettext("The parent of this differencing VHDX image is named by an unsupported locator type"),
            vec![Item::new("LocatorType", guid_text(&kind))],
        )
        .into());
    }
    let count = le16(item, 18);
    if count > MAX_LOCATOR_ENTRIES
        || LOCATOR_HEADER + usize::from(count) * LOCATOR_ENTRY > item.len()
    {
        return Err(bad_locator());
    }
    let mut seen = [false; LOCATOR_KEYS.len()];
    let mut values: [Option<String>; LOCATOR_KEYS.len()] = Default::default();
    for index in 0..usize::from(count) {
        let entry = &item[LOCATOR_HEADER + index * LOCATOR_ENTRY..][..LOCATOR_ENTRY];
        let key = locator_text(item, le32(entry, 0), le16(entry, 8))?;
        let value = locator_text(item, le32(entry, 4), le16(entry, 10))?;
        let Some(slot) = key.and_then(|key| LOCATOR_KEYS.iter().position(|known| *known == key))
        else {
            // A key of another implementation, or not text.
            continue;
        };
        // Keys are unique (section 2.6.2.6.2).
        if std::mem::replace(&mut seen[slot], true) {
            return Err(bad_locator());
        }
        values[slot] = value;
    }
    // parent_linkage is required. parent_linkage2 is a second value the
    // parent's DataWriteGuid may have, written while a child is merged into
    // its parent (product behavior note 12); it is an alternative identity of
    // the same kind (`parent.rs`: one of a kind is enough). A malformed
    // second value is left out.
    let [linkage, linkage2, relative, volume, absolute] = values;
    let linkage = linkage.as_deref().and_then(guid_value).ok_or_else(|| {
        invalid(crate::n_!(
            "the VHDX parent locator does not identify the parent image"
        ))
    })?;
    let mut identities = vec![Identity::new(IDENTITY, linkage)];
    identities.extend(
        linkage2
            .as_deref()
            .and_then(guid_value)
            .map(|second| Identity::new(IDENTITY, second)),
    );
    let mut paths = Vec::new();
    paths.extend(relative);
    paths.extend(volume.as_deref().and_then(file_name));
    paths.extend(absolute.as_deref().map(win32_path));
    Ok(ParentLink {
        paths,
        identities,
        format: Some(ContainerKind::VHDX),
    })
}

/// The UTF-16LE text of the `length` bytes at `offset` of the parent locator
/// `item`: an error when they do not lie inside it (or either is zero);
/// `None` when they are not text (an odd length, invalid UTF-16, a NUL
/// inside; NULs at the end are left out, although the length should not
/// count them).
fn locator_text(item: &[u8], offset: u32, length: u16) -> Result<Option<String>, DiskError> {
    let start = usize::try_from(offset).map_err(|_| bad_locator())?;
    let end = start
        .checked_add(usize::from(length))
        .filter(|end| offset != 0 && length != 0 && *end <= item.len())
        .ok_or_else(bad_locator)?;
    let bytes = &item[start..end];
    if !bytes.len().is_multiple_of(2) {
        return Ok(None);
    }
    let mut units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    while units.last() == Some(&0) {
        units.pop();
    }
    if units.contains(&0) {
        return Ok(None);
    }
    Ok(String::from_utf16(&units)
        .ok()
        .filter(|text| !text.is_empty()))
}

/// The GUID `text` (`{83ed0ec3-24c8-49a6-a959-5e4bf1288bfb}`, braces
/// optional, any case) as [`guid_text`] writes GUIDs, or `None` when it is
/// not one.
fn guid_value(text: &str) -> Option<String> {
    let bare = text
        .strip_prefix('{')
        .and_then(|rest| rest.strip_suffix('}'))
        .unwrap_or(text);
    let groups: Vec<&str> = bare.split('-').collect();
    let shape = [8, 4, 4, 4, 12];
    (groups.len() == shape.len()
        && groups.iter().zip(shape).all(|(group, len)| {
            group.len() == len && group.bytes().all(|byte| byte.is_ascii_hexdigit())
        }))
    .then(|| bare.to_ascii_uppercase())
}

/// The file name at the end of the Windows path `path`, if it has one.
fn file_name(path: &str) -> Option<String> {
    path.rsplit(['\\', '/'])
        .next()
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
}

/// The Win32 path `path` without its `\\?\` prefix: `\\?\d:\x` is
/// `d:\x`, `\\?\UNC\server\share` is `\\server\share` (a network path,
/// whose file name only is used).
fn win32_path(path: &str) -> String {
    match path.strip_prefix("\\\\?\\") {
        Some(rest) => match rest.get(..4) {
            Some(unc) if unc.eq_ignore_ascii_case("UNC\\") => format!("\\\\{}", &rest[4..]),
            _ => rest.to_owned(),
        },
        None => path.to_owned(),
    }
}

/// What identifies the VHDX image whose current header is `header` to its
/// children: its `DataWriteGuid`.
fn identity(header: &[u8; HEADER_BYTES]) -> Identity {
    let mut id = [0; 16];
    id.copy_from_slice(&header[32..48]);
    Identity::new(IDENTITY, guid_text(&id))
}

/// The checked layout of a VHDX image.
struct Layout {
    /// The current header and which of [`HEADERS`] it is.
    header: [u8; HEADER_BYTES],
    current: usize,
    size: u64,
    block_bytes: u64,
    chunk_ratio: u64,
    sector: u64,
    /// Where the BAT starts.
    bat_at: u64,
    /// The MiB of the image each payload block starts at, or [`UNALLOCATED`].
    blocks: Vec<u32>,
    /// A differencing disk's parent and block states.
    diff: Option<Diff>,
    /// The log replayed in memory, for an image not closed cleanly.
    log: Option<Arc<Overlay>>,
    /// The length of the file (once its log is replayed).
    file_len: u64,
}

/// What a differencing disk has besides the payload blocks.
struct Diff {
    link: ParentLink,
    /// How each payload block reads.
    kinds: Vec<Kind>,
    /// The MiB of each chunk's sector bitmap block, or [`UNALLOCATED`].
    bitmaps: Vec<u32>,
}

fn layout<R: Read + Seek + ?Sized>(reader: &mut R, len: u64) -> Result<Layout, DiskError> {
    let mut identifier = [0; 8];
    read_at(reader, len, 0, &mut identifier)?;
    if &identifier != SIGNATURE || len < HEADER_SECTION {
        return Err(invalid(crate::n_!("not a VHDX image")));
    }
    let (current, header) = current_header(reader, len)?;
    let Some(overlay) = vhdx_log::replay(reader, len, &header, &vhdx_log::LIMITS)? else {
        return layout_from(reader, len, current, &header, None);
    };
    // Everything after the headers is read in the logged state.
    let overlay = Arc::new(overlay);
    let file_len = overlay.file_len();
    let mut logged = OverlayReader::new(reader, &overlay);
    let log = (le64(&header, 72), u64::from(le32(&header, 68)));
    layout_from(
        &mut logged,
        file_len,
        current,
        &header,
        Some((log, overlay.clone())),
    )
}

/// The layout of the image `reader` of `len` bytes after its headers.
fn layout_from<R: Read + Seek + ?Sized>(
    reader: &mut R,
    len: u64,
    current: usize,
    header: &[u8; HEADER_BYTES],
    log: Option<(Range, Arc<Overlay>)>,
) -> Result<Layout, DiskError> {
    let (bat, metadata) = regions(reader, len)?;
    if let Some((region, _)) = &log
        && (super::overlaps(span(*region), span(bat))
            || super::overlaps(span(*region), span(metadata)))
    {
        return Err(invalid(crate::n_!("the VHDX regions overlap")));
    }
    let parameters = parameters(reader, len, metadata)?;
    let block = parameters.block_bytes;
    if !block.is_power_of_two() || !(MIN_BLOCK_BYTES..=MAX_BLOCK_BYTES).contains(&block) {
        return Err(invalid(crate::n_!("unsupported VHDX block size")));
    }
    let sector = parameters.logical_sector;
    if sector != 512 && sector != 4096 {
        return Err(invalid(crate::n_!("unsupported VHDX sector size")));
    }
    let size = parameters.disk_size;
    if size > MAX_DISK_BYTES || !size.is_multiple_of(u64::from(sector)) {
        return Err(invalid(crate::n_!("unsupported VHDX disk size")));
    }
    let link = if parameters.has_parent {
        // A differencing disk must have a parent locator (section 2.6.2.6).
        let locator = parameters
            .locator
            .ok_or_else(|| invalid(crate::n_!("the VHDX image has no parent locator")))?;
        Some(read_parent_link(reader, len, metadata.0, locator)?)
    } else {
        None
    };
    let block = u64::from(block);
    let sector = u64::from(sector);
    // Payload blocks per sector bitmap block (16 to 32768).
    let chunk_ratio = (sector * SECTORS_PER_CHUNK) / block;
    let table = read_bat(
        reader,
        &Bat {
            image_len: len,
            region: bat,
            metadata,
            log: log.as_ref().map(|(region, _)| *region),
            disk_size: size,
            block_bytes: block,
            chunk_ratio,
            differencing: link.is_some(),
        },
    )?;
    Ok(Layout {
        header: *header,
        current,
        size,
        block_bytes: block,
        chunk_ratio,
        sector,
        bat_at: bat.0,
        blocks: table.blocks,
        diff: link.map(|link| Diff {
            link,
            kinds: table.kinds,
            bitmaps: table.bitmaps,
        }),
        log: log.map(|(_, overlay)| overlay),
        file_len: len,
    })
}

impl Layout {
    fn map(&self) -> TableMap {
        TableMap {
            block_bytes: self.block_bytes,
            base: 0,
            stride: MIB,
            blocks: Arc::from(self.blocks.as_slice()),
        }
    }

    /// The sector bitmaps of a differencing disk, read through the log
    /// `overlay` while it is not replayed into the file.
    fn bitmaps(&self, diff: &Diff, overlay: Option<Arc<Overlay>>) -> Bitmaps {
        Bitmaps {
            blocks: Arc::from(diff.bitmaps.as_slice()),
            chunk_ratio: self.chunk_ratio,
            block_bytes: self.block_bytes,
            sector: self.sector,
            overlay: Mutex::new(overlay),
            cache: Mutex::new(VecDeque::new()),
        }
    }
}

/// The disk of the VHDX image `reader` of `len` bytes (writable: see
/// [`VhdxWriter`]), identified by its `DataWriteGuid`; a differencing disk
/// has a [`ParentLink`].
pub(super) fn open<R: Read + Seek + ?Sized>(reader: &mut R, len: u64) -> Result<Disk, DiskError> {
    let layout = layout(reader, len)?;
    let map: Arc<dyn BlockMap> = match &layout.diff {
        None => Arc::new(layout.map()),
        Some(diff) => Arc::new(DiffMap {
            table: layout.map(),
            kinds: Arc::from(diff.kinds.as_slice()),
            bitmaps: Arc::new(layout.bitmaps(diff, layout.log.clone())),
        }),
    };
    let mut disk = match &layout.log {
        None => Disk::new(layout.size, map),
        // Logged sectors are read from memory, image file 1.
        Some(overlay) => Disk::new(
            layout.size,
            Arc::new(OverlayMap {
                inner: map,
                overlay: overlay.clone(),
            }),
        )
        .with_files(Arc::new(OverlayFiles(overlay.clone()))),
    };
    if let Some(diff) = layout.diff {
        disk = disk.with_parent_link(diff.link);
    }
    Ok(disk
        .writable(WriteSupport::Writable(open_writable))
        .with_identities(vec![identity(&layout.header)]))
}

/// Opens the writable map of the VHDX image `image` of `len` bytes (its
/// `disk` opened for reading before, with its parent when it is a
/// differencing disk): see [`VhdxWriter`]. An image with a log replays it
/// into the file before its first change ([`ReplayFirst`]); the overlay is
/// made again from the same bytes, so its logged sectors lie where the
/// disk's image file 1 has them.
fn open_writable(
    image: &mut dyn ReadSeek,
    len: u64,
    disk: &Disk,
) -> Result<Arc<dyn WritableMap>, DiskError> {
    let layout = layout(image, len)?;
    if layout.size != disk.size || layout.diff.as_ref().map(|diff| &diff.link) != disk.parent_link()
    {
        return Err(invalid(crate::n_!("the VHDX image changed")));
    }
    if layout.diff.is_some() && disk.parent().is_none() {
        // New blocks and sectors would get zeros instead of the parent's bytes.
        return Err(invalid(crate::n_!(
            "the parent image of this disk image is not open"
        )));
    }
    let diff = layout.diff.as_ref().map(|diff| DiffState {
        kinds: diff.kinds.clone(),
        bitmaps: Arc::new(layout.bitmaps(diff, layout.log.clone())),
    });
    let map = AppendMap::new(VhdxWriter {
        table: EntryTable::new(&layout.map(), layout.bat_at, false),
        chunk_ratio: layout.chunk_ratio,
        size: layout.size,
        header: layout.header,
        current: layout.current,
        end: layout.file_len.div_ceil(MIB).saturating_mul(MIB),
        diff,
    });
    Ok(match layout.log {
        None => Arc::new(map),
        Some(overlay) => Arc::new(ReplayFirst::new(map, overlay)),
    })
}

fn bad_block() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        gettext("a disk image block lies outside the image"),
    )
}

/// The sector bitmap blocks of a differencing disk, read on demand: the bits
/// of one payload block at a time (at most 64 KiB), at most
/// [`BITMAP_CACHE`] kept.
#[derive(Debug)]
struct Bitmaps {
    /// The MiB of each chunk's sector bitmap block, or [`UNALLOCATED`].
    blocks: Arc<[u32]>,
    chunk_ratio: u64,
    block_bytes: u64,
    sector: u64,
    /// The log of an image not closed cleanly, until it is replayed into
    /// the file: bitmap blocks are read in the logged state.
    overlay: Mutex<Option<Arc<Overlay>>>,
    cache: Mutex<VecDeque<(u64, Arc<[u8]>)>>,
}

impl Bitmaps {
    /// The bits of payload block `index`, read from `file` (the image).
    fn get(&self, index: u64, file: &mut dyn ReadSeek) -> io::Result<Arc<[u8]>> {
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(found) = cache.iter().position(|(cached, _)| *cached == index)
            && let Some(entry) = cache.remove(found)
        {
            let bits = entry.1.clone();
            cache.push_front(entry);
            return Ok(bits);
        }
        // A bit per sector: at most 64 KiB for a block of 256 MiB of
        // 512-byte sectors, at least 32 bytes.
        let bytes = self.block_bytes / self.sector / 8;
        let megabyte = usize::try_from(index / self.chunk_ratio)
            .ok()
            .and_then(|chunk| self.blocks.get(chunk))
            .copied()
            .filter(|megabyte| *megabyte != UNALLOCATED)
            .ok_or_else(bad_block)?;
        let at = u64::from(megabyte) * MIB + (index % self.chunk_ratio) * bytes;
        let mut bits = vec![0; usize::try_from(bytes).map_err(|_| bad_block())?];
        let overlay = self
            .overlay
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let read = if let Some(overlay) = &overlay {
            let mut logged = OverlayReader::new(file, overlay);
            logged.seek(SeekFrom::Start(at))?;
            logged.read_exact(&mut bits)
        } else {
            file.seek(SeekFrom::Start(at))?;
            file.read_exact(&mut bits)
        };
        read.map_err(|error| {
            if error.kind() == io::ErrorKind::UnexpectedEof {
                bad_block()
            } else {
                error
            }
        })?;
        let bits: Arc<[u8]> = Arc::from(bits);
        cache.push_front((index, bits.clone()));
        cache.truncate(BITMAP_CACHE);
        Ok(bits)
    }

    /// The log was replayed into the file: read the file as it is.
    fn replayed(&self) {
        *self.overlay.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

/// Whether the sector bits `bits` of a block mark sector `sector` of it as
/// stored in the image (bit 0 of byte 0 is its first sector).
fn is_stored(bits: &[u8], sector: u64) -> bool {
    usize::try_from(sector / 8)
        .ok()
        .and_then(|at| bits.get(at))
        .is_some_and(|byte| byte & (1 << (sector % 8)) != 0)
}

/// From byte `within` of a block of `block` bytes of `sector`-byte sectors
/// with the sector bits `bits` on: how many bytes in a row are stored in the
/// image or not, and which.
fn sector_run(bits: &[u8], within: u64, block: u64, sector: u64) -> (u64, bool) {
    let sectors = block / sector;
    let first = within / sector;
    let stored = is_stored(bits, first);
    let whole = if stored { 0xFF } else { 0 };
    let mut end = first + 1;
    while end < sectors {
        // Whole bytes of the same bits at once.
        if end.is_multiple_of(8)
            && end + 8 <= sectors
            && usize::try_from(end / 8)
                .ok()
                .and_then(|at| bits.get(at))
                .is_some_and(|byte| *byte == whole)
        {
            end += 8;
            continue;
        }
        if is_stored(bits, end) != stored {
            break;
        }
        end += 1;
    }
    (end * sector - within, stored)
}

/// How block `index` of the `kinds` reads (an index past them is damaged).
fn kind_of(kinds: &[Kind], index: u64) -> io::Result<Kind> {
    usize::try_from(index)
        .ok()
        .and_then(|index| kinds.get(index))
        .copied()
        .ok_or_else(bad_block)
}

/// The map of a differencing VHDX: blocks by their state (see the module
/// documentation).
#[derive(Debug)]
struct DiffMap {
    table: TableMap,
    kinds: Arc<[Kind]>,
    bitmaps: Arc<Bitmaps>,
}

impl BlockMap for DiffMap {
    fn extent(&self, offset: u64, files: &mut dyn FileAccess) -> io::Result<Extent> {
        let block = self.table.block_bytes;
        let index = offset / block;
        let within = offset % block;
        let absent = |backing| Extent {
            len: block - within,
            backing,
        };
        match kind_of(&self.kinds, index)? {
            Kind::Parent => Ok(absent(Backing::Parent)),
            Kind::Zero => Ok(absent(Backing::Zero)),
            Kind::Full => self.table.extent(offset, files),
            Kind::Partial => {
                let extent = self.table.extent(offset, files)?;
                let bits = self.bitmaps.get(index, files.file(0)?)?;
                let (len, stored) = sector_run(&bits, within, block, self.bitmaps.sector);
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
    }
}

/// What the writer of a differencing disk keeps besides the BAT.
#[derive(Debug)]
struct DiffState {
    /// How each payload block reads, as written so far.
    kinds: Vec<Kind>,
    bitmaps: Arc<Bitmaps>,
}

/// Writing into a VHDX image, dynamic, fixed or differencing (see
/// [`super::append`]).
///
/// - Before the first change, both headers get a new `FileWriteGuid` and
///   `DataWriteGuid`, as the specification asks and Hyper-V and qemu do
///   (section 2.2.2: a differencing disk's children name it by its
///   `DataWriteGuid`, and children of an image that changes must not open
///   any more): the header that is not current is written first with the
///   next sequence number, then the other one with the number after it,
///   each with its CRC-32C and synced. An interruption leaves one valid
///   header at least (a torn header fails its checksum), the newest of which
///   is used. Both get a zero `LogGuid`: the log of an image that was not
///   closed cleanly was replayed into the file and synced before
///   ([`ReplayFirst`]).
/// - A payload block that is present (`FULLY_PRESENT`; every block of a fixed
///   image) is written in place. A block that is not (`NOT_PRESENT`, `ZERO`,
///   `UNMAPPED`, `UNDEFINED`) gets a new block at the end of the file,
///   aligned to 1 MiB (as qemu places them), zeroed, and in a differencing
///   disk a `NOT_PRESENT` block then gets the parent's bytes
///   ([`AppendMap`]); after a sync its BAT entry becomes `FULLY_PRESENT`
///   with the block's offset in MiB.
/// - A `PARTIALLY_PRESENT` block (differencing disks) is readied before the
///   first write into it: the parent's bytes are copied into every sector
///   whose bit is clear and synced, then its BAT entry becomes
///   `FULLY_PRESENT` (the same offset) and is synced. The block then reads
///   the same, its sector bitmap is not inspected any more (section
///   2.5.1.1), and every sector written later counts as the image's. An
///   interruption before the entry is written leaves sectors that still
///   read from the parent, holding its bytes or part of them.
///
/// Since a new block always holds the whole block (the parent's bytes
/// where the write does not land), the writer never needs a sector bitmap
/// block: it neither allocates nor changes them.
///
/// BAT entries are written in place, not through the log. The specification
/// routes metadata updates through the log, and qemu does so for BAT
/// entries too (it writes a log entry, flushes and then applies it). A BAT
/// entry is 8 bytes inside one
/// sector, written after the block it points to is durable, so it changes
/// atomically and the log adds no safety here; writing it in place keeps
/// the log empty (`LogGuid` zero), so Hyper-V, qemu and lcmd open the image
/// as closed cleanly after an interruption. The region tables, the metadata
/// region and the BAT never move; only the file grows.
#[derive(Debug)]
struct VhdxWriter {
    /// Payload block entries in MiB (`stride` 1 MiB), the BAT at `at`.
    table: EntryTable,
    chunk_ratio: u64,
    /// The size of the disk.
    size: u64,
    /// The current header and which of [`HEADERS`] it is.
    header: [u8; HEADER_BYTES],
    current: usize,
    /// Where the next block goes (MiB-aligned).
    end: u64,
    /// The block states of a differencing disk (`None`: a dynamic or fixed
    /// one, whose blocks without data read as zeros).
    diff: Option<DiffState>,
}

/// A random GUID (version 4) in its on-disk form.
fn new_guid() -> io::Result<[u8; 16]> {
    let mut guid: [u8; 16] = super::append::random()?;
    // The version in the high bits of the third field (little-endian), the
    // variant in byte 8.
    guid[7] = (guid[7] & 0x0F) | 0x40;
    guid[8] = (guid[8] & 0x3F) | 0x80;
    Ok(guid)
}

impl VhdxWriter {
    /// How block `index` reads as written so far.
    fn kind(&self, index: u64) -> io::Result<Kind> {
        match &self.diff {
            Some(diff) => kind_of(&diff.kinds, index),
            None => Ok(if self.table.lookup(index)?.is_some() {
                Kind::Full
            } else {
                Kind::Zero
            }),
        }
    }

    fn set_kind(&mut self, index: u64, kind: Kind) -> io::Result<()> {
        if let Some(diff) = &mut self.diff {
            let slot = usize::try_from(index)
                .ok()
                .and_then(|index| diff.kinds.get_mut(index))
                .ok_or_else(bad_block)?;
            *slot = kind;
        }
        Ok(())
    }
}

impl AppendFormat for VhdxWriter {
    fn block_bytes(&self) -> u64 {
        self.table.block_bytes
    }

    fn absent(&self) -> Backing {
        if self.diff.is_some() {
            Backing::Parent
        } else {
            Backing::Zero
        }
    }

    /// Blocks without data, and the sectors of partly present blocks whose
    /// bit is clear, read from the parent; blocks in a zero state as zeros.
    fn absent_at(&mut self, index: u64, _: &mut dyn FileAccess) -> io::Result<Backing> {
        Ok(match self.kind(index)? {
            Kind::Parent | Kind::Partial => Backing::Parent,
            Kind::Zero | Kind::Full => Backing::Zero,
        })
    }

    fn begin(&mut self, image: &mut dyn ImageFile) -> io::Result<()> {
        // The log (if any) is in the file by now (`ReplayFirst`).
        if let Some(diff) = &self.diff {
            diff.bitmaps.replayed();
        }
        let mut header = self.header;
        header[16..32].copy_from_slice(&new_guid()?);
        header[32..48].copy_from_slice(&new_guid()?);
        // The log is empty (replayed before, see `ReplayFirst`).
        header[48..64].fill(0);
        let mut sequence = le64(&header, 8);
        for slot in [1 - self.current, self.current] {
            sequence = sequence.checked_add(1).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "bad VHDX sequence number")
            })?;
            header[8..16].copy_from_slice(&sequence.to_le_bytes());
            header[4..8].fill(0);
            let crc = crc32c(&header);
            header[4..8].copy_from_slice(&crc.to_le_bytes());
            image.seek(SeekFrom::Start(HEADERS[slot]))?;
            image.write_all(&header)?;
            image.sync()?;
        }
        self.header = header;
        Ok(())
    }

    fn lookup(&mut self, index: u64, _: &mut dyn FileAccess) -> io::Result<Option<u64>> {
        self.table.lookup(index)
    }

    fn stored(
        &mut self,
        index: u64,
        _: u64,
        within: u64,
        files: &mut dyn FileAccess,
    ) -> io::Result<(u64, bool)> {
        let block = self.table.block_bytes;
        match (&self.diff, self.kind(index)?) {
            (Some(diff), Kind::Partial) => {
                let bits = diff.bitmaps.get(index, files.file(0)?)?;
                Ok(sector_run(&bits, within, block, diff.bitmaps.sector))
            }
            _ => Ok((block - within, true)),
        }
    }

    fn prepare(
        &mut self,
        index: u64,
        at: u64,
        image: &mut dyn ImageFile,
        parent: &mut dyn ParentBytes,
    ) -> io::Result<()> {
        let Some(diff) = &self.diff else {
            return Ok(());
        };
        if kind_of(&diff.kinds, index)? != Kind::Partial {
            return Ok(());
        }
        let bits = diff.bitmaps.get(index, image)?;
        let sector = diff.bitmaps.sector;
        // The sectors of the block on the disk (the image holds no more of
        // the last block, when the disk ends inside it).
        let block = self.table.block_bytes;
        let start = index.checked_mul(block).ok_or_else(bad_block)?;
        let on_disk = self.size.saturating_sub(start).min(block);
        let sectors = on_disk.div_ceil(sector);
        // Sectors not stored read from the parent: give them its bytes
        // before they count as the image's.
        let mut first = 0;
        while first < sectors {
            if is_stored(&bits, first) {
                first += 1;
                continue;
            }
            let mut end = first;
            while end < sectors && !is_stored(&bits, end) {
                end += 1;
            }
            let from = first * sector;
            let len = (end * sector).min(on_disk) - from;
            copy_parent(image, parent, at + from, start + from, len)?;
            first = end;
        }
        image.sync()?;
        // The same offset, now FULLY_PRESENT (written by `commit`, after
        // everything appended before was committed).
        let megabyte = u32::try_from(at / MIB).map_err(|_| bad_block())?;
        self.set_kind(index, Kind::Full)?;
        self.table.set(index, megabyte)?;
        self.commit(image)
    }

    fn append(&mut self, index: u64, image: &mut dyn ImageFile) -> io::Result<u64> {
        let at = self.end;
        let megabyte = u32::try_from(at / MIB)
            .ok()
            .filter(|megabyte| *megabyte != UNALLOCATED)
            .ok_or_else(full)?;
        let end = at.checked_add(self.table.block_bytes).ok_or_else(full)?;
        self.set_kind(index, Kind::Full)?;
        self.table.set(index, megabyte)?;
        write_zeros(image, at, self.table.block_bytes)?;
        self.end = end;
        Ok(at)
    }

    fn commit(&mut self, image: &mut dyn ImageFile) -> io::Result<()> {
        let dirty = self.table.take_dirty();
        if dirty.is_empty() {
            return Ok(());
        }
        // Runs of neighbouring BAT entries at once (a sector bitmap entry
        // separates the payload entries of two chunks).
        let position = |index: usize| index as u64 + index as u64 / self.chunk_ratio;
        let mut start = 0;
        while start < dirty.len() {
            let mut end = start + 1;
            while end < dirty.len() && position(dirty[end]) == position(dirty[end - 1]) + 1 {
                end += 1;
            }
            let mut bytes = Vec::with_capacity((end - start) * 8);
            for &index in &dirty[start..end] {
                let megabyte = u64::from(self.table.entries[index]);
                bytes.extend_from_slice(&((megabyte << 20) | FULLY_PRESENT).to_le_bytes());
            }
            let at = position(dirty[start])
                .checked_mul(8)
                .and_then(|offset| offset.checked_add(self.table.at))
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad VHDX BAT"))?;
            image.seek(SeekFrom::Start(at))?;
            image.write_all(&bytes)?;
            start = end;
        }
        image.sync()
    }

    fn snapshot(&self) -> Arc<dyn BlockMap> {
        match &self.diff {
            Some(diff) => Arc::new(DiffMap {
                table: TableMap {
                    block_bytes: self.table.block_bytes,
                    base: self.table.base,
                    stride: self.table.stride,
                    blocks: Arc::from(self.table.entries.as_slice()),
                },
                kinds: Arc::from(diff.kinds.as_slice()),
                bitmaps: diff.bitmaps.clone(),
            }),
            None => self.table.map(),
        }
    }
}

fn full() -> io::Error {
    io::Error::new(
        io::ErrorKind::StorageFull,
        // Translators: VHDX is a disk image format.
        gettext("The VHDX image cannot grow any more"),
    )
}

/// The block size, flags and parent of the VHDX image, for previews.
pub(super) fn info<R: Read + Seek + ?Sized>(
    reader: &mut R,
    len: u64,
) -> super::describe::ContainerInfo {
    let mut info = super::describe::ContainerInfo::default();
    let mut identifier = [0; 8];
    if read_at(reader, len, 0, &mut identifier).is_err()
        || &identifier != SIGNATURE
        || len < HEADER_SECTION
    {
        return info;
    }
    if let Ok((_, header)) = current_header(reader, len)
        && header[48..64].iter().any(|byte| *byte != 0)
    {
        info.notes.push(n_!("Not cleanly closed"));
    }
    let Ok((_, metadata)) = regions(reader, len) else {
        return info;
    };
    if let Ok(parameters) = parameters(reader, len, metadata) {
        info.block_bytes = Some(u64::from(parameters.block_bytes));
        if parameters.has_parent {
            info.notes.push(n_!("Differencing (has a parent)"));
            // The parent's file name, from the first stored path.
            info.parent = parameters
                .locator
                .and_then(|locator| read_parent_link(reader, len, metadata.0, locator).ok())
                .and_then(|link| link.paths.first().and_then(|path| file_name(path)));
        }
    }
    info
}

/// What [`read_bat`] reads and checks.
struct Bat {
    image_len: u64,
    region: Range,
    metadata: Range,
    /// The log region of an image with a log to replay.
    log: Option<Range>,
    disk_size: u64,
    block_bytes: u64,
    chunk_ratio: u64,
    /// A differencing disk: block states and sector bitmap blocks count.
    differencing: bool,
}

/// How a payload block reads (in a disk without a parent, only `Zero` and
/// `Full` occur).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// `NOT_PRESENT` in a differencing disk: the parent's bytes.
    Parent,
    /// No data in the image that counts: zeros (`ZERO`, `UNDEFINED`,
    /// `UNMAPPED`, and `NOT_PRESENT` in a disk without a parent).
    Zero,
    /// `FULLY_PRESENT`: the image's bytes.
    Full,
    /// `PARTIALLY_PRESENT`: by the sector bitmap.
    Partial,
}

/// The BAT as [`read_bat`] read it.
struct BatTable {
    /// The MiB of the image each payload block starts at, or
    /// [`UNALLOCATED`] for blocks without data.
    blocks: Vec<u32>,
    /// How each payload block reads (differencing disks; empty otherwise).
    kinds: Vec<Kind>,
    /// The MiB of each chunk's sector bitmap block, or [`UNALLOCATED`]
    /// (differencing disks; empty otherwise).
    bitmaps: Vec<u32>,
}

fn block_outside() -> DiskError {
    invalid(crate::n_!("a disk image block lies outside the image"))
}

/// The payload blocks of the disk (and, for a differencing disk, their
/// states and the sector bitmap blocks). Every present block is checked to
/// lie inside the image, outside the header section and the regions; a
/// differencing disk's sector bitmap blocks too, and they must not overlap
/// each other or a payload block (writes in place would change them). A
/// differencing disk's BAT holds the sector bitmap entry of its last chunk
/// too (section 2.5).
fn read_bat<R: Read + Seek + ?Sized>(reader: &mut R, bat: &Bat) -> Result<BatTable, DiskError> {
    let payload = bat.disk_size.div_ceil(bat.block_bytes);
    if payload > MAX_BLOCKS {
        return Err(invalid(crate::n_!(
            "the disk image block table is too large"
        )));
    }
    // A sector bitmap entry follows every `chunk_ratio` payload entries.
    let chunks = payload.div_ceil(bat.chunk_ratio);
    let entries = match payload {
        0 => 0,
        _ if bat.differencing => chunks * (bat.chunk_ratio + 1),
        _ => payload + (payload - 1) / bat.chunk_ratio,
    };
    if entries * 8 > bat.region.1 {
        return Err(invalid(crate::n_!(
            "the VHDX block table is smaller than the disk"
        )));
    }
    let too_large = || invalid(crate::n_!("the disk image block table is too large"));
    let payload = usize::try_from(payload).map_err(|_| too_large())?;
    let mut reserved = vec![(0, HEADER_SECTION), span(bat.region), span(bat.metadata)];
    reserved.extend(bat.log.map(span));
    let mut table = BatTable {
        blocks: Vec::with_capacity(payload),
        kinds: Vec::with_capacity(if bat.differencing { payload } else { 0 }),
        bitmaps: Vec::with_capacity(if bat.differencing {
            usize::try_from(chunks).map_err(|_| too_large())?
        } else {
            0
        }),
    };
    // A block of the current chunk is partly present: its sector bitmap
    // block must be.
    let mut partial = false;
    let mut chunk = vec![0; TABLE_CHUNK];
    let mut index = 0_u64;
    let mut offset = bat.region.0;
    let end = bat.region.0 + entries * 8;
    while offset < end {
        let count = usize::try_from((end - offset).min(TABLE_CHUNK as u64)).unwrap_or(TABLE_CHUNK);
        let bytes = &mut chunk[..count];
        read_at(reader, bat.image_len, offset, bytes)?;
        offset += count as u64;
        for raw in bytes.as_chunks::<8>().0 {
            let entry = u64::from_le_bytes(*raw);
            let position = index;
            index += 1;
            if position % (bat.chunk_ratio + 1) == bat.chunk_ratio {
                // A sector bitmap block: only differencing disks use them.
                if bat.differencing {
                    let bitmap = bitmap_block(bat, &reserved, entry, partial)?;
                    table.bitmaps.push(bitmap);
                    partial = false;
                }
                continue;
            }
            if table.blocks.len() == payload {
                // Past the disk in the last chunk of a differencing disk.
                continue;
            }
            let block = table.blocks.len() as u64;
            let (megabyte, kind) = payload_block(bat, &reserved, block, entry)?;
            partial |= kind == Kind::Partial;
            table.blocks.push(megabyte);
            if bat.differencing {
                table.kinds.push(kind);
            }
        }
    }
    if bat.differencing {
        check_bitmaps_apart(bat, &table)?;
    }
    Ok(table)
}

/// The MiB of the sector bitmap block of BAT entry `entry` of a
/// differencing disk, or [`UNALLOCATED`]; `partial`: a payload block of its
/// chunk is partly present, so it must be there.
fn bitmap_block(
    bat: &Bat,
    reserved: &[(u64, u64)],
    entry: u64,
    partial: bool,
) -> Result<u32, DiskError> {
    match entry & 7 {
        SB_NOT_PRESENT if partial => Err(invalid(crate::n_!(
            "a partly present VHDX block has no sector bitmap"
        ))),
        SB_NOT_PRESENT => Ok(UNALLOCATED),
        SB_PRESENT => present_at(bat, reserved, entry >> 20, MIB),
        _ => Err(invalid(crate::n_!("the VHDX block table is damaged"))),
    }
}

/// The MiB `megabyte` of a block of `len` bytes, checked to lie inside the
/// image and outside the `reserved` areas.
fn present_at(
    bat: &Bat,
    reserved: &[(u64, u64)],
    megabyte: u64,
    len: u64,
) -> Result<u32, DiskError> {
    let range = megabyte
        .checked_mul(MIB)
        .and_then(|start| Some((start, start.checked_add(len)?)))
        .filter(|(_, end)| *end <= bat.image_len)
        .ok_or_else(block_outside)?;
    if reserved.iter().any(|area| super::overlaps(*area, range)) {
        return Err(invalid(crate::n_!(
            "a disk image block overlaps the image headers"
        )));
    }
    // Below the image size, so far below u32::MAX MiB (UNALLOCATED).
    u32::try_from(megabyte)
        .ok()
        .filter(|megabyte| *megabyte != UNALLOCATED)
        .ok_or_else(block_outside)
}

fn payload_block(
    bat: &Bat,
    reserved: &[(u64, u64)],
    block: u64,
    entry: u64,
) -> Result<(u32, Kind), DiskError> {
    let absent = if bat.differencing {
        Kind::Parent
    } else {
        Kind::Zero
    };
    let kind = match entry & 7 {
        NOT_PRESENT => return Ok((UNALLOCATED, absent)),
        // See the module documentation.
        UNDEFINED | ZERO | UNMAPPED => return Ok((UNALLOCATED, Kind::Zero)),
        FULLY_PRESENT => Kind::Full,
        PARTIALLY_PRESENT if bat.differencing => Kind::Partial,
        PARTIALLY_PRESENT => {
            return Err(invalid(crate::n_!(
                "a VHDX block is only partly present, which only differencing disks allow"
            )));
        }
        _ => return Err(invalid(crate::n_!("the VHDX block table is damaged"))),
    };
    let block_len = bat.block_bytes.min(bat.disk_size - block * bat.block_bytes);
    Ok((present_at(bat, reserved, entry >> 20, block_len)?, kind))
}

/// Checks that the sector bitmap blocks of a differencing disk overlap
/// neither each other nor a payload block.
fn check_bitmaps_apart(bat: &Bat, table: &BatTable) -> Result<(), DiskError> {
    let mut bitmaps: Vec<u32> = table
        .bitmaps
        .iter()
        .copied()
        .filter(|megabyte| *megabyte != UNALLOCATED)
        .collect();
    bitmaps.sort_unstable();
    let overlap = || {
        invalid(crate::n_!(
            "a VHDX sector bitmap block overlaps another block"
        ))
    };
    if bitmaps.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(overlap());
    }
    if bitmaps.is_empty() {
        return Ok(());
    }
    let block_mib = bat.block_bytes / MIB;
    for &megabyte in &table.blocks {
        if megabyte == UNALLOCATED {
            continue;
        }
        // The first bitmap block at or after the payload block's start.
        let start = u64::from(megabyte);
        let next = bitmaps.partition_point(|bitmap| u64::from(*bitmap) < start);
        if bitmaps
            .get(next)
            .is_some_and(|bitmap| u64::from(*bitmap) < start + block_mib)
        {
            return Err(overlap());
        }
    }
    Ok(())
}

/// VHDX images: the file type identifier at the start.
pub(super) struct VhdxContainer;

impl Container for VhdxContainer {
    fn kind(&self) -> &'static str {
        "archive/vhdx"
    }

    fn label(&self) -> &'static str {
        n_!("VHDX disk image")
    }

    fn suffixes(&self) -> &'static [&'static str] {
        &[".vhdx"]
    }

    fn probe(&self, probe: &ContainerProbe<'_>) -> bool {
        probe.head.starts_with(SIGNATURE)
    }

    fn open(&self, input: &mut ContainerInput<'_>) -> Result<Disk, DiskError> {
        open(input.image, input.len)
    }
}

#[cfg(test)]
#[path = "vhdx_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "vhdx_diff_tests.rs"]
mod diff_tests;

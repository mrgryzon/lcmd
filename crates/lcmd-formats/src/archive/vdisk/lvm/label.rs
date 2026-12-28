//! The on-disk headers of an LVM2 physical volume (lvm2 `lib/label/label.c`,
//! `lib/format_text/layout.h`): the label in one of the first four sectors,
//! the PV header that follows it, and the metadata areas whose circular
//! buffer holds the volume group's text metadata.
//!
//! - **Label** (32 bytes at the start of its sector): `LABELONE`, the number
//!   of its sector, a CRC of the rest of the sector from byte 20, the offset
//!   of the PV header in the sector (32) and the type `LVM2 001`.
//! - **PV header**: the PV UUID (32 characters), the device size in bytes,
//!   then two lists of `{offset, size}` areas (bytes from the PV start), each
//!   ending in an all-zero entry: the data areas (the first one starts the
//!   extents) and the metadata areas.
//! - **Metadata area**: a 512-byte header (CRC of bytes 4..512, the magic
//!   ` LVM2 x[5A%r0N*>`, version 1, the area's start and size, then raw
//!   locations `{offset, size, CRC, flags}`, the first being the committed
//!   metadata), followed by a circular buffer: text that reaches the end of
//!   the area continues after the header.
//!
//! CRCs are the reflected CRC-32 (polynomial `0xEDB88320`) seeded with
//! `0xf597a6cf` and not inverted at the end.
use std::io::SeekFrom;

use super::super::{DiskError, invalid, le32, le64};
use crate::vfs::ReadSeek;

/// The sector size of labels.
pub const SECTOR: u64 = 512;
/// [`SECTOR`] as an index into bytes.
const SECTOR_BYTES: usize = 512;
/// The sectors a label may lie in.
pub const LABEL_SECTORS: u64 = 4;
/// The magic of a metadata area header.
pub const MDA_MAGIC: &[u8; 16] = b" LVM2 x[5A%r0N*>";
/// Bytes of a metadata area header.
pub const MDA_HEADER: u64 = 512;
/// Most data or metadata areas read from a PV header.
pub const MAX_AREAS: usize = 8;
/// The seed of LVM's CRCs.
pub const INITIAL_CRC: u32 = 0xf597_a6cf;
/// Raw location flag: this metadata copy is to be ignored.
const RAW_LOCN_IGNORED: u32 = 1;

/// Refused: a damaged label or PV header.
pub const DAMAGED_LABEL: &str = crate::n_!("the LVM2 physical volume label is damaged");
/// Refused: a damaged metadata area.
pub const DAMAGED_AREA: &str = crate::n_!("the LVM2 metadata area is damaged");

/// LVM's CRC of `data` continued from `crc`.
pub fn crc(crc: u32, data: &[u8]) -> u32 {
    // crc32fast inverts before and after (zlib's convention).
    let mut hasher = crc32fast::Hasher::new_with_initial(!crc);
    hasher.update(data);
    !hasher.finalize()
}

/// Whether the volume starting with `head` holds an LVM2 label (in one of
/// its first four sectors): the probe of the volume manager (the CRC is
/// checked when the volume is opened).
pub fn is_lvm(head: &[u8]) -> bool {
    label_sector(head).is_some()
}

/// The sector of the label in `head` (one of the first [`LABEL_SECTORS`]).
fn label_sector(head: &[u8]) -> Option<usize> {
    (0..4_usize).find(|sector| {
        let at = sector * SECTOR_BYTES;
        head.get(at..at + 8) == Some(b"LABELONE") && head.get(at + 24..at + 32) == Some(b"LVM2 001")
    })
}

/// An area of a PV (bytes from its start; size 0: to the end of the PV).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Area {
    pub offset: u64,
    pub size: u64,
}

/// A checked label and PV header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PvHeader {
    /// The sector of the label.
    pub sector: u64,
    /// The PV UUID (32 characters, without dashes).
    pub uuid: String,
    pub device_size: u64,
    pub data: Vec<Area>,
    pub metadata: Vec<Area>,
}

/// Reads the label sectors of the PV `volume` of `len` bytes and checks the
/// label and its PV header.
pub fn read_header(volume: &mut dyn ReadSeek, len: u64) -> Result<PvHeader, DiskError> {
    let bytes = usize::try_from((LABEL_SECTORS * SECTOR).min(len)).unwrap_or(0);
    let mut head = vec![0; bytes];
    volume.seek(SeekFrom::Start(0))?;
    volume.read_exact(&mut head)?;
    parse_header(&head)
}

/// [`read_header`] on the first sectors `head`.
pub fn parse_header(head: &[u8]) -> Result<PvHeader, DiskError> {
    let damaged = || invalid(DAMAGED_LABEL);
    let sector = label_sector(head).ok_or_else(damaged)?;
    let at = sector * SECTOR_BYTES;
    let label = head.get(at..at + SECTOR_BYTES).ok_or_else(damaged)?;
    if le64(label, 8) != sector as u64 {
        return Err(damaged());
    }
    if crc(INITIAL_CRC, &label[20..]) != le32(label, 16) {
        return Err(damaged());
    }
    let offset = usize::try_from(le32(label, 20)).map_err(|_| damaged())?;
    // The PV header: UUID, size and two lists of 16-byte areas.
    if !(32..SECTOR_BYTES).contains(&offset) {
        return Err(damaged());
    }
    let header = &label[offset..];
    let uuid = header.get(..32).ok_or_else(damaged)?;
    if !uuid.iter().all(u8::is_ascii_alphanumeric) {
        return Err(damaged());
    }
    let uuid = String::from_utf8_lossy(uuid).into_owned();
    let device_size = le64(header.get(..40).ok_or_else(damaged)?, 32);
    let mut at = 40;
    let mut lists = [Vec::new(), Vec::new()];
    for list in &mut lists {
        loop {
            let entry = header.get(at..at + 16).ok_or_else(damaged)?;
            at += 16;
            let area = Area {
                offset: le64(entry, 0),
                size: le64(entry, 8),
            };
            if area.offset == 0 {
                break;
            }
            if list.len() >= MAX_AREAS {
                return Err(damaged());
            }
            list.push(area);
        }
    }
    let [data, metadata] = lists;
    Ok(PvHeader {
        sector: sector as u64,
        uuid,
        device_size,
        data,
        metadata,
    })
}

/// One copy of the metadata text found in a metadata area.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetadataText {
    /// The text (without its terminating NUL).
    pub text: Vec<u8>,
    /// Where the copy starts, in bytes from the PV start.
    pub at: u64,
}

/// The committed metadata text of the metadata area `area` of the PV
/// `volume` (`len` bytes): the header checked, the text read from the
/// circular buffer (wrapping after its end) and its CRC checked. `None` when
/// the area holds no metadata (a new or ignored area).
pub fn read_area(
    volume: &mut dyn ReadSeek,
    len: u64,
    area: Area,
    max_text: usize,
) -> Result<Option<MetadataText>, DiskError> {
    let damaged = || invalid(DAMAGED_AREA);
    let end = area.offset.checked_add(area.size).ok_or_else(damaged)?;
    if area.size <= MDA_HEADER || end > len {
        return Err(damaged());
    }
    let mut header = [0; 512];
    volume.seek(SeekFrom::Start(area.offset))?;
    volume.read_exact(&mut header)?;
    if &header[4..20] != MDA_MAGIC
        || le32(&header, 20) != 1
        || crc(INITIAL_CRC, &header[4..]) != le32(&header, 0)
        || le64(&header, 24) != area.offset
        || le64(&header, 32) != area.size
    {
        return Err(damaged());
    }
    let offset = le64(&header, 40);
    let size = le64(&header, 48);
    let checksum = le32(&header, 56);
    let flags = le32(&header, 60);
    if offset == 0 || size == 0 || flags & RAW_LOCN_IGNORED != 0 {
        return Ok(None);
    }
    let ring = area.size - MDA_HEADER;
    if offset < MDA_HEADER || offset >= area.size || size > ring || size > max_text as u64 {
        return Err(damaged());
    }
    let size = usize::try_from(size).map_err(|_| damaged())?;
    let mut text = vec![0; size];
    // Up to the end of the area, then after the header.
    let first = usize::try_from((area.size - offset).min(size as u64)).map_err(|_| damaged())?;
    volume.seek(SeekFrom::Start(area.offset + offset))?;
    volume.read_exact(&mut text[..first])?;
    if first < size {
        volume.seek(SeekFrom::Start(area.offset + MDA_HEADER))?;
        volume.read_exact(&mut text[first..])?;
    }
    if crc(INITIAL_CRC, &text) != checksum {
        return Err(damaged());
    }
    while text.last() == Some(&0) {
        text.pop();
    }
    Ok(Some(MetadataText {
        text,
        at: area.offset + offset,
    }))
}

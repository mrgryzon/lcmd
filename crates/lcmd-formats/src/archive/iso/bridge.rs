//! UDF bridge discs whose ISO 9660 tree is only a stub.
//!
//! A UDF bridge disc has both an ISO 9660 and a UDF file system over the same
//! data. On most DVDs both describe the same files, and lcmd reads the ISO 9660
//! one with its own parser (it works on any reader, also remote files and images
//! inside archives). Some discs only put a placeholder into the ISO 9660 tree:
//! Windows installation images have a single `README.TXT` there ("This disc
//! contains a UDF file system and requires an operating system that supports
//! the ISO-13346 UDF file system specification"), and the real files, some
//! larger than the 4 GiB an ISO 9660 extent can hold, only in UDF.
//!
//! [`is_stub`] tells such discs apart by the root folders of the ISO 9660
//! trees (the primary one and Joliet's, if there is one): each must hold no
//! folder, at most [`MAX_STUB_FILES`] files, and these files together at most
//! [`MAX_STUB_BYTES`] and less than a sixteenth of the image. A real bridge
//! disc has folders or files that make up much of the image; a placeholder
//! has neither. The check reads at most the two volume descriptors and one
//! sector of each root folder, all bounds-checked against the image; anything
//! malformed counts as "not a stub", so the ISO 9660 reader reports it as
//! before.
use std::io::{self, Read, Seek, SeekFrom};

use super::{
    DESCRIPTOR_START, FLAG_DIRECTORY, SECTOR, SECTOR_BYTES, STANDARD_ID, TYPE_PRIMARY,
    TYPE_SUPPLEMENTARY, TYPE_TERMINATOR, is_joliet, parse_record, root_extent, u16_le,
};

/// Most files the ISO 9660 root folder of a stub holds.
pub const MAX_STUB_FILES: usize = 4;
/// Most bytes the files of a stub's root folder hold together.
pub const MAX_STUB_BYTES: u64 = 64 * 1024;
/// The files of a stub's root folder hold less than the image size divided by this.
pub const STUB_IMAGE_RATIO: u64 = 16;

/// Whether the ISO 9660 trees of the image in `reader` (`size` bytes, with the
/// volume descriptors `descriptors`, see [`super::descriptor_ids`]) are only a
/// stub (see the module documentation). Meant for UDF bridges (both
/// [`super::classify`] says ISO 9660 and [`super::has_udf`]); `false` for images
/// without a readable primary volume descriptor.
///
/// # Errors
/// Reading the image failed.
pub fn is_stub<R: Read + Seek + ?Sized>(
    reader: &mut R,
    size: u64,
    descriptors: &[[u8; 6]],
) -> io::Result<bool> {
    let mut sector = vec![0; SECTOR_BYTES];
    let mut primary = false;
    let mut joliet = false;
    for (index, id) in descriptors
        .iter()
        .enumerate()
        .take_while(|(_, id)| &id[1..] == STANDARD_ID && id[0] != TYPE_TERMINATOR)
    {
        let wanted = match id[0] {
            TYPE_PRIMARY => !primary,
            TYPE_SUPPLEMENTARY => !joliet,
            _ => false,
        };
        if !wanted {
            continue;
        }
        let offset = (DESCRIPTOR_START + index as u64) * SECTOR;
        if !read_inside(reader, size, offset, &mut sector)? {
            return Ok(false);
        }
        if id[0] == TYPE_SUPPLEMENTARY {
            if !is_joliet(&sector) {
                continue;
            }
            joliet = true;
        } else {
            primary = true;
        }
        if u16_le(&sector, 128) != 2048 || !stub_root(reader, size, &sector)? {
            return Ok(false);
        }
    }
    Ok(primary)
}

/// Reads `buffer.len()` bytes at `offset` when they lie inside the image;
/// `false` when they do not.
fn read_inside<R: Read + Seek + ?Sized>(
    reader: &mut R,
    size: u64,
    offset: u64,
    buffer: &mut [u8],
) -> io::Result<bool> {
    let inside = offset
        .checked_add(buffer.len() as u64)
        .is_some_and(|end| end <= size);
    if inside {
        reader.seek(SeekFrom::Start(offset))?;
        reader.read_exact(buffer)?;
    }
    Ok(inside)
}

/// Whether the root folder of the volume descriptor `descriptor` looks like a
/// stub: one sector at most, no folders, few and small files.
fn stub_root<R: Read + Seek + ?Sized>(
    reader: &mut R,
    size: u64,
    descriptor: &[u8],
) -> io::Result<bool> {
    let Ok(root) = root_extent(descriptor) else {
        return Ok(false);
    };
    // The `.` and `..` records alone take 68 bytes; a stub's root fits one sector.
    let Ok(len) = usize::try_from(root.len) else {
        return Ok(false);
    };
    if !(68..=SECTOR_BYTES).contains(&len) {
        return Ok(false);
    }
    let mut records = vec![0; len];
    if !read_inside(reader, size, root.start, &mut records)? {
        return Ok(false);
    }
    let mut files = 0_usize;
    let mut bytes = 0_u64;
    let mut at = 0;
    while at < records.len() {
        let length = usize::from(records[at]);
        if length == 0 {
            // Padding up to the end of the (only) sector.
            break;
        }
        let Ok(record) = parse_record(&records[at..]) else {
            return Ok(false);
        };
        at += length;
        if matches!(record.identifier, [0 | 1]) {
            continue;
        }
        if record.flags & FLAG_DIRECTORY != 0 {
            return Ok(false);
        }
        files += 1;
        bytes = bytes.saturating_add(record.data_len);
        if files > MAX_STUB_FILES || bytes > MAX_STUB_BYTES {
            return Ok(false);
        }
    }
    Ok(bytes.saturating_mul(STUB_IMAGE_RATIO) < size)
}

#[cfg(test)]
#[path = "bridge_tests.rs"]
mod tests;

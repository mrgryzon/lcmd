//! Self-extracting archives: a program (a Windows PE `.exe` or a Linux ELF
//! binary) with a 7z, RAR or ZIP archive after it, as 7-Zip's `-sfx`
//! modules, `WinRAR`, `rar a -sfx` and `zip -A` with `unzipsfx` make them, or
//! with a `SquashFS` image after it (an `AppImage` of type 2).
//!
//! [`scan`] recognises the archive by content, in bounded memory and time:
//!
//! - Only files that start like a program ([`is_program`]: `MZ` or
//!   `\x7fELF`) are looked at.
//! - `SquashFS`: the superblock right where the ELF file ends by its headers
//!   ([`elf_ends`]: that is where an `AppImage` has its image), else in the
//!   range searched for 7z and RAR (with the image inside the file).
//! - ZIP: the end of central directory record in the last 64 KiB (as
//!   [`super::ZipFormat`] finds it), whose central directory must start with
//!   its signature where the record says, counting the program before it
//!   (offsets made relative to the archive or to the whole file both work).
//! - 7z and RAR: their signature anywhere in the first [`SCAN_LIMIT`] bytes
//!   (unrar looks no further either), read in [`CHUNK`]-byte pieces. A
//!   signature counts only with a valid header after it: the 7z start header
//!   with its CRC-32, the RAR 4 main header with its CRC-16, the RAR 5 main
//!   (or encryption) header with its CRC-32, so the signature bytes that the
//!   extraction program itself holds are passed over.
//!
//! Detection is the only place that reads the payload: listing and reading go
//! through the formats' usual paths (7-Zip with an explicit archive type for
//! 7z and RAR, the `zip` crate for ZIP), which find the archive after the
//! program themselves.
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use super::seven_zip_format::SEVEN_ZIP_MAGIC;
use super::squashfs::{SUPERBLOCK_LEN, is_squashfs};

/// How far into the file an archive signature is looked for: 4 MiB, the
/// limit of unrar (`MAXSFXSIZE`); the extraction programs of 7-Zip and
/// `WinRAR` are a few hundred KiB.
pub const SCAN_LIMIT: u64 = 4 * 1024 * 1024;
/// How many bytes are read at once while scanning.
const CHUNK: usize = 64 * 1024;
/// How many bytes after a signature are kept to check the header that
/// follows it (the largest header checked fits).
const LOOKAHEAD: usize = 512;
/// How many bytes at the end are searched for the ZIP end record: the record
/// (22 bytes) and the longest comment.
const ZIP_TAIL: u64 = 22 + 0xFFFF;

const RAR4_MAGIC: &[u8] = b"Rar!\x1a\x07\x00";
const RAR5_MAGIC: &[u8] = b"Rar!\x1a\x07\x01\x00";
/// What both RAR signatures and the 7z signature are recognised by while
/// scanning (their common first bytes are checked fully afterwards).
const RAR_PREFIX: &[u8] = b"Rar!\x1a\x07";

/// The archive a self-extracting program holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Payload {
    /// A 7z archive whose signature is at `offset`.
    SevenZip { offset: u64 },
    /// A RAR archive whose signature is at `offset` (`rar5`: RAR 5 format).
    Rar { offset: u64, rar5: bool },
    /// A ZIP archive (its central directory is found from the end).
    Zip,
    /// A `SquashFS` image that starts at `offset` (an `AppImage`).
    SquashFs { offset: u64 },
    /// An `AppImage` of type 2 whose image cannot be read.
    AppImage(UnreadableImage),
}

/// What an `AppImage` without a `SquashFS` image holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnreadableImage {
    /// A `DwarFS` image, as some tools make them.
    DwarFs,
    /// Nothing recognised.
    Unknown,
}

impl UnreadableImage {
    /// Why the `AppImage` cannot be browsed (a message id).
    pub fn message(self) -> &'static str {
        match self {
            // Translators: DwarFS is the name of a file system.
            Self::DwarFs => crate::n_!(
                "this AppImage holds a DwarFS image, which is not supported (only SquashFS is)"
            ),
            Self::Unknown => crate::n_!("no SquashFS image was found in this AppImage"),
        }
    }
}

impl Payload {
    /// The archive type 7-Zip gets for the payload (`-t<type>`): with an
    /// explicit type it reads the archive after the program instead of
    /// listing the program's own sections. `None` for what 7-Zip is not asked
    /// to read.
    pub fn seven_zip_type(self) -> Option<&'static str> {
        Some(match self {
            Self::SevenZip { .. } => "7z",
            Self::Rar { rar5: false, .. } => "rar",
            Self::Rar { rar5: true, .. } => "rar5",
            Self::Zip => "zip",
            // Read here, never by 7-Zip.
            Self::SquashFs { .. } | Self::AppImage(_) => return None,
        })
    }
}

/// Whether `magic` (the first bytes of a file) starts like a program: a DOS
/// or Windows PE executable (`MZ`) or an ELF binary.
pub fn is_program(magic: &[u8]) -> bool {
    magic.starts_with(b"MZ") || magic.starts_with(b"\x7fELF")
}

/// The archive inside the self-extracting program `reader` (`size` bytes),
/// if it is one. `None` for files that do not start like a program
/// ([`is_program`]) and programs without a recognised archive.
///
/// # Errors
///
/// Reading or seeking failed.
pub fn scan<R: Read + Seek + ?Sized>(reader: &mut R, size: u64) -> io::Result<Option<Payload>> {
    let mut header = [0; ELF_HEADER];
    reader.seek(SeekFrom::Start(0))?;
    let filled = fill(reader, &mut header)?;
    let header = &header[..filled];
    if !is_program(header) {
        return Ok(None);
    }
    let mut dwarfs = false;
    for offset in elf_ends(reader, header, size)? {
        let mut start = [0; SUPERBLOCK_LEN];
        reader.seek(SeekFrom::Start(offset))?;
        let filled = fill(reader, &mut start)?;
        if is_squashfs(&start[..filled]) {
            return Ok(Some(Payload::SquashFs { offset }));
        }
        dwarfs |= start.starts_with(b"DWARFS");
    }
    if zip_payload(reader, size)? {
        return Ok(Some(Payload::Zip));
    }
    if let Some(found) = signature_payload(reader, size)? {
        return Ok(Some(found));
    }
    Ok(is_appimage(header).then_some(Payload::AppImage(if dwarfs {
        UnreadableImage::DwarFs
    } else {
        UnreadableImage::Unknown
    })))
}

/// Length of the ELF header of a 64-bit program (that of 32-bit ones is
/// shorter).
const ELF_HEADER: usize = 64;
/// Most section or program headers looked at.
const MAX_ELF_HEADERS: u64 = 4096;

/// Whether `header` is that of an `AppImage` of type 2: an ELF file with
/// `AI\x02` in the padding of its identification.
fn is_appimage(header: &[u8]) -> bool {
    header.starts_with(b"\x7fELF") && header.get(8..11) == Some(b"AI\x02")
}

/// Where the ELF file with the header `header` may end, by its headers: after
/// the last of its sections, segments and header tables, and after its
/// section header table (where the `AppImage` tools look). Only places inside
/// the `size` bytes of the file, at most two; none for other files and
/// damaged headers.
fn elf_ends<R: Read + Seek + ?Sized>(
    reader: &mut R,
    header: &[u8],
    size: u64,
) -> io::Result<Vec<u64>> {
    if header.len() < ELF_HEADER || !header.starts_with(b"\x7fELF") {
        return Ok(Vec::new());
    }
    let (wide, little) = match (header[4], header[5]) {
        (class @ 1..=2, order @ 1..=2) => (class == 2, order == 1),
        _ => return Ok(Vec::new()),
    };
    // A field of `width` bytes at `at` (0 past the end).
    let field = |bytes: &[u8], at: usize, width: usize| -> u64 {
        let Some(bytes) = bytes.get(at..at + width) else {
            return 0;
        };
        let add = |value: u64, byte: &u8| (value << 8) | u64::from(*byte);
        if little {
            bytes.iter().rev().fold(0, add)
        } else {
            bytes.iter().fold(0, add)
        }
    };
    let pick = |narrow: usize, broad: usize| if wide { broad } else { narrow };
    let word = pick(4, 8);
    // (table, entry size, entries, offset field, size field) of the program
    // and section headers.
    let tables = [
        (
            field(header, pick(28, 32), word),
            field(header, pick(42, 54), 2),
            field(header, pick(44, 56), 2),
            pick(4, 8),
            pick(16, 32),
        ),
        (
            field(header, pick(32, 40), word),
            field(header, pick(46, 58), 2),
            field(header, pick(48, 60), 2),
            pick(16, 24),
            pick(20, 32),
        ),
    ];
    let mut end = 0;
    let mut sections_end = 0;
    for (index, (at, width, count, offset_at, size_at)) in tables.into_iter().enumerate() {
        let sections = index == 1;
        let Some(table_end) = at.checked_add(width * count).filter(|end| *end <= size) else {
            continue;
        };
        if at == 0 || count == 0 || count > MAX_ELF_HEADERS || !(32..=128).contains(&width) {
            continue;
        }
        end = end.max(table_end);
        if sections {
            sections_end = table_end;
        }
        // At most 128 * MAX_ELF_HEADERS bytes.
        let mut table = vec![0; usize::try_from(width * count).unwrap_or(0)];
        reader.seek(SeekFrom::Start(at))?;
        let filled = fill(reader, &mut table)?;
        for entry in table[..filled].chunks_exact(usize::try_from(width).unwrap_or(usize::MAX)) {
            // SHT_NOBITS: the section takes no room in the file.
            if sections && field(entry, 4, 4) == 8 {
                continue;
            }
            if let Some(entry_end) = field(entry, offset_at, word)
                .checked_add(field(entry, size_at, word))
                .filter(|end| *end <= size)
            {
                end = end.max(entry_end);
            }
        }
    }
    let mut ends = vec![end, sections_end];
    ends.dedup();
    ends.retain(|end| *end > 0 && *end < size);
    Ok(ends)
}

/// [`scan`] of the local file `path`; `None` also when it cannot be read.
pub fn scan_file(path: &Path) -> Option<Payload> {
    let mut file = File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() {
        return None;
    }
    scan(&mut file, metadata.len()).ok().flatten()
}

/// The archive type switch 7-Zip gets for the local file `path` when it is
/// a self-extracting archive (`-t7z`, `-trar`, `-trar5`, `-tzip`; see
/// [`Payload::seven_zip_type`]), so it reads the archive after the program
/// rather than the program's own sections. `None` for other files (only
/// their first bytes are read).
pub fn seven_zip_type_switch(path: &Path) -> Option<String> {
    let mut magic = [0; 4];
    let read = File::open(path)
        .and_then(|mut file| fill(&mut file, &mut magic))
        .ok()?;
    if !is_program(&magic[..read]) {
        return None;
    }
    scan_file(path)
        .and_then(Payload::seven_zip_type)
        .map(|kind| format!("-t{kind}"))
}

/// Reads until `buffer` is full or the input ends; how many bytes were read.
fn fill<R: Read + ?Sized>(reader: &mut R, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match reader.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    let field = bytes.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes(field.try_into().ok()?))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    let field = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(field.try_into().ok()?))
}

fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    let field = bytes.get(at..at.checked_add(8)?)?;
    Some(u64::from_le_bytes(field.try_into().ok()?))
}

/// Whether a ZIP archive ends the file after a program: an end of central
/// directory record that ends the file (with its comment) and a central
/// directory signature where the record puts it.
fn zip_payload<R: Read + Seek + ?Sized>(reader: &mut R, size: u64) -> io::Result<bool> {
    let tail_len = size.min(ZIP_TAIL);
    let tail_start = size - tail_len;
    reader.seek(SeekFrom::Start(tail_start))?;
    // At most 64 KiB + 21 bytes (a constant, not a size from the file).
    let mut tail = vec![0; usize::try_from(tail_len).unwrap_or(0)];
    let filled = fill(reader, &mut tail)?;
    tail.truncate(filled);
    let Some(position) = (0..tail.len().saturating_sub(21)).rev().find(|&at| {
        tail.get(at..at + 4) == Some(b"PK\x05\x06")
            && u16_at(&tail, at + 20)
                .is_some_and(|comment| at + 22 + usize::from(comment) == tail.len())
    }) else {
        return Ok(false);
    };
    let record = &tail[position..];
    let (Some(entries), Some(directory_size), Some(directory_offset)) =
        (u16_at(record, 10), u32_at(record, 12), u32_at(record, 16))
    else {
        return Ok(false);
    };
    if entries == 0 {
        return Ok(false);
    }
    let end = tail_start + position as u64;
    if directory_offset == u32::MAX || directory_size == u32::MAX || entries == u16::MAX {
        // ZIP64: the locator that must come right before the record.
        if end < 20 {
            return Ok(false);
        }
        reader.seek(SeekFrom::Start(end - 20))?;
        let mut locator = [0; 4];
        return Ok(fill(reader, &mut locator)? == 4 && &locator == b"PK\x06\x07");
    }
    // Where the central directory starts: right before the end record. The
    // program before the archive is what the offset leaves unexplained.
    let Some(start) = end.checked_sub(u64::from(directory_size)) else {
        return Ok(false);
    };
    if start < u64::from(directory_offset) {
        return Ok(false);
    }
    reader.seek(SeekFrom::Start(start))?;
    let mut signature = [0; 4];
    Ok(fill(reader, &mut signature)? == 4 && &signature == b"PK\x01\x02")
}

/// The first 7z or RAR archive or `SquashFS` image (by a valid header) that
/// starts in the first [`SCAN_LIMIT`] bytes.
fn signature_payload<R: Read + Seek + ?Sized>(
    reader: &mut R,
    size: u64,
) -> io::Result<Option<Payload>> {
    let limit = size.min(SCAN_LIMIT);
    let mut window = vec![0; CHUNK + LOOKAHEAD];
    let mut at = 0_u64;
    while at < limit {
        reader.seek(SeekFrom::Start(at))?;
        let filled = fill(reader, &mut window)?;
        let window = &window[..filled];
        // Signatures starting in this chunk (and before the limit).
        let starts = usize::try_from((limit - at).min(CHUNK as u64)).unwrap_or(CHUNK);
        for start in 0..starts.min(filled) {
            let rest = &window[start..];
            let offset = at + start as u64;
            if rest.starts_with(SEVEN_ZIP_MAGIC) {
                if seven_zip_header(rest, offset, size) {
                    return Ok(Some(Payload::SevenZip { offset }));
                }
            } else if rest.starts_with(b"hsqs") {
                if squashfs_header(rest, offset, size) {
                    return Ok(Some(Payload::SquashFs { offset }));
                }
            } else if rest.starts_with(RAR_PREFIX) {
                if rest.starts_with(RAR5_MAGIC) && rar5_header(&rest[RAR5_MAGIC.len()..]) {
                    return Ok(Some(Payload::Rar { offset, rar5: true }));
                }
                if rest.starts_with(RAR4_MAGIC) && rar4_header(&rest[RAR4_MAGIC.len()..]) {
                    return Ok(Some(Payload::Rar {
                        offset,
                        rar5: false,
                    }));
                }
            }
        }
        if filled < window.len() {
            break;
        }
        at += CHUNK as u64;
    }
    Ok(None)
}

/// Whether `bytes` (from a `SquashFS` magic at `offset` in a file of `size`
/// bytes) hold a superblock of version 4 whose image lies inside the file.
fn squashfs_header(bytes: &[u8], offset: u64, size: u64) -> bool {
    is_squashfs(bytes)
        && u16_at(bytes, 28) == Some(4)
        && u64_at(bytes, 40)
            .filter(|len| *len > SUPERBLOCK_LEN as u64)
            .and_then(|len| offset.checked_add(len))
            .is_some_and(|end| end <= size)
}

/// Whether `bytes` (from a 7z signature at `offset` in a file of `size`
/// bytes) hold a valid start header: its CRC-32 matches and the header it
/// points to lies inside the file.
fn seven_zip_header(bytes: &[u8], offset: u64, size: u64) -> bool {
    let (Some(crc), Some(fields), Some(next_offset), Some(next_size)) = (
        u32_at(bytes, 8),
        bytes.get(12..32),
        u64_at(bytes, 12),
        u64_at(bytes, 20),
    ) else {
        return false;
    };
    crc32fast::hash(fields) == crc
        && next_size > 0
        && offset
            .checked_add(32)
            .and_then(|end| end.checked_add(next_offset))
            .and_then(|end| end.checked_add(next_size))
            .is_some_and(|end| end <= size)
}

/// Whether `bytes` (after a RAR 4 signature) start with a valid main archive
/// header: type 0x73, a plausible size and a matching CRC-16 (the low half
/// of the CRC-32 of the header after its CRC field).
fn rar4_header(bytes: &[u8]) -> bool {
    let (Some(crc), Some(&kind), Some(size)) = (u16_at(bytes, 0), bytes.get(2), u16_at(bytes, 5))
    else {
        return false;
    };
    let size = usize::from(size);
    if kind != 0x73 || size < 7 {
        return false;
    }
    bytes
        .get(2..size)
        .is_some_and(|header| (crc32fast::hash(header) & 0xFFFF) as u16 == crc)
}

/// A RAR 5 variable-length integer at the start of `bytes` (at most three
/// bytes here: header sizes checked are small) and its length.
fn vint(bytes: &[u8]) -> Option<(u64, usize)> {
    let mut value = 0_u64;
    for (index, &byte) in bytes.iter().take(3).enumerate() {
        value |= u64::from(byte & 0x7F) << (7 * index);
        if byte & 0x80 == 0 {
            return Some((value, index + 1));
        }
    }
    None
}

/// Whether `bytes` (after a RAR 5 signature) start with a valid main archive
/// header (type 1) or archive encryption header (type 4): a header CRC-32
/// over its size and contents.
fn rar5_header(bytes: &[u8]) -> bool {
    let Some(crc) = u32_at(bytes, 0) else {
        return false;
    };
    let Some(rest) = bytes.get(4..) else {
        return false;
    };
    let Some((size, size_len)) = vint(rest) else {
        return false;
    };
    let Some(end) = usize::try_from(size)
        .ok()
        .and_then(|size| size.checked_add(size_len))
    else {
        return false;
    };
    let (Some(header), Some((kind, _))) = (rest.get(..end), rest.get(size_len..).and_then(vint))
    else {
        return false;
    };
    size > 0 && matches!(kind, 1 | 4) && crc32fast::hash(header) == crc
}

#[cfg(test)]
#[path = "sfx_tests.rs"]
mod tests;

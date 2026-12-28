//! PE/COFF (Windows `.exe`, `.dll`, `.sys`, EFI applications): the COFF and
//! optional headers (machine, PE32/PE32+, subsystem, DLL flag, link time,
//! linker version), the section table (to map RVAs to file offsets), the
//! import directory (DLL names), the CLR header (.NET runtime version) and
//! the version resource (`VS_VERSIONINFO` → `StringFileInfo`).
//!
//! Bounds: at most [`MAX_SECTIONS`] sections and [`MAX_ENTRIES`] import
//! descriptors; the resource walk follows fixed levels (type → name →
//! language → data) with [`MAX_ENTRIES`] entries per directory, so a
//! self-referencing directory ends at the third level; the version resource
//! is read with a cap of [`MAX_VERSION_BYTES`] and its blocks are walked by
//! their declared lengths clamped to the parent, at most [`MAX_BLOCKS`] of
//! them; strings are capped at [`MAX_UTF16_UNITS`] code units.

use std::time::{SystemTime, UNIX_EPOCH};

use crate::i18n::{Fill, gettext};
use crate::n_;

use super::{MAX_ENTRIES, MAX_LISTED, NameList, Reader, c_string, push_static};
use crate::metadata::{MetadataDateTime, MetadataGroup, MetadataValue, clean_text, le_u16, le_u32};

const MAX_SECTIONS: usize = 256;
const MAX_VERSION_BYTES: u64 = 64 * 1024;
const MAX_BLOCKS: usize = 1024;
const MAX_UTF16_UNITS: usize = 512;
const IMAGE_FILE_DLL: u16 = 0x2000;
const RT_VERSION: u32 = 16;
/// 1990-01-01: earlier link times are not real dates.
const PLAUSIBLE_SINCE: u32 = 631_152_000;

/// `MZ` with a DOS header that points at a `PE\0\0` signature (or past the
/// detection header, checked again when parsing).
pub(super) fn detect(header: &[u8]) -> bool {
    if !header.starts_with(b"MZ") {
        return false;
    }
    let Some(lfanew) = le_u32(header, 0x3C) else {
        return false;
    };
    match usize::try_from(lfanew)
        .ok()
        .and_then(|at| header.get(at..at.checked_add(4)?))
    {
        Some(signature) => signature == b"PE\0\0",
        // Beyond the detection header: binary DOS headers have NUL bytes.
        None => lfanew >= 0x40 && header.len() >= 0x40 && header[..0x40].contains(&0),
    }
}

#[derive(Clone, Copy)]
struct PeSection {
    virtual_address: u32,
    virtual_size: u32,
    raw_size: u32,
    raw_pointer: u32,
}

struct Image {
    sections: Vec<PeSection>,
    headers_size: u32,
}

impl Image {
    /// The file offset of an RVA, when it lies in a section's file data or
    /// in the headers.
    fn offset(&self, rva: u32) -> Option<u64> {
        if rva < self.headers_size {
            return Some(rva.into());
        }
        self.sections.iter().find_map(|section| {
            let delta = rva.checked_sub(section.virtual_address)?;
            let span = if section.virtual_size == 0 {
                section.raw_size
            } else {
                section.virtual_size.min(section.raw_size)
            };
            (delta < span).then(|| u64::from(section.raw_pointer) + u64::from(delta))
        })
    }
}

pub(super) fn extract(reader: &mut Reader<'_, '_>, extension: &str) -> Option<Vec<MetadataGroup>> {
    let dos = reader.read(0, 0x40)?;
    let lfanew = u64::from(le_u32(&dos, 0x3C)?);
    let head = reader.read(lfanew, 24)?;
    if head.get(..4) != Some(b"PE\0\0") || head.len() < 24 {
        return None;
    }
    let mut general = MetadataGroup::new(n_!("General"));
    let machine = le_u16(&head, 4)?;
    let section_count = le_u16(&head, 6)?;
    let timestamp = le_u32(&head, 8)?;
    let optional_size = le_u16(&head, 20)?;
    let characteristics = le_u16(&head, 22)?;
    let optional_at = lfanew.checked_add(24)?;
    let optional = reader
        .read(optional_at, optional_size.into())
        .unwrap_or_default();
    let magic = le_u16(&optional, 0);
    let wide = magic == Some(0x20b);
    let format = match magic {
        Some(0x10b) => "PE32",
        Some(0x20b) => "PE32+",
        _ => "PE",
    };
    push_static(&mut general, "executable.format", n_!("Format"), format);
    let subsystem = le_u16(&optional, 68);
    let dll = characteristics & IMAGE_FILE_DLL != 0;
    let kind = if dll {
        n_!("Dynamic-link library (DLL)")
    } else if subsystem == Some(1) && extension == "sys" {
        n_!("Driver")
    } else {
        n_!("Executable")
    };
    push_static(&mut general, "executable.type", n_!("Type"), kind);
    match pe_machine(machine) {
        Some(name) => push_static(
            &mut general,
            "executable.architecture",
            n_!("Architecture"),
            name,
        ),
        None => general.push_text(
            "executable.architecture",
            n_!("Architecture"),
            // Translators: {code} is a hexadecimal machine code such as 0x01c4.
            &gettext("Unknown ({code})").fill(&[("code", &format!("0x{machine:04x}"))]),
        ),
    }
    if let Some(name) = subsystem.and_then(subsystem_name) {
        push_static(&mut general, "executable.subsystem", n_!("Subsystem"), name);
    }
    if timestamp != 0 {
        general.push(
            "executable.timestamp",
            n_!("Link time"),
            link_time(timestamp, SystemTime::now()),
        );
    }
    if let (Some(&major), Some(&minor)) = (optional.get(2), optional.get(3)) {
        general.push_text(
            "executable.linker_version",
            n_!("Linker version"),
            &format!("{major}.{minor:02}"),
        );
    }

    let (dirs_at, count_at) = if wide { (112, 108) } else { (96, 92) };
    let dir_count = le_u32(&optional, count_at).unwrap_or(0).min(16);
    let directory = |index: u32| -> Option<(u32, u32)> {
        if index >= dir_count {
            return None;
        }
        let at = dirs_at + 8 * usize::try_from(index).ok()?;
        let rva = le_u32(&optional, at)?;
        let size = le_u32(&optional, at + 4)?;
        (rva != 0).then_some((rva, size))
    };
    let image = Image {
        sections: sections(reader, optional_at, optional_size, section_count),
        headers_size: le_u32(&optional, 60).unwrap_or(0),
    };
    if let Some((rva, _)) = directory(14) {
        let runtime = clr_version(reader, &image, rva)
            .map_or_else(|| ".NET".to_owned(), |version| format!(".NET ({version})"));
        general.push_text("executable.runtime", n_!("Runtime"), &runtime);
    }

    let mut linking = MetadataGroup::new(n_!("Linking"));
    if let Some((rva, size)) = directory(1) {
        imports(reader, &image, rva, size).push_to(
            &mut linking,
            "executable.libraries",
            n_!("Imported DLLs"),
        );
    }
    let mut version = MetadataGroup::new(n_!("Version"));
    if let Some((rva, _)) = directory(2)
        && let Some(info) = version_resource(reader, &image, rva)
    {
        version_fields(&info, &mut version);
    }
    Some(vec![general, linking, version])
}

fn sections(
    reader: &mut Reader<'_, '_>,
    optional_at: u64,
    optional_size: u16,
    count: u16,
) -> Vec<PeSection> {
    let Some(table_at) = optional_at.checked_add(optional_size.into()) else {
        return Vec::new();
    };
    let count = usize::from(count).min(MAX_SECTIONS);
    let Some(table) = reader.read(table_at, 40 * count as u64) else {
        return Vec::new();
    };
    table
        .as_chunks::<40>()
        .0
        .iter()
        .filter_map(|entry| {
            Some(PeSection {
                virtual_size: le_u32(entry, 8)?,
                virtual_address: le_u32(entry, 12)?,
                raw_size: le_u32(entry, 16)?,
                raw_pointer: le_u32(entry, 20)?,
            })
        })
        .collect()
}

fn imports(reader: &mut Reader<'_, '_>, image: &Image, rva: u32, size: u32) -> NameList {
    let mut list = NameList::default();
    let Some(offset) = image.offset(rva) else {
        return list;
    };
    // The table ends with an all-zero descriptor; the declared size is often
    // wrong, so it only bounds the read together with MAX_ENTRIES.
    let max = (MAX_ENTRIES as u64 * 20).min(u64::from(size).max(20 * MAX_LISTED as u64));
    let Some(table) = reader.read(offset, max) else {
        return list;
    };
    for descriptor in table.as_chunks::<20>().0 {
        if descriptor.iter().all(|&byte| byte == 0) {
            break;
        }
        let name_rva = le_u32(descriptor, 12).unwrap_or(0);
        list.add(|| {
            let at = image.offset(name_rva)?;
            Some(c_string(&reader.read(at, 256)?))
        });
    }
    list
}

/// The runtime version string of the CLR metadata root ("v4.0.30319").
fn clr_version(reader: &mut Reader<'_, '_>, image: &Image, rva: u32) -> Option<String> {
    let header = reader.read(image.offset(rva)?, 72)?;
    let metadata_rva = le_u32(&header, 8)?;
    let root = reader.read(image.offset(metadata_rva)?, 16 + 256)?;
    if le_u32(&root, 0)? != 0x424A_5342 {
        return None;
    }
    let length = usize::try_from(le_u32(&root, 12)?).ok()?.min(255);
    let text = c_string(root.get(16..16_usize.checked_add(length)?)?);
    (!text.is_empty()).then_some(text)
}

/// The data of the first `RT_VERSION` resource: type → name → language.
fn version_resource(reader: &mut Reader<'_, '_>, image: &Image, rva: u32) -> Option<Vec<u8>> {
    let base = image.offset(rva)?;
    let mut entry = resource_entry(reader, base, 0, Some(RT_VERSION))?;
    for _ in 0..2 {
        // Name, then language: the first entry, which must be a directory.
        let subdir = entry.checked_sub(0x8000_0000)?;
        entry = resource_entry(reader, base, subdir, None)?;
    }
    // The data entry: a leaf, not a directory.
    if entry & 0x8000_0000 != 0 {
        return None;
    }
    let data = reader.read(base.checked_add(entry.into())?, 16)?;
    let data_rva = le_u32(&data, 0)?;
    let size = le_u32(&data, 4)?;
    reader.read(
        image.offset(data_rva)?,
        u64::from(size).min(MAX_VERSION_BYTES),
    )
}

/// The `OffsetToData` of the entry with this id in the resource directory at
/// `base + offset` (the first entry for `None`).
fn resource_entry(
    reader: &mut Reader<'_, '_>,
    base: u64,
    offset: u32,
    id: Option<u32>,
) -> Option<u32> {
    let at = base.checked_add(offset.into())?;
    let head = reader.read(at, 16)?;
    let named = usize::from(le_u16(&head, 12)?);
    let ids = usize::from(le_u16(&head, 14)?);
    let count = named.saturating_add(ids).min(MAX_ENTRIES);
    let entries = reader.read(at.checked_add(16)?, 8 * count as u64)?;
    entries
        .as_chunks::<8>()
        .0
        .iter()
        .enumerate()
        .find(|(index, entry)| match id {
            // Ids follow the named entries.
            Some(id) => *index >= named && le_u32(*entry, 0) == Some(id),
            None => true,
        })
        .and_then(|(_, entry)| le_u32(entry, 4))
}

/// One `VS_VERSIONINFO`-style block: its key, value and children ranges.
struct Block {
    key: String,
    value: std::ops::Range<usize>,
    children: std::ops::Range<usize>,
    end: usize,
}

fn block(data: &[u8], at: usize, parent_end: usize) -> Option<Block> {
    let length = usize::from(le_u16(data, at)?);
    let value_length = usize::from(le_u16(data, at.checked_add(2)?)?);
    let text = le_u16(data, at.checked_add(4)?)? == 1;
    if length < 6 {
        return None;
    }
    let end = at.checked_add(length)?.min(parent_end).min(data.len());
    let (key, key_end) = utf16_string(data, at.checked_add(6)?, end);
    let value_start = align4(key_end)?.min(end);
    let value_bytes = if text {
        value_length.checked_mul(2)?
    } else {
        value_length
    };
    let value_end = value_start.checked_add(value_bytes)?.min(end);
    let children_start = align4(value_end)?.min(end);
    Some(Block {
        key,
        value: value_start..value_end,
        children: children_start..end,
        end,
    })
}

/// The blocks in `range`, at most `budget` (shared by the whole walk).
fn children(data: &[u8], range: std::ops::Range<usize>, budget: &mut usize) -> Vec<Block> {
    let mut found = Vec::new();
    let mut at = range.start;
    while *budget > 0 && at.checked_add(6).is_some_and(|head| head <= range.end) {
        *budget -= 1;
        let Some(child) = block(data, at, range.end) else {
            break;
        };
        let Some(next) = align4(child.end) else {
            break;
        };
        found.push(child);
        if next <= at {
            break;
        }
        at = next;
    }
    found
}

fn align4(value: usize) -> Option<usize> {
    Some(value.checked_add(3)? & !3)
}

/// A NUL-terminated UTF-16LE string at `at` (before `end`), capped; returns
/// the text and the offset after its NUL.
fn utf16_string(data: &[u8], at: usize, end: usize) -> (String, usize) {
    let mut units = Vec::new();
    let mut pos = at;
    while let Some(unit) = le_u16(data, pos).filter(|_| pos.saturating_add(2) <= end) {
        pos += 2;
        if unit == 0 {
            break;
        }
        if units.len() < MAX_UTF16_UNITS {
            units.push(unit);
        }
    }
    (String::from_utf16_lossy(&units), pos)
}

const VERSION_FIELDS: [(&str, &str, &str); 7] = [
    ("FileDescription", "version.description", n_!("Description")),
    ("CompanyName", "version.company", n_!("Company")),
    ("ProductName", "version.product", n_!("Product")),
    ("FileVersion", "version.file_version", n_!("File version")),
    (
        "ProductVersion",
        "version.product_version",
        n_!("Product version"),
    ),
    ("LegalCopyright", "version.copyright", n_!("Copyright")),
    (
        "OriginalFilename",
        "version.original_name",
        n_!("Original file name"),
    ),
];

fn version_fields(data: &[u8], group: &mut MetadataGroup) {
    let Some(root) = block(data, 0, data.len()) else {
        return;
    };
    if root.key != "VS_VERSION_INFO" {
        return;
    }
    let mut budget = MAX_BLOCKS;
    let mut strings: Vec<(String, String)> = Vec::new();
    for info in children(data, root.children.clone(), &mut budget) {
        if info.key != "StringFileInfo" {
            continue;
        }
        // The first string table (one per language and code page).
        if let Some(table) = children(data, info.children.clone(), &mut budget)
            .into_iter()
            .next()
        {
            for string in children(data, table.children.clone(), &mut budget) {
                let (value, _) = utf16_string(data, string.value.start, string.end);
                strings.push((string.key, value));
            }
        }
        break;
    }
    // The fixed part has the numeric versions when the strings lack them.
    let fixed = data.get(root.value.clone()).unwrap_or_default();
    let fixed = (le_u32(fixed, 0) == Some(0xFEEF_04BD)).then_some(fixed);
    for (name, key, label) in VERSION_FIELDS {
        let text = strings
            .iter()
            .find(|(found, _)| found == name)
            .map(|(_, value)| clean_text(value))
            .filter(|value| !value.is_empty())
            .or_else(|| match (name, fixed) {
                ("FileVersion", Some(fixed)) => fixed_version(fixed, 8),
                ("ProductVersion", Some(fixed)) => fixed_version(fixed, 16),
                _ => None,
            });
        if let Some(text) = text {
            group.push_text(key, label, &text);
        }
    }
}

fn fixed_version(fixed: &[u8], at: usize) -> Option<String> {
    let high = le_u32(fixed, at)?;
    let low = le_u32(fixed, at + 4)?;
    (high != 0 || low != 0).then(|| {
        format!(
            "{}.{}.{}.{}",
            high >> 16,
            high & 0xFFFF,
            low >> 16,
            low & 0xFFFF
        )
    })
}

/// The link time as a UTC date, or the raw value when it cannot be one:
/// reproducible builds store a hash there.
fn link_time(timestamp: u32, now: SystemTime) -> MetadataValue {
    let now = now
        .duration_since(UNIX_EPOCH)
        .map_or(u64::MAX, |since| since.as_secs());
    if timestamp < PLAUSIBLE_SINCE || u64::from(timestamp) > now.saturating_add(86_400) {
        // Translators: {value} is a hexadecimal number such as 0x5f3a9c1d.
        return MetadataValue::Text(
            gettext("Not a date ({value}, reproducible build)")
                .fill(&[("value", &format!("0x{timestamp:08x}"))]),
        );
    }
    MetadataValue::DateTime(utc_datetime(timestamp.into()))
}

/// Seconds since 1970 as a UTC date and time (proleptic Gregorian).
pub(super) fn utc_datetime(seconds: u64) -> MetadataDateTime {
    let days = seconds / 86_400;
    let rest = seconds % 86_400;
    // Howard Hinnant's civil_from_days, for days since 1970 ≥ 0.
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    let narrow = |value: u64| u8::try_from(value).unwrap_or(0);
    MetadataDateTime {
        year: u16::try_from(year).unwrap_or(u16::MAX),
        month: narrow(month),
        day: narrow(day),
        hour: narrow(rest / 3600),
        minute: narrow(rest / 60 % 60),
        second: narrow(rest % 60),
        offset: Some(0),
    }
}

fn pe_machine(code: u16) -> Option<&'static str> {
    Some(match code {
        0x014c => "x86",
        0x8664 => "x86-64",
        0xAA64 => "ARM64",
        0xA641 => "ARM64EC",
        0x01c0 => "ARM",
        0x01c4 => "ARM Thumb-2",
        0x0200 => "IA-64",
        0x5032 => "RISC-V 32-bit",
        0x5064 => "RISC-V 64-bit",
        0x6264 => "LoongArch 64-bit",
        0x0EBC => "EFI byte code",
        0x0000 => "Any",
        _ => return None,
    })
}

fn subsystem_name(code: u16) -> Option<&'static str> {
    Some(match code {
        1 => n_!("Native"),
        2 => n_!("Windows GUI"),
        3 => n_!("Windows console"),
        5 => n_!("OS/2 console"),
        7 => n_!("POSIX console"),
        9 => n_!("Windows CE GUI"),
        10 => n_!("EFI application"),
        11 => n_!("EFI boot service driver"),
        12 => n_!("EFI runtime driver"),
        13 => n_!("EFI ROM"),
        14 => n_!("Xbox"),
        16 => n_!("Windows boot application"),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_dates() {
        let date = utc_datetime(0);
        assert_eq!((date.year, date.month, date.day), (1970, 1, 1));
        let date = utc_datetime(1_700_000_000);
        assert_eq!(
            (
                date.year,
                date.month,
                date.day,
                date.hour,
                date.minute,
                date.second
            ),
            (2023, 11, 14, 22, 13, 20)
        );
        let date = utc_datetime(951_782_400);
        assert_eq!((date.year, date.month, date.day), (2000, 2, 29));
        let _ = utc_datetime(u64::MAX);
    }

    #[test]
    fn implausible_link_times_are_not_dates() {
        let now = UNIX_EPOCH + std::time::Duration::from_hours(500_000);
        assert!(matches!(
            link_time(1_700_000_000, now),
            MetadataValue::DateTime(_)
        ));
        assert!(matches!(link_time(1000, now), MetadataValue::Text(_)));
        assert!(matches!(link_time(u32::MAX, now), MetadataValue::Text(_)));
    }
}

//! Partition tables: MBR (primary partitions and logical partitions in an
//! extended partition) and GPT (header and entries checked with their CRC-32;
//! the backup header at the end of the disk when the primary one is damaged;
//! the MBR entries of a hybrid MBR when both are).
//!
//! Every partition is checked against the disk: a partition that ends past the
//! disk is reported ([`Partition::beyond_end`]) and never read; partitions that
//! overlap, logical partitions outside their extended partition, an extended
//! partition chain that loops or is too long, and GPT tables larger than
//! [`MAX_GPT_TABLE`] fail.
use std::collections::HashSet;
use std::io::{Read, Seek};

use crate::n_;

use super::{DiskError, invalid, le16, le32, le64, read_at};

/// The sector size of MBR disks and of GPT disks (also tried: 4096).
pub const SECTOR: u64 = 512;
/// GPT disks with 4096-byte sectors are recognised too.
const GPT_SECTOR_SIZES: [u64; 2] = [512, 4096];
/// Largest partition entry array read (128 entries of 128 bytes are usual).
pub const MAX_GPT_TABLE: u64 = 1024 * 1024;
/// Logical partitions followed in an extended partition at most.
pub const MAX_LOGICAL: usize = 128;
const PROTECTIVE: u8 = 0xEE;
const GPT_SIGNATURE: &[u8; 8] = b"EFI PART";

pub use lcmd_vfs::diagnosis::Scheme;

/// One partition of a disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Partition {
    /// The partition number: the slot of an MBR primary partition (1–4), 5 on
    /// for logical partitions, the entry number for GPT.
    pub number: u32,
    /// Byte offset and length on the disk.
    pub start: u64,
    pub len: u64,
    /// The partition type: the MBR type byte or the GPT type GUID.
    pub kind: PartitionType,
    /// The GPT partition name, when it is a safe, non-empty name.
    pub name: Option<String>,
    /// The GPT attribute flags of the entry (`None` for MBR partitions).
    pub attributes: Option<u64>,
    /// The partition ends past the end of the disk (a cut-off image): it is
    /// listed, never read.
    pub beyond_end: bool,
}

/// The type of a partition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartitionType {
    Mbr(u8),
    /// The type GUID as stored (mixed-endian).
    Gpt([u8; 16]),
}

impl PartitionType {
    /// The name of a well-known type (English, marked for translation), if any.
    pub fn known_name(self) -> Option<&'static str> {
        match self {
            Self::Mbr(kind) => mbr_type_name(kind),
            Self::Gpt(guid) => gpt_type_name(&guid),
        }
    }

    /// The type as an identifier: `0x0C` or the GUID.
    pub fn id(self) -> String {
        match self {
            Self::Mbr(kind) => format!("0x{kind:02X}"),
            Self::Gpt(guid) => guid_text(&guid),
        }
    }
}

/// A partition table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Table {
    pub scheme: Scheme,
    pub partitions: Vec<Partition>,
}

/// One of the four entries of an MBR or extended boot record.
#[derive(Clone, Copy, Debug)]
struct RawEntry {
    status: u8,
    kind: u8,
    start: u32,
    count: u32,
}

impl RawEntry {
    fn is_empty(self) -> bool {
        self.kind == 0 || self.count == 0
    }
}

fn is_extended(kind: u8) -> bool {
    matches!(kind, 0x05 | 0x0F | 0x85)
}

fn entries(sector: &[u8]) -> Option<[RawEntry; 4]> {
    if sector.len() < 512 || sector[510..512] != [0x55, 0xAA] {
        return None;
    }
    Some(std::array::from_fn(|slot| {
        let at = 446 + slot * 16;
        RawEntry {
            status: sector[at],
            kind: sector[at + 4],
            start: le32(sector, at + 8),
            count: le32(sector, at + 12),
        }
    }))
}

/// Whether `sector` (the first sector of a disk of `disk_size` bytes) is an MBR
/// with at least one partition: the boot signature, every status byte 0x00 or
/// 0x80, every used entry starting after the MBR and inside the disk.
pub fn is_mbr(sector: &[u8], disk_size: u64) -> bool {
    let Some(entries) = entries(sector) else {
        return false;
    };
    let mut used = 0;
    for entry in entries {
        if entry.status & 0x7F != 0 {
            return false;
        }
        if entry.is_empty() {
            continue;
        }
        if entry.start == 0 || u64::from(entry.start) * SECTOR >= disk_size {
            return false;
        }
        used += 1;
    }
    used > 0
}

/// The partition table of the disk `reader` of `disk_size` bytes, or `None` when
/// its first sector is not an MBR ([`is_mbr`]).
pub fn read<R: Read + Seek + ?Sized>(
    reader: &mut R,
    disk_size: u64,
) -> Result<Option<Table>, DiskError> {
    if disk_size < SECTOR {
        return Ok(None);
    }
    let mut mbr = [0; 512];
    read_at(reader, disk_size, 0, &mut mbr)?;
    if !is_mbr(&mbr, disk_size) {
        return Ok(None);
    }
    let Some(slots) = entries(&mbr) else {
        return Ok(None);
    };
    let table = if slots.iter().any(|entry| entry.kind == PROTECTIVE) {
        if let Some(partitions) = gpt(reader, disk_size)? {
            Table {
                scheme: Scheme::Gpt,
                partitions,
            }
        } else {
            let partitions = mbr_partitions(reader, disk_size, &slots, true)?;
            if partitions.is_empty() {
                return Err(invalid(crate::n_!("the GPT partition table is damaged")));
            }
            Table {
                scheme: Scheme::Mbr,
                partitions,
            }
        }
    } else {
        Table {
            scheme: Scheme::Mbr,
            partitions: mbr_partitions(reader, disk_size, &slots, false)?,
        }
    };
    check_overlaps(&table.partitions)?;
    Ok(Some(table))
}

fn partition(number: u32, start: u64, len: u64, kind: PartitionType, disk_size: u64) -> Partition {
    Partition {
        number,
        start,
        len,
        kind,
        name: None,
        attributes: None,
        beyond_end: start.checked_add(len).is_none_or(|end| end > disk_size),
    }
}

fn mbr_partitions<R: Read + Seek + ?Sized>(
    reader: &mut R,
    disk_size: u64,
    slots: &[RawEntry; 4],
    skip_protective: bool,
) -> Result<Vec<Partition>, DiskError> {
    let mut partitions = Vec::new();
    let mut logical = Vec::new();
    for (number, entry) in (1..).zip(slots) {
        if entry.is_empty() || (skip_protective && entry.kind == PROTECTIVE) {
            continue;
        }
        let start = u64::from(entry.start) * SECTOR;
        let len = u64::from(entry.count) * SECTOR;
        if is_extended(entry.kind) {
            if !logical.is_empty() {
                return Err(invalid(crate::n_!(
                    "the disk has more than one extended partition"
                )));
            }
            logical = logical_partitions(reader, disk_size, start, len)?;
        } else {
            partitions.push(partition(
                number,
                start,
                len,
                PartitionType::Mbr(entry.kind),
                disk_size,
            ));
        }
    }
    partitions.extend(logical);
    Ok(partitions)
}

/// The logical partitions of the extended partition at `start` (`len` bytes),
/// following its chain of extended boot records.
fn logical_partitions<R: Read + Seek + ?Sized>(
    reader: &mut R,
    disk_size: u64,
    start: u64,
    len: u64,
) -> Result<Vec<Partition>, DiskError> {
    let end = start.saturating_add(len).min(disk_size);
    let mut partitions = Vec::new();
    let mut visited = HashSet::new();
    let mut record = start;
    let mut number = 5;
    loop {
        if !visited.insert(record) {
            return Err(invalid(crate::n_!("the extended partition chain loops")));
        }
        if visited.len() > MAX_LOGICAL {
            return Err(invalid(crate::n_!(
                "the extended partition has too many logical partitions"
            )));
        }
        if record
            .checked_add(SECTOR)
            .is_none_or(|record_end| record_end > end)
        {
            return Err(invalid(crate::n_!(
                "an extended boot record lies outside the extended partition"
            )));
        }
        let mut sector = [0; 512];
        read_at(reader, disk_size, record, &mut sector)?;
        let Some([first, next, ..]) = entries(&sector) else {
            return Err(invalid(crate::n_!("an extended boot record is damaged")));
        };
        if !first.is_empty() {
            let offset = u64::from(first.start) * SECTOR;
            let part_start = record + offset;
            let part_len = u64::from(first.count) * SECTOR;
            if first.start == 0 || part_start.saturating_add(part_len) > start.saturating_add(len) {
                return Err(invalid(crate::n_!(
                    "a logical partition lies outside the extended partition"
                )));
            }
            partitions.push(partition(
                number,
                part_start,
                part_len,
                PartitionType::Mbr(first.kind),
                disk_size,
            ));
            number += 1;
        }
        if next.is_empty() || !is_extended(next.kind) {
            break;
        }
        record = start
            .checked_add(u64::from(next.start) * SECTOR)
            .ok_or(invalid(crate::n_!(
                "an extended boot record lies outside the extended partition"
            )))?;
    }
    Ok(partitions)
}

fn check_overlaps(partitions: &[Partition]) -> Result<(), DiskError> {
    let mut ranges: Vec<(u64, u64)> = partitions
        .iter()
        .map(|partition| {
            (
                partition.start,
                partition.start.saturating_add(partition.len),
            )
        })
        .collect();
    ranges.sort_unstable();
    if ranges.windows(2).any(|pair| pair[0].1 > pair[1].0) {
        return Err(invalid(crate::n_!("partitions overlap")));
    }
    Ok(())
}

/// The GPT partitions, from the primary header (for each sector size) or else
/// the backup header at the last sector; `None` when no valid header is found.
fn gpt<R: Read + Seek + ?Sized>(
    reader: &mut R,
    disk_size: u64,
) -> Result<Option<Vec<Partition>>, DiskError> {
    for sector in GPT_SECTOR_SIZES {
        if let Some(partitions) = gpt_at(reader, disk_size, sector, 1)? {
            return Ok(Some(partitions));
        }
    }
    for sector in GPT_SECTOR_SIZES {
        let last = disk_size / sector;
        if last >= 2
            && let Some(partitions) = gpt_at(reader, disk_size, sector, last - 1)?
        {
            return Ok(Some(partitions));
        }
    }
    Ok(None)
}

/// The partitions of the GPT header at sector `lba` (of `sector` bytes), or
/// `None` when it is not a valid header or its entry array is damaged.
fn gpt_at<R: Read + Seek + ?Sized>(
    reader: &mut R,
    disk_size: u64,
    sector: u64,
    lba: u64,
) -> Result<Option<Vec<Partition>>, DiskError> {
    let Some(at) = lba.checked_mul(sector) else {
        return Ok(None);
    };
    if at.checked_add(sector).is_none_or(|end| end > disk_size) {
        return Ok(None);
    }
    let mut header = vec![0; usize::try_from(sector).unwrap_or(512)];
    read_at(reader, disk_size, at, &mut header)?;
    if &header[..8] != GPT_SIGNATURE {
        return Ok(None);
    }
    let header_size = le32(&header, 12) as usize;
    if !(92..=header.len()).contains(&header_size) {
        return Ok(None);
    }
    let stored_crc = le32(&header, 16);
    let mut checked = header[..header_size].to_vec();
    checked[16..20].fill(0);
    if crc32fast::hash(&checked) != stored_crc || le64(&header, 24) != lba {
        return Ok(None);
    }
    let disk_sectors = disk_size / sector;
    let first_usable = le64(&header, 40);
    let last_usable = le64(&header, 48);
    if first_usable > last_usable || last_usable >= disk_sectors {
        return Ok(None);
    }
    let entries_lba = le64(&header, 72);
    let count = u64::from(le32(&header, 80));
    let entry_size = u64::from(le32(&header, 84));
    if entry_size < 128 || !entry_size.is_multiple_of(8) || entry_size > 4096 {
        return Ok(None);
    }
    let Some(table_bytes) = count
        .checked_mul(entry_size)
        .filter(|bytes| *bytes <= MAX_GPT_TABLE)
    else {
        return Ok(None);
    };
    let Some(table_at) = entries_lba.checked_mul(sector) else {
        return Ok(None);
    };
    if (entries_lba < 2 && lba == 1)
        || table_at
            .checked_add(table_bytes)
            .is_none_or(|end| end > disk_size)
    {
        return Ok(None);
    }
    let mut table = vec![0; usize::try_from(table_bytes).unwrap_or(0)];
    read_at(reader, disk_size, table_at, &mut table)?;
    if crc32fast::hash(&table) != le32(&header, 88) {
        return Ok(None);
    }
    let mut partitions = Vec::new();
    for (number, entry) in (1..).zip(table.chunks_exact(usize::try_from(entry_size).unwrap_or(128)))
    {
        let mut guid = [0; 16];
        guid.copy_from_slice(&entry[..16]);
        if guid == [0; 16] {
            continue;
        }
        let first = le64(entry, 32);
        let last = le64(entry, 40);
        if first > last || first == 0 {
            return Err(invalid(crate::n_!("a GPT partition entry is damaged")));
        }
        let start = first.checked_mul(sector);
        let len = (last - first)
            .checked_add(1)
            .and_then(|count| count.checked_mul(sector));
        let (Some(start), Some(len)) = (start, len) else {
            return Err(invalid(crate::n_!("a GPT partition lies outside the disk")));
        };
        let mut partition = partition(number, start, len, PartitionType::Gpt(guid), disk_size);
        partition.name = gpt_name(&entry[56..128]);
        partition.attributes = Some(le64(entry, 48));
        partitions.push(partition);
    }
    Ok(Some(partitions))
}

/// The name of a GPT entry (UTF-16LE up to the first NUL), when it is a safe
/// name for a folder.
fn gpt_name(raw: &[u8]) -> Option<String> {
    let units: Vec<u16> = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .take_while(|unit| *unit != 0)
        .collect();
    let name = String::from_utf16_lossy(&units);
    let name = name.trim();
    let safe = !name.is_empty()
        && name != "."
        && name != ".."
        && !name
            .chars()
            .any(|c| c == '/' || c == '\\' || c == ':' || c.is_control());
    safe.then(|| name.to_owned())
}

/// The usual text form of a GUID stored mixed-endian.
pub fn guid_text(guid: &[u8; 16]) -> String {
    format!(
        "{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        le32(guid, 0),
        le16(guid, 4),
        le16(guid, 6),
        guid[8],
        guid[9],
        guid[10],
        guid[11],
        guid[12],
        guid[13],
        guid[14],
        guid[15]
    )
}

fn mbr_type_name(kind: u8) -> Option<&'static str> {
    Some(match kind {
        0x01 => "FAT12",
        0x04 | 0x06 | 0x0E => "FAT16",
        0x07 => n_!("NTFS or exFAT"),
        0x0B | 0x0C => "FAT32",
        0x82 => n_!("Linux swap"),
        0x83 => "Linux",
        0x8E => "Linux LVM",
        0xA5 => "FreeBSD",
        0xA6 => "OpenBSD",
        0xA9 => "NetBSD",
        0xAF => "HFS+",
        0xEF => n_!("EFI system partition"),
        0xFD => n_!("Linux RAID"),
        _ => return None,
    })
}

const GPT_TYPES: &[(&str, &str)] = &[
    (
        "C12A7328-F81F-11D2-BA4B-00A0C93EC93B",
        n_!("EFI system partition"),
    ),
    (
        "21686148-6449-6E6F-744E-656564454649",
        n_!("BIOS boot partition"),
    ),
    (
        "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7",
        n_!("Microsoft basic data"),
    ),
    (
        "E3C9E316-0B5C-4DB8-817D-F92DF00215AE",
        n_!("Microsoft reserved"),
    ),
    (
        "DE94BBA4-06D1-4D40-A16A-BFD50179D6AC",
        n_!("Windows recovery environment"),
    ),
    (
        "0FC63DAF-8483-4772-8E79-3D69D8477DE4",
        n_!("Linux file system"),
    ),
    ("0657FD6D-A4AB-43C4-84E5-0933C84B4F4F", n_!("Linux swap")),
    ("E6D6D379-F507-44C2-A23C-238F2A3DF928", "Linux LVM"),
    ("A19D880F-05FC-4D3B-A006-743F0F84911E", n_!("Linux RAID")),
    ("48465300-0000-11AA-AA11-00306543ECAC", "HFS+"),
    ("7C3457EF-0000-11AA-AA11-00306543ECAC", "APFS"),
];

fn gpt_type_name(guid: &[u8; 16]) -> Option<&'static str> {
    let text = guid_text(guid);
    GPT_TYPES
        .iter()
        .find(|(id, _)| *id == text)
        .map(|(_, name)| *name)
}

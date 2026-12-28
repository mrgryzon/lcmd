//! File records of the master file table and their attributes.
//!
//! A record is checked once, when it is parsed ([`FileRecord::parse`]): the
//! update sequence, the sizes in its header, every attribute header (long
//! enough for the fields read from it, inside the record), the data runs of
//! non-resident attributes (inside the volume) and file names and standard
//! information resident. Names and resident values are checked when they are
//! read, so a damaged attribute the reader never looks at (a security
//! descriptor, an index root) does not make the record unreadable.
use super::super::{le16, le32, le64};
use super::runs::decode_runs;
use super::{END, FILE_NAME, STANDARD_INFORMATION};

/// The unit of the update sequence array (protected sectors of a record).
const FIXUP_SECTOR: usize = 512;
/// Bytes of a resident and a non-resident attribute header.
const RESIDENT_HEADER: usize = 24;
const NON_RESIDENT_HEADER: usize = 64;
/// Record header flags.
const IN_USE: u16 = 0x0001;
const IS_DIRECTORY: u16 = 0x0002;

const INVALID_ATTRIBUTE: &str = "an NTFS attribute is invalid";

/// The file record `raw` (as stored) with its update sequence applied, if it
/// is one: at least 1 KiB, `FILE`, an update sequence array inside the record
/// that covers no more sectors than it has, and every protected sector ending
/// in the update sequence number.
fn fixed_record(raw: &[u8]) -> Result<Vec<u8>, &'static str> {
    let size = raw.len();
    if size < 1024 || raw.get(0..4) != Some(b"FILE") {
        return Err("an NTFS file record is invalid");
    }
    let usa_offset = usize::from(le16(raw, 4));
    let usa_count = usize::from(le16(raw, 6));
    if usa_count == 0 || usa_offset + 2 * usa_count > size || (usa_count - 1) * FIXUP_SECTOR > size
    {
        return Err("the update sequence of an NTFS file record is invalid");
    }
    let mut record = raw.to_vec();
    let number = [raw[usa_offset], raw[usa_offset + 1]];
    for sector in 1..usa_count {
        let at = sector * FIXUP_SECTOR - 2;
        if record[at..at + 2] != number {
            return Err("an NTFS file record is torn (update sequence mismatch)");
        }
        let from = usa_offset + 2 * sector;
        record[at..at + 2].copy_from_slice(&raw[from..from + 2]);
    }
    Ok(record)
}

/// Why the file record `raw` (as stored) of a volume of `len` bytes with
/// clusters of `cluster_size` cannot be read, if it cannot: see
/// [`FileRecord::parse`].
#[cfg(test)]
pub(crate) fn check_record(raw: &[u8], cluster_size: u64, len: u64) -> Result<(), &'static str> {
    FileRecord::parse(raw, cluster_size, len).map(drop)
}

/// A file record, fixed up and checked.
#[derive(Debug)]
pub(crate) struct FileRecord {
    data: Vec<u8>,
    /// Where each attribute starts and its length (checked).
    attributes: Vec<(usize, usize)>,
}

impl FileRecord {
    /// Parses the file record `raw` (as stored) of a volume of `len` bytes
    /// with clusters of `cluster_size`.
    pub(crate) fn parse(raw: &[u8], cluster_size: u64, len: u64) -> Result<Self, &'static str> {
        let data = fixed_record(raw)?;
        let size = data.len();
        // The bytes in use and the bytes allocated.
        let used = le32(&data, 0x18) as usize;
        let allocated = le32(&data, 0x1C) as usize;
        if allocated > size || used > allocated {
            return Err("an NTFS file record is invalid");
        }
        let mut attributes = Vec::new();
        let mut at = usize::from(le16(&data, 0x14));
        // Each attribute takes at least a header: the walk is bounded by the
        // record.
        while at.checked_add(4).is_some_and(|end| end <= used) {
            let kind = le32(&data, at);
            if kind == END {
                break;
            }
            if size - at < RESIDENT_HEADER {
                return Err(INVALID_ATTRIBUTE);
            }
            let length = le32(&data, at + 4) as usize;
            let non_resident = data[at + 8] != 0;
            let header = if non_resident {
                NON_RESIDENT_HEADER
            } else {
                RESIDENT_HEADER
            };
            if length < header || length > size - at {
                return Err(INVALID_ATTRIBUTE);
            }
            if non_resident {
                // NTFS keeps these resident; the reader reads them so.
                if kind == STANDARD_INFORMATION || kind == FILE_NAME {
                    return Err("an NTFS file name is not resident");
                }
                let runs = usize::from(le16(&data, at + 0x20));
                if runs > length {
                    return Err(INVALID_ATTRIBUTE);
                }
                decode_runs(&data[at + runs..at + length], cluster_size, len)?;
            }
            attributes.push((at, length));
            at += length;
        }
        Ok(Self { data, attributes })
    }

    /// Whether the record is in use (not free).
    pub(crate) fn in_use(&self) -> bool {
        le16(&self.data, 0x16) & IN_USE != 0
    }

    /// Whether the record is a folder's (it has a file name index).
    pub(crate) fn is_directory(&self) -> bool {
        le16(&self.data, 0x16) & IS_DIRECTORY != 0
    }

    /// The sequence number of the record (counts its reuses).
    pub(crate) fn sequence(&self) -> u16 {
        le16(&self.data, 0x10)
    }

    /// The base record this one extends (0: a base record itself).
    pub(crate) fn base_record(&self) -> u64 {
        le64(&self.data, 0x20) & 0xFFFF_FFFF_FFFF
    }

    /// The attributes, in order.
    pub(crate) fn attributes(&self) -> impl Iterator<Item = Attribute<'_>> {
        self.attributes.iter().map(|&(at, length)| Attribute {
            bytes: &self.data[at..at + length],
        })
    }

    /// The first attribute of type `kind`.
    pub(crate) fn find(&self, kind: u32) -> Option<Attribute<'_>> {
        self.attributes().find(|attribute| attribute.kind() == kind)
    }
}

/// One attribute of a [`FileRecord`]: its header is long enough for every
/// field read here and, when it is non-resident, its data runs lie inside the
/// attribute (checked by [`FileRecord::parse`]).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Attribute<'r> {
    bytes: &'r [u8],
}

impl<'r> Attribute<'r> {
    pub(crate) fn kind(&self) -> u32 {
        le32(self.bytes, 0)
    }

    pub(crate) fn is_resident(&self) -> bool {
        self.bytes[8] == 0
    }

    /// The attribute flags (compression, encryption, sparse).
    pub(crate) fn flags(&self) -> u16 {
        le16(self.bytes, 0x0C)
    }

    /// The number of the attribute in its record (named by attribute lists).
    pub(crate) fn instance(&self) -> u16 {
        le16(self.bytes, 0x0E)
    }

    /// Whether the attribute has a name (an alternate data stream, an index).
    pub(crate) fn named(&self) -> Result<bool, &'static str> {
        self.name().map(|name| name.is_some())
    }

    /// The name of the attribute as stored (UTF-16LE), if it has one: inside
    /// the attribute.
    pub(crate) fn name(&self) -> Result<Option<&'r [u8]>, &'static str> {
        let length = usize::from(self.bytes[9]) * 2;
        let offset = usize::from(le16(self.bytes, 0x0A));
        if length == 0 || offset == 0 {
            return Ok(None);
        }
        if offset >= self.bytes.len() || offset + length > self.bytes.len() {
            return Err(INVALID_ATTRIBUTE);
        }
        Ok(Some(&self.bytes[offset..offset + length]))
    }

    /// The length of the value: of a resident value, or the data size of a
    /// non-resident one.
    pub(crate) fn value_length(&self) -> u64 {
        if self.is_resident() {
            u64::from(le32(self.bytes, 0x10))
        } else {
            le64(self.bytes, 0x30)
        }
    }

    /// The value of a resident attribute (`None` for a non-resident one).
    pub(crate) fn resident_value(&self) -> Option<Result<&'r [u8], &'static str>> {
        if !self.is_resident() {
            return None;
        }
        let length = le32(self.bytes, 0x10) as usize;
        let offset = usize::from(le16(self.bytes, 0x14));
        Some(
            offset
                .checked_add(length)
                .and_then(|end| self.bytes.get(offset..end))
                .ok_or(INVALID_ATTRIBUTE),
        )
    }

    /// The first cluster of the stream that a non-resident attribute maps (0
    /// for a resident one).
    pub(crate) fn lowest_vcn(&self) -> u64 {
        if self.is_resident() {
            0
        } else {
            le64(self.bytes, 0x10)
        }
    }

    /// The compression unit of a non-resident attribute: units of
    /// 2^`compression_unit` clusters (0 for a resident one).
    pub(crate) fn compression_unit(&self) -> u8 {
        if self.is_resident() {
            0
        } else {
            self.bytes[0x22]
        }
    }

    /// The initialized size of a non-resident attribute: past it the clusters
    /// hold what was there before and read as zeros (the value length for a
    /// resident one).
    pub(crate) fn initialized_size(&self) -> u64 {
        if self.is_resident() {
            self.value_length()
        } else {
            le64(self.bytes, 0x38)
        }
    }

    /// The data runs of a non-resident attribute (empty for a resident one).
    pub(crate) fn runs(&self) -> &'r [u8] {
        if self.is_resident() {
            return &[];
        }
        // Checked by `FileRecord::parse`: inside the attribute.
        let offset = usize::from(le16(self.bytes, 0x20));
        self.bytes.get(offset..).unwrap_or_default()
    }
}

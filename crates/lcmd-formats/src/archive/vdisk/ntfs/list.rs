//! Attribute lists: where the attributes of a file that fill more than one
//! file record lie.
use super::super::{le16, le32, le64};

/// Most attributes looked at in one file (with its attribute list).
pub(crate) const MAX_ATTRIBUTES: usize = 4096;
/// Largest attribute list accepted (NTFS limits it to 256 KiB).
pub(crate) const MAX_ATTRIBUTE_LIST: u64 = 256 * 1024;
/// Bytes of an entry before its name.
const HEADER: usize = 26;

/// One entry of an attribute list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ListEntry {
    pub kind: u32,
    pub named: bool,
    pub lowest_vcn: u64,
    /// The file record that holds the attribute.
    pub record: u64,
    pub instance: u16,
}

/// The entries of the attribute list `data`, at most [`MAX_ATTRIBUTES`]; a
/// trailing piece shorter than an entry header is ignored.
pub(crate) fn list_entries(data: &[u8]) -> Result<Vec<ListEntry>, &'static str> {
    let mut entries = Vec::new();
    let mut at = 0;
    while data.len() - at >= HEADER {
        let length = usize::from(le16(data, at + 4));
        if length < HEADER || length > data.len() - at {
            return Err("an NTFS attribute list is invalid");
        }
        if entries.len() >= MAX_ATTRIBUTES {
            return Err("an NTFS file has too many attributes");
        }
        entries.push(ListEntry {
            kind: le32(data, at),
            named: data[at + 6] != 0,
            lowest_vcn: le64(data, at + 8),
            record: le64(data, at + 16) & 0xFFFF_FFFF_FFFF,
            instance: le16(data, at + 24),
        });
        at += length;
    }
    Ok(entries)
}

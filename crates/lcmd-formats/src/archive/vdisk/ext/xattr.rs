//! Extended attributes of ext inodes: in the inode after `i_extra_isize`, in
//! an attribute block (`i_file_acl`, checksummed with `metadata_csum`), and
//! values kept in an inode of their own (`ea_inode`). POSIX ACLs are stored
//! in ext's own compact form; they are given in the form the kernel's
//! `getxattr` returns (version 2), and [`acl_text`] decodes them.
use std::io::{Read, Seek};

use super::super::filesystem::{Extended, MAX_XATTR_BYTES};
use super::super::{DiskError, invalid, le16, le32};
use super::blocks::Blocks;
use super::checksum::crc32c;
use super::inode::{EA_INODE_FL, INLINE_DATA_FL, Inode, read_inode};
use super::superblock::{Superblock, checksum_refusal};

/// The magic of an attribute area (in the inode) or block.
const MAGIC: u32 = 0xEA02_0000;
/// The bytes of an attribute block's header.
const BLOCK_HEADER: usize = 32;
/// Name indexes of the ACLs.
const ACL_ACCESS: u8 = 2;
const ACL_DEFAULT: u8 = 3;

/// One attribute entry as stored.
struct Entry<'a> {
    index: u8,
    name: &'a [u8],
    value: Value<'a>,
}

enum Value<'a> {
    Here(&'a [u8]),
    /// In the data of the inode `inode`, `size` bytes (`ea_inode`).
    Inode {
        inode: u32,
        size: u32,
    },
}

/// The entries from `entries` (the start of the entry list) of `area`, whose
/// values lie at offsets from `values` in `area`.
fn entries(area: &[u8], entries: usize, values: usize) -> Result<Vec<Entry<'_>>, DiskError> {
    let damaged = || {
        invalid(crate::n_!(
            "the extended attributes of an ext file are damaged"
        ))
    };
    let mut found = Vec::new();
    let mut at = entries;
    loop {
        // The list ends with four zero bytes (or the end of the area).
        if at + 4 > area.len() || le32(area, at) == 0 {
            break;
        }
        if at + 16 > area.len() {
            return Err(damaged());
        }
        let name_len = usize::from(area[at]);
        let index = area[at + 1];
        let value_offset = usize::from(le16(area, at + 2));
        let value_inode = le32(area, at + 4);
        let value_size = le32(area, at + 8);
        let name = area.get(at + 16..at + 16 + name_len).ok_or_else(damaged)?;
        let value = if value_inode != 0 {
            Value::Inode {
                inode: value_inode,
                size: value_size,
            }
        } else {
            let start = values.checked_add(value_offset).ok_or_else(damaged)?;
            let size = usize::try_from(value_size).map_err(|_| damaged())?;
            let end = start.checked_add(size).ok_or_else(damaged)?;
            Value::Here(area.get(start..end).ok_or_else(damaged)?)
        };
        found.push(Entry { index, name, value });
        at += (16 + name_len + 3) & !3;
    }
    Ok(found)
}

/// The entries of the in-inode area `area` (empty when it has none).
fn inode_entries(area: &[u8]) -> Result<Vec<Entry<'_>>, DiskError> {
    if area.len() < 4 || le32(area, 0) != MAGIC {
        return Ok(Vec::new());
    }
    // Values are relative to the first entry.
    let list = &area[4..];
    entries(list, 0, 0)
}

/// The value of the `system.data` attribute of the in-inode area `area` (the
/// rest of an inline file or folder; empty when there is none).
pub(super) fn inline_data_value(area: &[u8]) -> Result<Vec<u8>, DiskError> {
    for entry in inode_entries(area)? {
        if entry.index == 7 && entry.name == b"data" {
            return match entry.value {
                Value::Here(value) => Ok(value.to_vec()),
                Value::Inode { .. } => Err(invalid(crate::n_!(
                    "the extended attributes of an ext file are damaged"
                ))),
            };
        }
    }
    Ok(Vec::new())
}

/// The full name of an attribute: its index's prefix and the stored name.
fn full_name(index: u8, name: &[u8]) -> Option<String> {
    let prefix = match index {
        0 => "",
        1 => "user.",
        ACL_ACCESS => "system.posix_acl_access",
        ACL_DEFAULT => "system.posix_acl_default",
        4 => "trusted.",
        6 => "security.",
        7 => "system.",
        8 => "system.richacl",
        _ => return None,
    };
    Some(format!("{prefix}{}", String::from_utf8_lossy(name)))
}

/// The extended attributes of `inode`, in-inode ones first, then those of its
/// attribute block, within the bounds of [`Extended`]. The inline data
/// (`system.data`) is file data, not an attribute.
pub(super) fn read<R: Read + Seek>(
    sb: &Superblock,
    blocks: &mut Blocks<R>,
    inode: &Inode,
) -> Result<Extended, DiskError> {
    let mut extended = Extended::default();
    for entry in inode_entries(&inode.xattrs)? {
        add(sb, blocks, &mut extended, inode, &entry)?;
    }
    if inode.file_acl != 0 {
        let data = attribute_block(sb, blocks, inode.file_acl)?;
        for entry in entries(&data, BLOCK_HEADER, 0)? {
            add(sb, blocks, &mut extended, inode, &entry)?;
        }
    }
    Ok(extended)
}

/// The attribute block `block`, checked (magic, one reference, checksum).
fn attribute_block<R: Read + Seek>(
    sb: &Superblock,
    blocks: &mut Blocks<R>,
    block: u64,
) -> Result<std::sync::Arc<[u8]>, DiskError> {
    let data = blocks.block(block)?;
    if data.len() < BLOCK_HEADER || le32(&data, 0) != MAGIC || le32(&data, 8) != 1 {
        return Err(invalid(crate::n_!(
            "the extended attributes of an ext file are damaged"
        )));
    }
    if sb.metadata_csum() {
        let stored = le32(&data, 0x10);
        let mut copy = data.to_vec();
        copy[0x10..0x14].fill(0);
        let computed = crc32c(crc32c(sb.csum_seed, &block.to_le_bytes()), &copy);
        if stored != computed {
            return Err(checksum_refusal("attribute block", block, stored, computed).into());
        }
    }
    Ok(data)
}

/// The value of the attribute `name` of the name index `index` of `inode`
/// (in the inode or its attribute block, not in an inode of its own), at
/// most `max` bytes; `None` when it has none.
pub(super) fn find_value<R: Read + Seek>(
    sb: &Superblock,
    blocks: &mut Blocks<R>,
    inode: &Inode,
    index: u8,
    name: &[u8],
    max: usize,
) -> Result<Option<Vec<u8>>, DiskError> {
    let pick = |found: Vec<Entry<'_>>| -> Result<Option<Vec<u8>>, DiskError> {
        for entry in found {
            if entry.index == index && entry.name == name {
                return match entry.value {
                    Value::Here(value) if value.len() <= max => Ok(Some(value.to_vec())),
                    _ => Err(invalid(crate::n_!(
                        "the extended attributes of an ext file are damaged"
                    ))),
                };
            }
        }
        Ok(None)
    };
    if let Some(value) = pick(inode_entries(&inode.xattrs)?)? {
        return Ok(Some(value));
    }
    if inode.file_acl != 0 {
        let data = attribute_block(sb, blocks, inode.file_acl)?;
        return pick(entries(&data, BLOCK_HEADER, 0)?);
    }
    Ok(None)
}

fn add<R: Read + Seek>(
    sb: &Superblock,
    blocks: &mut Blocks<R>,
    extended: &mut Extended,
    owner: &Inode,
    entry: &Entry<'_>,
) -> Result<(), DiskError> {
    if entry.index == 7 && entry.name == b"data" && owner.has(INLINE_DATA_FL) {
        return Ok(());
    }
    let Some(name) = full_name(entry.index, entry.name) else {
        return Ok(());
    };
    let value = match entry.value {
        Value::Here(value) => value.to_vec(),
        Value::Inode { inode, size } => ea_inode_value(sb, blocks, inode, size)?,
    };
    let value = if matches!(entry.index, ACL_ACCESS | ACL_DEFAULT) {
        acl_to_xattr(&value)?
    } else {
        value
    };
    extended.add_xattr(name, value)
}

/// The value kept in the inode `number` (`size` bytes).
fn ea_inode_value<R: Read + Seek>(
    sb: &Superblock,
    blocks: &mut Blocks<R>,
    number: u32,
    size: u32,
) -> Result<Vec<u8>, DiskError> {
    let damaged = || {
        invalid(crate::n_!(
            "the extended attributes of an ext file are damaged"
        ))
    };
    let size = usize::try_from(size).map_err(|_| damaged())?;
    if size > MAX_XATTR_BYTES {
        return Err(invalid(crate::n_!(
            "a file has too many extended attributes"
        )));
    }
    let inode = read_inode(sb, blocks, number)?;
    if !inode.has(EA_INODE_FL) || inode.size != size as u64 {
        return Err(damaged());
    }
    let mut value = vec![0; size];
    super::file::read_all(sb, blocks, &inode, &mut value)?;
    Ok(value)
}

/// ACL tags.
const ACL_USER_OBJ: u16 = 0x01;
const ACL_USER: u16 = 0x02;
const ACL_GROUP_OBJ: u16 = 0x04;
const ACL_GROUP: u16 = 0x08;
const ACL_MASK: u16 = 0x10;
const ACL_OTHER: u16 = 0x20;
/// The id of entries without one, in the `getxattr` form.
const ACL_UNDEFINED_ID: u32 = u32::MAX;

/// An ACL in ext's form (version 1; short entries without an id for the
/// owner, group, mask and others) in the form of `getxattr` (version 2,
/// every entry with an id).
fn acl_to_xattr(stored: &[u8]) -> Result<Vec<u8>, DiskError> {
    let damaged = || {
        invalid(crate::n_!(
            "an access control list of an ext file is damaged"
        ))
    };
    if stored.len() < 4 || le32(stored, 0) != 1 {
        return Err(damaged());
    }
    let mut out = 2_u32.to_le_bytes().to_vec();
    let mut at = 4;
    while at < stored.len() {
        if at + 4 > stored.len() {
            return Err(damaged());
        }
        let tag = le16(stored, at);
        let permissions = le16(stored, at + 2);
        let id = match tag {
            ACL_USER | ACL_GROUP => {
                if at + 8 > stored.len() {
                    return Err(damaged());
                }
                let id = le32(stored, at + 4);
                at += 8;
                id
            }
            ACL_USER_OBJ | ACL_GROUP_OBJ | ACL_MASK | ACL_OTHER => {
                at += 4;
                ACL_UNDEFINED_ID
            }
            _ => return Err(damaged()),
        };
        out.extend_from_slice(&tag.to_le_bytes());
        out.extend_from_slice(&permissions.to_le_bytes());
        out.extend_from_slice(&id.to_le_bytes());
    }
    Ok(out)
}

/// An ACL in the `getxattr` form as `getfacl` writes it on one line:
/// `user::rw-,user:1000:r--,group::r--,mask::r--,other::r--`; `None` when the
/// value is not such an ACL.
pub fn acl_text(value: &[u8]) -> Option<String> {
    if value.len() < 4 || le32(value, 0) != 2 || !(value.len() - 4).is_multiple_of(8) {
        return None;
    }
    let mut parts = Vec::new();
    for entry in value[4..].as_chunks::<8>().0 {
        let tag = le16(entry, 0);
        let permissions = le16(entry, 2);
        let id = le32(entry, 4);
        let bits = format!(
            "{}{}{}",
            if permissions & 4 != 0 { 'r' } else { '-' },
            if permissions & 2 != 0 { 'w' } else { '-' },
            if permissions & 1 != 0 { 'x' } else { '-' },
        );
        parts.push(match tag {
            ACL_USER_OBJ => format!("user::{bits}"),
            ACL_USER => format!("user:{id}:{bits}"),
            ACL_GROUP_OBJ => format!("group::{bits}"),
            ACL_GROUP => format!("group:{id}:{bits}"),
            ACL_MASK => format!("mask::{bits}"),
            ACL_OTHER => format!("other::{bits}"),
            _ => return None,
        });
    }
    Some(parts.join(","))
}

/// The value of the extended attribute `name` as text for the properties:
/// POSIX ACLs (of ext and Btrfs, in the `getxattr` form) decoded by
/// [`acl_text`], other values when they are UTF-8 text without control
/// characters (trailing NULs dropped); `None` for binary values.
pub fn xattr_text(name: &str, value: &[u8]) -> Option<String> {
    if matches!(name, "system.posix_acl_access" | "system.posix_acl_default") {
        return acl_text(value);
    }
    let end = value
        .iter()
        .rposition(|byte| *byte != 0)
        .map_or(0, |at| at + 1);
    let text = std::str::from_utf8(&value[..end]).ok()?;
    (!text.chars().any(char::is_control)).then(|| text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_show_as_text_when_they_are_text() {
        assert_eq!(
            xattr_text("user.comment", b"hello\0\0").as_deref(),
            Some("hello")
        );
        assert_eq!(xattr_text("user.empty", b"").as_deref(), Some(""));
        assert_eq!(xattr_text("user.binary", &[0xFF, 0x00, 0x01]), None);
        assert_eq!(xattr_text("user.lines", b"a\nb"), None);
        assert_eq!(xattr_text("system.posix_acl_access", b"text"), None);
        let mut acl = 2_u32.to_le_bytes().to_vec();
        acl.extend_from_slice(&[1, 0, 6, 0, 0xFF, 0xFF, 0xFF, 0xFF]);
        assert_eq!(
            xattr_text("system.posix_acl_default", &acl).as_deref(),
            Some("user::rw-")
        );
    }

    #[test]
    fn acls_convert_to_the_getxattr_form_and_decode() {
        let mut stored = 1_u32.to_le_bytes().to_vec();
        for (tag, permissions, id) in [
            (ACL_USER_OBJ, 6, None),
            (ACL_USER, 4, Some(1234)),
            (ACL_GROUP_OBJ, 4, None),
            (ACL_MASK, 5, None),
            (ACL_OTHER, 0, None),
        ] {
            stored.extend_from_slice(&u16::to_le_bytes(tag));
            stored.extend_from_slice(&u16::to_le_bytes(permissions));
            if let Some(id) = id {
                stored.extend_from_slice(&u32::to_le_bytes(id));
            }
        }
        let value = acl_to_xattr(&stored).unwrap();
        assert_eq!(value.len(), 4 + 5 * 8);
        assert_eq!(
            acl_text(&value).unwrap(),
            "user::rw-,user:1234:r--,group::r--,mask::r-x,other::---"
        );
        // Damaged lists fail; values that are not ACLs give no text.
        assert!(acl_to_xattr(&stored[..stored.len() - 2]).is_err());
        assert!(acl_to_xattr(&[2, 0, 0, 0]).is_err());
        assert!(acl_to_xattr(&[1, 0, 0, 0, 0x40, 0, 0, 0]).is_err());
        assert_eq!(acl_text(b"plain"), None);
    }
}

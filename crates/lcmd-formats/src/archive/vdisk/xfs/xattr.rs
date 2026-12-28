//! Extended attributes of XFS inodes, in the attribute fork: a short list in
//! the inode, or leaf blocks (behind index nodes when there are several)
//! whose large values lie in blocks of their own. The `user`, `trusted` and
//! `security` namespaces are flags of an entry; POSIX ACLs are attributes of
//! the `trusted` one in XFS's own form and are given in the form the
//! kernel's `getxattr` returns. Parent pointers and attributes whose writing
//! was not finished are left out: the kernel does not list them either.
//!
//! Attributes past the bound of [`Extended`] and a second attribute of one
//! name are left out and named ([`Extended::omit_xattr`]).
use std::collections::HashSet;
use std::io::{Read, Seek};

use super::super::filesystem::{Extended, MAX_XATTR_BYTES};
use super::super::{DiskError, be32, invalid};
use super::blocks::Blocks;
use super::inode::{Fork, Format, Inode};
use super::map::{Mapping, map};
use super::superblock::{SelfFields, Superblock};

/// Flags of an entry.
const ROOT: u8 = 0x2;
const SECURE: u8 = 0x4;
const PARENT: u8 = 0x8;
const INCOMPLETE: u8 = 0x80;
const LOCAL: u8 = 0x1;

/// The magic numbers of index nodes and leaves, versions 4 and 5.
const NODE: u16 = 0xFEBE;
const NODE5: u16 = 0x3EBE;
const LEAF: u16 = 0xFBEE;
const LEAF5: u16 = 0x3BEE;
/// What a block of version 5 says of itself.
const SELF: SelfFields = SelfFields {
    crc: 12,
    block: 16,
    uuid: 32,
    owner: 48,
};
/// The header of a block of a value in version 5, and what it says of
/// itself.
const VALUE_HEADER: usize = 56;
const VALUE_SELF: SelfFields = SelfFields {
    crc: 12,
    block: 40,
    uuid: 16,
    owner: 32,
};
/// The most levels of index nodes (`XFS_DA_NODE_MAXDEPTH` is 5).
const MAX_LEVELS: usize = 8;
/// The most leaves, and entries, of a file looked at.
const MAX_LEAVES: usize = 4096;
const MAX_ENTRIES: usize = 4096;

fn damaged() -> DiskError {
    invalid(crate::n_!(
        "the extended attributes of an XFS file are damaged"
    ))
}

fn be16(bytes: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([bytes[at], bytes[at + 1]])
}

/// Where the value of an attribute is.
enum Value<'a> {
    Here(&'a [u8]),
    /// `size` bytes from the block `block` of the attribute fork.
    Blocks {
        block: u32,
        size: u32,
    },
}

struct Entry<'a> {
    flags: u8,
    name: &'a [u8],
    value: Value<'a>,
}

/// The entries of the list `data` in an inode.
fn short_entries(data: &[u8]) -> Result<Vec<Entry<'_>>, DiskError> {
    if data.len() < 4 {
        return Err(damaged());
    }
    let data = data
        .get(..usize::from(be16(data, 0)))
        .filter(|data| data.len() >= 4)
        .ok_or_else(damaged)?;
    let mut found = Vec::new();
    let mut at = 4;
    for _ in 0..data[2] {
        let head = data.get(at..at + 3).ok_or_else(damaged)?;
        let name_end = at + 3 + usize::from(head[0]);
        let value_end = name_end + usize::from(head[1]);
        found.push(Entry {
            flags: head[2],
            name: data.get(at + 3..name_end).ok_or_else(damaged)?,
            value: Value::Here(data.get(name_end..value_end).ok_or_else(damaged)?),
        });
        at = value_end;
    }
    Ok(found)
}

/// The entries of the leaf `data`.
fn leaf_entries<'a>(sb: &Superblock, data: &'a [u8]) -> Result<Vec<Entry<'a>>, DiskError> {
    let (header, count_at) = if sb.v5 { (80, 56) } else { (32, 12) };
    let count = usize::from(be16(data, count_at));
    let table = data.get(header..header + count * 8).ok_or_else(damaged)?;
    let mut found = Vec::with_capacity(count);
    for entry in table.as_chunks::<8>().0 {
        let at = usize::from(be16(entry, 4));
        let flags = entry[6];
        if at < header + count * 8 {
            return Err(damaged());
        }
        found.push(if flags & LOCAL != 0 {
            let head = data.get(at..at + 3).ok_or_else(damaged)?;
            let name_end = at + 3 + usize::from(head[2]);
            let value_end = name_end + usize::from(be16(head, 0));
            Entry {
                flags,
                name: data.get(at + 3..name_end).ok_or_else(damaged)?,
                value: Value::Here(data.get(name_end..value_end).ok_or_else(damaged)?),
            }
        } else {
            let head = data.get(at..at + 9).ok_or_else(damaged)?;
            let name_end = at + 9 + usize::from(head[8]);
            Entry {
                flags,
                name: data.get(at + 9..name_end).ok_or_else(damaged)?,
                value: Value::Blocks {
                    block: be32(head, 0),
                    size: be32(head, 4),
                },
            }
        });
    }
    Ok(found)
}

/// The attribute fork of a file, read block by block.
struct Reader<'a, R> {
    sb: &'a Superblock,
    blocks: &'a mut Blocks<R>,
    owner: u64,
    fork: &'a Fork,
}

impl<R: Read + Seek> Reader<'_, R> {
    /// The block `logical` of the fork and where it lies.
    fn block(&mut self, logical: u32) -> Result<(Vec<u8>, u64), DiskError> {
        let mapping = map(
            self.sb,
            self.blocks,
            self.owner,
            self.fork,
            u64::from(logical),
        )?;
        let Mapping::Data { block, .. } = mapping else {
            return Err(damaged());
        };
        // At most 64 KiB.
        let mut data = vec![0; usize::try_from(self.sb.block_size).unwrap_or(0)];
        self.blocks.read(block, &mut data)?;
        Ok((data, block))
    }

    /// The index or leaf block `logical`, checked, and whether it is a leaf.
    fn tree_block(&mut self, logical: u32) -> Result<(Vec<u8>, bool), DiskError> {
        let (data, block) = self.block(logical)?;
        let (node, leaf) = if self.sb.v5 {
            (NODE5, LEAF5)
        } else {
            (NODE, LEAF)
        };
        let magic = be16(&data, 8);
        if magic != node && magic != leaf {
            return Err(damaged());
        }
        if self.sb.v5 {
            self.sb
                .verify(&data, &SELF, "attribute block", block, self.owner)?;
        }
        Ok((data, magic == leaf))
    }

    /// Adds the attributes of every leaf to `collector`.
    fn leaves(&mut self, collector: &mut Collector) -> Result<(), DiskError> {
        // Down to the first leaf, then along the chain of leaves.
        let mut logical = 0;
        let mut levels = 0;
        let (mut data, mut leaf) = self.tree_block(logical)?;
        while !leaf {
            levels += 1;
            let (count_at, first) = if self.sb.v5 { (56, 64) } else { (12, 16) };
            if levels > MAX_LEVELS || be16(&data, count_at) == 0 {
                return Err(damaged());
            }
            // The first child: after the hash.
            logical = be32(&data, first + 4);
            (data, leaf) = self.tree_block(logical)?;
        }
        let mut seen = HashSet::from([logical]);
        loop {
            for entry in leaf_entries(self.sb, &data)? {
                if !self.add(collector, &entry)? {
                    return Ok(());
                }
            }
            let next = be32(&data, 0);
            if next == 0 {
                return Ok(());
            }
            if seen.len() >= MAX_LEAVES || !seen.insert(next) {
                return Err(damaged());
            }
            (data, leaf) = self.tree_block(next)?;
            if !leaf {
                return Err(damaged());
            }
        }
    }

    /// Adds the attribute `entry`; `false` once enough were looked at.
    fn add(&mut self, collector: &mut Collector, entry: &Entry<'_>) -> Result<bool, DiskError> {
        collector.looked_at += 1;
        if collector.looked_at > MAX_ENTRIES {
            return Ok(false);
        }
        let Some((name, acl)) = full_name(entry.flags, entry.name) else {
            return Ok(true);
        };
        let size = match entry.value {
            Value::Here(value) => value.len(),
            Value::Blocks { size, .. } => usize::try_from(size).unwrap_or(usize::MAX),
        };
        // Not read when there is no room for it.
        if collector.bytes.saturating_add(size) > MAX_XATTR_BYTES || collector.names.contains(&name)
        {
            collector.extended.omit_xattr(&name);
            return Ok(true);
        }
        let value = match entry.value {
            Value::Here(value) => value.to_vec(),
            Value::Blocks { block, .. } => self.value(block, size)?,
        };
        let value = if acl { acl_to_xattr(&value)? } else { value };
        let bytes = name.len() + value.len();
        if collector.extended.add_xattr(name.clone(), value).is_ok() {
            collector.bytes += bytes;
            collector.names.insert(name);
        } else {
            collector.extended.omit_xattr(&name);
        }
        Ok(true)
    }

    /// The value of `size` bytes (at most [`MAX_XATTR_BYTES`]) from the block
    /// `first` of the fork.
    fn value(&mut self, first: u32, size: usize) -> Result<Vec<u8>, DiskError> {
        let mut value = Vec::with_capacity(size);
        let mut logical = first;
        while value.len() < size {
            let (data, block) = self.block(logical)?;
            let left = size - value.len();
            let part = if self.sb.v5 {
                if !data.starts_with(b"XARM") {
                    return Err(damaged());
                }
                self.sb
                    .verify(&data, &VALUE_SELF, "attribute value", block, self.owner)?;
                let part = left.min(data.len() - VALUE_HEADER);
                if be32(&data, 4) as usize != value.len() || be32(&data, 8) as usize != part {
                    return Err(damaged());
                }
                &data[VALUE_HEADER..VALUE_HEADER + part]
            } else {
                &data[..left.min(data.len())]
            };
            value.extend_from_slice(part);
            logical = logical.checked_add(1).ok_or_else(damaged)?;
        }
        Ok(value)
    }
}

/// The attributes of a file as they are found, within the bounds.
#[derive(Default)]
struct Collector {
    extended: Extended,
    names: HashSet<String>,
    /// Of the names and values kept.
    bytes: usize,
    looked_at: usize,
}

/// The full name of an attribute and whether it is an ACL; `None` for what is
/// not listed.
fn full_name(flags: u8, name: &[u8]) -> Option<(String, bool)> {
    if flags & (INCOMPLETE | PARENT) != 0 {
        return None;
    }
    let prefix = match flags & (ROOT | SECURE) {
        ROOT => match name {
            b"SGI_ACL_FILE" => return Some(("system.posix_acl_access".to_owned(), true)),
            b"SGI_ACL_DEFAULT" => return Some(("system.posix_acl_default".to_owned(), true)),
            _ => "trusted.",
        },
        SECURE => "security.",
        _ => "user.",
    };
    // Names that are not UTF-8 are shown with replacement characters.
    Some((format!("{prefix}{}", String::from_utf8_lossy(name)), false))
}

/// An ACL as XFS stores it (a count, then a tag, an id and permissions for
/// each entry) in the form of `getxattr` (version 2).
fn acl_to_xattr(stored: &[u8]) -> Result<Vec<u8>, DiskError> {
    let damaged = || {
        invalid(crate::n_!(
            "an access control list of an XFS file is damaged"
        ))
    };
    if stored.len() < 4 {
        return Err(damaged());
    }
    let entries = usize::try_from(be32(stored, 0))
        .ok()
        .and_then(|count| count.checked_mul(12))
        .and_then(|len| stored[4..].get(..len))
        .ok_or_else(damaged)?;
    let mut out = 2_u32.to_le_bytes().to_vec();
    for entry in entries.as_chunks::<12>().0 {
        let tag = u16::try_from(be32(entry, 0)).map_err(|_| damaged())?;
        // Only users and groups (named ones) have an id.
        let id = match tag {
            0x02 | 0x08 => be32(entry, 4),
            0x01 | 0x04 | 0x10 | 0x20 => u32::MAX,
            _ => return Err(damaged()),
        };
        out.extend_from_slice(&tag.to_le_bytes());
        out.extend_from_slice(&be16(entry, 8).to_le_bytes());
        out.extend_from_slice(&id.to_le_bytes());
    }
    Ok(out)
}

/// The extended attributes of `inode`, within the bounds of [`Extended`].
pub(super) fn read<R: Read + Seek>(
    sb: &Superblock,
    blocks: &mut Blocks<R>,
    inode: &Inode,
) -> Result<Extended, DiskError> {
    let mut collector = Collector::default();
    if let Some(fork) = &inode.attributes {
        let mut reader = Reader {
            sb,
            blocks,
            owner: inode.number,
            fork,
        };
        match fork.format {
            Format::Local => {
                for entry in short_entries(&fork.bytes)? {
                    reader.add(&mut collector, &entry)?;
                }
            }
            // An empty fork: every attribute was removed.
            Format::Extents if fork.extents == 0 => {}
            Format::Extents | Format::Tree => reader.leaves(&mut collector)?,
            Format::Device => return Err(damaged()),
        }
    }
    Ok(collector.extended)
}

#[cfg(test)]
mod tests {
    use super::super::super::acl_text;
    use super::*;

    #[test]
    fn acls_convert_to_the_getxattr_form() {
        let mut stored = 5_u32.to_be_bytes().to_vec();
        for (tag, id, permissions) in [
            (0x01_u32, 0_u32, 6_u16),
            (0x02, 1234, 4),
            (0x04, 0, 4),
            (0x10, 0, 5),
            (0x20, 0, 0),
        ] {
            stored.extend(tag.to_be_bytes());
            stored.extend(id.to_be_bytes());
            stored.extend(permissions.to_be_bytes());
            stored.extend([0, 0]);
        }
        let value = acl_to_xattr(&stored).unwrap();
        assert_eq!(
            acl_text(&value).unwrap(),
            "user::rw-,user:1234:r--,group::r--,mask::r-x,other::---"
        );
        assert!(acl_to_xattr(&stored[..stored.len() - 1]).is_err());
        assert!(acl_to_xattr(&[0, 0]).is_err());
        stored[..4].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(acl_to_xattr(&stored).is_err());
        assert!(acl_to_xattr(&[0, 0, 0, 1, 0, 0, 0, 0x40, 0, 0, 0, 0, 0, 0, 0, 0]).is_err());
    }

    #[test]
    fn what_the_kernel_does_not_list_has_no_name() {
        assert_eq!(full_name(0, b"a"), Some(("user.a".into(), false)));
        assert_eq!(full_name(ROOT, b"a"), Some(("trusted.a".into(), false)));
        assert_eq!(full_name(SECURE, b"a"), Some(("security.a".into(), false)));
        assert_eq!(full_name(PARENT, b"a"), None);
        assert_eq!(full_name(INCOMPLETE, b"a"), None);
    }
}

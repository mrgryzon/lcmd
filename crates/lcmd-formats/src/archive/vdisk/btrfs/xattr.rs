//! Extended attributes of Btrfs inodes. Each is an entry of an `XATTR_ITEM`
//! item keyed by the inode and the hash of its name (CRC-32C seeded with
//! `!1`, as the kernel's `btrfs_name_hash`); names with one hash share an
//! item. An entry is laid out like a folder entry: a 30-byte head (a location
//! key that is not used, the transaction, the lengths of the value and the
//! name, and the type `FT_XATTR`), then the name and the value. POSIX ACLs
//! (`system.posix_acl_access`, `system.posix_acl_default`) are stored in the
//! form `getxattr` returns, which [`super::super::acl_text`] decodes as it
//! is.
//!
//! Entries are checked as the kernel's tree checker checks them (the type,
//! the name length, the lengths within the item, the hash of the name in the
//! key): a damaged entry fails the read. Attributes past the bound of
//! [`Extended`] and a second attribute of one name are left out and named
//! ([`Extended::omit_xattr`]), so that Unpack reports them instead of
//! failing. At most [`MAX_ENTRIES`] entries of a file are looked at.
use std::collections::HashSet;
use std::io::{Read, Seek};

use super::super::filesystem::Extended;
use super::super::{DiskError, invalid, le16};
use super::checksum::crc32c_update;
use super::format::{Key, TreeRoot, XATTR_ITEM};
use super::log::TreeLog;
use super::tree::TreeReader;

/// The type of an extended attribute entry.
pub const FT_XATTR: u8 = 8;
/// Bytes of an entry before its name.
const HEAD: usize = 30;
/// Names are at most this long (`XATTR_NAME_MAX`).
const MAX_NAME: usize = 255;
/// Entries of one file looked at, at most: far more than fit in
/// [`super::super::filesystem::MAX_XATTR_BYTES`] (each has a name), so a
/// file with more has left out many already; the rest are not looked at.
pub const MAX_ENTRIES: usize = 1 << 16;

/// One extended attribute as stored.
#[derive(Debug, PartialEq, Eq)]
pub struct Entry<'a> {
    pub name: &'a [u8],
    pub value: &'a [u8],
}

/// The hash of an attribute name, the offset of its item's key.
pub fn name_hash(name: &[u8]) -> u64 {
    u64::from(crc32c_update(!1, name))
}

fn damaged() -> DiskError {
    invalid(crate::n_!(
        "the extended attributes of a Btrfs file are damaged"
    ))
}

/// The entries of the `XATTR_ITEM` item `data` whose key offset is `hash`.
pub fn parse(mut data: &[u8], hash: u64) -> Result<Vec<Entry<'_>>, DiskError> {
    if data.is_empty() {
        return Err(damaged());
    }
    let mut entries = Vec::new();
    while !data.is_empty() {
        if data.len() < HEAD {
            return Err(damaged());
        }
        let value_len = usize::from(le16(data, 25));
        let name_len = usize::from(le16(data, 27));
        if data[29] != FT_XATTR || name_len == 0 || name_len > MAX_NAME {
            return Err(damaged());
        }
        // At most 30 + 255 + 65535: no overflow.
        let end = HEAD + name_len + value_len;
        if data.len() < end {
            return Err(damaged());
        }
        let name = &data[HEAD..HEAD + name_len];
        if name.contains(&0) || name_hash(name) != hash {
            return Err(damaged());
        }
        entries.push(Entry {
            name,
            value: &data[HEAD + name_len..end],
        });
        data = &data[end..];
    }
    Ok(entries)
}

/// The attributes of a file as they are found, within the bounds.
#[derive(Default)]
struct Collector {
    extended: Extended,
    names: HashSet<String>,
    looked_at: usize,
}

impl Collector {
    /// Adds `entries`; `false` once [`MAX_ENTRIES`] have been looked at.
    fn add(&mut self, entries: Vec<Entry<'_>>) -> bool {
        for entry in entries {
            self.looked_at += 1;
            if self.looked_at > MAX_ENTRIES {
                return false;
            }
            // Names that are not UTF-8 are shown with replacement characters.
            let name = String::from_utf8_lossy(entry.name).into_owned();
            if self.names.contains(&name)
                || self
                    .extended
                    .add_xattr(name.clone(), entry.value.to_vec())
                    .is_err()
            {
                self.extended.omit_xattr(&name);
            } else {
                self.names.insert(name);
            }
        }
        true
    }
}

/// The extended attributes of the inode `inode` of the tree `root`, with the
/// log `log` of that tree laid over them as its replay would: an inode the
/// log holds has the log's attributes only (the replay deletes the others);
/// otherwise an item of the log replaces the committed item of its hash.
/// Committed attributes come first, in key order, then those of the log.
pub fn read<R: Read + Seek>(
    reader: &mut TreeReader<R>,
    root: TreeRoot,
    inode: u64,
    log: Option<&TreeLog>,
) -> Result<Extended, DiskError> {
    let logged = log.and_then(|log| log.xattrs.get(&inode));
    let mut collector = Collector::default();
    let mut more = true;
    if !log.is_some_and(|log| log.inodes.contains_key(&inode)) {
        let mut cursor = reader.seek(root, Key::new(inode, XATTR_ITEM, 0))?;
        while let Some(item) = cursor.next(reader)? {
            if item.key.objectid != inode || item.key.kind != XATTR_ITEM {
                break;
            }
            // Sorted by hash (log items are read in key order).
            if logged.is_some_and(|items| {
                items
                    .binary_search_by_key(&item.key.offset, |(hash, _)| *hash)
                    .is_ok()
            }) {
                continue;
            }
            if !collector.add(parse(item.data(), item.key.offset)?) {
                more = false;
                break;
            }
        }
    }
    if more {
        for (hash, data) in logged.into_iter().flatten() {
            if !collector.add(parse(data, *hash)?) {
                break;
            }
        }
    }
    Ok(collector.extended)
}

#[cfg(test)]
mod tests {
    use super::super::super::filesystem::{MAX_OMITTED_XATTRS, MAX_XATTR_BYTES};
    use super::*;

    /// An entry of an `XATTR_ITEM` item.
    fn entry(name: &[u8], value: &[u8]) -> Vec<u8> {
        let mut out = vec![0; HEAD];
        out[25..27].copy_from_slice(&u16::try_from(value.len()).unwrap().to_le_bytes());
        out[27..29].copy_from_slice(&u16::try_from(name.len()).unwrap().to_le_bytes());
        out[29] = FT_XATTR;
        out.extend_from_slice(name);
        out.extend_from_slice(value);
        out
    }

    #[test]
    fn names_hash_as_the_kernel_hashes_them() {
        // From `btrfs inspect-internal dump-tree` of a volume made by
        // mkfs.btrfs --rootdir.
        assert_eq!(name_hash(b"user.comment"), 3_011_624_986);
        assert_eq!(name_hash(b"system.posix_acl_access"), 2_038_346_239);
        assert_eq!(name_hash(b"system.posix_acl_default"), 367_492_571);
    }

    #[test]
    fn items_with_several_entries_parse() {
        // Two names in one item (as if their hashes were equal): the hash of
        // each must match, so only an item of one name parses here.
        let item = entry(b"user.comment", b"hello");
        assert_eq!(
            parse(&item, name_hash(b"user.comment")).unwrap(),
            [Entry {
                name: b"user.comment",
                value: b"hello"
            }]
        );
        let mut two = item.clone();
        two.extend(entry(b"user.comment", b""));
        assert_eq!(parse(&two, name_hash(b"user.comment")).unwrap().len(), 2);
    }

    /// Regression: malformed entries fail with "damaged" and never panic.
    #[test]
    fn malformed_items_are_damaged() {
        let name = b"user.comment";
        let hash = name_hash(name);
        let good = entry(name, b"hello");
        let mut cases: Vec<Vec<u8>> = vec![
            // Empty, and shorter than a head.
            Vec::new(),
            good[..HEAD - 1].to_vec(),
            // Cut in the name and in the value.
            good[..HEAD + 3].to_vec(),
            good[..good.len() - 1].to_vec(),
            // A second entry cut short.
            [good.clone(), good[..10].to_vec()].concat(),
        ];
        // The value or the name longer than the item (up to the largest
        // lengths).
        for (at, value) in [(25, 6_u16), (25, u16::MAX), (27, 13), (27, u16::MAX)] {
            let mut bad = good.clone();
            bad[at..at + 2].copy_from_slice(&value.to_le_bytes());
            cases.push(bad);
        }
        // No name, a name longer than any, a NUL in the name, another type,
        // and a name whose hash is not the key's.
        let mut bad = good.clone();
        bad[27..29].copy_from_slice(&0_u16.to_le_bytes());
        cases.push(bad);
        cases.push(entry(&[b'a'; 256], b""));
        cases.push(entry(b"user.a\0b", b""));
        let mut bad = good.clone();
        bad[29] = 1;
        cases.push(bad);
        cases.push(entry(b"user.other", b"hello"));
        for (index, case) in cases.iter().enumerate() {
            let error = parse(case, hash).unwrap_err();
            assert!(error.to_string().contains("damaged"), "{index}: {error}");
        }
    }

    /// Regression: attributes past the bound and a second one of one name are
    /// left out and named, and the walk stops after `MAX_ENTRIES`.
    #[test]
    fn too_many_and_duplicate_attributes_are_left_out() {
        let big = vec![b'x'; MAX_XATTR_BYTES / 2];
        let mut collector = Collector::default();
        let entries = vec![
            Entry {
                name: b"user.a",
                value: &big,
            },
            Entry {
                name: b"user.a",
                value: b"again",
            },
            Entry {
                name: b"user.b",
                value: &big,
            },
            Entry {
                name: b"user.c",
                value: b"small",
            },
        ];
        assert!(collector.add(entries));
        let names: Vec<&str> = collector
            .extended
            .xattrs()
            .iter()
            .map(|xattr| xattr.name.as_str())
            .collect();
        assert_eq!(names, ["user.a", "user.c"]);
        assert_eq!(collector.extended.omitted_xattrs(), ["user.a", "user.b"]);
        assert_eq!(collector.extended.omitted_xattr_count(), 2);
        let mut collector = Collector::default();
        let many: Vec<Entry<'_>> = (0..=MAX_ENTRIES)
            .map(|_| Entry {
                name: b"user.same",
                value: b"",
            })
            .collect();
        assert!(!collector.add(many));
        assert_eq!(collector.extended.xattrs().len(), 1);
        assert_eq!(collector.extended.omitted_xattr_count(), MAX_ENTRIES - 1);
        assert_eq!(
            collector.extended.omitted_xattrs().len(),
            MAX_OMITTED_XATTRS
        );
    }
}

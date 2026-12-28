//! The log tree, replayed in memory. A file system that was not cleanly
//! unmounted after an fsync has a log root in its superblock: the log root
//! tree holds one log tree per subvolume with the items written since the
//! last commit. The kernel replays them at the next mount; the reader never
//! writes to the image, so it lays them over the committed trees while
//! reading, as the replay would:
//!
//! - an inode item of the log replaces the committed one (sizes, modes, times;
//!   a regular file ends at the logged size);
//! - a file extent of the log replaces what the committed extents hold in its
//!   range ([`super::file`]);
//! - in a folder, the ranges of indexes (`DIR_LOG_INDEX`) and of name hashes
//!   (`DIR_LOG_ITEM`) the log holds in full drop the committed entries in
//!   them, so names deleted since the commit disappear; the log's entries are
//!   added, and replace committed entries of the same name;
//! - an inode reference of the log (its names in one folder) drops the
//!   committed names of that inode in that folder that the log does not have
//!   (renames), and adds the log's names to the folder;
//! - data checksums of the log are used for the data it points to;
//! - an extended attribute item of the log replaces the committed item of its
//!   name hash, and an inode the log holds has the log's attributes only
//!   ([`super::xattr`]).
//!
//! The log is read once, when the volume is opened, bounded by
//! [`MAX_LOG_ITEMS`] items and [`MAX_LOG_BYTES`] bytes of item data. A log
//! that is damaged in any way (an unreadable block, an item that does not
//! parse, a range that ends before it starts, too large) is ignored as a whole
//! and the committed state is shown, with a note.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Seek};
use std::sync::Arc;

use super::super::{DiskError, invalid, le64};
use super::csum::LogCsum;
use super::format::{
    DIR_INDEX, DIR_ITEM, DIR_LOG_INDEX, DIR_LOG_ITEM, DirEntry, EXTENT_CSUM, EXTENT_CSUM_OBJECTID,
    EXTENT_DATA, Extent, FS_TREE, INODE_EXTREF, INODE_ITEM, INODE_REF, Inode, InodeRef, Key,
    ROOT_ITEM, RootItem, TREE_LOG, TreeRoot, XATTR_ITEM,
};
use super::tree::TreeReader;

/// Items of the log trees looked at, at most (committed references read for
/// the replay count too).
pub const MAX_LOG_ITEMS: usize = 1 << 16;
/// Bytes of log item data kept, at most.
pub const MAX_LOG_BYTES: usize = 16 << 20;

/// A file extent item of the log tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogExtent {
    /// The file offset (the key's offset).
    pub start: u64,
    /// The item (checked to parse).
    pub item: Box<[u8]>,
}

/// What the log says about one folder.
#[derive(Debug, Default)]
pub struct DirLog {
    /// Ranges (inclusive) of `DIR_INDEX` keys whose committed entries the log
    /// replaces; sorted, disjoint.
    index_ranges: Vec<(u64, u64)>,
    /// The same for `DIR_ITEM` keys (name hashes).
    item_ranges: Vec<(u64, u64)>,
    /// Entries by index.
    index_entries: BTreeMap<u64, DirEntry>,
    /// Entries by name hash (several per item), and the names of inode
    /// references.
    item_entries: Vec<DirEntry>,
    /// Names the replay of inode references removes.
    removed: HashSet<Vec<u8>>,
}

/// Sorts `ranges` and merges the ones that overlap or touch.
fn merge_ranges(ranges: &mut Vec<(u64, u64)>) {
    ranges.sort_unstable();
    let mut merged: Vec<(u64, u64)> = Vec::with_capacity(ranges.len());
    for &(start, end) in ranges.iter() {
        match merged.last_mut() {
            Some(last) if start <= last.1.saturating_add(1) => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    *ranges = merged;
}

/// Whether `offset` lies in one of `ranges` (sorted, disjoint).
fn in_ranges(ranges: &[(u64, u64)], offset: u64) -> bool {
    let at = ranges.partition_point(|range| range.0 <= offset);
    at.checked_sub(1).is_some_and(|at| offset <= ranges[at].1)
}

impl DirLog {
    /// Whether the log has index entries or index ranges for the folder: then
    /// its `DIR_INDEX` items are the listing, even when none is left.
    pub fn has_index(&self) -> bool {
        !self.index_entries.is_empty() || !self.index_ranges.is_empty()
    }

    /// The entries of the folder: the committed entries `committed` (key
    /// offset, entry) of the kind `kind` (`DIR_INDEX` or `DIR_ITEM`) with the
    /// log laid over them.
    pub fn merge(&self, kind: u8, committed: Vec<(u64, DirEntry)>) -> Vec<DirEntry> {
        let (ranges, added): (&[(u64, u64)], Vec<&DirEntry>) = if kind == DIR_INDEX {
            (&self.index_ranges, self.index_entries.values().collect())
        } else {
            (&self.item_ranges, self.item_entries.iter().collect())
        };
        // Each name once (the first the log has).
        let mut added_names: HashSet<&[u8]> = HashSet::new();
        let added: Vec<&DirEntry> = added
            .into_iter()
            .filter(|entry| added_names.insert(entry.name.as_slice()))
            .collect();
        let mut entries: Vec<DirEntry> = committed
            .into_iter()
            .filter(|(offset, entry)| {
                !in_ranges(ranges, *offset)
                    && !self.removed.contains(&entry.name)
                    && !added_names.contains(entry.name.as_slice())
            })
            .map(|(_, entry)| entry)
            .collect();
        entries.extend(added.into_iter().cloned());
        entries
    }
}

/// The extended attribute items of an inode in the log: (name hash, item),
/// sorted by hash (checked to parse).
pub type LogXattrs = Vec<(u64, Box<[u8]>)>;

/// What the log says about one subvolume.
#[derive(Debug, Default)]
pub struct TreeLog {
    pub inodes: HashMap<u64, Inode>,
    pub dirs: HashMap<u64, DirLog>,
    /// File extents by inode, sorted by file offset.
    pub extents: HashMap<u64, Arc<[LogExtent]>>,
    /// A name of each inode the log has references of (for messages).
    pub names: HashMap<u64, Vec<u8>>,
    /// Extended attribute items by inode.
    pub xattrs: HashMap<u64, LogXattrs>,
}

/// The log tree of a volume, ready to be laid over the committed trees.
#[derive(Debug, Default)]
pub struct LogOverlay {
    /// By subvolume (tree id).
    pub trees: HashMap<u64, TreeLog>,
    /// Data checksums, sorted by address.
    pub csums: Arc<[LogCsum]>,
}

/// Counts the items and bytes read.
#[derive(Default)]
struct Budget {
    items: usize,
    bytes: usize,
}

impl Budget {
    fn take(&mut self, bytes: usize) -> Result<(), DiskError> {
        self.items += 1;
        self.bytes = self.bytes.saturating_add(bytes);
        if self.items > MAX_LOG_ITEMS || self.bytes > MAX_LOG_BYTES {
            return Err(invalid(crate::n_!("the Btrfs log tree is too large")));
        }
        Ok(())
    }
}

/// Reads the log tree at `log_root`. `committed` gives the root of the
/// committed tree of a subvolume (`None`: it does not exist, and its log is
/// skipped, as the kernel does).
pub fn read<R: Read + Seek>(
    reader: &mut TreeReader<R>,
    log_root: TreeRoot,
    csum_size: usize,
    mut committed: impl FnMut(&mut TreeReader<R>, u64) -> Result<Option<TreeRoot>, DiskError>,
) -> Result<LogOverlay, DiskError> {
    let mut budget = Budget::default();
    let mut roots = Vec::new();
    let mut cursor = reader.seek(log_root, Key::new(0, 0, 0))?;
    while let Some(item) = cursor.next(reader)? {
        budget.take(item.data().len())?;
        if item.key.objectid == TREE_LOG && item.key.kind == ROOT_ITEM {
            roots.push((item.key.offset, RootItem::parse(item.data())?.root));
        }
    }
    let mut overlay = LogOverlay::default();
    let mut csums = Vec::new();
    for (tree, log) in roots {
        if tree != FS_TREE
            && !(super::format::FIRST_FREE..=super::format::LAST_FREE).contains(&tree)
        {
            return Err(invalid(crate::n_!(
                "the Btrfs log tree names an invalid subvolume"
            )));
        }
        let Some(root) = committed(reader, tree)? else {
            continue;
        };
        let mut found = TreeLog::default();
        let mut refs = Vec::new();
        read_tree(
            reader,
            log,
            csum_size,
            &mut budget,
            &mut found,
            &mut refs,
            &mut csums,
        )?;
        replay_refs(reader, root, &mut budget, &mut found, refs)?;
        for dir in found.dirs.values_mut() {
            merge_ranges(&mut dir.index_ranges);
            merge_ranges(&mut dir.item_ranges);
        }
        overlay.trees.insert(tree, found);
    }
    csums.sort_by_key(|run: &LogCsum| run.start);
    overlay.csums = csums.into();
    Ok(overlay)
}

/// A name of an inode in the log: its inode, the name, and whether it came
/// from an extended reference.
type LoggedRef = (u64, InodeRef, bool);

/// Reads the items of the log tree `log` of one subvolume into `found`.
fn read_tree<R: Read + Seek>(
    reader: &mut TreeReader<R>,
    log: TreeRoot,
    csum_size: usize,
    budget: &mut Budget,
    found: &mut TreeLog,
    refs: &mut Vec<LoggedRef>,
    csums: &mut Vec<LogCsum>,
) -> Result<(), DiskError> {
    let mut extents: HashMap<u64, Vec<LogExtent>> = HashMap::new();
    let mut cursor = reader.seek(log, Key::new(0, 0, 0))?;
    while let Some(item) = cursor.next(reader)? {
        let data = item.data();
        budget.take(data.len())?;
        let key = item.key;
        match key.kind {
            INODE_ITEM => {
                found.inodes.insert(key.objectid, Inode::parse(data)?);
            }
            INODE_REF | INODE_EXTREF => {
                let extended = key.kind == INODE_EXTREF;
                for name in InodeRef::parse_all(data, key.offset, extended)? {
                    refs.push((key.objectid, name, extended));
                }
            }
            DIR_INDEX => {
                let mut entries = DirEntry::parse_all(data)?;
                let entry = entries
                    .pop()
                    .filter(|_| entries.is_empty())
                    .ok_or(invalid(crate::n_!("a Btrfs folder index entry is damaged")))?;
                found
                    .dirs
                    .entry(key.objectid)
                    .or_default()
                    .index_entries
                    .insert(key.offset, entry);
            }
            DIR_ITEM => {
                let entries = DirEntry::parse_all(data)?;
                found
                    .dirs
                    .entry(key.objectid)
                    .or_default()
                    .item_entries
                    .extend(entries);
            }
            DIR_LOG_INDEX | DIR_LOG_ITEM => {
                if data.len() < 8 || le64(data, 0) < key.offset {
                    return Err(invalid(crate::n_!("a Btrfs log range is damaged")));
                }
                let dir = found.dirs.entry(key.objectid).or_default();
                let ranges = if key.kind == DIR_LOG_INDEX {
                    &mut dir.index_ranges
                } else {
                    &mut dir.item_ranges
                };
                ranges.push((key.offset, le64(data, 0)));
            }
            EXTENT_DATA => {
                Extent::parse(data)
                    .map_err(|_| invalid(crate::n_!("a Btrfs file extent is damaged")))?;
                extents.entry(key.objectid).or_default().push(LogExtent {
                    start: key.offset,
                    item: data.into(),
                });
            }
            EXTENT_CSUM if key.objectid == EXTENT_CSUM_OBJECTID => {
                if data.is_empty() || !data.len().is_multiple_of(csum_size) {
                    return Err(invalid(crate::n_!("a Btrfs checksum item is damaged")));
                }
                csums.push(LogCsum {
                    start: key.offset,
                    sums: data.into(),
                });
            }
            XATTR_ITEM => {
                super::xattr::parse(data, key.offset)?;
                found
                    .xattrs
                    .entry(key.objectid)
                    .or_default()
                    .push((key.offset, data.into()));
            }
            // Orphan items and the like: not shown.
            _ => {}
        }
    }
    // In key order: sorted by file offset already.
    found.extents = extents
        .into_iter()
        .map(|(inode, list)| (inode, list.into()))
        .collect();
    Ok(())
}

/// Replays the inode references `refs` of the log: the committed names of
/// each inode in each folder the log has names of are replaced by the log's.
fn replay_refs<R: Read + Seek>(
    reader: &mut TreeReader<R>,
    root: TreeRoot,
    budget: &mut Budget,
    found: &mut TreeLog,
    refs: Vec<LoggedRef>,
) -> Result<(), DiskError> {
    // The log's names by inode, folder and kind of reference.
    let mut groups: BTreeMap<(u64, u64, bool), Vec<InodeRef>> = BTreeMap::new();
    for (inode, name, extended) in refs {
        groups
            .entry((inode, name.parent, extended))
            .or_default()
            .push(name);
    }
    for ((inode, parent, extended), names) in groups {
        let mut committed = Vec::new();
        if extended {
            let mut cursor = reader.seek(root, Key::new(inode, INODE_EXTREF, 0))?;
            while let Some(item) = cursor.next(reader)? {
                if item.key.objectid != inode || item.key.kind != INODE_EXTREF {
                    break;
                }
                budget.take(0)?;
                committed.extend(InodeRef::parse_all(item.data(), 0, true)?);
            }
        } else if let Some(item) = reader.lookup(root, Key::new(inode, INODE_REF, parent))? {
            budget.take(0)?;
            committed = InodeRef::parse_all(item.data(), parent, false)?;
        }
        let dir = found.dirs.entry(parent).or_default();
        for old in committed {
            if old.parent == parent && !names.iter().any(|name| name.name == old.name) {
                dir.removed.insert(old.name);
            }
        }
        for name in names {
            let entry = DirEntry {
                location: Key::new(inode, INODE_ITEM, 0),
                name: name.name,
            };
            dir.item_entries.push(entry.clone());
            found
                .names
                .entry(inode)
                .or_insert_with(|| entry.name.clone());
            dir.index_entries.entry(name.index).or_insert(entry);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_merge_and_hold_their_ends() {
        let mut ranges = vec![(10, 20), (0, 3), (21, 25), (40, 50), (45, 46), (4, 4)];
        merge_ranges(&mut ranges);
        assert_eq!(ranges, [(0, 4), (10, 25), (40, 50)]);
        for (offset, inside) in [
            (0, true),
            (4, true),
            (5, false),
            (25, true),
            (26, false),
            (50, true),
            (51, false),
        ] {
            assert_eq!(in_ranges(&ranges, offset), inside, "{offset}");
        }
        let mut whole = vec![(0, u64::MAX), (5, 6)];
        merge_ranges(&mut whole);
        assert_eq!(whole, [(0, u64::MAX)]);
        assert!(in_ranges(&whole, u64::MAX));
    }

    #[test]
    fn the_log_is_bounded() {
        let mut budget = Budget::default();
        for _ in 0..MAX_LOG_ITEMS {
            budget.take(1).unwrap();
        }
        assert!(budget.take(0).is_err());
        let mut budget = Budget::default();
        budget.take(MAX_LOG_BYTES).unwrap();
        let error = budget.take(1).unwrap_err();
        assert!(error.to_string().contains("too large"), "{error}");
    }

    #[test]
    fn log_entries_replace_committed_ones() {
        let entry = |inode: u64, name: &str| DirEntry {
            location: Key::new(inode, INODE_ITEM, 0),
            name: name.as_bytes().to_vec(),
        };
        let mut dir = DirLog {
            index_ranges: vec![(5, 6)],
            ..DirLog::default()
        };
        dir.index_entries.insert(9, entry(300, "same"));
        dir.index_entries.insert(10, entry(301, "same"));
        dir.removed.insert(b"renamed".to_vec());
        let merged = dir.merge(
            DIR_INDEX,
            vec![
                (2, entry(257, "kept")),
                (3, entry(258, "same")),
                (4, entry(259, "renamed")),
                (5, entry(260, "deleted")),
            ],
        );
        assert_eq!(merged, [entry(257, "kept"), entry(300, "same")]);
        assert!(dir.has_index());
        assert!(!DirLog::default().has_index());
    }
}

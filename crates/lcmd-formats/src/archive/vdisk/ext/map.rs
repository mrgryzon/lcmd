//! Where the data of an inode lies: extent trees (checked headers, depth
//! falling by one a level, extent blocks' checksums, extents inside the file
//! system; unwritten extents read as zeros) and the block maps of ext2 and
//! ext3 (direct, indirect, double and triple indirect blocks; a zero pointer
//! is a hole over everything below it). Inline data is read by
//! [`inline_data`].
use std::io::{Read, Seek};
use std::sync::Arc;

use super::super::{DiskError, invalid, le16, le32};
use super::blocks::Blocks;
use super::checksum::crc32c;
use super::inode::{EXTENTS_FL, I_BLOCK_LEN, INLINE_DATA_FL, Inode};
use super::superblock::{Superblock, checksum_refusal};
use super::xattr;

/// The magic of an extent tree node header.
const EXTENT_MAGIC: u16 = 0xF30A;
/// The deepest extent tree the kernel makes.
const MAX_EXTENT_DEPTH: u16 = 5;
/// The longest initialized extent; longer lengths mark unwritten extents.
const INIT_MAX_LEN: u16 = 32768;
/// Block numbers in a logical block of an extent (32 bits).
const MAX_LOGICAL: u64 = 1 << 32;

/// Where a run of logical blocks of a file lies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mapping {
    /// `len` blocks from the block `physical`.
    Data { physical: u64, len: u64 },
    /// `len` blocks that read as zeros (a hole, an unwritten extent).
    Zeros { len: u64 },
}

impl Mapping {
    pub fn len(self) -> u64 {
        match self {
            Self::Data { len, .. } | Self::Zeros { len } => len,
        }
    }
}

/// Where the logical block `logical` of `inode` lies, and how many blocks
/// after it lie the same way.
pub(super) fn map<R: Read + Seek>(
    sb: &Superblock,
    blocks: &mut Blocks<R>,
    inode: &Inode,
    logical: u64,
) -> Result<Mapping, DiskError> {
    if inode.has(INLINE_DATA_FL) {
        return Err(invalid(crate::n_!("an ext inode is damaged")));
    }
    if inode.has(EXTENTS_FL) {
        extent_map(sb, blocks, inode, logical)
    } else {
        block_map(blocks, inode, logical)
    }
}

/// A checked extent tree node header: (entries, max, depth).
fn header(node: &[u8]) -> Result<(usize, usize, u16), DiskError> {
    let damaged = || invalid(crate::n_!("an ext extent tree is damaged"));
    if node.len() < 12 || le16(node, 0) != EXTENT_MAGIC {
        return Err(damaged());
    }
    let entries = usize::from(le16(node, 2));
    let max = usize::from(le16(node, 4));
    let depth = le16(node, 6);
    if entries > max || 12 + 12 * max > node.len() || depth > MAX_EXTENT_DEPTH {
        return Err(damaged());
    }
    Ok((entries, max, depth))
}

/// The index of the last of `count` entries (12 bytes each from byte 12 of
/// `node`) whose first logical block is at most `logical`, and the first
/// logical block of the entry after it, if any.
fn find(node: &[u8], count: usize, logical: u64) -> (Option<usize>, Option<u64>) {
    let start = |index: usize| u64::from(le32(node, 12 + 12 * index));
    // Entries are sorted; a damaged node gives a wrong but bounded answer.
    let (mut low, mut high) = (0, count);
    while low < high {
        let middle = usize::midpoint(low, high);
        if start(middle) <= logical {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    let next = (low < count).then(|| start(low));
    (low.checked_sub(1), next)
}

fn extent_map<R: Read + Seek>(
    sb: &Superblock,
    blocks: &mut Blocks<R>,
    inode: &Inode,
    logical: u64,
) -> Result<Mapping, DiskError> {
    let damaged = || invalid(crate::n_!("an ext extent tree is damaged"));
    let mut node: Arc<[u8]> = Arc::from(&inode.block[..]);
    // The first logical block past this node's range.
    let mut limit = MAX_LOGICAL;
    let mut expected = None;
    if logical >= MAX_LOGICAL {
        return Ok(Mapping::Zeros { len: u64::MAX });
    }
    loop {
        let (entries, _, depth) = header(&node)?;
        if expected.is_some_and(|expected| expected != depth) {
            return Err(damaged());
        }
        let (found, next) = find(&node, entries, logical);
        let next = next.map_or(limit, |next| next.min(limit));
        if depth == 0 {
            if let Some(index) = found {
                let at = 12 + 12 * index;
                let start = u64::from(le32(&node, at));
                let raw_len = le16(&node, at + 4);
                let (len, unwritten) = if raw_len > INIT_MAX_LEN {
                    (u64::from(raw_len - INIT_MAX_LEN), true)
                } else {
                    (u64::from(raw_len), false)
                };
                if len == 0 {
                    return Err(damaged());
                }
                let physical =
                    (u64::from(le16(&node, at + 6)) << 32) | u64::from(le32(&node, at + 8));
                if !blocks.contains(physical, len) || physical < sb.first_data_block {
                    return Err(invalid(crate::n_!(
                        "an ext extent points outside the file system"
                    )));
                }
                if logical < start + len {
                    let left = (start + len - logical).min(next.saturating_sub(logical).max(1));
                    return Ok(if unwritten {
                        Mapping::Zeros { len: left }
                    } else {
                        Mapping::Data {
                            physical: physical + (logical - start),
                            len: left,
                        }
                    });
                }
            }
            return Ok(Mapping::Zeros {
                len: next.saturating_sub(logical).max(1),
            });
        }
        let Some(index) = found else {
            return Ok(Mapping::Zeros {
                len: next.saturating_sub(logical).max(1),
            });
        };
        let at = 12 + 12 * index;
        let child = (u64::from(le16(&node, at + 8)) << 32) | u64::from(le32(&node, at + 4));
        limit = next;
        expected = Some(depth - 1);
        node = blocks.block(child)?;
        if sb.metadata_csum() {
            let (_, max, _) = header(&node)?;
            let tail = 12 + 12 * max;
            if tail + 4 > node.len() {
                return Err(damaged());
            }
            let stored = le32(&node, tail);
            let computed = crc32c(inode.csum_seed, &node[..tail]);
            if stored != computed {
                return Err(checksum_refusal("extent block", child, stored, computed).into());
            }
        }
    }
}

fn block_map<R: Read + Seek>(
    blocks: &mut Blocks<R>,
    inode: &Inode,
    logical: u64,
) -> Result<Mapping, DiskError> {
    let per = blocks.block_size() / 4;
    let pointer =
        |data: &[u8], index: u64| u64::from(le32(data, usize::try_from(index).unwrap_or(0) * 4));
    // Which slot of i_block, and how many levels of indirect blocks below it.
    let (slot, mut index, mut levels) = if logical < 12 {
        (logical, logical, 0)
    } else if logical - 12 < per {
        (12, logical - 12, 1)
    } else if logical - 12 - per < per * per {
        (13, logical - 12 - per, 2)
    } else if logical - 12 - per - per * per < per * per * per {
        (14, logical - 12 - per - per * per, 3)
    } else {
        return Ok(Mapping::Zeros { len: u64::MAX });
    };
    if levels == 0 {
        return Ok(run(&inode.block[..48], index, 12, pointer, blocks));
    }
    let mut block = pointer(&inode.block, slot);
    loop {
        // The blocks the subtree under `block` covers from `index`.
        let span = per.pow(levels);
        if block == 0 {
            return Ok(Mapping::Zeros { len: span - index });
        }
        let data = blocks.block(block)?;
        if levels == 1 {
            return Ok(run(&data, index, per, pointer, blocks));
        }
        let below = span / per;
        block = pointer(&data, index / below);
        index %= below;
        levels -= 1;
    }
}

/// The run that starts at the entry `index` of the `count` block pointers in
/// `data`: contiguous blocks, or zero pointers.
fn run<R: Read + Seek>(
    data: &[u8],
    index: u64,
    count: u64,
    pointer: impl Fn(&[u8], u64) -> u64,
    blocks: &Blocks<R>,
) -> Mapping {
    let first = pointer(data, index);
    let mut len = 1;
    if first == 0 {
        while index + len < count && pointer(data, index + len) == 0 {
            len += 1;
        }
        return Mapping::Zeros { len };
    }
    while index + len < count && pointer(data, index + len) == first + len {
        len += 1;
    }
    if blocks.contains(first, len) {
        Mapping::Data {
            physical: first,
            len,
        }
    } else {
        // Checked when read: outside the file system.
        Mapping::Data {
            physical: u64::MAX,
            len: 1,
        }
    }
}

/// The inline data of `inode` (`INLINE_DATA_FL`): `i_block`, then the value
/// of its `system.data` attribute, cut to the inode's size.
pub(super) fn inline_data(inode: &Inode) -> Result<Vec<u8>, DiskError> {
    let mut data = inode.block.to_vec();
    if inode.size > I_BLOCK_LEN as u64 {
        let more = xattr::inline_data_value(&inode.xattrs)?;
        data.extend_from_slice(&more);
    }
    let size = usize::try_from(inode.size).unwrap_or(usize::MAX);
    if size > data.len() {
        return Err(invalid(crate::n_!("an ext inode is damaged")));
    }
    data.truncate(size);
    Ok(data)
}

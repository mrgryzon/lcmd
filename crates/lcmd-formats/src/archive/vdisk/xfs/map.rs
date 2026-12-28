//! Where the blocks of a fork lie: the extent list in the inode, or the
//! B+tree of extents whose root the inode holds. Every extent is checked
//! against its allocation group; the levels of a tree fall by one at each
//! step, so that a tree that loops is damaged instead of endless.
use std::io::{Read, Seek};

use super::super::{DiskError, be64, invalid};
use super::blocks::{Blocks, Kind};
use super::inode::{Fork, Format};
use super::superblock::{SelfFields, Superblock};

/// Where a run of blocks of a fork is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mapping {
    /// A hole or space that was allocated and never written: zeros.
    Zeros { len: u64 },
    /// `len` blocks from `block` (counted from the start of the volume).
    Data { block: u64, len: u64 },
}

impl Mapping {
    /// The blocks of the run, at least one.
    pub fn len(self) -> u64 {
        match self {
            Self::Zeros { len } | Self::Data { len, .. } => len,
        }
    }
}

/// The bytes of an extent record.
const RECORD: usize = 16;
/// The most levels of a B+tree (`XFS_BTREE_MAXLEVELS` is smaller).
const MAX_LEVELS: u16 = 12;
/// The headers of tree blocks, versions 4 and 5.
const HEADER: usize = 24;
const HEADER5: usize = 72;
const SELF: SelfFields = SelfFields {
    crc: 64,
    block: 24,
    uuid: 40,
    owner: 56,
};

fn damaged() -> DiskError {
    invalid(crate::n_!("an XFS extent map is damaged"))
}

fn be16(bytes: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([bytes[at], bytes[at + 1]])
}

/// An extent record: the first block of the file it holds, the file system
/// block number it starts at, how many blocks, and whether they were never
/// written.
#[derive(Clone, Copy, Debug)]
struct Extent {
    start: u64,
    number: u64,
    len: u64,
    unwritten: bool,
}

impl Extent {
    /// The record `index` of `records`, which hold it.
    fn at(records: &[u8], index: usize) -> Self {
        let high = be64(records, index * RECORD);
        let low = be64(records, index * RECORD + 8);
        Self {
            start: (high >> 9) & ((1 << 54) - 1),
            number: ((high & 0x1FF) << 43) | (low >> 21),
            len: low & 0x1F_FFFF,
            unwritten: high >> 63 != 0,
        }
    }

    fn end(self) -> u64 {
        self.start + self.len
    }
}

/// Checks that the extents of `records` are not empty, in order and do not
/// overlap.
fn check_order(records: &[u8]) -> Result<(), DiskError> {
    let mut end = 0;
    for index in 0..records.len() / RECORD {
        let extent = Extent::at(records, index);
        if extent.len == 0 || extent.start < end {
            return Err(damaged());
        }
        end = extent.end();
    }
    Ok(())
}

/// The run at the block `logical` by `records` (in order), which cover the
/// fork up to the block `limit`.
fn find(sb: &Superblock, records: &[u8], logical: u64, limit: u64) -> Result<Mapping, DiskError> {
    let count = records.len() / RECORD;
    // The records up to `after` start at or before `logical`.
    let (mut after, mut high) = (0, count);
    while after < high {
        let middle = usize::midpoint(after, high);
        if Extent::at(records, middle).start <= logical {
            after = middle + 1;
        } else {
            high = middle;
        }
    }
    if let Some(index) = after.checked_sub(1) {
        let extent = Extent::at(records, index);
        if logical < extent.end() {
            // The whole extent must lie in its group.
            let block = sb.extent(extent.number, extent.len)?;
            let skip = logical - extent.start;
            let len = extent.len - skip;
            return Ok(if extent.unwritten {
                Mapping::Zeros { len }
            } else {
                Mapping::Data {
                    block: block + skip,
                    len,
                }
            });
        }
    }
    let next = if after < count {
        Extent::at(records, after).start
    } else {
        limit
    };
    next.checked_sub(logical)
        .filter(|len| *len > 0)
        .map(|len| Mapping::Zeros { len })
        .ok_or_else(damaged)
}

/// The child for `logical` among `count` keys and pointers of `node` (room
/// for `room` of each from its start): its block number and the first block
/// after what it covers (`limit` at most). `Err(first)` when `logical` lies
/// before the first key.
fn child(
    node: &[u8],
    room: usize,
    count: usize,
    logical: u64,
    limit: u64,
) -> Result<Result<(u64, u64), u64>, DiskError> {
    if count == 0 || count > room || node.len() < room * 16 {
        return Err(damaged());
    }
    let key = |index: usize| be64(node, index * 8);
    let mut found = None;
    for index in 0..count {
        if key(index) > logical {
            break;
        }
        found = Some(index);
    }
    let Some(index) = found else {
        return Ok(Err(key(0)));
    };
    let next = if index + 1 < count {
        key(index + 1).min(limit)
    } else {
        limit
    };
    Ok(Ok((be64(node, room * 8 + index * 8), next)))
}

/// The run at the block `logical` of the fork `fork` of the inode `owner`.
pub(super) fn map<R: Read + Seek>(
    sb: &Superblock,
    blocks: &mut Blocks<R>,
    owner: u64,
    fork: &Fork,
    logical: u64,
) -> Result<Mapping, DiskError> {
    match fork.format {
        Format::Extents => {
            let bytes = usize::try_from(fork.extents)
                .ok()
                .and_then(|count| count.checked_mul(RECORD))
                .and_then(|len| fork.bytes.get(..len))
                .ok_or_else(damaged)?;
            check_order(bytes)?;
            find(sb, bytes, logical, u64::MAX)
        }
        Format::Tree => map_tree(sb, blocks, owner, fork, logical),
        Format::Device | Format::Local => Err(damaged()),
    }
}

fn map_tree<R: Read + Seek>(
    sb: &Superblock,
    blocks: &mut Blocks<R>,
    owner: u64,
    fork: &Fork,
    logical: u64,
) -> Result<Mapping, DiskError> {
    let root = &fork.bytes;
    if root.len() < 4 + 16 {
        return Err(damaged());
    }
    let mut level = be16(root, 0);
    if !(1..=MAX_LEVELS).contains(&level) {
        return Err(damaged());
    }
    let capacity = (root.len() - 4) / 16;
    let hole = |first: u64| Mapping::Zeros {
        len: first - logical,
    };
    let (mut number, mut limit) = match child(
        &root[4..],
        capacity,
        usize::from(be16(root, 2)),
        logical,
        u64::MAX,
    )? {
        Ok(found) => found,
        Err(first) => return Ok(hole(first)),
    };
    loop {
        level -= 1;
        let block = sb.extent(number, 1)?;
        let data = blocks.block(block, Kind::Tree, |data| {
            check_block(sb, data, block, owner)
        })?;
        // A cached block was checked for another place in a tree.
        if be16(&data, 4) != level || (sb.v5 && be64(&data, SELF.owner) != owner) {
            return Err(damaged());
        }
        let count = usize::from(be16(&data, 6));
        let body = &data[if sb.v5 { HEADER5 } else { HEADER }..];
        if level == 0 {
            // Checked by `check_block`.
            return find(sb, &body[..count * RECORD], logical, limit);
        }
        (number, limit) = match child(body, body.len() / 16, count, logical, limit)? {
            Ok(found) => found,
            Err(first) => return Ok(hole(first)),
        };
    }
}

/// Checks a block of an extent tree as it is read: its magic, what it says of
/// itself, how many records it has and, in a leaf, their order.
fn check_block(sb: &Superblock, data: &[u8], block: u64, owner: u64) -> Result<(), DiskError> {
    let (magic, header) = if sb.v5 {
        (b"BMA3", HEADER5)
    } else {
        (b"BMAP", HEADER)
    };
    if !data.starts_with(magic) {
        return Err(damaged());
    }
    if sb.v5 {
        sb.verify(data, &SELF, "extent block", block, owner)?;
    }
    let count = usize::from(be16(data, 6));
    if count == 0 || count > (data.len() - header) / RECORD {
        return Err(damaged());
    }
    if be16(data, 4) == 0 {
        check_order(&data[header..header + count * RECORD])?;
    }
    Ok(())
}

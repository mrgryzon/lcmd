//! Thin pools and thin volumes (the kernel's `dm-thin` target; the on-disk
//! format of `drivers/md/dm-thin-metadata.c` and `persistent-data/`, as
//! thin-provisioning-tools read it), read-only.
//!
//! The pool's metadata volume is made of 4 KiB blocks. Block 0 is the
//! superblock: CRC-32C (the kernel's `dm_bm_checksum`: the register from all
//! ones over bytes 4..4096, XOR `160774`), the block number 0, the magic
//! `27022010`, version 1 or 2, the roots of the space maps (the data space
//! map's first field: the number of data blocks), of the mapping tree and of
//! the device details tree, the data block size in sectors (the pool's
//! `chunk_size`), the metadata block size (8 sectors) and the number of
//! metadata blocks, and feature flags (incompatible ones are refused).
//!
//! The mapping tree has two levels: a B-tree from thin device id to the root
//! of that device's tree, which maps virtual blocks to `data block << 24 |
//! time`. Every node is checked when it is read: its CRC (XOR `121107`), its
//! own block number, internal or leaf, entry counts that fit the block,
//! value sizes and keys in ascending order; lookups descend at most
//! [`MAX_DEPTH`] levels, so a tree that loops ends in an error, and every
//! block number (node or data) must lie inside its volume. Blocks a thin
//! volume never wrote read as zeros (or from its external origin). Nodes
//! read are kept in a small cache per pool ([`MAX_CACHED`]).
use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex, PoisonError};

use super::super::btrfs::checksum::crc32c_update;
use super::super::diagnosis::Item;
use super::super::diagnosis::Refusal;
use super::super::{le32, le64};
use super::compose::{Fail, Io, Node, bad_map, damaged_structure};
use crate::i18n::gettext;

/// Bytes of a metadata block.
pub const BLOCK: u64 = 4096;
/// [`BLOCK`] as a length.
const BLOCK_BYTES: usize = 4096;
/// The magic of a thin pool superblock (`THIN_SUPERBLOCK_MAGIC`).
pub const MAGIC: u64 = 27_022_010;
/// Combined by exclusive or with the CRC of the superblock (`SUPERBLOCK_CSUM_XOR`).
pub const SUPERBLOCK_XOR: u32 = 160_774;
/// Combined by exclusive or with the CRC of a B-tree node (`BTREE_CSUM_XOR`).
pub const NODE_XOR: u32 = 121_107;
/// Node flags.
pub const INTERNAL: u32 = 1;
pub const LEAF: u32 = 2;
/// Bytes of a node header.
pub const NODE_HEADER: usize = 32;
/// Most levels a lookup descends.
pub const MAX_DEPTH: usize = 32;
/// Most nodes kept per pool.
const MAX_CACHED: usize = 256;

/// Refused: damaged thin pool metadata.
pub const DAMAGED: &str = crate::n_!("the thin pool metadata is damaged");

/// The checksum of a metadata block (`dm_bm_checksum`) over `bytes`.
pub fn checksum(bytes: &[u8], xor: u32) -> u32 {
    crc32c_update(!0, bytes) ^ xor
}

fn damaged_io() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, gettext(DAMAGED))
}

/// A B-tree node, checked.
#[derive(Debug)]
struct BtreeNode {
    leaf: bool,
    keys: Vec<u64>,
    values: Vec<u8>,
    value_size: usize,
}

impl BtreeNode {
    /// The node in `bytes` (block `block`), with leaf values of
    /// `value_size` bytes.
    fn parse(bytes: &[u8], block: u64, value_size: usize) -> Option<Self> {
        if bytes.len() != BLOCK_BYTES || checksum(&bytes[4..], NODE_XOR) != le32(bytes, 0) {
            return None;
        }
        let flags = le32(bytes, 4);
        let leaf = match flags {
            INTERNAL => false,
            LEAF => true,
            _ => return None,
        };
        let count = usize::try_from(le32(bytes, 16)).ok()?;
        let max = usize::try_from(le32(bytes, 20)).ok()?;
        let size = usize::try_from(le32(bytes, 24)).ok()?;
        if le64(bytes, 8) != block || count > max || size != if leaf { value_size } else { 8 } {
            return None;
        }
        let values_at = max.checked_mul(8)?.checked_add(NODE_HEADER)?;
        let end = max.checked_mul(size)?.checked_add(values_at)?;
        if end > bytes.len() {
            return None;
        }
        let keys: Vec<u64> = (0..count)
            .map(|index| le64(bytes, NODE_HEADER + index * 8))
            .collect();
        if keys.windows(2).any(|pair| pair[0] >= pair[1]) {
            return None;
        }
        Some(Self {
            leaf,
            keys,
            values: bytes[values_at..values_at + count * size].to_vec(),
            value_size: size,
        })
    }

    fn value(&self, index: usize) -> &[u8] {
        &self.values[index * self.value_size..(index + 1) * self.value_size]
    }
}

/// A thin pool: its metadata and data volumes.
#[derive(Debug)]
pub struct ThinPool {
    meta: Arc<Node>,
    meta_blocks: u64,
    data: Arc<Node>,
    data_blocks: u64,
    block_bytes: u64,
    mapping_root: u64,
    cache: Mutex<HashMap<(u64, usize), Arc<BtreeNode>>>,
}

/// An I/O error of reading metadata as a refusal of the volume.
fn fail(error: io::Error) -> Fail {
    if error.kind() == io::ErrorKind::InvalidData {
        damaged_structure(DAMAGED)
    } else {
        Fail::from(super::super::DiskError::Io(error))
    }
}

impl ThinPool {
    /// The pool whose metadata volume is `meta` (`meta_len` bytes) and whose
    /// data volume is `data`, in blocks of `block_bytes` (the metadata's
    /// `chunk_size`): its superblock read and checked.
    pub fn build(
        io: &mut Io<'_>,
        (meta, meta_len): (Arc<Node>, u64),
        (data, data_len): (Arc<Node>, u64),
        block_bytes: u64,
    ) -> Result<Self, Fail> {
        let damaged = || damaged_structure(DAMAGED);
        if meta_len < BLOCK || block_bytes == 0 {
            return Err(damaged());
        }
        let mut superblock = vec![0; BLOCK_BYTES];
        meta.read(io, 0, &mut superblock).map_err(fail)?;
        if checksum(&superblock[4..], SUPERBLOCK_XOR) != le32(&superblock, 0)
            || le64(&superblock, 8) != 0
            || le64(&superblock, 32) != MAGIC
            || !(1..=2).contains(&le32(&superblock, 40))
            || le32(&superblock, 340) != 8
        {
            return Err(damaged());
        }
        if u64::from(le32(&superblock, 336)) * 512 != block_bytes {
            return Err(damaged());
        }
        let incompatible = le32(&superblock, 360);
        if incompatible != 0 {
            return Err(Fail::Refused(Refusal::features(
                gettext("this thin pool uses metadata features that are not supported"),
                vec![Item::new(
                    "incompatible features",
                    format!("{incompatible:#x}"),
                )],
            )));
        }
        let meta_blocks = le64(&superblock, 344).min(meta_len / BLOCK);
        let data_blocks = le64(&superblock, 64).min(data_len / block_bytes);
        let mapping_root = le64(&superblock, 320);
        if mapping_root >= meta_blocks || mapping_root == 0 {
            return Err(damaged());
        }
        Ok(Self {
            meta,
            meta_blocks,
            data,
            data_blocks,
            block_bytes,
            mapping_root,
            cache: Mutex::new(HashMap::new()),
        })
    }

    /// The checked node at metadata block `block` (leaf values of
    /// `value_size` bytes).
    fn node(&self, io: &mut Io<'_>, block: u64, value_size: usize) -> io::Result<Arc<BtreeNode>> {
        if block == 0 || block >= self.meta_blocks {
            return Err(damaged_io());
        }
        if let Some(node) = self
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(block, value_size))
        {
            return Ok(node.clone());
        }
        let mut bytes = vec![0; BLOCK_BYTES];
        self.meta.read(io, block * BLOCK, &mut bytes)?;
        let node = Arc::new(BtreeNode::parse(&bytes, block, value_size).ok_or_else(damaged_io)?);
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        if cache.len() >= MAX_CACHED {
            cache.clear();
        }
        cache.insert((block, value_size), node.clone());
        Ok(node)
    }

    /// The value of `key` in the tree at `root` whose leaves hold
    /// `value_size`-byte values, or `None`.
    fn lookup(
        &self,
        io: &mut Io<'_>,
        root: u64,
        key: u64,
        value_size: usize,
    ) -> io::Result<Option<Vec<u8>>> {
        let mut block = root;
        for _ in 0..MAX_DEPTH {
            let node = self.node(io, block, value_size)?;
            // The last key not above `key`.
            let index = node.keys.partition_point(|known| *known <= key);
            let Some(index) = index.checked_sub(1) else {
                return Ok(None);
            };
            if node.leaf {
                return Ok((node.keys[index] == key).then(|| node.value(index).to_vec()));
            }
            block = le64(node.value(index), 0);
        }
        Err(damaged_io())
    }
}

/// A thin volume.
#[derive(Debug)]
pub struct Thin {
    pool: Arc<ThinPool>,
    root: u64,
    origin: Option<Arc<Node>>,
}

impl Thin {
    /// The thin volume `device_id` of `pool`, `len` bytes, reading unmapped
    /// blocks from `origin` (an external origin) or as zeros.
    pub fn build(
        io: &mut Io<'_>,
        pool: Arc<ThinPool>,
        device_id: u64,
        _len: u64,
        origin: Option<Arc<Node>>,
    ) -> Result<Self, Fail> {
        let root = pool
            .lookup(io, pool.mapping_root, device_id, 8)
            .map_err(fail)?
            .map(|value| le64(&value, 0))
            .ok_or_else(|| {
                damaged_structure(crate::n_!(
                    "the thin volume is not in the metadata of its thin pool"
                ))
            })?;
        // The device's tree must at least have a readable root.
        pool.node(io, root, 8).map_err(fail)?;
        Ok(Self { pool, root, origin })
    }

    pub fn read(&self, io: &mut Io<'_>, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        let block_bytes = self.pool.block_bytes;
        let mut done = 0;
        while done < buffer.len() {
            let at = offset.checked_add(done as u64).ok_or_else(bad_map)?;
            let block = at / block_bytes;
            let within = at % block_bytes;
            let run = usize::try_from(block_bytes - within)
                .unwrap_or(usize::MAX)
                .min(buffer.len() - done);
            let part = &mut buffer[done..done + run];
            match self.pool.lookup(io, self.root, block, 8)? {
                Some(value) => {
                    let data = le64(&value, 0) >> 24;
                    if data >= self.pool.data_blocks {
                        return Err(damaged_io());
                    }
                    let inside = (data * block_bytes)
                        .checked_add(within)
                        .ok_or_else(bad_map)?;
                    self.pool.data.read(io, inside, part)?;
                }
                None => match &self.origin {
                    Some(origin) => origin.read(io, at, part)?,
                    None => part.fill(0),
                },
            }
            done += run;
        }
        Ok(())
    }
}

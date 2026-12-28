//! Tree blocks and B-tree walks. Every block read is checked (checksum, the
//! address it says it has, the file system id, its level against the level
//! its parent expects, item counts and item data inside the block, keys in
//! order); walks keep keys strictly increasing, so no block is visited twice
//! for the same walk, and callers bound the items they look at.
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Seek};
use std::sync::Arc;

use super::super::{DiskError, invalid, le32, le64};
use super::checksum::CsumType;
use super::chunks::{ChunkMap, Mapping};
use super::devices::{DeviceReader, missing_devids, missing_refusal};
use super::format::{CSUM_SIZE, Key, MAX_LEVEL, TreeRoot};
use super::raid56;

/// Bytes of a block header.
pub const HEADER_SIZE: usize = 101;
/// Bytes of an item header in a leaf (key, data offset, data size).
const ITEM_SIZE: usize = Key::SIZE + 8;
/// Bytes of a key pointer in a node (key, block, generation).
const POINTER_SIZE: usize = Key::SIZE + 16;

/// What reading tree blocks needs to know of the file system.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    pub nodesize: u32,
    pub sectorsize: u32,
    pub csum: CsumType,
    pub fsid: [u8; 16],
}

/// A checked tree block.
#[derive(Debug)]
pub struct Node {
    data: Box<[u8]>,
    level: u8,
    count: usize,
}

impl Node {
    /// Checks the block `data` read at the logical address `logical`.
    fn parse(data: Box<[u8]>, logical: u64, geometry: &Geometry) -> Result<Self, DiskError> {
        if !geometry.csum.verify(&data[..CSUM_SIZE], &data[CSUM_SIZE..]) {
            return Err(invalid(crate::n_!(
                "a Btrfs tree block checksum does not match"
            )));
        }
        if le64(&data, 0x30) != logical {
            return Err(invalid(crate::n_!(
                "a Btrfs tree block is not where it says it is"
            )));
        }
        if data[0x20..0x30] != geometry.fsid {
            return Err(invalid(crate::n_!(
                "a Btrfs tree block belongs to another file system"
            )));
        }
        let level = data[0x64];
        if level >= MAX_LEVEL {
            return Err(invalid(crate::n_!("a Btrfs tree is too deep")));
        }
        let count = le32(&data, 0x60) as usize;
        let room = data.len() - HEADER_SIZE;
        let entry = if level == 0 { ITEM_SIZE } else { POINTER_SIZE };
        if count > room / entry || (level > 0 && count == 0) {
            return Err(invalid(crate::n_!(
                "a Btrfs tree block has a bad item count"
            )));
        }
        let node = Self { data, level, count };
        for index in 0..count {
            if index > 0 && node.key(index) <= node.key(index - 1) {
                return Err(invalid(crate::n_!(
                    "the keys of a Btrfs tree block are out of order"
                )));
            }
            if level == 0 {
                let at = HEADER_SIZE + index * ITEM_SIZE + Key::SIZE;
                let offset = le32(&node.data, at) as usize;
                let size = le32(&node.data, at + 4) as usize;
                if offset < count * ITEM_SIZE
                    || offset.checked_add(size).is_none_or(|end| end > room)
                {
                    return Err(invalid(crate::n_!(
                        "a Btrfs item lies outside its tree block"
                    )));
                }
            }
        }
        Ok(node)
    }

    /// The key of item or pointer `index` (below [`Node::count`]).
    pub fn key(&self, index: usize) -> Key {
        let size = if self.level == 0 {
            ITEM_SIZE
        } else {
            POINTER_SIZE
        };
        Key::parse(&self.data[HEADER_SIZE + index * size..])
    }

    /// The data of item `index` of a leaf (checked when the block was read).
    pub fn item(&self, index: usize) -> &[u8] {
        let at = HEADER_SIZE + index * ITEM_SIZE + Key::SIZE;
        let offset = le32(&self.data, at) as usize;
        let size = le32(&self.data, at + 4) as usize;
        &self.data[HEADER_SIZE + offset..HEADER_SIZE + offset + size]
    }

    /// The block pointer `index` of a node.
    fn child(&self, index: usize) -> u64 {
        le64(&self.data, HEADER_SIZE + index * POINTER_SIZE + Key::SIZE)
    }
}

/// Reads tree blocks of the devices of a file system through a small cache.
pub struct TreeReader<R> {
    devices: DeviceReader<R>,
    geometry: Geometry,
    chunks: Arc<ChunkMap>,
    cache: HashMap<u64, Arc<Node>>,
    order: VecDeque<u64>,
    capacity: usize,
}

impl<R: Read + Seek> TreeReader<R> {
    /// A reader of the blocks of `devices` that keeps about `cache_bytes` of
    /// blocks.
    pub fn new(
        devices: DeviceReader<R>,
        geometry: Geometry,
        chunks: Arc<ChunkMap>,
        cache_bytes: usize,
    ) -> Self {
        Self {
            devices,
            geometry,
            chunks,
            cache: HashMap::new(),
            order: VecDeque::new(),
            capacity: (cache_bytes / geometry.nodesize as usize).max(4),
        }
    }

    pub fn geometry(&self) -> &Geometry {
        &self.geometry
    }

    pub fn chunks(&self) -> &ChunkMap {
        &self.chunks
    }

    /// Reads attempt `attempt` of the piece `mapping` (a copy, or for RAID5
    /// and RAID6 the piece rebuilt from its row) into `buffer`, at most the
    /// piece's length.
    pub fn read_piece(
        &mut self,
        mapping: &Mapping,
        attempt: usize,
        buffer: &mut [u8],
    ) -> std::io::Result<()> {
        raid56::read_piece(&mut self.devices, mapping, attempt, buffer)
    }

    /// Reads the `buffer.len()` bytes at `logical` (in one chunk) from
    /// attempt `mirror` of each piece (a copy, or a rebuild from parity).
    fn read_mirror(
        &mut self,
        logical: u64,
        mirror: usize,
        buffer: &mut [u8],
    ) -> Result<(), DiskError> {
        let mut done = 0;
        while done < buffer.len() {
            let mapping = self
                .chunks
                .map(logical + done as u64, (buffer.len() - done) as u64)?;
            // At most the rest of the buffer.
            let len = usize::try_from(mapping.len)
                .unwrap_or(0)
                .min(buffer.len() - done);
            if mirror >= mapping.attempts() {
                return Err(invalid(crate::n_!("a Btrfs tree block address is invalid")));
            }
            raid56::read_piece(
                &mut self.devices,
                &mapping,
                mirror,
                &mut buffer[done..done + len],
            )?;
            done += len.max(1);
        }
        Ok(())
    }

    /// The block at `logical`, of level `level` when given; a copy that cannot
    /// be read or is damaged is read from the next (DUP, RAID1, RAID10…), or
    /// rebuilt from parity (RAID5, RAID6).
    pub fn node(&mut self, logical: u64, level: Option<u8>) -> Result<Arc<Node>, DiskError> {
        let node = if let Some(node) = self.cache.get(&logical) {
            node.clone()
        } else {
            let node = Arc::new(self.read_node(logical)?);
            if self.order.len() >= self.capacity
                && let Some(oldest) = self.order.pop_front()
            {
                self.cache.remove(&oldest);
            }
            self.cache.insert(logical, node.clone());
            self.order.push_back(logical);
            node
        };
        if level.is_some_and(|level| level != node.level) {
            return Err(invalid(crate::n_!(
                "a Btrfs tree block has the wrong level"
            )));
        }
        Ok(node)
    }

    fn read_node(&mut self, logical: u64) -> Result<Node, DiskError> {
        let size = self.geometry.nodesize as usize;
        if logical == 0 || !logical.is_multiple_of(u64::from(self.geometry.sectorsize)) {
            return Err(invalid(crate::n_!("a Btrfs tree block address is invalid")));
        }
        let mirrors = self.chunks.map(logical, size as u64)?.attempts();
        let mut last = invalid(crate::n_!("a Btrfs tree block address is invalid"));
        let mut missing = Vec::new();
        for mirror in 0..mirrors {
            let mut data = vec![0; size].into_boxed_slice();
            match self.read_mirror(logical, mirror, &mut data) {
                Ok(()) => {}
                Err(DiskError::Io(error)) => {
                    match missing_devids(&error) {
                        Some(devids) => {
                            for devid in devids {
                                if !missing.contains(devid) {
                                    missing.push(*devid);
                                }
                            }
                        }
                        None => last = error.into(),
                    }
                    continue;
                }
                Err(error) => {
                    last = error;
                    continue;
                }
            }
            match Node::parse(data, logical, &self.geometry) {
                Ok(node) => return Ok(node),
                Err(error) => last = error,
            }
        }
        if !missing.is_empty() {
            missing.sort_unstable();
            return Err(missing_refusal(&missing));
        }
        Err(last)
    }

    /// A cursor at the first item of the tree `root` whose key is at least
    /// `key`.
    pub fn seek(&mut self, root: TreeRoot, key: Key) -> Result<Cursor, DiskError> {
        let mut node = self.node(root.bytenr, Some(root.level))?;
        let mut path = Vec::with_capacity(usize::from(root.level) + 1);
        while node.level > 0 {
            let slot = partition(&node, |at| at <= key).saturating_sub(1);
            let child = self.node(node.child(slot), Some(node.level - 1))?;
            check_child(&node, slot, &child)?;
            path.push((node, slot));
            node = child;
        }
        let index = partition(&node, |at| at < key);
        path.push((node, index));
        Ok(Cursor { path, last: None })
    }

    /// The last item of the tree `root` whose key is at most `key`, if any.
    /// Looked for in the one leaf whose range holds `key` (a node's pointer
    /// key is the first key of its child), so a damaged tree may hide it.
    pub fn last_at_or_before(
        &mut self,
        root: TreeRoot,
        key: Key,
    ) -> Result<Option<Item>, DiskError> {
        let mut node = self.node(root.bytenr, Some(root.level))?;
        while node.level > 0 {
            let slot = partition(&node, |at| at <= key).saturating_sub(1);
            let child = self.node(node.child(slot), Some(node.level - 1))?;
            check_child(&node, slot, &child)?;
            node = child;
        }
        let index = partition(&node, |at| at <= key);
        Ok(index.checked_sub(1).map(|index| Item {
            key: node.key(index),
            leaf: node,
            index,
        }))
    }

    /// The data of the item with the key `key` in the tree `root`, if any.
    pub fn lookup(&mut self, root: TreeRoot, key: Key) -> Result<Option<Item>, DiskError> {
        let mut cursor = self.seek(root, key)?;
        Ok(cursor.next(self)?.filter(|item| item.key == key))
    }

    /// The first item of the tree `root` at or after `key` with the object id
    /// and type of `key`, if any.
    pub fn first_of(&mut self, root: TreeRoot, key: Key) -> Result<Option<Item>, DiskError> {
        let mut cursor = self.seek(root, key)?;
        Ok(cursor
            .next(self)?
            .filter(|item| item.key.objectid == key.objectid && item.key.kind == key.kind))
    }
}

/// The number of keys of `node` for which `before` holds (they come first).
fn partition(node: &Node, before: impl Fn(Key) -> bool) -> usize {
    let (mut low, mut high) = (0, node.count);
    while low < high {
        let middle = low + (high - low) / 2;
        if before(node.key(middle)) {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    low
}

/// Checks that `child`, pointed to by `slot` of `parent`, starts at or after
/// the key of that pointer, and that a leaf below a node is not empty.
fn check_child(parent: &Node, slot: usize, child: &Node) -> Result<(), DiskError> {
    if child.count == 0 || child.key(0) < parent.key(slot) {
        return Err(invalid(crate::n_!(
            "a Btrfs tree block does not match its parent"
        )));
    }
    Ok(())
}

/// An item of a leaf.
#[derive(Clone, Debug)]
pub struct Item {
    pub key: Key,
    leaf: Arc<Node>,
    index: usize,
}

impl Item {
    pub fn data(&self) -> &[u8] {
        self.leaf.item(self.index)
    }
}

/// A position in a tree: the blocks from the root to a leaf.
#[derive(Debug)]
pub struct Cursor {
    path: Vec<(Arc<Node>, usize)>,
    last: Option<Key>,
}

impl Cursor {
    /// The next item, in key order.
    pub fn next<R: Read + Seek>(
        &mut self,
        reader: &mut TreeReader<R>,
    ) -> Result<Option<Item>, DiskError> {
        loop {
            let Some((leaf, index)) = self.path.last_mut() else {
                return Ok(None);
            };
            if *index < leaf.count {
                let item = Item {
                    key: leaf.key(*index),
                    leaf: leaf.clone(),
                    index: *index,
                };
                *index += 1;
                if self.last.is_some_and(|last| item.key <= last) {
                    return Err(invalid(crate::n_!(
                        "the keys of a Btrfs tree are out of order"
                    )));
                }
                self.last = Some(item.key);
                return Ok(Some(item));
            }
            // Up to the first node with a pointer left, then down its leftmost
            // path.
            self.path.pop();
            loop {
                let Some((node, slot)) = self.path.last_mut() else {
                    return Ok(None);
                };
                if *slot + 1 < node.count {
                    *slot += 1;
                    break;
                }
                self.path.pop();
            }
            while let Some((node, slot)) = self.path.last() {
                if node.level == 0 {
                    break;
                }
                let (node, slot) = (node.clone(), *slot);
                let child = reader.node(node.child(slot), Some(node.level - 1))?;
                check_child(&node, slot, &child)?;
                self.path.push((child, 0));
            }
        }
    }
}

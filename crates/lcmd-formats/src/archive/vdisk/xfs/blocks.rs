//! Reading blocks of an XFS volume, by their number from the start of the
//! volume ([`super::superblock::Superblock::extent`] checks the numbers the
//! file system stores), with a bounded cache for metadata.
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Seek};
use std::sync::Arc;

use super::super::DiskError;

/// What a cached block was checked as when it was read: a block read as one
/// kind is read and checked again as another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Kind {
    /// Not checked (inodes, checked one by one).
    Raw,
    /// A block of an extent B+tree.
    Tree,
}

/// Reads the blocks of one volume.
pub(super) struct Blocks<R> {
    volume: R,
    /// The bytes of the volume.
    len: u64,
    block_size: u64,
    cache: HashMap<(u64, Kind), Arc<[u8]>>,
    order: VecDeque<(u64, Kind)>,
    /// Blocks the cache keeps at most.
    capacity: usize,
}

impl<R: Read + Seek> Blocks<R> {
    /// A reader of `volume` (`len` bytes) with blocks of `block_size` bytes,
    /// keeping about `cache` bytes of metadata.
    pub fn new(volume: R, len: u64, block_size: u64, cache: usize) -> Self {
        let size = usize::try_from(block_size).unwrap_or(usize::MAX).max(1);
        Self {
            volume,
            len,
            block_size,
            cache: HashMap::new(),
            order: VecDeque::new(),
            capacity: (cache / size).max(16),
        }
    }

    /// The block `block` as metadata of the kind `kind`, cached; `check` runs
    /// when it is read from the volume.
    pub fn block(
        &mut self,
        block: u64,
        kind: Kind,
        check: impl FnOnce(&[u8]) -> Result<(), DiskError>,
    ) -> Result<Arc<[u8]>, DiskError> {
        let key = (block, kind);
        if let Some(found) = self.cache.get(&key) {
            return Ok(found.clone());
        }
        // At most 64 KiB.
        let mut data = vec![0; usize::try_from(self.block_size).unwrap_or(0)];
        self.read(block, &mut data)?;
        check(&data)?;
        let data: Arc<[u8]> = Arc::from(data);
        if self.order.len() >= self.capacity
            && let Some(oldest) = self.order.pop_front()
        {
            self.cache.remove(&oldest);
        }
        self.cache.insert(key, data.clone());
        self.order.push_back(key);
        Ok(data)
    }

    /// Reads `buffer.len()` bytes from the start of `block`, uncached.
    pub fn read(&mut self, block: u64, buffer: &mut [u8]) -> Result<(), DiskError> {
        self.read_within(block, 0, buffer)
    }

    /// Reads `buffer.len()` bytes from the byte `within` after the start of
    /// `block`, uncached.
    pub fn read_within(
        &mut self,
        block: u64,
        within: u64,
        buffer: &mut [u8],
    ) -> Result<(), DiskError> {
        let at = block
            .checked_mul(self.block_size)
            .and_then(|at| at.checked_add(within))
            // Past every volume: refused by `read_at`.
            .unwrap_or(u64::MAX);
        super::super::read_at(&mut self.volume, self.len, at, buffer)
    }
}

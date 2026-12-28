//! Reading blocks of an ext volume: every block number is checked against
//! the file system, blocks the journal replay changed come from its overlay
//! ([`Overlay`]), and metadata blocks are kept in a bounded cache.
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Seek, SeekFrom};
use std::sync::Arc;

use super::super::{DiskError, invalid};

/// Blocks the journal replay changed, by block number, each one block long.
pub(super) type Overlay = HashMap<u64, Box<[u8]>>;

/// Reads the blocks of one volume.
pub(super) struct Blocks<R> {
    volume: R,
    /// The bytes of the volume.
    len: u64,
    block_size: u64,
    /// The blocks of the file system.
    count: u64,
    overlay: Arc<Overlay>,
    cache: HashMap<u64, Arc<[u8]>>,
    order: VecDeque<u64>,
    /// Blocks the cache keeps at most.
    capacity: usize,
}

impl<R: Read + Seek> Blocks<R> {
    /// A reader of `volume` (`len` bytes) whose file system has `blocks`
    /// blocks of `block_size` bytes, keeping about `cache` bytes of metadata.
    pub fn new(
        volume: R,
        len: u64,
        block_size: u64,
        blocks: u64,
        overlay: Arc<Overlay>,
        cache: usize,
    ) -> Self {
        let size = usize::try_from(block_size).unwrap_or(usize::MAX).max(1);
        Self {
            volume,
            len,
            block_size,
            count: blocks,
            overlay,
            cache: HashMap::new(),
            order: VecDeque::new(),
            capacity: (cache / size).max(16),
        }
    }

    pub fn block_size(&self) -> u64 {
        self.block_size
    }

    /// Replaces the overlay (after the journal was replayed) and forgets the
    /// cached blocks.
    pub fn set_overlay(&mut self, overlay: Arc<Overlay>) {
        self.overlay = overlay;
        self.cache.clear();
        self.order.clear();
    }

    /// Whether `count` blocks from `block` lie inside the file system.
    pub fn contains(&self, block: u64, count: u64) -> bool {
        block
            .checked_add(count)
            .is_some_and(|end| end <= self.count)
    }

    fn check(&self, block: u64, count: u64) -> Result<u64, DiskError> {
        if !self.contains(block, count) {
            return Err(invalid(crate::n_!(
                "an ext block number lies outside the file system"
            )));
        }
        // Inside the file system, which fits the volume: no overflow.
        let at = block * self.block_size;
        if at + count * self.block_size > self.len {
            return Err(invalid(crate::n_!(
                "an ext block number lies outside the file system"
            )));
        }
        Ok(at)
    }

    /// The block `block` (metadata: cached).
    pub fn block(&mut self, block: u64) -> Result<Arc<[u8]>, DiskError> {
        if let Some(found) = self.cache.get(&block) {
            return Ok(found.clone());
        }
        let mut data = vec![0; usize::try_from(self.block_size).unwrap_or(0)];
        self.read(block, &mut data)?;
        let data: Arc<[u8]> = Arc::from(data);
        if self.order.len() >= self.capacity
            && let Some(oldest) = self.order.pop_front()
        {
            self.cache.remove(&oldest);
        }
        self.cache.insert(block, data.clone());
        self.order.push_back(block);
        Ok(data)
    }

    /// Reads whole blocks from `block` into `buffer` (a multiple of the
    /// block size), uncached, with the overlay applied.
    pub fn read(&mut self, block: u64, buffer: &mut [u8]) -> Result<(), DiskError> {
        let size = usize::try_from(self.block_size).unwrap_or(1);
        let count = (buffer.len() / size) as u64;
        let at = self.check(block, count)?;
        self.volume.seek(SeekFrom::Start(at))?;
        self.volume.read_exact(buffer)?;
        if !self.overlay.is_empty() {
            for (index, chunk) in buffer.chunks_exact_mut(size).enumerate() {
                if let Some(changed) = self.overlay.get(&(block + index as u64)) {
                    chunk.copy_from_slice(changed);
                }
            }
        }
        Ok(())
    }

    /// Reads `buffer.len()` bytes at the byte `offset` of the volume, with the
    /// overlay applied (the superblock after a replay).
    pub fn read_bytes(&mut self, offset: u64, buffer: &mut [u8]) -> Result<(), DiskError> {
        let first = offset / self.block_size;
        let end = offset
            .checked_add(buffer.len() as u64)
            .ok_or(invalid(crate::n_!(
                "an ext block number lies outside the file system"
            )))?;
        let last = end.div_ceil(self.block_size);
        let mut filled = 0;
        for block in first..last {
            let data = self.block(block)?;
            let start = if block == first {
                usize::try_from(offset % self.block_size).unwrap_or(0)
            } else {
                0
            };
            let take = (data.len() - start).min(buffer.len() - filled);
            buffer[filled..filled + take].copy_from_slice(&data[start..start + take]);
            filled += take;
        }
        Ok(())
    }
}

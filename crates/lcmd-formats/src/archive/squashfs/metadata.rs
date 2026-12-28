//! Metadata blocks (inodes, directories, owner numbers, the fragment table,
//! extended attributes): a chain of blocks of at most 8 KiB, each compressed
//! on its own behind a 2-byte length, read through a [`Cursor`] that crosses
//! from one block into the next. Decompressed blocks stay in a bounded
//! [`Cache`] that all readers of the image share.
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use crate::n_;
use crate::vfs::ReadSeek;

use super::codec::Compression;
use super::superblock::SUPERBLOCK_LEN;
use crate::archive::vdisk::{DiskError, invalid, le16, le64, read_at};

/// Most bytes a metadata block decompresses to.
pub const METADATA_BLOCK: usize = 8192;
/// In the length of a metadata block: stored uncompressed.
const UNCOMPRESSED: u16 = 0x8000;

/// A decompressed block and where the one after it starts.
#[derive(Clone, Debug)]
pub struct Block {
    pub data: Arc<[u8]>,
    pub next: u64,
}

/// Decompressed blocks by their place in the image, the least recently used
/// ones dropped past a number of bytes. A block counts as [`METADATA_BLOCK`]
/// bytes at least: an image can hold millions of blocks of one byte, whose
/// bookkeeping would take far more memory than their data.
pub struct Cache {
    capacity: usize,
    state: Mutex<CacheState>,
}

#[derive(Default)]
struct CacheState {
    blocks: HashMap<u64, (Block, u64)>,
    bytes: usize,
    clock: u64,
}

/// What `block` counts for in a [`Cache`].
fn cost(block: &Block) -> usize {
    block.data.len().max(METADATA_BLOCK)
}

impl Cache {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            state: Mutex::default(),
        }
    }

    pub fn get(&self, at: u64) -> Option<Block> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.clock += 1;
        let clock = state.clock;
        let (block, used) = state.blocks.get_mut(&at)?;
        *used = clock;
        Some(block.clone())
    }

    pub fn insert(&self, at: u64, block: Block) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.clock += 1;
        let clock = state.clock;
        state.bytes += cost(&block);
        if let Some((old, _)) = state.blocks.insert(at, (block, clock)) {
            state.bytes -= cost(&old);
        }
        while state.bytes > self.capacity && state.blocks.len() > 1 {
            // A few hundred blocks at most: a search costs less than
            // decompressing one.
            let Some(oldest) = state
                .blocks
                .iter()
                .min_by_key(|(_, (_, used))| *used)
                .map(|(at, _)| *at)
            else {
                break;
            };
            if let Some((old, _)) = state.blocks.remove(&oldest) {
                state.bytes -= cost(&old);
            }
        }
    }

    /// What its blocks count for, in bytes.
    #[cfg(test)]
    pub fn bytes(&self) -> usize {
        self.state.lock().unwrap().bytes
    }

    /// How many blocks it holds.
    #[cfg(test)]
    pub fn blocks(&self) -> usize {
        self.state.lock().unwrap().blocks.len()
    }
}

/// What reading metadata of an image needs.
pub struct Metadata {
    pub compression: Compression,
    /// The length of the image.
    pub len: u64,
    pub cache: Cache,
}

fn damaged() -> DiskError {
    invalid(n_!("a metadata block of the SquashFS image is damaged"))
}

impl Metadata {
    /// The metadata block at `at`.
    fn block(&self, image: &mut dyn ReadSeek, at: u64) -> Result<Block, DiskError> {
        if let Some(block) = self.cache.get(at) {
            return Ok(block);
        }
        if at < SUPERBLOCK_LEN as u64 {
            return Err(damaged());
        }
        let mut header = [0; 2];
        read_at(image, self.len, at, &mut header)?;
        let header = le16(&header, 0);
        // 32768 bytes stored are written as length 0; no block is that long.
        let size = usize::from(header & !UNCOMPRESSED);
        if size == 0 || size > METADATA_BLOCK {
            return Err(damaged());
        }
        let mut stored = vec![0; size];
        read_at(image, self.len, at + 2, &mut stored)?;
        let data = if header & UNCOMPRESSED == 0 {
            self.compression
                .decompress(&stored, METADATA_BLOCK)
                .map_err(|_| damaged())?
        } else {
            stored
        };
        if data.is_empty() {
            return Err(damaged());
        }
        let block = Block {
            data: data.into(),
            next: at + 2 + size as u64,
        };
        self.cache.insert(at, block.clone());
        Ok(block)
    }

    /// The bytes at `offset` of the metadata block at `at` and after it, up
    /// to the end of the table at `end` (blocks starting there are not its).
    pub fn cursor(
        &self,
        image: &mut dyn ReadSeek,
        at: u64,
        offset: usize,
        end: u64,
    ) -> Result<Cursor, DiskError> {
        if at >= end {
            return Err(damaged());
        }
        let block = self.block(image, at)?;
        if offset > block.data.len() {
            return Err(damaged());
        }
        Ok(Cursor { block, offset, end })
    }

    /// A cursor at the item `index` (`size` bytes each) of a table whose
    /// metadata blocks are listed at `table` (their positions, 8 bytes each,
    /// one for each full block of items).
    pub fn indexed(
        &self,
        image: &mut dyn ReadSeek,
        table: u64,
        index: u32,
        size: usize,
    ) -> Result<Cursor, DiskError> {
        let place = u64::from(index) * size as u64;
        let mut pointer = [0; 8];
        let entry = (place / METADATA_BLOCK as u64)
            .checked_mul(8)
            .and_then(|at| at.checked_add(table))
            .ok_or_else(damaged)?;
        read_at(image, self.len, entry, &mut pointer)?;
        // Below METADATA_BLOCK.
        let offset = usize::try_from(place % METADATA_BLOCK as u64).unwrap_or(0);
        self.cursor(image, le64(&pointer, 0), offset, table)
    }
}

/// A place in a chain of metadata blocks.
#[derive(Clone, Debug)]
pub struct Cursor {
    block: Block,
    offset: usize,
    end: u64,
}

impl Cursor {
    /// Reads `buffer.len()` bytes, going on in the next blocks as needed.
    pub fn read(
        &mut self,
        metadata: &Metadata,
        image: &mut dyn ReadSeek,
        buffer: &mut [u8],
    ) -> Result<(), DiskError> {
        let mut filled = 0;
        while filled < buffer.len() {
            if self.offset == self.block.data.len() {
                if self.block.next >= self.end {
                    return Err(damaged());
                }
                self.block = metadata.block(image, self.block.next)?;
                self.offset = 0;
            }
            let from = &self.block.data[self.offset..];
            let count = from.len().min(buffer.len() - filled);
            buffer[filled..filled + count].copy_from_slice(&from[..count]);
            filled += count;
            self.offset += count;
        }
        Ok(())
    }

    /// The next `N` bytes.
    pub fn take<const N: usize>(
        &mut self,
        metadata: &Metadata,
        image: &mut dyn ReadSeek,
    ) -> Result<[u8; N], DiskError> {
        let mut bytes = [0; N];
        self.read(metadata, image, &mut bytes)?;
        Ok(bytes)
    }
}

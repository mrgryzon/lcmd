//! Writing into containers whose disk is a table of equal blocks and that
//! grow by appending blocks at the end of the image: [`AppendMap`], the
//! [`WritableMap`] of such a container over its [`AppendFormat`]. Dynamic VHD
//! (`vhd.rs`), VDI (`vdi.rs`), VHDX (`vhdx.rs`, dynamic and fixed) and hosted
//! sparse VMDK extents (`vmdk_write.rs`: monolithicSparse, and each sparse
//! extent of a twoGbMaxExtentSparse descriptor through
//! `vmdk_extent_write.rs`) use it.
//!
//! A format records what it must before the first change
//! ([`AppendFormat::begin`], e.g. new write GUIDs in the VHDX headers),
//! answers where the data of a block is ([`AppendFormat::lookup`]),
//! readies a block it already has for writing in place
//! ([`AppendFormat::prepare`], e.g. the sector bitmap of a VHD block), places
//! a new block at the end of the image ([`AppendFormat::append`]) and writes
//! the table entries of new blocks ([`AppendFormat::commit`]). [`AppendMap`]
//! does the rest: it keeps the blocks allocated since the last commit, commits
//! before a write in place into an older block (so writes reach the image in
//! the order they were made), commits when many blocks wait, and stops after
//! an error. [`EntryTable`] is the in-memory block table of 32-bit entries
//! (dynamic VHD, VDI) with the entries changed since the last commit.
//!
//! # Order of writes
//!
//! 0. Before the first change of a writer, [`AppendFormat::begin`] writes
//!    and syncs what marks the image as changed (VHDX headers, the VMDK
//!    content ID).
//! 1. [`AppendFormat::append`] writes the new block where nothing refers to
//!    yet (past the data the image's tables refer to) with zeros, and keeps
//!    its table entry in memory; a block that read through the parent disk
//!    ([`AppendFormat::absent_at`] is [`Backing::Parent`]: a differencing image)
//!    then gets the parent's bytes, so it holds the disk's current bytes
//!    before any write lands in it; writes into it go in place.
//!    A block the image has but holds only in part (a differencing VHD's
//!    sector bitmap, [`AppendFormat::stored`]) is readied by
//!    [`AppendFormat::prepare`] before the first write into it: the parent's
//!    bytes are copied into the sectors it did not hold and synced, then
//!    the bitmap is set and synced.
//! 2. On commit, the image is synced (the new blocks' data is durable), then
//!    [`AppendFormat::commit`] writes the header fields and table entries
//!    that refer to them, syncing after each step.
//!
//! An interruption at any point leaves at worst bytes at the end of the image
//! that no table entry refers to, never an entry that refers to data not
//! written yet.
//!
//! # Encrypted images
//!
//! A map made with [`AppendMap::sealed`] (an unlocked encrypted VDI) writes
//! the bytes of every new block encrypted: after [`AppendFormat::append`]
//! placed it, its current bytes (zeros, or the parent's) are encrypted with
//! the image's key and IV numbers counted as its lock says (from the
//! logical disk or the image file) and written over it, before anything
//! refers to it. Writes in place re-encrypt the sectors they change
//! (`device.rs`). [`AppendFormat::prepare`] is not sealed: formats whose
//! `prepare` writes data must not be sealed.
use std::collections::{BTreeSet, HashSet};
use std::fmt;
use std::io::{self, SeekFrom};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::crypt::{Decryption, IvNumbers};
use super::device::{
    Backing, BlockMap, Extent, FileAccess, ImageFile, OneFile, ParentBytes, TableMap, UNALLOCATED,
    WritableMap,
};

/// Blocks allocated before they are committed anyway.
const MAX_FRESH: usize = 1024;
/// Zeros written at a time.
const ZERO_CHUNK: usize = 64 * 1024;

fn damaged(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, crate::i18n::gettext(message))
}

/// A container format that maps its disk through a table of blocks of
/// [`AppendFormat::block_bytes`] and grows by appending blocks: the part of
/// [`AppendMap`] that knows the format. Block `index` holds logical bytes
/// `index * block_bytes` up to the next block.
pub(super) trait AppendFormat: Send + fmt::Debug {
    /// The bytes of the disk each block holds.
    fn block_bytes(&self) -> u64;
    /// How a block without data reads: zeros, or the parent disk's bytes
    /// ([`Backing::Parent`], a differencing image).
    fn absent(&self) -> Backing {
        Backing::Zero
    }
    /// How block `index`, which has no data ([`AppendFormat::lookup`] gave
    /// `None`), reads: [`AppendFormat::absent`] unless the format marks some
    /// blocks otherwise (a zero grain of a VMDK child reads as zeros, not
    /// through the parent).
    fn absent_at(&mut self, index: u64, files: &mut dyn FileAccess) -> io::Result<Backing> {
        let _ = (index, files);
        Ok(self.absent())
    }
    /// Called once per writer before its first change (before
    /// [`AppendFormat::prepare`] or [`AppendFormat::append`]): records what
    /// the format records when an image is changed. Changes are synced
    /// before it returns.
    fn begin(&mut self, image: &mut dyn ImageFile) -> io::Result<()> {
        let _ = image;
        Ok(())
    }
    /// Where the data of block `index` starts in the image (file 0), as
    /// written so far; `None`: the block reads as zeros.
    fn lookup(&mut self, index: u64, files: &mut dyn FileAccess) -> io::Result<Option<u64>>;
    /// How the bytes of block `index` (its data at `at`, as
    /// [`AppendFormat::lookup`] gave it) read from byte `within` of the block
    /// on, before the block is readied for writing: how many bytes in a row
    /// read the same way (at least one, at most to the end of the block),
    /// and whether the image holds them (`true`) or they read as
    /// [`AppendFormat::absent`] says (a differencing VHD's sectors whose
    /// bitmap bit is clear). By default the image holds the whole block.
    fn stored(
        &mut self,
        index: u64,
        at: u64,
        within: u64,
        files: &mut dyn FileAccess,
    ) -> io::Result<(u64, bool)> {
        let _ = (index, at, files);
        Ok((self.block_bytes() - within, true))
    }
    /// Called once per writer before the first write in place into block
    /// `index` (its data at `at`) that the image had before: makes the format
    /// record what it must before data lands there (a dynamic VHD sets the
    /// bits of its sector bitmap; a differencing one first copies the
    /// parent's bytes, from `parent`, into the sectors it did not hold).
    /// Afterwards the image holds the whole block. Allocations are committed
    /// by then. Changes are synced before it returns.
    fn prepare(
        &mut self,
        index: u64,
        at: u64,
        image: &mut dyn ImageFile,
        parent: &mut dyn ParentBytes,
    ) -> io::Result<()> {
        let _ = (index, at, image, parent);
        Ok(())
    }
    /// Places a new block for `index` (which reads as zeros) where nothing
    /// refers to yet, writes its bytes (zeros) and whatever must follow it
    /// (a footer), and keeps its table entry in memory for
    /// [`AppendFormat::commit`]. Returns where its data starts.
    fn append(&mut self, index: u64, image: &mut dyn ImageFile) -> io::Result<u64>;
    /// Writes the table entries (and header fields) of the blocks appended
    /// since the last commit, whose data is durable by then, so that an
    /// interruption leaves at worst unreferenced blocks; syncs after each
    /// step.
    fn commit(&mut self, image: &mut dyn ImageFile) -> io::Result<()>;
    /// A map of the disk as written so far, for readers.
    fn snapshot(&self) -> Arc<dyn BlockMap>;
}

#[derive(Debug)]
struct State<F> {
    format: F,
    /// The key new blocks are encrypted with, and how their IVs count.
    seal: Option<(Decryption, IvNumbers)>,
    /// Blocks appended since the last commit.
    fresh: HashSet<u64>,
    /// Blocks readied for writing in place (or appended) by this writer.
    prepared: HashSet<u64>,
    /// [`AppendFormat::begin`] was called.
    begun: bool,
    /// A write failed: nothing more is written.
    failed: bool,
}

impl<F: AppendFormat> State<F> {
    fn commit(&mut self, image: &mut dyn ImageFile) -> io::Result<()> {
        if self.fresh.is_empty() {
            return Ok(());
        }
        image.sync()?;
        self.format.commit(image)?;
        self.fresh.clear();
        Ok(())
    }

    fn allocate(
        &mut self,
        offset: u64,
        image: &mut dyn ImageFile,
        parent: &mut dyn ParentBytes,
    ) -> io::Result<Extent> {
        if !self.begun {
            self.format.begin(image)?;
            self.begun = true;
        }
        let block = self.format.block_bytes();
        let index = offset / block;
        let within = offset % block;
        let at = if let Some(at) = self.format.lookup(index, &mut OneFile(image))? {
            if !self.fresh.contains(&index) {
                // Written in place, after what was written before.
                self.commit(image)?;
                if !self.prepared.contains(&index) {
                    self.format.prepare(index, at, image, parent)?;
                    self.prepared.insert(index);
                }
            }
            at
        } else {
            if self.fresh.len() >= MAX_FRESH {
                self.commit(image)?;
            }
            let absent = self.format.absent_at(index, &mut OneFile(image))?;
            let at = self.format.append(index, image)?;
            let start = index
                .checked_mul(block)
                .ok_or_else(|| damaged(crate::n_!("bad disk image block")))?;
            if let Some(seal) = &self.seal {
                let from_parent = absent == Backing::Parent;
                seal_block(image, parent, seal, (at, start, block), from_parent)?;
            } else if absent == Backing::Parent {
                copy_parent(image, parent, at, start, block)?;
            }
            self.fresh.insert(index);
            self.prepared.insert(index);
            at
        };
        let offset = at
            .checked_add(within)
            .ok_or_else(|| damaged(crate::n_!("a disk image block lies outside the image")))?;
        Ok(Extent {
            len: block - within,
            backing: Backing::Image { file: 0, offset },
        })
    }
}

fn failed() -> io::Error {
    io::Error::other(crate::i18n::gettext(
        "an earlier write to the disk image failed",
    ))
}

/// The [`WritableMap`] of a container that grows by appending blocks (see
/// the module documentation).
#[derive(Debug)]
pub(super) struct AppendMap<F> {
    state: Mutex<State<F>>,
}

impl<F: AppendFormat> AppendMap<F> {
    pub(super) fn new(format: F) -> Self {
        Self::sealed(format, None)
    }

    /// The map of an encrypted image (unencrypted with `None`): new blocks
    /// are written encrypted with `seal` (see the module documentation). The
    /// caller checks that blocks and their places are whole sectors.
    pub(super) fn sealed(format: F, seal: Option<(Decryption, IvNumbers)>) -> Self {
        Self {
            state: Mutex::new(State {
                format,
                seal,
                fresh: HashSet::new(),
                prepared: HashSet::new(),
                begun: false,
                failed: false,
            }),
        }
    }

    fn state(&self) -> MutexGuard<'_, State<F>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether blocks were appended since the last commit (their table
    /// entries are not written yet).
    pub(super) fn pending(&self) -> bool {
        !self.state().fresh.is_empty()
    }

    /// `look` at the format as written so far.
    pub(super) fn with_format<T>(&self, look: impl FnOnce(&F) -> T) -> T {
        look(&self.state().format)
    }

    /// Runs `step` on the state unless an earlier step failed; a failure
    /// stops every later one.
    fn guarded<T>(&self, step: impl FnOnce(&mut State<F>) -> io::Result<T>) -> io::Result<T> {
        let mut state = self.state();
        if state.failed {
            return Err(failed());
        }
        let result = step(&mut state);
        if result.is_err() {
            state.failed = true;
        }
        result
    }
}

impl<F: AppendFormat + 'static> BlockMap for AppendMap<F> {
    fn extent(&self, offset: u64, files: &mut dyn FileAccess) -> io::Result<Extent> {
        let mut state = self.state();
        let block = state.format.block_bytes();
        let index = offset / block;
        let within = offset % block;
        let whole = block - within;
        let Some(at) = state.format.lookup(index, files)? else {
            return Ok(Extent {
                len: whole,
                backing: state.format.absent_at(index, files)?,
            });
        };
        let (len, stored) = if state.prepared.contains(&index) {
            (whole, true)
        } else {
            state.format.stored(index, at, within, files)?
        };
        if len == 0 || len > whole {
            return Err(damaged(crate::n_!("bad disk image block")));
        }
        let backing = if stored {
            Backing::Image {
                file: 0,
                offset: at.checked_add(within).ok_or_else(|| {
                    damaged(crate::n_!("a disk image block lies outside the image"))
                })?,
            }
        } else {
            state.format.absent_at(index, files)?
        };
        Ok(Extent { len, backing })
    }
}

impl<F: AppendFormat + Sync + 'static> WritableMap for AppendMap<F> {
    fn allocate(
        &self,
        offset: u64,
        image: &mut dyn ImageFile,
        parent: &mut dyn ParentBytes,
    ) -> io::Result<Extent> {
        self.guarded(|state| state.allocate(offset, image, parent))
    }

    fn commit(&self, image: &mut dyn ImageFile) -> io::Result<()> {
        self.guarded(|state| state.commit(image))
    }

    fn snapshot(&self) -> Option<Arc<dyn BlockMap>> {
        Some(self.state().format.snapshot())
    }
}

/// Copies the `len` bytes of the parent disk at logical byte `start` to `at`
/// of `image` (a new block, not referred to yet), in chunks.
pub(super) fn copy_parent(
    image: &mut dyn ImageFile,
    parent: &mut dyn ParentBytes,
    at: u64,
    start: u64,
    len: u64,
) -> io::Result<()> {
    let mut buffer = vec![0; usize::try_from(len).map_or(ZERO_CHUNK, |len| len.min(ZERO_CHUNK))];
    let mut done = 0;
    while done < len {
        let count = usize::try_from(len - done).map_or(buffer.len(), |left| left.min(buffer.len()));
        let chunk = &mut buffer[..count];
        let logical = start
            .checked_add(done)
            .ok_or_else(|| damaged(crate::n_!("bad disk image block")))?;
        parent.read_parent(logical, chunk)?;
        let to = at
            .checked_add(done)
            .ok_or_else(|| damaged(crate::n_!("a disk image block lies outside the image")))?;
        image.seek(SeekFrom::Start(to))?;
        image.write_all(chunk)?;
        done += count as u64;
    }
    Ok(())
}

/// Writes the new block at `at` of `image` (logical bytes from `start`,
/// `len` of them) encrypted with `seal`: its current bytes, the parent's
/// (`from_parent`) or zeros, encrypted for their place, in chunks.
fn seal_block(
    image: &mut dyn ImageFile,
    parent: &mut dyn ParentBytes,
    (decryption, numbers): &(Decryption, IvNumbers),
    (at, start, len): (u64, u64, u64),
    from_parent: bool,
) -> io::Result<()> {
    let sector = u64::from(decryption.sector_size);
    let chunk = (ZERO_CHUNK as u64).max(sector);
    if !len.is_multiple_of(sector) || !chunk.is_multiple_of(sector) {
        return Err(damaged(crate::n_!(
            "an encrypted disk image block is not aligned to its sectors"
        )));
    }
    let mut buffer = zeroize::Zeroizing::new(vec![
        0;
        usize::try_from(len.min(chunk))
            .unwrap_or(ZERO_CHUNK)
    ]);
    let mut done = 0;
    while done < len {
        let count = usize::try_from(len - done).map_or(buffer.len(), |left| left.min(buffer.len()));
        let data = &mut buffer[..count];
        let logical = start
            .checked_add(done)
            .ok_or_else(|| damaged(crate::n_!("bad disk image block")))?;
        let to = at
            .checked_add(done)
            .ok_or_else(|| damaged(crate::n_!("a disk image block lies outside the image")))?;
        if from_parent {
            parent.read_parent(logical, data)?;
        } else {
            data.fill(0);
        }
        let position = match numbers {
            IvNumbers::Logical => logical,
            IvNumbers::Image => to,
        };
        decryption.encrypt_at(position, data)?;
        image.seek(SeekFrom::Start(to))?;
        image.write_all(data)?;
        done += count as u64;
    }
    Ok(())
}

/// Writes `len` zeros at `at` of `image`.
pub(super) fn write_zeros(image: &mut dyn ImageFile, at: u64, len: u64) -> io::Result<()> {
    static ZEROS: [u8; ZERO_CHUNK] = [0; ZERO_CHUNK];
    image.seek(SeekFrom::Start(at))?;
    let mut left = len;
    while left > 0 {
        let count = usize::try_from(left).map_or(ZERO_CHUNK, |left| left.min(ZERO_CHUNK));
        image.write_all(&ZEROS[..count])?;
        left -= count as u64;
    }
    Ok(())
}

/// A block table of 32-bit entries as [`super::read_block_table`] read it
/// (blocks without data [`UNALLOCATED`]), stored at `at` of the image with
/// the byte order `big_endian`: block `n` with entry `e` lies at
/// `base + e * stride`. Keeps the entries changed since they were last
/// written.
#[derive(Debug)]
pub(super) struct EntryTable {
    pub block_bytes: u64,
    pub base: u64,
    pub stride: u64,
    pub at: u64,
    pub big_endian: bool,
    pub entries: Vec<u32>,
    dirty: BTreeSet<usize>,
}

impl EntryTable {
    pub(super) fn new(map: &TableMap, at: u64, big_endian: bool) -> Self {
        Self {
            block_bytes: map.block_bytes,
            base: map.base,
            stride: map.stride,
            at,
            big_endian,
            entries: map.blocks.to_vec(),
            dirty: BTreeSet::new(),
        }
    }

    /// The image offset of the data of block `index`, if it has data.
    pub(super) fn lookup(&self, index: u64) -> io::Result<Option<u64>> {
        let entry = usize::try_from(index)
            .ok()
            .and_then(|index| self.entries.get(index))
            .copied()
            .unwrap_or(UNALLOCATED);
        if entry == UNALLOCATED {
            return Ok(None);
        }
        self.stride
            .checked_mul(u64::from(entry))
            .and_then(|at| at.checked_add(self.base))
            .map(Some)
            .ok_or_else(|| damaged(crate::n_!("a disk image block lies outside the image")))
    }

    /// Sets the entry of block `index` (it must be in the table).
    pub(super) fn set(&mut self, index: u64, entry: u32) -> io::Result<()> {
        let index = usize::try_from(index)
            .ok()
            .filter(|index| *index < self.entries.len())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    crate::i18n::gettext("write past the end of the disk image block table"),
                )
            })?;
        self.entries[index] = entry;
        self.dirty.insert(index);
        Ok(())
    }

    /// Whether entries changed since they were last written.
    pub(super) fn is_dirty(&self) -> bool {
        !self.dirty.is_empty()
    }

    /// The indexes of the entries changed since the last call (in order),
    /// for formats that store their entries in another layout (VHDX).
    pub(super) fn take_dirty(&mut self) -> Vec<usize> {
        std::mem::take(&mut self.dirty).into_iter().collect()
    }

    /// Writes the changed entries (runs of neighbours at once); the caller
    /// syncs.
    pub(super) fn write_dirty(&mut self, image: &mut dyn ImageFile) -> io::Result<()> {
        let dirty = self.take_dirty();
        let mut start = 0;
        while start < dirty.len() {
            let mut end = start + 1;
            while end < dirty.len() && dirty[end] == dirty[end - 1] + 1 {
                end += 1;
            }
            let first = dirty[start];
            let mut bytes = Vec::with_capacity((end - start) * 4);
            for &index in &dirty[start..end] {
                let entry = self.entries[index];
                bytes.extend_from_slice(&if self.big_endian {
                    entry.to_be_bytes()
                } else {
                    entry.to_le_bytes()
                });
            }
            let at = self
                .at
                .checked_add(first as u64 * 4)
                .ok_or_else(|| damaged(crate::n_!("bad disk image block table")))?;
            image.seek(SeekFrom::Start(at))?;
            image.write_all(&bytes)?;
            start = end;
        }
        Ok(())
    }

    /// The map of the disk as the table says now.
    pub(super) fn map(&self) -> Arc<dyn BlockMap> {
        Arc::new(TableMap {
            block_bytes: self.block_bytes,
            base: self.base,
            stride: self.stride,
            blocks: Arc::from(self.entries.as_slice()),
        })
    }
}

/// `N` random bytes (new GUIDs and IDs written into images).
pub(super) fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|_| io::Error::other("no random numbers available"))?;
    Ok(bytes)
}

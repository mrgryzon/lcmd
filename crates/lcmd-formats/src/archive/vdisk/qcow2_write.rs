//! Writing into QCOW2 images (versions 2 and 3): the [`WritableMap`] of a
//! QCOW2 disk.
//!
//! Writes go in place into clusters that are the active disk's alone:
//! standard L2 entries with the COPIED flag (refcount one) in L2 tables whose
//! L1 entry has it. Everything else gets a new cluster at the end of the
//! image (cluster-aligned), holding the cluster's current bytes before the
//! write lands in it:
//!
//! - unallocated clusters: zeros, or the parent disk's bytes when the disk
//!   has one (its backing file: unallocated clusters read through it);
//!   zero clusters without data: zeros;
//! - zero clusters with data (version 3, the zero flag on an allocated
//!   cluster with the COPIED flag): the cluster is zeroed in place and keeps
//!   its place, only its zero flag goes;
//! - compressed clusters: the decoded cluster; once the new one is in the
//!   tables, the refcounts of the compressed sectors drop by one (a cluster
//!   that held only this compressed cluster becomes free);
//! - clusters shared with internal snapshots (no COPIED flag: their refcount
//!   counts every L1 table that reaches them): copied (copy-on-write), and
//!   once the new cluster is in the tables the old one's refcount drops by
//!   one. Zero clusters with data that are shared get a new cluster of zeros
//!   the same way.
//!
//! An L2 table shared with snapshots (its L1 entry without COPIED) is copied
//! to a new cluster before any of its entries changes, as QEMU does: the
//! copy's entries keep pointing to the same clusters (whose refcounts count
//! L1 tables, so they do not change; COPIED is cleared in the copy), the L1
//! entry points to the copy, and the old table's refcount drops by one after
//! that. Snapshot tables, their L1 tables and the L2 tables they keep are
//! never written; the active L1 table is never shared (QEMU copies it into
//! each snapshot).
//!
//! Extended L2 entries (subclusters, 16-byte entries: the entry and a bitmap
//! of 32 allocated and 32 zero subclusters): a cluster of the disk's own that
//! has subclusters not allocated gets their current bytes written into them
//! in place (zeros; the parent's bytes for subclusters without the zero bit
//! when the disk has a parent) and then every subcluster marked allocated,
//! so writes may cover the whole cluster; new clusters (zeros or the
//! parent's bytes, a decoded compressed cluster or a copy of a shared one,
//! its unallocated subclusters as they read) have every subcluster
//! allocated.
//!
//! A range without an L2 table gets a new one (a cluster of zeros), and the
//! refcount of every new cluster is set to one in its refcount block, which
//! may be new too (`refcount_order` from the header: 1 to 64-bit refcounts).
//! A new refcount block whose slot lies past the end of the refcount table
//! moves the table: a new, larger table (half as large again at least, as
//! QEMU grows it, and large enough for its own refcount blocks and the rest of
//! the write: the self-referencing problem of QEMU's `alloc_refcount_block`)
//! goes in new clusters at the end of the image, counted like the others, and
//! replaces the old one when committed; the old table's clusters are freed.
//! A table would not grow past [`qcow2::MAX_REFCOUNT_TABLE_BYTES`] (QEMU's
//! limit): such a write fails with that reason.
//!
//! # Order of writes
//!
//! New clusters' data is written when the cluster is allocated; the table
//! entries are kept in memory and written by [`WritableMap::commit`] in this
//! order, with a sync after each step:
//!
//! 1. (the data clusters, synced);
//! 2. refcount blocks (new ones, and new counts in existing ones);
//! 3. refcount table entries of new refcount blocks; or, when the table
//!    moved, the whole new table, then the header's refcount table offset and
//!    size (12 bytes in the first sector: one write);
//! 4. L2 tables (new ones and copies, and new entries in existing ones);
//! 5. L1 entries of new or copied L2 tables;
//! 6. the refcounts of replaced clusters lowered: compressed clusters,
//!    clusters and L2 tables shared with snapshots, the old refcount table.
//!
//! An interruption at any point leaves clusters whose refcount is higher than
//! their references (leaks, which `qemu-img check` reports and `-r leaks`
//! repairs), never a reference to a cluster that is free or not written yet:
//! before the header points to a new refcount table, the new table and the
//! refcount blocks only it refers to are unused clusters. Commits happen
//! before a write in place into a cluster that was there before allocations
//! not committed yet (so writes reach the image's tables in the order they
//! were made), when many tables have changed, after the refcount table moved
//! (at the next write), and on [`std::io::Write::flush`] of the disk (the FAT
//! writer flushes after every operation). After an error nothing more is
//! written.
//!
//! # Encrypted images
//!
//! LUKS-encrypted images (`encrypt.format=luks`) are written once unlocked,
//! with the master key the reader decrypts with (kept in memory only, in the
//! unlocked [`Disk`]). QEMU counts their IV numbers from the start of the
//! image file (the cluster's host offset in 512-byte sectors, not the guest
//! offset), so the bytes of a new cluster (zeros, the parent's bytes, a copy
//! of a shared cluster, which is decrypted with the IVs of its old place
//! first) are encrypted for the place they go to, and so are the zeros
//! written into zero clusters; writes in place re-encrypt the sectors they
//! change ([`super::device::DiskWriter`]). Metadata (header, tables,
//! refcounts) is never encrypted, and the order of writes above is the
//! same. Compressed clusters in an encrypted image (QEMU never writes them)
//! fail the write. The legacy AES encryption stays read-only: QEMU no longer
//! writes it.
//!
//! Read-only, with the reason ([`super::qcow2::write_support`]): images with
//! a missing or damaged refcount table, with an external data file, dirty
//! images too large to count, and images with the legacy AES encryption.
//! Encrypted images are read-only until they are unlocked. Images with lazy
//! refcounts (a compatible feature) are written like others: refcounts are
//! always kept exact, and the dirty bit is never set. Images with the dirty
//! bit (lazy refcounts, not closed cleanly: stale refcounts) get exact ones
//! first: the writer counts every cluster's users when it opens
//! (`qcow2_rebuild.rs`) and, before the first change, writes new refcount
//! structures at the end of the image, points the header to them and clears
//! the dirty bit. Autoclear feature bits (e.g. "bitmaps consistent") are
//! cleared before the first change (before the new refcounts, which do not
//! count bitmaps), as the specification asks of writers that do not keep
//! those features up to date; nothing else in the header changes but the
//! refcount table's place and the dirty bit.
use std::collections::{BTreeSet, HashMap};
use std::io::{self, SeekFrom};
use std::sync::{Arc, Mutex, PoisonError};

use crate::i18n::gettext;
use crate::vfs::ReadSeek;

use super::crypt::{Decryption, IMAGE_WRITE_MESSAGE, IvNumbers};
use super::device::{
    BlockMap, Disk, Extent, FileAccess, ImageFile, OneFile, ParentBytes, WritableMap, WriteSupport,
};
use super::qcow2::{
    self, AUTOCLEAR_AT, COMPRESSED, COPIED, L2Cache, Layout, MAX_REFCOUNT_TABLE_BYTES, OFFSET_MASK,
    Qcow2Map, REFCOUNT_TABLE_AT, ZERO,
};
use super::qcow2_rebuild::{self, Rebuild};
use super::{Backing, DiskError, invalid};

/// Changed tables and refcount blocks kept before they are committed anyway.
const MAX_DIRTY_CLUSTERS: usize = 256;
/// Clusters allocated before they are committed anyway.
const MAX_FRESH: usize = 16_384;
/// Bytes of unchanged L2 tables (and, apart, refcount blocks) kept.
const CLEAN_CACHE_BYTES: u64 = 4 << 20;
/// New refcount blocks (and refcount table moves) one allocation may need
/// (each covering the next).
const MAX_BLOCK_DEPTH: u32 = 8;
/// Clusters past a new refcount table (and its refcount blocks) that it
/// covers at least: all one allocation may need after it moved (an L2 table,
/// a data cluster and their refcount blocks).
const GROW_SLACK: u64 = 64;
/// Bits 0–8 of a refcount table entry are reserved.
const REFTABLE_RESERVED: u64 = 0x1FF;
/// The allocated bits of a subcluster bitmap (the zero bits are above them).
const ALL_ALLOCATED: u64 = 0xFFFF_FFFF;

fn damaged(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, crate::i18n::gettext(message))
}

/// Opens the writable map of the QCOW2 image `image` of `len` bytes (its
/// `disk` opened for reading before): the header checked again, the L1 table
/// and the refcount table read and checked.
pub(super) fn open(
    image: &mut dyn ReadSeek,
    len: u64,
    disk: &Disk,
) -> Result<Arc<dyn WritableMap>, DiskError> {
    let layout = qcow2::layout(image, len)?;
    if let WriteSupport::ReadOnly(reason) = qcow2::write_support(&layout, len) {
        return Err(DiskError::Unsupported(reason.into()));
    }
    if layout.disk_size != disk.size {
        return Err(invalid(crate::n_!("the QCOW2 image changed")));
    }
    let seal = seal(&layout, disk)?;
    let l1 = qcow2::read_l1(image, len, &layout)?;
    // A dirty image's refcounts are counted again; its refcount table is
    // replaced before the first change.
    let (refcount_table, rebuild) = if layout.dirty {
        (Vec::new(), Some(qcow2_rebuild::plan(image, len, &layout)?))
    } else {
        (read_refcount_table(image, len, &layout)?, None)
    };
    let cluster = layout.cluster();
    Ok(Arc::new(Qcow2Writable {
        layout,
        state: Mutex::new(State {
            seal,
            rebuild,
            image_len: len,
            end: len.div_ceil(cluster) * cluster,
            l1,
            l1_dirty: BTreeSet::new(),
            l2: Clusters::default(),
            refcount_table,
            table_at: layout.refcount_table_at,
            table_clusters: u64::from(layout.refcount_table_clusters),
            table_moved: false,
            table_dirty: BTreeSet::new(),
            blocks: Clusters::default(),
            released: Vec::new(),
            fresh: BTreeSet::new(),
            header_done: layout.autoclear == 0,
            failed: false,
        }),
    }))
}

/// The key new clusters of the LUKS-encrypted image with `layout` are
/// encrypted with (its unlocked `disk`'s: IV numbers counted from the start
/// of the image file, as QEMU counts them for LUKS, so a cluster's IVs
/// depend on where it lies, not on the guest offset), or `None` for an image
/// without encryption. Refused for a disk that is not unlocked, legacy AES
/// (read-only: QEMU no longer writes it) and anything that does not match.
fn seal(layout: &Layout, disk: &Disk) -> Result<Option<Decryption>, DiskError> {
    match (layout.crypt_method, layout.crypto_header, disk.encryption()) {
        (0, _, None) => Ok(None),
        (_, Some(_), Some((decryption, IvNumbers::Image)))
            if decryption.sector_size == 512 && decryption.can_encrypt() =>
        {
            Ok(Some(decryption.clone()))
        }
        (_, _, Some((_, IvNumbers::Logical))) => {
            Err(DiskError::Unsupported(qcow2::AES_WRITE_MESSAGE.into()))
        }
        (0, _, Some(_)) => Err(invalid(crate::n_!("the QCOW2 image changed"))),
        _ => Err(DiskError::Unsupported(IMAGE_WRITE_MESSAGE.into())),
    }
}

/// The refcount table, each entry checked: a cluster inside the image after
/// the header, outside the L1 table and the refcount table (0: no block).
fn read_refcount_table(
    image: &mut dyn ReadSeek,
    len: u64,
    layout: &Layout,
) -> Result<Vec<u64>, DiskError> {
    let cluster = layout.cluster();
    let bytes = u64::from(layout.refcount_table_clusters) * cluster;
    // At most MAX_REFCOUNT_TABLE_BYTES (checked by write_support).
    let mut raw =
        vec![0; usize::try_from(bytes).map_err(|_| invalid(crate::n_!("bad refcount table")))?];
    super::read_at(image, len, layout.refcount_table_at, &mut raw)?;
    let table_range = (layout.refcount_table_at, layout.refcount_table_at + bytes);
    let overlaps = |a: (u64, u64), b: (u64, u64)| a.0 < b.1 && b.0 < a.1;
    raw.as_chunks::<8>()
        .0
        .iter()
        .map(|entry| {
            let entry = u64::from_be_bytes(*entry);
            if entry == 0 {
                return Ok(0);
            }
            let block = (entry, entry.saturating_add(cluster));
            let valid = entry & REFTABLE_RESERVED == 0
                && entry.is_multiple_of(cluster)
                && entry >= cluster
                && block.1 <= len
                && !overlaps(block, layout.l1_range())
                && !overlaps(block, table_range);
            if valid {
                Ok(entry)
            } else {
                Err(invalid(qcow2::REFCOUNT_WRITE_MESSAGE))
            }
        })
        .collect()
}

/// Clusters of metadata (L2 tables or refcount blocks) read or changed, by
/// image offset; changed ones stay until they are written.
#[derive(Debug, Default)]
struct Clusters {
    loaded: HashMap<u64, Vec<u8>>,
    dirty: BTreeSet<u64>,
}

impl Clusters {
    /// The cluster at `at`, read when it is not loaded (dropping unchanged
    /// ones beyond [`CLEAN_CACHE_BYTES`] first).
    fn get(
        &mut self,
        layout: &Layout,
        at: u64,
        files: &mut dyn FileAccess,
    ) -> io::Result<&mut Vec<u8>> {
        if !self.loaded.contains_key(&at) {
            let keep = usize::try_from(CLEAN_CACHE_BYTES / layout.cluster())
                .unwrap_or(1)
                .max(1);
            if self.loaded.len() - self.dirty.len() >= keep {
                let dirty = &self.dirty;
                self.loaded.retain(|at, _| dirty.contains(at));
            }
            let cluster = qcow2::read_cluster(layout, at, files)?;
            self.loaded.insert(at, cluster);
        }
        self.loaded
            .get_mut(&at)
            .ok_or_else(|| damaged(crate::n_!("QCOW2 table cache miss")))
    }

    /// A new cluster of zeros at `at`, changed.
    fn create(&mut self, layout: &Layout, at: u64) -> io::Result<()> {
        let size = usize::try_from(layout.cluster())
            .map_err(|_| damaged(crate::n_!("bad QCOW2 cluster")))?;
        self.insert(at, vec![0; size]);
        Ok(())
    }

    /// A new cluster at `at` holding `bytes`, changed.
    fn insert(&mut self, at: u64, bytes: Vec<u8>) {
        self.loaded.insert(at, bytes);
        self.dirty.insert(at);
    }

    /// Writes the changed clusters; returns the end of the last one.
    fn write_dirty(&mut self, image: &mut dyn ImageFile) -> io::Result<u64> {
        let mut end = 0;
        for at in std::mem::take(&mut self.dirty) {
            if let Some(bytes) = self.loaded.get(&at) {
                image.seek(SeekFrom::Start(at))?;
                image.write_all(bytes)?;
                end = end.max(at + bytes.len() as u64);
            }
        }
        Ok(end)
    }
}

/// The 8-byte big-endian field at byte `at` of `table`, set to `value`.
fn set_field(table: &mut [u8], at: usize, value: u64) -> io::Result<()> {
    let field = at
        .checked_add(8)
        .and_then(|end| table.get_mut(at..end))
        .ok_or_else(|| damaged(crate::n_!("bad QCOW2 L2 entry")))?;
    field.copy_from_slice(&value.to_be_bytes());
    Ok(())
}

/// Refcount `index` of a refcount block with `bits`-bit entries (big-endian
/// from 8 bits on; narrower ones packed from the least significant bit).
fn refcount(block: &[u8], index: u64, bits: u32) -> io::Result<u64> {
    let bit = index * u64::from(bits);
    let at = usize::try_from(bit / 8).map_err(|_| damaged(crate::n_!("bad refcount")))?;
    if bits < 8 {
        let byte = *block
            .get(at)
            .ok_or_else(|| damaged(crate::n_!("bad refcount")))?;
        let shift = bit % 8;
        return Ok(u64::from(byte >> shift) & ((1 << bits) - 1));
    }
    let width = (bits / 8) as usize;
    let bytes = block
        .get(at..at + width)
        .ok_or_else(|| damaged(crate::n_!("bad refcount")))?;
    Ok(bytes
        .iter()
        .fold(0_u64, |value, byte| (value << 8) | u64::from(*byte)))
}

pub(super) fn set_refcount(block: &mut [u8], index: u64, bits: u32, value: u64) -> io::Result<()> {
    let bit = index * u64::from(bits);
    let at = usize::try_from(bit / 8).map_err(|_| damaged(crate::n_!("bad refcount")))?;
    if bits < 8 {
        let byte = block
            .get_mut(at)
            .ok_or_else(|| damaged(crate::n_!("bad refcount")))?;
        let shift = bit % 8;
        let mask =
            u8::try_from((1_u16 << bits) - 1).map_err(|_| damaged(crate::n_!("bad refcount")))?;
        // `value` fits in `bits` (checked by the callers).
        let value = u8::try_from(value).map_err(|_| damaged(crate::n_!("bad refcount")))?;
        *byte = (*byte & !(mask << shift)) | ((value & mask) << shift);
        return Ok(());
    }
    let width = (bits / 8) as usize;
    let bytes = block
        .get_mut(at..at + width)
        .ok_or_else(|| damaged(crate::n_!("bad refcount")))?;
    bytes.copy_from_slice(&value.to_be_bytes()[8 - width..]);
    Ok(())
}

/// Reads `buffer.len()` bytes at `at` of the image.
fn read_exact_at(image: &mut dyn ImageFile, at: u64, buffer: &mut [u8]) -> io::Result<()> {
    image.seek(SeekFrom::Start(at))?;
    image.read_exact(buffer)
}

/// The byte ranges (within a cluster of `cluster` bytes, the first `need` of
/// them) of the subclusters whose bits are set (`set`) or clear (`!set`) in
/// the 32 allocation bits of `bitmap`, adjacent ones joined.
fn subcluster_runs(cluster: u64, need: u64, bitmap: u64, set: bool) -> Vec<(u64, u64)> {
    let sub = cluster / 32;
    let mut runs: Vec<(u64, u64)> = Vec::new();
    for index in 0..32 {
        if ((bitmap >> index) & 1 == 1) != set {
            continue;
        }
        let start = index * sub;
        let end = (start + sub).min(need);
        if start >= end {
            break;
        }
        match runs.last_mut() {
            Some(last) if last.1 == start => last.1 = end,
            _ => runs.push((start, end)),
        }
    }
    runs
}

/// Fills `out`, the bytes `range` (within the cluster at logical byte
/// `logical`, of `cluster` bytes) that are not allocated, as they read now:
/// zeros where the zero bits `zeros` (one per subcluster of an extended
/// entry; 0 otherwise) are set or the disk has no parent, else the parent's
/// bytes.
fn unallocated_bytes(
    layout: &Layout,
    parent: &mut dyn ParentBytes,
    (logical, zeros): (u64, u64),
    range: (u64, u64),
    out: &mut [u8],
) -> io::Result<()> {
    out.fill(0);
    if !parent.present() {
        return Ok(());
    }
    let cluster = layout.cluster();
    let sub = if layout.extended {
        cluster / 32
    } else {
        cluster
    };
    let mut at = range.0;
    while at < range.1 {
        let end = (at / sub + 1).saturating_mul(sub).min(range.1);
        let zero = layout.extended && (zeros >> (at / sub)) & 1 == 1;
        if !zero {
            let from = usize::try_from(at - range.0).unwrap_or(usize::MAX);
            let to = usize::try_from(end - range.0).unwrap_or(usize::MAX);
            let buffer = out
                .get_mut(from..to)
                .ok_or_else(|| damaged(crate::n_!("bad QCOW2 cluster")))?;
            let offset = logical
                .checked_add(at)
                .ok_or_else(|| damaged(crate::n_!("bad QCOW2 cluster")))?;
            parent.read_parent(offset, buffer)?;
        }
        at = end;
    }
    Ok(())
}

/// The end (in bytes within the cluster) of the last allocated subcluster of
/// `bitmap` in a cluster of `cluster` bytes.
fn allocated_end(cluster: u64, bitmap: u64) -> u64 {
    let allocated = bitmap & ALL_ALLOCATED;
    (64 - u64::from(allocated.leading_zeros())) * (cluster / 32)
}

/// What a writer changed in the image and has not committed yet.
#[derive(Debug)]
struct State {
    /// The key of a LUKS-encrypted image: the data of new clusters (and the
    /// zeros written into zero clusters) is encrypted with IVs of the image
    /// offset it goes to, and clusters copied from elsewhere are decrypted
    /// first (their IVs are those of their old place). Metadata stays plain.
    seal: Option<Decryption>,
    /// The new refcounts of an image with the dirty bit, written before the
    /// first change (until then, the refcount table fields are unused).
    rebuild: Option<Rebuild>,
    /// The image's length as written so far.
    image_len: u64,
    /// Where the next new cluster goes (the end of the image, aligned).
    end: u64,
    /// The L1 table as stored (with the COPIED flags).
    l1: Vec<u64>,
    l1_dirty: BTreeSet<usize>,
    l2: Clusters,
    /// The refcount table: image offsets of the refcount blocks (0: none).
    refcount_table: Vec<u64>,
    /// Where the refcount table is (or goes, when it moved) and its clusters.
    table_at: u64,
    table_clusters: u64,
    /// The refcount table moved since the last commit: the commit writes all
    /// of it and points the header to it.
    table_moved: bool,
    table_dirty: BTreeSet<usize>,
    blocks: Clusters,
    /// Image byte ranges (whole sectors or clusters) replaced since the last
    /// commit, still counted: compressed clusters, clusters and L2 tables
    /// shared with snapshots, an old refcount table. Their refcounts drop
    /// after it.
    released: Vec<(u64, u64)>,
    /// Clusters allocated (or turned from zeros into data) since the last
    /// commit: written in place without committing first.
    fresh: BTreeSet<u64>,
    /// The autoclear bits are clear.
    header_done: bool,
    /// A write failed: nothing more is written.
    failed: bool,
}

impl State {
    fn pending(&self) -> bool {
        !self.fresh.is_empty()
            || !self.released.is_empty()
            || !self.l1_dirty.is_empty()
            || !self.l2.dirty.is_empty()
            || !self.blocks.dirty.is_empty()
            || !self.table_dirty.is_empty()
            || self.table_moved
    }

    /// Where the refcount of the cluster at `host` is: its block's index in
    /// the refcount table and its index in the block.
    fn refcount_place(layout: &Layout, host: u64) -> (u64, u64) {
        let per_block = (layout.cluster() * 8) >> layout.refcount_order;
        let index = host >> layout.cluster_bits;
        (index / per_block, index % per_block)
    }

    /// The refcount block holding the refcount of `host`, if there is one:
    /// its image offset and the index in it.
    fn refcount_block(&self, layout: &Layout, host: u64) -> io::Result<(Option<u64>, u64)> {
        let (block, within) = Self::refcount_place(layout, host);
        let entry = usize::try_from(block)
            .ok()
            .and_then(|block| self.refcount_table.get(block))
            .copied()
            .ok_or_else(|| damaged(crate::n_!("a QCOW2 cluster lies past its refcount table")))?;
        Ok(((entry != 0).then_some(entry), within))
    }

    fn get_refcount(
        &mut self,
        layout: &Layout,
        host: u64,
        files: &mut dyn FileAccess,
    ) -> io::Result<u64> {
        match self.refcount_block(layout, host)? {
            (Some(at), within) => {
                let block = self.blocks.get(layout, at, files)?;
                refcount(block, within, 1 << layout.refcount_order)
            }
            (None, _) => Ok(0),
        }
    }

    /// Sets the refcount of the new cluster at `host` (free until now) to
    /// one, creating its refcount block (at the end of the image) when the
    /// table has none for it, and moving the table when it is too short.
    fn take(
        &mut self,
        layout: &Layout,
        host: u64,
        files: &mut dyn FileAccess,
        depth: u32,
    ) -> io::Result<()> {
        if depth > MAX_BLOCK_DEPTH {
            return Err(damaged(crate::n_!(
                "QCOW2 refcount blocks cannot be placed"
            )));
        }
        let (block, within) = Self::refcount_place(layout, host);
        let slot = usize::try_from(block).map_err(|_| table_full())?;
        if slot >= self.refcount_table.len() {
            self.grow_table(layout, block, files, depth)?;
        }
        if self
            .refcount_table
            .get(slot)
            .copied()
            .ok_or_else(table_full)?
            == 0
        {
            let at = self.end;
            self.end += layout.cluster();
            self.blocks.create(layout, at)?;
            self.refcount_table[slot] = at;
            self.table_dirty.insert(slot);
            self.take(layout, at, files, depth + 1)?;
        }
        let at = self.refcount_table[slot];
        let bits = 1 << layout.refcount_order;
        let block = self.blocks.get(layout, at, files)?;
        if refcount(block, within, bits)? != 0 {
            return Err(damaged(crate::n_!(
                "the QCOW2 refcounts are damaged: a cluster past the end of the image is in use"
            )));
        }
        set_refcount(block, within, bits, 1)?;
        self.blocks.dirty.insert(at);
        Ok(())
    }

    /// Moves the refcount table (in memory, until the commit) to new clusters
    /// at the end of the image, with room for refcount block `slot`: half as
    /// large again at least, and covering itself, the refcount blocks it
    /// needs and [`GROW_SLACK`] clusters after them. The old table is
    /// released once the header points to the new one.
    fn grow_table(
        &mut self,
        layout: &Layout,
        slot: u64,
        files: &mut dyn FileAccess,
        depth: u32,
    ) -> io::Result<()> {
        if self.table_moved {
            // Each move leaves room for the rest of the allocation; the next
            // one commits first.
            return Err(damaged(crate::n_!(
                "QCOW2 refcount blocks cannot be placed"
            )));
        }
        let cluster = layout.cluster();
        let per_table_cluster = cluster / 8;
        let per_block = (cluster * 8) >> layout.refcount_order;
        let old_entries = self.refcount_table.len() as u64;
        let mut clusters = (old_entries + old_entries / 2)
            .max(slot + 1)
            .div_ceil(per_table_cluster)
            .max(self.table_clusters + 1);
        let max_clusters = MAX_REFCOUNT_TABLE_BYTES / cluster;
        loop {
            if clusters > max_clusters {
                return Err(table_full());
            }
            // The clusters up to the end of the new table, of the refcount
            // blocks for its clusters, and of the rest of the allocation.
            let end = self.end / cluster + clusters + clusters.div_ceil(per_block) + GROW_SLACK;
            let needed = end.div_ceil(per_block).div_ceil(per_table_cluster);
            if needed <= clusters {
                break;
            }
            clusters = needed;
        }
        let old = (self.table_at, self.table_at + self.table_clusters * cluster);
        self.check_release(layout, old, files)?;
        let entries = usize::try_from(clusters * per_table_cluster).map_err(|_| table_full())?;
        let at = self.end;
        self.end += clusters * cluster;
        self.refcount_table.resize(entries, 0);
        self.table_at = at;
        self.table_clusters = clusters;
        self.table_moved = true;
        self.table_dirty.clear();
        self.released.push(old);
        for index in 0..clusters {
            self.take(layout, at + index * cluster, files, depth + 1)?;
        }
        Ok(())
    }

    /// A new cluster at the end of the image, its refcount set.
    fn allocate_cluster(&mut self, layout: &Layout, files: &mut dyn FileAccess) -> io::Result<u64> {
        let at = self.end;
        self.end += layout.cluster();
        self.take(layout, at, files, 0)?;
        Ok(at)
    }

    /// Checks that every cluster of the range `range` (a compressed cluster,
    /// a shared cluster or table) is in use as often as the ranges released
    /// before and this one need.
    fn check_release(
        &mut self,
        layout: &Layout,
        range: (u64, u64),
        files: &mut dyn FileAccess,
    ) -> io::Result<()> {
        let cluster = layout.cluster();
        let mut host = range.0 / cluster * cluster;
        while host < range.1 {
            let planned = self
                .released
                .iter()
                .filter(|(start, end)| *start < host + cluster && host < *end)
                .count() as u64;
            if self.get_refcount(layout, host, files)? <= planned {
                return Err(damaged(crate::n_!(
                    "the QCOW2 refcounts are damaged: a replaced cluster is not counted"
                )));
            }
            host += cluster;
        }
        Ok(())
    }

    fn write_at(&mut self, image: &mut dyn ImageFile, at: u64, bytes: &[u8]) -> io::Result<()> {
        image.seek(SeekFrom::Start(at))?;
        image.write_all(bytes)?;
        self.image_len = self.image_len.max(at + bytes.len() as u64);
        Ok(())
    }

    /// Writes the disk bytes `bytes` (whole sectors) at `at`: encrypted for
    /// that place in an encrypted image, as they are otherwise.
    fn write_data(
        &mut self,
        image: &mut dyn ImageFile,
        at: u64,
        bytes: &mut [u8],
    ) -> io::Result<()> {
        if let Some(seal) = &self.seal {
            seal.encrypt_at(at, bytes)?;
        }
        self.write_at(image, at, bytes)
    }

    /// Replaces the L2 table at `old` of L1 entry `slot`, shared with
    /// snapshots, by a copy of it at the end of the image (its entries
    /// without COPIED: the clusters stay shared); the old table's refcount
    /// drops after the commit. Returns where the copy is.
    fn copy_l2(
        &mut self,
        layout: &Layout,
        slot: usize,
        old: u64,
        image: &mut dyn ImageFile,
    ) -> io::Result<u64> {
        let cluster = layout.cluster();
        self.check_release(layout, (old, old + cluster), &mut OneFile(image))?;
        let mut table = self.l2.get(layout, old, &mut OneFile(image))?.clone();
        let step = usize::try_from(layout.entry_bytes()).unwrap_or(8);
        for entry in table.chunks_exact_mut(step) {
            entry[0] &= 0x7F;
        }
        let copy = self.allocate_cluster(layout, &mut OneFile(image))?;
        self.l2.insert(copy, table);
        self.l1[slot] = copy | COPIED;
        self.l1_dirty.insert(slot);
        self.released.push((old, old + cluster));
        Ok(copy)
    }

    /// The current bytes of the cluster at `host` (logical byte `logical`),
    /// shared with snapshots, of the entry `entry` with subcluster bitmap
    /// `bitmap` in the L2 table at `l2` (`need`: the bytes of it the disk
    /// uses): read from the image, zeros where it reads as zeros, the
    /// parent's bytes where it reads through the parent.
    fn shared_bytes(
        &self,
        layout: &Layout,
        (entry, bitmap): (u64, u64),
        (logical, need): (u64, u64),
        l2: u64,
        image: &mut dyn ImageFile,
        parent: &mut dyn ParentBytes,
    ) -> io::Result<Vec<u8>> {
        let cluster = layout.cluster();
        let host = entry & OFFSET_MASK;
        let mut data = vec![0; usize::try_from(cluster).unwrap_or(0)];
        let runs = if layout.extended {
            subcluster_runs(cluster, need, bitmap, true)
        } else if entry & ZERO != 0 {
            Vec::new()
        } else {
            vec![(0, need)]
        };
        let last = runs.last().map_or(0, |run| run.1);
        qcow2::check_data(layout, self.image_len, host, last, l2)?;
        for (start, end) in runs {
            let range = usize::try_from(start).unwrap_or(0)..usize::try_from(end).unwrap_or(0);
            let buffer = data
                .get_mut(range)
                .ok_or_else(|| damaged(crate::n_!("bad QCOW2 cluster")))?;
            read_exact_at(image, host + start, buffer)?;
            if let Some(seal) = &self.seal {
                // Encrypted for where it was: plain before it moves.
                if !buffer.len().is_multiple_of(seal.sector_size as usize) {
                    return Err(damaged(crate::n_!("bad QCOW2 cluster")));
                }
                seal.decrypt_at(host + start, buffer);
            }
        }
        if layout.extended && parent.present() {
            for (from, to) in subcluster_runs(cluster, need, bitmap, false) {
                let range = usize::try_from(from).unwrap_or(0)..usize::try_from(to).unwrap_or(0);
                let buffer = data
                    .get_mut(range)
                    .ok_or_else(|| damaged(crate::n_!("bad QCOW2 cluster")))?;
                unallocated_bytes(layout, parent, (logical, bitmap >> 32), (from, to), buffer)?;
            }
        }
        Ok(data)
    }

    fn allocate(
        &mut self,
        layout: &Layout,
        offset: u64,
        image: &mut dyn ImageFile,
        parent: &mut dyn ParentBytes,
    ) -> io::Result<Extent> {
        let cluster = layout.cluster();
        if !self.header_done {
            // Features this writer does not keep up to date are marked as
            // such before anything changes.
            self.write_at(image, AUTOCLEAR_AT, &[0; 8])?;
            image.sync()?;
            self.header_done = true;
        }
        if let Some(rebuild) = self.rebuild.take() {
            // Exact refcounts first (the dirty bit goes with them).
            let written = rebuild.write(layout, image)?;
            self.image_len = self.image_len.max(written.end);
            self.end = written.end;
            self.refcount_table = written.table;
            self.table_at = written.table_at;
            self.table_clusters = written.table_clusters;
            self.blocks = Clusters::default();
        }
        if self.l2.dirty.len() + self.blocks.dirty.len() > MAX_DIRTY_CLUSTERS
            || self.fresh.len() > MAX_FRESH
            || self.table_moved
        {
            self.commit(layout, image)?;
        }
        let entry_bytes = layout.entry_bytes();
        let entries = cluster / entry_bytes;
        let within = offset % cluster;
        let start = offset - within;
        let slot = usize::try_from(offset / (cluster * entries))
            .ok()
            .filter(|slot| *slot < self.l1.len())
            .ok_or_else(|| damaged(crate::n_!("write past the QCOW2 L1 table")))?;
        let index = usize::try_from((offset >> layout.cluster_bits) % entries * entry_bytes)
            .map_err(|_| damaged(crate::n_!("bad QCOW2 L2 entry")))?;
        let l1_entry = self.l1[slot];
        let mut l2_at = l1_entry & OFFSET_MASK;
        if l2_at != 0 && l1_entry & COPIED == 0 {
            // Shared with snapshots: this disk's own copy first.
            l2_at = self.copy_l2(layout, slot, l2_at, image)?;
        }
        let (entry, bitmap) = if l2_at == 0 {
            (0, 0)
        } else {
            let table = self.l2.get(layout, l2_at, &mut OneFile(image))?;
            let bitmap = if layout.extended {
                qcow2::table_field(table, index + 8)?
            } else {
                0
            };
            (qcow2::table_field(table, index)?, bitmap)
        };
        let extent = |host: u64| Extent {
            len: cluster - within,
            backing: Backing::Image {
                file: 0,
                offset: host + within,
            },
        };
        let host = entry & OFFSET_MASK;
        let mut need = cluster.min(layout.disk_size.saturating_sub(start));
        if let Some(seal) = &self.seal {
            if entry & COMPRESSED != 0 {
                // QEMU never writes them into encrypted images.
                return Err(damaged(qcow2::COMPRESSED_ENCRYPTED_MESSAGE));
            }
            // Encrypted in whole sectors: a cluster at the end of a disk
            // whose size is not a multiple of them is read and written to
            // the end of its last sector.
            need = need
                .next_multiple_of(u64::from(seal.sector_size))
                .min(cluster);
        }
        if entry & COMPRESSED == 0 {
            let bad_zero = entry & ZERO != 0 && (!layout.zero_flag || layout.extended);
            if entry & !(OFFSET_MASK | COPIED | ZERO) != 0 || bad_zero {
                return Err(damaged(crate::n_!("a QCOW2 L2 table is damaged")));
            }
            let allocated = bitmap & ALL_ALLOCATED;
            if allocated & (bitmap >> 32) != 0 || (host == 0 && allocated != 0) {
                return Err(damaged(crate::n_!("a QCOW2 subcluster bitmap is damaged")));
            }
            if host != 0 && entry & COPIED != 0 {
                self.in_place(
                    layout,
                    (entry, bitmap),
                    (l2_at, index),
                    (start, need),
                    image,
                    parent,
                )?;
                return Ok(extent(host));
            }
        }
        // The cluster's bytes now: zeros or the parent's bytes, the
        // compressed cluster decoded, or the shared cluster's bytes.
        let (mut data, released) = if entry & COMPRESSED != 0 {
            let (chunk, range) = qcow2::compressed(layout, self.image_len, entry, l2_at)?;
            (
                super::device::decode(chunk, &mut OneFile(image))?,
                Some(range),
            )
        } else if host == 0 {
            let mut data = vec![0; usize::try_from(cluster).unwrap_or(0)];
            // A zero cluster (version 3, without extended entries) reads as
            // zeros; an unallocated one through the parent, if there is one.
            if entry & ZERO == 0 {
                unallocated_bytes(
                    layout,
                    parent,
                    (start, bitmap >> 32),
                    (0, need),
                    &mut data[..usize::try_from(need).unwrap_or(0)],
                )?;
            }
            (data, None)
        } else {
            let data =
                self.shared_bytes(layout, (entry, bitmap), (start, need), l2_at, image, parent)?;
            (data, Some((host, host + cluster)))
        };
        if let Some(range) = released {
            self.check_release(layout, range, &mut OneFile(image))?;
        }
        if l2_at == 0 {
            let table = self.allocate_cluster(layout, &mut OneFile(image))?;
            self.l2.create(layout, table)?;
            self.l1[slot] = table | COPIED;
            self.l1_dirty.insert(slot);
            l2_at = table;
        }
        let host = self.allocate_cluster(layout, &mut OneFile(image))?;
        self.write_data(image, host, &mut data)?;
        let table = self.l2.get(layout, l2_at, &mut OneFile(image))?;
        set_field(table, index, host | COPIED)?;
        if layout.extended {
            set_field(table, index + 8, ALL_ALLOCATED)?;
        }
        self.l2.dirty.insert(l2_at);
        self.fresh.insert(host);
        if let Some(range) = released {
            self.released.push(range);
        }
        Ok(extent(host))
    }

    /// Makes the cluster of `entry` (the disk's own, at logical byte
    /// `start`) with subcluster bitmap `bitmap` at byte `index` of the L2
    /// table at `l2` (`need`: the bytes of it the disk uses) writable in
    /// place: a zero flag and subclusters that are not allocated get their
    /// current bytes (zeros, or the parent's) and are cleared first.
    fn in_place(
        &mut self,
        layout: &Layout,
        (entry, bitmap): (u64, u64),
        (l2, index): (u64, usize),
        (start, need): (u64, u64),
        image: &mut dyn ImageFile,
        parent: &mut dyn ParentBytes,
    ) -> io::Result<()> {
        let cluster = layout.cluster();
        let host = entry & OFFSET_MASK;
        let allocated_need = if layout.extended {
            need.min(allocated_end(cluster, bitmap))
        } else {
            need
        };
        qcow2::check_data(layout, self.image_len, host, allocated_need, l2)?;
        let zeros = if layout.extended {
            subcluster_runs(cluster, cluster, bitmap, false)
        } else if entry & ZERO != 0 {
            vec![(0, cluster)]
        } else {
            Vec::new()
        };
        if zeros.is_empty() {
            // Written in place, after what was written before.
            if !self.fresh.contains(&host) && self.pending() {
                self.commit(layout, image)?;
            }
        } else {
            // What the disk reads there (zeros, or the parent's bytes in
            // subclusters without the zero bit) becomes data, then the flags
            // go. (A cluster written only up to its last allocated subcluster
            // may end past the image: new clusters go after it.)
            self.end = self.end.max(host + cluster);
            let zero_bits = if layout.extended { bitmap >> 32 } else { 0 };
            for (from, to) in zeros {
                let mut bytes = vec![0; usize::try_from(to - from).unwrap_or(0)];
                if layout.extended && from < need {
                    let end = to.min(need);
                    let within = usize::try_from(end - from).unwrap_or(0);
                    unallocated_bytes(
                        layout,
                        parent,
                        (start, zero_bits),
                        (from, end),
                        &mut bytes[..within],
                    )?;
                }
                self.write_data(image, host + from, &mut bytes)?;
            }
            let table = self.l2.get(layout, l2, &mut OneFile(image))?;
            set_field(table, index, host | COPIED)?;
            if layout.extended {
                set_field(table, index + 8, ALL_ALLOCATED)?;
            }
            self.l2.dirty.insert(l2);
            self.fresh.insert(host);
        }
        Ok(())
    }

    fn commit(&mut self, layout: &Layout, image: &mut dyn ImageFile) -> io::Result<()> {
        if !self.pending() {
            return Ok(());
        }
        // 1. The data of the new clusters.
        image.sync()?;
        // 2. Refcounts of the new clusters (new blocks are not in the table
        // yet: unreferenced until step 3).
        let end = self.blocks.write_dirty(image)?;
        self.image_len = self.image_len.max(end);
        image.sync()?;
        // 3. The refcount table entries of new blocks, or the moved table
        // and then the header pointing to it.
        if self.table_moved {
            let cluster = layout.cluster();
            let mut raw = vec![0; usize::try_from(self.table_clusters * cluster).unwrap_or(0)];
            for (entry, field) in self.refcount_table.iter().zip(raw.as_chunks_mut::<8>().0) {
                field.copy_from_slice(&entry.to_be_bytes());
            }
            let at = self.table_at;
            self.write_at(image, at, &raw)?;
            image.sync()?;
            let clusters = u32::try_from(self.table_clusters).map_err(|_| table_full())?;
            let mut header = [0; 12];
            header[..8].copy_from_slice(&at.to_be_bytes());
            header[8..].copy_from_slice(&clusters.to_be_bytes());
            self.write_at(image, REFCOUNT_TABLE_AT, &header)?;
            image.sync()?;
            self.table_moved = false;
            self.table_dirty.clear();
        } else if !self.table_dirty.is_empty() {
            for slot in std::mem::take(&mut self.table_dirty) {
                let at = self.table_at + slot as u64 * 8;
                let entry = self.refcount_table[slot];
                self.write_at(image, at, &entry.to_be_bytes())?;
            }
            image.sync()?;
        }
        // 4. L2 tables.
        let end = self.l2.write_dirty(image)?;
        self.image_len = self.image_len.max(end);
        image.sync()?;
        // 5. L1 entries of new L2 tables.
        if !self.l1_dirty.is_empty() {
            for slot in std::mem::take(&mut self.l1_dirty) {
                let at = layout.l1_at + slot as u64 * 8;
                let entry = self.l1[slot];
                self.write_at(image, at, &entry.to_be_bytes())?;
            }
            image.sync()?;
        }
        // 6. Clusters no longer referenced from here.
        if !self.released.is_empty() {
            let cluster = layout.cluster();
            let bits = 1 << layout.refcount_order;
            for (start, end) in std::mem::take(&mut self.released) {
                let mut host = start / cluster * cluster;
                while host < end {
                    let (Some(at), within) = self.refcount_block(layout, host)? else {
                        return Err(damaged(crate::n_!(
                            "a replaced QCOW2 cluster is not counted"
                        )));
                    };
                    let block = self.blocks.get(layout, at, &mut OneFile(image))?;
                    let count = refcount(block, within, bits)?;
                    let lower = count.checked_sub(1).ok_or_else(|| {
                        damaged(crate::n_!("a replaced QCOW2 cluster is not counted"))
                    })?;
                    set_refcount(block, within, bits, lower)?;
                    self.blocks.dirty.insert(at);
                    host += cluster;
                }
            }
            self.blocks.write_dirty(image)?;
            image.sync()?;
        }
        self.fresh.clear();
        Ok(())
    }
}

pub(super) fn table_full() -> io::Error {
    io::Error::new(
        io::ErrorKind::StorageFull,
        // Translators: the refcount table is the QCOW2 table that counts the
        // users of each cluster.
        gettext("The QCOW2 image cannot grow: its refcount table is full"),
    )
}

fn failed() -> io::Error {
    io::Error::other(crate::i18n::gettext(
        "an earlier write to the QCOW2 image failed",
    ))
}

/// The [`WritableMap`] of a QCOW2 disk (see the module documentation).
#[derive(Debug)]
pub(super) struct Qcow2Writable {
    layout: Layout,
    state: Mutex<State>,
}

impl Qcow2Writable {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl BlockMap for Qcow2Writable {
    fn extent(&self, offset: u64, files: &mut dyn FileAccess) -> io::Result<Extent> {
        let layout = &self.layout;
        let mut state = self.state();
        let State {
            image_len, l1, l2, ..
        } = &mut *state;
        qcow2::map_extent(layout, (*image_len, None), l1, offset, &mut |at, index| {
            let table = l2.get(layout, at, files)?;
            let bitmap = if layout.extended {
                qcow2::table_field(table, index + 8)?
            } else {
                0
            };
            Ok((qcow2::table_field(table, index)?, bitmap))
        })
    }
}

impl WritableMap for Qcow2Writable {
    fn allocate(
        &self,
        offset: u64,
        image: &mut dyn ImageFile,
        parent: &mut dyn ParentBytes,
    ) -> io::Result<Extent> {
        let mut state = self.state();
        if state.failed {
            return Err(failed());
        }
        let result = state.allocate(&self.layout, offset, image, parent);
        if result.is_err() {
            state.failed = true;
        }
        result
    }

    fn commit(&self, image: &mut dyn ImageFile) -> io::Result<()> {
        let mut state = self.state();
        if state.failed {
            return Err(failed());
        }
        let result = state.commit(&self.layout, image);
        if result.is_err() {
            state.failed = true;
        }
        result
    }

    fn snapshot(&self) -> Option<Arc<dyn BlockMap>> {
        let state = self.state();
        let l1: Vec<u64> = state.l1.iter().map(|entry| entry & OFFSET_MASK).collect();
        Some(Arc::new(Qcow2Map {
            layout: self.layout,
            image_len: state.image_len,
            data_len: None,
            l1: Arc::from(l1),
            cache: Mutex::new(L2Cache::default()),
        }))
    }
}

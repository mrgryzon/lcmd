//! New refcounts for QCOW2 images with the dirty bit (lazy refcounts, not
//! closed cleanly): their refcounts are stale, so before the first change the
//! writer (`qcow2_write.rs`) counts the users of every cluster again and
//! writes new refcount structures, as `qemu-img check -r all` does.
//!
//! # Counting ([`plan`], when the writer opens)
//!
//! Every cluster is counted as often as QEMU counts it (`docs/interop/
//! qcow2.txt`, and QEMU's `qemu-img check`): the header cluster; the clusters
//! of the active L1 table (all `l1_size` entries of the header) and of each
//! internal snapshot's L1 table; the snapshot table; the LUKS header of an
//! encrypted image; each L2 table once for every L1 entry that reaches it; and
//! the data clusters (standard entries with an offset, also zero clusters
//! that keep theirs) and the sectors of compressed clusters of an L2 table as
//! often as the table is reached. The old refcount table and blocks are not
//! counted: the new ones replace them and they become free. Bitmaps are not
//! counted either: the writer clears the autoclear bits (among them
//! "bitmaps consistent") before the new refcounts are written, after which
//! QEMU ignores the bitmaps extension. Backing files and external data files
//! are other files: nothing in them is counted (images with an external data
//! file are read-only anyway).
//!
//! An L2 table is read once whatever its users: the L1 tables are walked
//! first, counting their L2 tables, and then each L2 table adds its count to
//! the clusters it maps. A table cluster (the header, an L1 or L2 table, the
//! snapshot table, the LUKS header) that is also something else (data,
//! another table, an L2 entry pointing back to a table: a cycle) refuses the
//! rebuild; only an L2 table may be reached more than once. So do entries
//! with reserved bits, misaligned offsets, tables or clusters past the end of
//! the image file, and counts beyond what `refcount_order` holds.
//! The active state must be what QEMU leaves, so that the image passes
//! `qemu-img check` after the writer's changes too: two entries of the
//! active L1 table never share an L2 table, the active L2 tables never map
//! one cluster twice, and its COPIED flags agree with the counts (set exactly
//! where a cluster has one user: a cluster marked as the disk's own is
//! written in place, so it must have no other user; and a copy-on-write of a
//! cluster used twice by the disk would leave the other user unmarked).
//! Anything else refuses the writer.
//!
//! Bounds: one 32-bit count per cluster of the image file, at most
//! [`MAX_REBUILD_CLUSTERS`] of them (larger dirty images are read-only, see
//! `qcow2::write_support`), two bits per cluster marking tables, at most
//! [`MAX_REBUILD_L1_ENTRIES`] L1 entries over all L1 tables, one cluster read
//! at a time, each L2 table read once (the active state's twice); the
//! snapshot table is bounded by its reader. The writer's opener has no
//! cancel token: these bounds keep the walk short instead.
//!
//! # Writing ([`Rebuild::write`], before the first change)
//!
//! The new refcount blocks go after the end of the image file, the new
//! refcount table after them; together they cover the image, themselves and
//! [`GROW_SLACK`] clusters more. In this order, with a sync after each step:
//!
//! 1. the refcount blocks, then the refcount table (neither is referenced
//!    yet);
//! 2. the header's refcount table offset and size (one 12-byte write in the
//!    first sector);
//! 3. the incompatible feature bits without the dirty bit.
//!
//! An interruption before step 2 leaves the image as it was (dirty, which
//! QEMU repairs when it opens it) with unused clusters at its end; after step
//! 2 the refcounts are exact, whether the dirty bit is still set or not.
use std::io::{self, SeekFrom};

use crate::vfs::ReadSeek;

use super::device::ImageFile;
use super::qcow2::{
    self, COMPRESSED, COPIED, DIRTY, INCOMPATIBLE_AT, L1_CHUNK, L1_RESERVED, L2_RESERVED, Layout,
    MAX_L1_ENTRIES, MAX_REFCOUNT_TABLE_BYTES, OFFSET_MASK, REFCOUNT_TABLE_AT, ZERO,
};
use super::{DiskError, invalid, read_at};

/// Most clusters of an image file whose users a rebuild counts (16 MiB of
/// counts): 256 GiB of image with 64 KiB clusters, 2 GiB with 512-byte ones.
pub(super) const MAX_REBUILD_CLUSTERS: u64 = 1 << 22;
/// Most L1 entries a rebuild reads over all L1 tables (256 MiB of tables).
pub(super) const MAX_REBUILD_L1_ENTRIES: u64 = 1 << 25;
/// Clusters past the new refcount structures that they cover at least, so
/// the first allocations need no new refcount block.
const GROW_SLACK: u64 = 64;

/// The refcount structures of an image with the dirty bit, counted again and
/// not written yet.
#[derive(Debug)]
pub(super) struct Rebuild {
    /// The users of each cluster of the image file (the clusters of `len`,
    /// rounded up).
    counts: Vec<u32>,
    /// Refcount blocks and refcount table clusters of the new structures:
    /// the blocks start where the image file ends (rounded up to a cluster),
    /// the table follows them.
    blocks: u64,
    table_clusters: u64,
    /// The incompatible feature bits as stored.
    incompatible: u64,
}

fn damaged(message: &'static str) -> DiskError {
    invalid(message)
}

/// One bit per cluster (a mark: an L2 table, another table).
#[derive(Debug)]
struct Bits(Vec<u64>);

impl Bits {
    fn new(len: usize) -> Self {
        Self(vec![0; len.div_ceil(64)])
    }

    fn set(&mut self, index: usize) {
        if let Some(word) = self.0.get_mut(index / 64) {
            *word |= 1 << (index % 64);
        }
    }

    fn get(&self, index: usize) -> bool {
        self.0
            .get(index / 64)
            .is_some_and(|word| word >> (index % 64) & 1 == 1)
    }

    /// The first set bit at `from` or after it.
    fn next(&self, from: usize) -> Option<usize> {
        let mut at = from / 64;
        let mut word = self.0.get(at)? & (u64::MAX << (from % 64));
        loop {
            if word != 0 {
                return Some(at * 64 + word.trailing_zeros() as usize);
            }
            at += 1;
            word = *self.0.get(at)?;
        }
    }
}

/// The counts while they are made.
struct Counter<'a> {
    layout: &'a Layout,
    counts: Vec<u32>,
    /// L2 tables, and the other tables (header, L1 tables, snapshot table,
    /// LUKS header): clusters nothing else may use.
    l2: Bits,
    meta: Bits,
}

impl Counter<'_> {
    /// The index of the cluster holding image byte `at`, which must lie in
    /// the image file.
    fn index(&self, at: u64) -> Result<usize, DiskError> {
        usize::try_from(at >> self.layout.cluster_bits)
            .ok()
            .filter(|index| *index < self.counts.len())
            .ok_or_else(|| {
                damaged(crate::n_!(
                    "a QCOW2 cluster in use lies past the end of the image"
                ))
            })
    }

    /// Adds `users` to the data cluster `index`, which must not be a table.
    fn add_index(&mut self, index: usize, users: u32) -> Result<(), DiskError> {
        if self.l2.get(index) || self.meta.get(index) {
            return Err(overlap());
        }
        self.bump(index, users)
    }

    /// Counts the table in the image bytes `start..end` once; its clusters
    /// must have no other user.
    fn add_table(&mut self, start: u64, end: u64) -> Result<(), DiskError> {
        if end <= start {
            return Ok(());
        }
        let first = self.index(start)?;
        let last = self.index(end - 1)?;
        for index in first..=last {
            if self.l2.get(index) || self.meta.get(index) {
                return Err(overlap());
            }
            self.meta.set(index);
            self.bump(index, 1)?;
        }
        Ok(())
    }

    fn bump(&mut self, index: usize, users: u32) -> Result<(), DiskError> {
        let count = self.counts.get_mut(index).ok_or_else(|| {
            damaged(crate::n_!(
                "a QCOW2 cluster in use lies past the end of the image"
            ))
        })?;
        *count = count.checked_add(users).ok_or_else(overflow)?;
        Ok(())
    }

    /// Adds `users` to every cluster of the image bytes `start..end`.
    fn add_range(&mut self, start: u64, end: u64, users: u32) -> Result<(), DiskError> {
        if end <= start {
            return Ok(());
        }
        let first = self.index(start)?;
        let last = self.index(end - 1)?;
        for index in first..=last {
            self.add_index(index, users)?;
        }
        Ok(())
    }
}

fn overlap() -> DiskError {
    damaged(crate::n_!(
        "a QCOW2 table shares a cluster with another table or with data"
    ))
}

fn overflow() -> DiskError {
    // Translators: a refcount counts the users of a cluster of a QCOW2 image.
    damaged(crate::n_!(
        "a QCOW2 cluster has more users than its refcount can count"
    ))
}

/// Calls `each` with the image and every entry of the L1 table at `at` with
/// `size` entries (checked: inside the image of `len` bytes), read in
/// chunks.
fn walk_l1(
    image: &mut dyn ReadSeek,
    len: u64,
    (at, size): (u64, u64),
    each: &mut dyn FnMut(&mut dyn ReadSeek, u64) -> Result<(), DiskError>,
) -> Result<(), DiskError> {
    let mut chunk = vec![0; L1_CHUNK];
    let mut slot = 0;
    while slot < size {
        let count = usize::try_from((size - slot).min((L1_CHUNK / 8) as u64)).unwrap_or(0);
        if count == 0 {
            break;
        }
        let bytes = &mut chunk[..count * 8];
        read_at(image, len, at + slot * 8, bytes)?;
        for raw in bytes.as_chunks::<8>().0 {
            each(image, u64::from_be_bytes(*raw))?;
        }
        slot += count as u64;
    }
    Ok(())
}

/// The L2 table of an L1 entry (0: none), checked: no reserved bits, a whole
/// cluster inside the image of `len` bytes, after the header.
fn l2_of(layout: &Layout, len: u64, entry: u64) -> Result<u64, DiskError> {
    if entry & L1_RESERVED != 0 {
        return Err(damaged(crate::n_!("the QCOW2 L1 table is damaged")));
    }
    let at = entry & OFFSET_MASK;
    let cluster = layout.cluster();
    if at != 0
        && (!at.is_multiple_of(cluster)
            || at < cluster
            || at.checked_add(cluster).is_none_or(|end| end > len))
    {
        return Err(damaged(crate::n_!(
            "a QCOW2 L2 table lies outside the image"
        )));
    }
    Ok(at)
}

/// Counts the users of every cluster of the image `image` of `len` bytes
/// with the dirty bit (see the module documentation) and plans the new
/// refcount structures.
pub(super) fn plan(
    image: &mut dyn ReadSeek,
    len: u64,
    layout: &Layout,
) -> Result<Rebuild, DiskError> {
    let cluster = layout.cluster();
    let file_clusters = len.div_ceil(cluster);
    if file_clusters > MAX_REBUILD_CLUSTERS || layout.refcount_order > 6 {
        return Err(DiskError::Unsupported(qcow2::DIRTY_WRITE_MESSAGE.into()));
    }
    // At most MAX_REBUILD_CLUSTERS.
    let clusters = usize::try_from(file_clusters).map_err(|_| overflow())?;
    let mut counter = Counter {
        layout,
        counts: vec![0; clusters],
        l2: Bits::new(clusters),
        meta: Bits::new(clusters),
    };
    // The L1 tables: the active one (all its entries), then the snapshots'.
    let (snapshots, snapshot_table) = qcow2::snapshot_table(image, len, layout)?;
    let mut tables = vec![(layout.l1_at, u64::from(layout.l1_size))];
    tables.extend(snapshots.iter().map(|snapshot| snapshot.table));
    let mut total = 0_u64;
    for &(at, size) in &tables {
        total = total.saturating_add(size);
        let placed = size == 0
            || (at >= cluster
                && at.is_multiple_of(cluster)
                && at.checked_add(size * 8).is_some_and(|end| end <= len));
        if size > MAX_L1_ENTRIES || !placed {
            return Err(damaged(crate::n_!(
                "the QCOW2 L1 table lies outside the image"
            )));
        }
    }
    if total > MAX_REBUILD_L1_ENTRIES {
        return Err(damaged(crate::n_!(
            "the QCOW2 image has too many L1 table entries to count"
        )));
    }
    // 1. Each L2 table, once per L1 entry that reaches it. The active L1
    // table comes first: an L2 table it reaches twice is refused.
    for (number, &table) in tables.iter().enumerate() {
        let active = number == 0;
        walk_l1(image, len, table, &mut |_, entry| {
            let at = l2_of(layout, len, entry)?;
            if at != 0 {
                let index = counter.index(at)?;
                if active && counter.l2.get(index) {
                    return Err(shared_in_disk());
                }
                counter.l2.set(index);
                counter.bump(index, 1)?;
            }
            Ok(())
        })?;
    }
    // 2. The header, the L1 tables, the snapshot table, the LUKS header.
    counter.add_table(0, cluster)?;
    for &(at, size) in &tables {
        counter.add_table(at, at + size * 8)?;
    }
    // (The padding of its last entry may lie past the end of the image.)
    counter.add_table(snapshot_table.0, snapshot_table.1.min(len))?;
    if let Some(header) = layout.crypto_header {
        let end = header.offset.saturating_add(header.len);
        counter.add_table(header.offset, end)?;
    }
    // 3. What each L2 table maps, as often as the table is reached.
    let mut table = vec![0; usize::try_from(cluster).map_err(|_| overflow())?];
    let mut next = counter.l2.next(0);
    while let Some(index) = next {
        let users = counter.counts.get(index).copied().unwrap_or(0);
        let at = index as u64 * cluster;
        read_at(image, len, at, &mut table)?;
        count_l2(&mut counter, len, at, &table, users)?;
        next = counter.l2.next(index + 1);
    }
    // 4. Counts the refcounts hold, and the active state's COPIED flags.
    let bits = 1_u32 << layout.refcount_order;
    if bits < 32 && counter.counts.iter().any(|count| *count >> bits != 0) {
        return Err(overflow());
    }
    check_copied(image, len, layout, &counter.counts)?;
    let (blocks, table_clusters) = place(layout, file_clusters)?;
    Ok(Rebuild {
        counts: counter.counts,
        blocks,
        table_clusters,
        incompatible: layout.incompatible,
    })
}

/// Adds `users` to every cluster the L2 table `table` (at image byte `at`)
/// maps.
fn count_l2(
    counter: &mut Counter<'_>,
    len: u64,
    at: u64,
    table: &[u8],
    users: u32,
) -> Result<(), DiskError> {
    let layout = counter.layout;
    let cluster = layout.cluster();
    let step = usize::try_from(layout.entry_bytes()).unwrap_or(8);
    for raw in table.chunks_exact(step) {
        let entry = qcow2::table_field(raw, 0)?;
        if entry & COMPRESSED != 0 {
            let (_, (start, end)) = qcow2::compressed(layout, len, entry, at)?;
            counter.add_range(start, end, users)?;
            continue;
        }
        let bad_zero = entry & ZERO != 0 && (!layout.zero_flag || layout.extended);
        if entry & L2_RESERVED != 0 || bad_zero {
            return Err(damaged(crate::n_!("a QCOW2 L2 table is damaged")));
        }
        let host = entry & OFFSET_MASK;
        if host == 0 {
            continue;
        }
        if !host.is_multiple_of(cluster) || host < cluster {
            return Err(damaged(crate::n_!("a QCOW2 cluster is not aligned")));
        }
        let index = counter.index(host)?;
        counter.add_index(index, users)?;
    }
    Ok(())
}

fn shared_in_disk() -> DiskError {
    // Translators: L1 and L2 tables map the disk of a QCOW2 image.
    damaged(crate::n_!(
        "the QCOW2 image maps a cluster or an L2 table twice in its current disk"
    ))
}

/// Checks the COPIED flags of the active L1 table and its L2 tables against
/// `counts`, as `qemu-img check` does: set exactly where the count is one
/// (compressed clusters have none). Also refuses data clusters the active L2
/// tables map twice. The active L2 tables are distinct (checked when
/// counting), so each is read once.
fn check_copied(
    image: &mut dyn ReadSeek,
    len: u64,
    layout: &Layout,
    counts: &[u32],
) -> Result<(), DiskError> {
    let mut mapped = Bits::new(counts.len());
    let cluster = layout.cluster();
    let count = |at: u64| {
        usize::try_from(at >> layout.cluster_bits)
            .ok()
            .and_then(|index| counts.get(index))
            .copied()
            .unwrap_or(0)
    };
    let shared = || {
        // Translators: COPIED is a flag of QCOW2 images; keep it as it is.
        damaged(crate::n_!(
            "the COPIED flags of the QCOW2 image do not match the users of its clusters"
        ))
    };
    let mut table = vec![0; usize::try_from(cluster).map_err(|_| overflow())?];
    let step = usize::try_from(layout.entry_bytes()).unwrap_or(8);
    walk_l1(
        image,
        len,
        (layout.l1_at, u64::from(layout.l1_size)),
        &mut |image, entry| {
            let at = l2_of(layout, len, entry)?;
            if at == 0 {
                return Ok(());
            }
            if (entry & COPIED != 0) != (count(at) == 1) {
                return Err(shared());
            }
            read_at(image, len, at, &mut table)?;
            for raw in table.chunks_exact(step) {
                let entry = qcow2::table_field(raw, 0)?;
                let host = entry & OFFSET_MASK;
                if entry & COMPRESSED != 0 || host == 0 {
                    continue;
                }
                let index = usize::try_from(host >> layout.cluster_bits).unwrap_or(usize::MAX);
                if mapped.get(index) {
                    return Err(shared_in_disk());
                }
                mapped.set(index);
                if (entry & COPIED != 0) != (count(host) == 1) {
                    return Err(shared());
                }
            }
            Ok(())
        },
    )
}

/// The refcount blocks and refcount table clusters of new structures placed
/// after `file_clusters` clusters: enough blocks for the image, themselves,
/// the table and [`GROW_SLACK`] clusters, and a table for those blocks.
fn place(layout: &Layout, file_clusters: u64) -> Result<(u64, u64), DiskError> {
    let cluster = layout.cluster();
    let per_block = (cluster * 8) >> layout.refcount_order;
    let per_table_cluster = cluster / 8;
    let (mut blocks, mut table) = (0_u64, 0_u64);
    // Each round only grows both; a few rounds settle (a block covers at
    // least 64 clusters, a table cluster at least 64 blocks).
    for _ in 0..32 {
        let covered = file_clusters + blocks + table + GROW_SLACK;
        let need_blocks = covered.div_ceil(per_block);
        let need_table = need_blocks.div_ceil(per_table_cluster).max(1);
        if need_blocks == blocks && need_table == table {
            if table * cluster > MAX_REFCOUNT_TABLE_BYTES {
                return Err(DiskError::Io(super::qcow2_write::table_full()));
            }
            return Ok((blocks, table));
        }
        blocks = need_blocks;
        table = need_table;
    }
    Err(DiskError::Io(super::qcow2_write::table_full()))
}

/// Where the new refcount structures go and what they hold, once written.
#[derive(Debug)]
pub(super) struct Written {
    /// The image offsets of the refcount blocks, the refcount table's.
    pub(super) table: Vec<u64>,
    pub(super) table_at: u64,
    pub(super) table_clusters: u64,
    /// Where new clusters go: after the refcount table.
    pub(super) end: u64,
}

impl Rebuild {
    /// Writes the new refcount structures and switches the header to them,
    /// then clears the dirty bit (see the module documentation for the
    /// order).
    pub(super) fn write(&self, layout: &Layout, image: &mut dyn ImageFile) -> io::Result<Written> {
        let write_at = |image: &mut dyn ImageFile, at: u64, bytes: &[u8]| {
            image.seek(SeekFrom::Start(at))?;
            image.write_all(bytes)
        };
        let cluster = layout.cluster();
        let bits = 1_u32 << layout.refcount_order;
        let per_block = (cluster * 8) >> layout.refcount_order;
        let file_clusters = self.counts.len() as u64;
        let first_block = file_clusters * cluster;
        let table_at = first_block + self.blocks * cluster;
        let used_end = file_clusters + self.blocks + self.table_clusters;
        // 1. The refcount blocks, then the table pointing to them.
        let size =
            usize::try_from(cluster).map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
        let mut block = vec![0; size];
        let mut table = Vec::new();
        for number in 0..self.blocks {
            block.fill(0);
            for within in 0..per_block {
                let index = number * per_block + within;
                let count = match usize::try_from(index)
                    .ok()
                    .and_then(|at| self.counts.get(at))
                {
                    Some(count) => u64::from(*count),
                    None if index < used_end => 1,
                    None => 0,
                };
                if count != 0 {
                    super::qcow2_write::set_refcount(&mut block, within, bits, count)?;
                }
            }
            let at = first_block + number * cluster;
            write_at(image, at, &block)?;
            table.push(at);
        }
        let entries = usize::try_from(self.table_clusters * cluster / 8)
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
        let mut raw = vec![0; entries * 8];
        for (field, at) in raw.as_chunks_mut::<8>().0.iter_mut().zip(&table) {
            field.copy_from_slice(&at.to_be_bytes());
        }
        write_at(image, table_at, &raw)?;
        image.sync()?;
        // 2. The header points to them.
        let clusters = u32::try_from(self.table_clusters)
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
        let mut header = [0; 12];
        header[..8].copy_from_slice(&table_at.to_be_bytes());
        header[8..].copy_from_slice(&clusters.to_be_bytes());
        write_at(image, REFCOUNT_TABLE_AT, &header)?;
        image.sync()?;
        // 3. Clean.
        write_at(
            image,
            INCOMPATIBLE_AT,
            &(self.incompatible & !DIRTY).to_be_bytes(),
        )?;
        image.sync()?;
        table.resize(entries, 0);
        Ok(Written {
            table,
            table_at,
            table_clusters: self.table_clusters,
            end: used_end * cluster,
        })
    }
}

#[cfg(test)]
#[path = "qcow2_rebuild_tests.rs"]
mod tests;

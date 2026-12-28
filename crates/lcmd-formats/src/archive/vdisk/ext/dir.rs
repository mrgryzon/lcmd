//! Folder entries: linear folder blocks (with the checksum tail of
//! `metadata_csum`), the index blocks of htree folders (root and inner nodes,
//! any depth, `large_dir` included: their entries are not needed to list a
//! folder, only their checksums are checked) and inline folders (in `i_block`
//! and `system.data`). Names are returned as stored (`casefold` folders
//! included).
use super::super::{DiskError, invalid, le16, le32};
use super::checksum::crc32c;
use super::superblock::checksum_refusal;

/// The file type of the checksum tail entry.
const TAIL_TYPE: u8 = 0xDE;
/// The bytes of the checksum tail of a leaf block.
const TAIL: usize = 12;

/// One folder entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DirEntry {
    pub inode: u32,
    pub name: Vec<u8>,
    /// The hash and minor hash stored after the name (padded to 4 bytes),
    /// if the record has room for them: encrypted and casefolded folders
    /// keep their entries' hashes there (`EXT4_DIRENT_HASHES`); in other
    /// folders the bytes mean nothing.
    pub stored_hash: Option<(u32, u32)>,
}

fn damaged() -> DiskError {
    invalid(crate::n_!("an ext folder block is damaged"))
}

/// The record length stored as `raw` in a block of `block_size` bytes (64 KiB
/// blocks store 65536 as 0 or 65535).
fn record_len(raw: u16, block_size: usize) -> usize {
    if block_size >= 65536 && (raw == 0 || raw == u16::MAX) {
        65536
    } else {
        usize::from(raw)
    }
}

/// Adds the entries of `data` (folder records filling it) to `out`.
/// `filetype` says whether names are at most 255 bytes with a file type byte
/// (the `filetype` feature) or have a 16-bit length.
pub(super) fn parse(
    data: &[u8],
    block_size: usize,
    filetype: bool,
    out: &mut Vec<DirEntry>,
) -> Result<(), DiskError> {
    let mut at = 0;
    while at < data.len() {
        if at + 8 > data.len() {
            return Err(damaged());
        }
        let inode = le32(data, at);
        let len = record_len(le16(data, at + 4), block_size);
        if inode == 0 && len == TAIL && at + TAIL == data.len() && data[at + 7] == TAIL_TYPE {
            // The checksum tail (whose name length reads as 0xDE00 without
            // the filetype feature).
            break;
        }
        let name_len = if filetype {
            usize::from(data[at + 6])
        } else {
            usize::from(le16(data, at + 6))
        };
        if len < 8 || !len.is_multiple_of(4) || at + len > data.len() || 8 + name_len > len {
            return Err(damaged());
        }
        if inode != 0 && name_len > 0 {
            let hashes = at + ((8 + name_len + 3) & !3);
            let stored_hash =
                (hashes + 8 <= at + len).then(|| (le32(data, hashes), le32(data, hashes + 4)));
            out.push(DirEntry {
                inode,
                name: data[at + 8..at + 8 + name_len].to_vec(),
                stored_hash,
            });
        }
        at += len;
    }
    Ok(())
}

/// What a block of a folder holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BlockKind {
    /// Folder entries.
    Leaf,
    /// An htree index: the root (block 0 of an indexed folder) or an inner
    /// node (a block that one empty record fills).
    Index { count_at: usize },
}

/// What the block `index` of a folder (`indexed`: with `INDEX_FL`) holds.
pub(super) fn kind(data: &[u8], index: u64, indexed: bool) -> BlockKind {
    if !indexed || data.len() < 12 {
        return BlockKind::Leaf;
    }
    if index == 0 {
        // `.` (12 bytes), `..` (filling the block), then dx_root_info (8).
        return BlockKind::Index { count_at: 32 };
    }
    if le32(data, 0) == 0 && record_len(le16(data, 4), data.len()) == data.len() {
        return BlockKind::Index { count_at: 8 };
    }
    BlockKind::Leaf
}

/// The hash version of the htree root block `data` (`dx_root_info`, after
/// `.` and `..`).
pub(super) fn root_hash_version(data: &[u8]) -> Option<u8> {
    data.get(28).copied()
}

/// Verifies the checksum of the folder block `data` (block `block` of the
/// volume) whose inode's checksum seed is `seed`: the tail of a leaf, or the
/// tail after the entries of an index block.
pub(super) fn verify(data: &[u8], kind: BlockKind, seed: u32, block: u64) -> Result<(), DiskError> {
    match kind {
        BlockKind::Leaf => {
            let at = data.len().checked_sub(TAIL).ok_or_else(damaged)?;
            let tail = &data[at..];
            if le32(tail, 0) != 0 || le16(tail, 4) != 12 || tail[6] != 0 || tail[7] != TAIL_TYPE {
                return Err(invalid(crate::n_!("an ext folder block has no checksum")));
            }
            let stored = le32(tail, 8);
            let computed = crc32c(seed, &data[..at]);
            if stored != computed {
                return Err(checksum_refusal("folder block", block, stored, computed).into());
            }
        }
        BlockKind::Index { count_at } => {
            if count_at + 4 > data.len() {
                return Err(damaged());
            }
            let limit = usize::from(le16(data, count_at));
            let count = usize::from(le16(data, count_at + 2));
            let tail = count_at + 8 * limit;
            if count > limit || tail + 8 > data.len() {
                return Err(damaged());
            }
            let stored = le32(data, tail + 4);
            let crc = crc32c(seed, &data[..count_at + 8 * count]);
            let crc = crc32c(crc, &data[tail..tail + 4]);
            let computed = crc32c(crc, &[0; 4]);
            if stored != computed {
                return Err(checksum_refusal("folder index block", block, stored, computed).into());
            }
        }
    }
    Ok(())
}

/// The entries of an inline folder whose data (`i_block`, then
/// `system.data`) is `data`: the parent's inode number, records to byte 60,
/// then records filling the rest.
pub(super) fn parse_inline(data: &[u8], filetype: bool) -> Result<Vec<DirEntry>, DiskError> {
    let mut out = Vec::new();
    if data.len() < 4 {
        return Err(damaged());
    }
    let first = &data[4..data.len().min(60)];
    parse(first, 4096, filetype, &mut out)?;
    if data.len() > 60 {
        parse(&data[60..], 4096, filetype, &mut out)?;
    }
    Ok(out)
}

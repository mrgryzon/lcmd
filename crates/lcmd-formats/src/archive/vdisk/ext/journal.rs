//! Replaying the jbd2 journal of a volume that was not cleanly unmounted
//! (`needs_recovery`), in memory: the kernel's `fs/jbd2/recovery.c` passes
//! (scan, revoke, replay) over the internal journal (an inode, read through
//! its extents or block map) into an [`Overlay`] of changed blocks, nothing
//! written to the volume.
//!
//! The scan follows the log from `s_start` with consecutive sequence
//! numbers: descriptor blocks (tags naming the blocks the data blocks after
//! them belong to; escaped data blocks get their magic back), commit blocks
//! (a transaction counts only once committed) and revoke blocks (a block
//! revoked by a transaction is not replayed from that or any earlier
//! transaction). The log ends at the first block that is not the next one
//! of the sequence: a wrong magic or sequence, an unknown block type, a
//! descriptor, revoke or commit block whose checksum (`csum_v2`/`csum_v3`)
//! does not match. Data blocks whose tag checksum does not match are left
//! out and counted. `64bit` block numbers and tags of every size are read;
//! fast commits are not replayed (noted).
//!
//! Bounds: the log is walked at most once around, every block number is
//! checked, and the overlay keeps at most [`MAX_OVERLAY`] bytes; a journal
//! with more changes is refused, naming the bound.
use std::collections::HashMap;
use std::io::{Read, Seek};

use crate::i18n::gettext;

use super::super::diagnosis::{Item, Refusal};
use super::super::{DiskError, be32, invalid};
use super::blocks::{Blocks, Overlay};
use super::checksum::crc32c;
use super::inode::{Inode, read_inode};
use super::map::{Mapping, map};
use super::superblock::{COMPAT_HAS_JOURNAL, INCOMPAT_RECOVER, Superblock};

/// The most bytes of replayed blocks kept in memory.
pub(super) const MAX_OVERLAY: u64 = 64 << 20;
const MIB: u64 = 1 << 20;

/// The magic of every journal metadata block.
const MAGIC: u32 = 0xC03B_3998;
/// Block types.
const DESCRIPTOR: u32 = 1;
const COMMIT: u32 = 2;
const SUPERBLOCK_V1: u32 = 3;
const SUPERBLOCK_V2: u32 = 4;
const REVOKE: u32 = 5;
/// Journal `s_feature_incompat` bits.
const JOURNAL_REVOKE: u32 = 0x1;
const JOURNAL_64BIT: u32 = 0x2;
const JOURNAL_ASYNC_COMMIT: u32 = 0x4;
const JOURNAL_CSUM_V2: u32 = 0x8;
const JOURNAL_CSUM_V3: u32 = 0x10;
const JOURNAL_FAST_COMMIT: u32 = 0x20;
const JOURNAL_KNOWN: u32 = JOURNAL_REVOKE
    | JOURNAL_64BIT
    | JOURNAL_ASYNC_COMMIT
    | JOURNAL_CSUM_V2
    | JOURNAL_CSUM_V3
    | JOURNAL_FAST_COMMIT;
/// Tag flags.
const TAG_ESCAPE: u32 = 0x1;
const TAG_SAME_UUID: u32 = 0x2;
const TAG_LAST: u32 = 0x8;
/// The blocks the kernel keeps for fast commits when the superblock says 0.
const DEFAULT_FAST_COMMIT_BLOCKS: u32 = 256;

/// The message of a journal with more changes than [`MAX_OVERLAY`].
pub(super) const TOO_LARGE_MESSAGE: &str =
    crate::n_!("the journal of this ext volume holds more changes than can be replayed in memory");

/// The item of the refusal of a journal with too many changes.
const OVERLAY_ITEM: &str = "journal overlay";

/// What became of the journal of a volume.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum JournalState {
    /// Nothing to replay (cleanly unmounted, or no journal).
    Clean,
    /// Replayed: the transactions applied, the data blocks left out because
    /// their checksum did not match, and whether the journal has fast
    /// commits (not replayed).
    Replayed {
        transactions: usize,
        skipped: usize,
        fast_commit: bool,
    },
    /// The journal is on another device: not replayed.
    External,
    /// The journal is damaged (the reason, in English) and was ignored.
    Ignored(String),
}

/// One logged block of a transaction.
#[derive(Clone, Copy)]
struct Tag {
    /// The block of the file system it replaces.
    target: u64,
    /// Where its data lies in the journal.
    at: u64,
    flags: u32,
    checksum: u32,
}

struct Transaction {
    sequence: u32,
    tags: Vec<Tag>,
}

/// The journal geometry and features.
struct Journal<'a> {
    inode: &'a Inode,
    block_size: usize,
    first: u64,
    /// One past the last block of the log.
    last: u64,
    incompat: u32,
    seed: u32,
}

impl Journal<'_> {
    fn csum(&self) -> bool {
        self.incompat & (JOURNAL_CSUM_V2 | JOURNAL_CSUM_V3) != 0
    }

    fn next(&self, at: u64) -> u64 {
        if at + 1 >= self.last {
            self.first
        } else {
            at + 1
        }
    }

    /// The bytes of a tag.
    fn tag_bytes(&self) -> usize {
        if self.incompat & JOURNAL_CSUM_V3 != 0 {
            return 16;
        }
        let mut size = 12;
        if self.incompat & JOURNAL_CSUM_V2 != 0 {
            size += 2;
        }
        if self.incompat & JOURNAL_64BIT == 0 {
            size -= 4;
        }
        size
    }

    /// Whether the checksum in the last four bytes of `block` (a descriptor
    /// or revoke block) matches, when the journal has checksums.
    fn tail_ok(&self, block: &[u8]) -> bool {
        if !self.csum() {
            return true;
        }
        let at = block.len() - 4;
        let mut copy = block.to_vec();
        copy[at..].fill(0);
        be32(block, at) == crc32c(self.seed, &copy)
    }
}

/// Reads the block `at` of the journal into `buffer`.
fn read_journal<R: Read + Seek>(
    sb: &Superblock,
    blocks: &mut Blocks<R>,
    journal: &Inode,
    at: u64,
    buffer: &mut [u8],
) -> Result<(), DiskError> {
    match map(sb, blocks, journal, at)? {
        Mapping::Data { physical, .. } => blocks.read(physical, buffer),
        Mapping::Zeros { .. } => Err(invalid(crate::n_!("the ext journal has a hole"))),
    }
}

/// Whether the transaction id `a` is at or after `b` (ids wrap around).
fn tid_geq(a: u32, b: u32) -> bool {
    #[allow(clippy::cast_possible_wrap)]
    let difference = a.wrapping_sub(b) as i32;
    difference >= 0
}

/// Replays the journal of the volume whose superblock is `sb`.
pub(super) fn replay<R: Read + Seek>(
    sb: &Superblock,
    blocks: &mut Blocks<R>,
) -> Result<(Overlay, JournalState), DiskError> {
    if sb.incompat & INCOMPAT_RECOVER == 0 || sb.compat & COMPAT_HAS_JOURNAL == 0 {
        return Ok((Overlay::new(), JournalState::Clean));
    }
    if sb.journal_inode == 0 {
        return Ok((Overlay::new(), JournalState::External));
    }
    match replay_internal(sb, blocks) {
        Ok(found) => Ok(found),
        Err(error @ (DiskError::Io(_) | DiskError::Cancelled)) => Err(error),
        Err(DiskError::Refused(refusal))
            if refusal
                .items
                .first()
                .is_some_and(|item| item.name == OVERLAY_ITEM) =>
        {
            Err(DiskError::Refused(refusal))
        }
        Err(error) => Ok((Overlay::new(), JournalState::Ignored(reason(&error)))),
    }
}

/// The reason of `error` in English.
fn reason(error: &DiskError) -> String {
    match error {
        DiskError::Invalid(reason) | DiskError::Unsupported(reason) => reason.to_string(),
        DiskError::Refused(refusal) => refusal.message.clone(),
        other => other.to_string(),
    }
}

fn damaged() -> DiskError {
    invalid(crate::n_!("the ext journal is damaged"))
}

fn replay_internal<R: Read + Seek>(
    sb: &Superblock,
    blocks: &mut Blocks<R>,
) -> Result<(Overlay, JournalState), DiskError> {
    let inode = read_inode(sb, blocks, sb.journal_inode)?;
    let block_size = usize::try_from(sb.block_size).map_err(|_| damaged())?;
    let mut buffer = vec![0; block_size];
    read_journal(sb, blocks, &inode, 0, &mut buffer)?;
    let kind = be32(&buffer, 4);
    if be32(&buffer, 0) != MAGIC || !matches!(kind, SUPERBLOCK_V1 | SUPERBLOCK_V2) {
        return Err(invalid(crate::n_!("the ext journal superblock is missing")));
    }
    let max_len = u64::from(be32(&buffer, 0x10));
    let first = u64::from(be32(&buffer, 0x14));
    let sequence = be32(&buffer, 0x18);
    let start = u64::from(be32(&buffer, 0x1C));
    if u64::from(be32(&buffer, 0x0C)) != sb.block_size
        || first == 0
        || max_len > inode.size / sb.block_size
    {
        return Err(damaged());
    }
    let incompat = if kind == SUPERBLOCK_V2 {
        be32(&buffer, 0x28)
    } else {
        0
    };
    if incompat & !JOURNAL_KNOWN != 0 {
        return Err(DiskError::Refused(Box::new(Refusal::features(
            gettext("the journal of this ext volume uses features that are not supported"),
            vec![Item::new(
                "journal incompatible features",
                format!("0x{:X}", incompat & !JOURNAL_KNOWN),
            )],
        ))));
    }
    let mut last = max_len;
    let fast_commit = incompat & JOURNAL_FAST_COMMIT != 0;
    if fast_commit {
        let reserved = match be32(&buffer, 0x54) {
            0 => DEFAULT_FAST_COMMIT_BLOCKS,
            blocks => blocks,
        };
        last = last.saturating_sub(u64::from(reserved));
    }
    if first >= last {
        return Err(damaged());
    }
    let seed = crc32c(!0, &buffer[0x30..0x40]);
    if incompat & (JOURNAL_CSUM_V2 | JOURNAL_CSUM_V3) != 0 {
        if buffer[0x50] != 4 {
            return Err(damaged());
        }
        let stored = be32(&buffer, 0xFC);
        let mut copy = buffer[..1024].to_vec();
        copy[0xFC..0x100].fill(0);
        if stored != crc32c(!0, &copy) {
            return Err(invalid(crate::n_!(
                "the checksum of the ext journal superblock does not match"
            )));
        }
    }
    if start == 0 {
        // Cleanly closed journal: nothing to replay.
        return Ok((Overlay::new(), JournalState::Clean));
    }
    if start < first || start >= last {
        return Err(damaged());
    }
    let journal = Journal {
        inode: &inode,
        block_size,
        first,
        last,
        incompat,
        seed,
    };
    let (transactions, revoked) = scan(sb, blocks, &journal, start, sequence, &mut buffer)?;
    let mut overlay = Overlay::new();
    let mut bytes = 0_u64;
    let mut skipped = 0;
    for transaction in &transactions {
        for tag in &transaction.tags {
            if revoked
                .get(&tag.target)
                .is_some_and(|revoked| tid_geq(*revoked, transaction.sequence))
            {
                continue;
            }
            read_journal(sb, blocks, &inode, tag.at, &mut buffer)?;
            if journal.csum() {
                let crc = crc32c(seed, &transaction.sequence.to_be_bytes());
                let crc = crc32c(crc, &buffer);
                let matches = if incompat & JOURNAL_CSUM_V3 != 0 {
                    crc == tag.checksum
                } else {
                    crc & 0xFFFF == tag.checksum
                };
                if !matches {
                    skipped += 1;
                    continue;
                }
            }
            if !blocks.contains(tag.target, 1) {
                skipped += 1;
                continue;
            }
            if tag.flags & TAG_ESCAPE != 0 {
                buffer[..4].copy_from_slice(&MAGIC.to_be_bytes());
            }
            if !overlay.contains_key(&tag.target) {
                bytes += sb.block_size;
                if bytes > MAX_OVERLAY {
                    return Err(Refusal::features(
                        gettext(TOO_LARGE_MESSAGE),
                        vec![Item::new(
                            OVERLAY_ITEM,
                            format!("more than {} MiB", MAX_OVERLAY / MIB),
                        )],
                    )
                    .into());
                }
            }
            overlay.insert(tag.target, buffer.clone().into_boxed_slice());
        }
    }
    Ok((
        overlay,
        JournalState::Replayed {
            transactions: transactions.len(),
            skipped,
            fast_commit,
        },
    ))
}

/// The committed transactions of the log from `start` (sequence `sequence`)
/// and the revoked blocks with the newest transaction revoking each.
fn scan<R: Read + Seek>(
    sb: &Superblock,
    blocks: &mut Blocks<R>,
    journal: &Journal<'_>,
    start: u64,
    mut sequence: u32,
    buffer: &mut [u8],
) -> Result<(Vec<Transaction>, HashMap<u64, u32>), DiskError> {
    let log_blocks = journal.last - journal.first;
    let mut transactions = Vec::new();
    let mut revoked: HashMap<u64, u32> = HashMap::new();
    let mut tags = Vec::new();
    let mut pending = Vec::new();
    let mut at = start;
    let mut walked = 0_u64;
    let tag_bytes = journal.tag_bytes();
    let wide = journal.incompat & JOURNAL_64BIT != 0;
    loop {
        if walked >= log_blocks {
            break;
        }
        read_journal(sb, blocks, journal.inode, at, buffer)?;
        walked += 1;
        if be32(buffer, 0) != MAGIC || be32(buffer, 8) != sequence {
            break;
        }
        match be32(buffer, 4) {
            DESCRIPTOR => {
                if !journal.tail_ok(buffer) {
                    break;
                }
                let end = journal.block_size - if journal.csum() { 4 } else { 0 };
                let mut offset = 12;
                let mut found = Vec::new();
                while offset + tag_bytes <= end {
                    let tag = &buffer[offset..offset + tag_bytes];
                    let low = u64::from(be32(tag, 0));
                    let (flags, checksum, high) = if journal.incompat & JOURNAL_CSUM_V3 != 0 {
                        (be32(tag, 4), be32(tag, 12), be32(tag, 8))
                    } else {
                        let flags = u32::from(u16::from_be_bytes([tag[6], tag[7]]));
                        let checksum = u32::from(u16::from_be_bytes([tag[4], tag[5]]));
                        let high = if wide { be32(tag, 8) } else { 0 };
                        (flags, checksum, high)
                    };
                    let target = if wide {
                        low | (u64::from(high) << 32)
                    } else {
                        low
                    };
                    found.push((target, flags, checksum));
                    offset += tag_bytes;
                    if flags & TAG_SAME_UUID == 0 {
                        offset += 16;
                    }
                    if flags & TAG_LAST != 0 {
                        break;
                    }
                }
                if found.len() as u64 >= log_blocks.saturating_sub(walked) {
                    break;
                }
                for (target, flags, checksum) in found {
                    at = journal.next(at);
                    walked += 1;
                    tags.push(Tag {
                        target,
                        at,
                        flags,
                        checksum,
                    });
                }
            }
            COMMIT => {
                if journal.csum() {
                    let mut copy = buffer.to_vec();
                    copy[16..20].fill(0);
                    if be32(buffer, 16) != crc32c(journal.seed, &copy) {
                        break;
                    }
                }
                for block in pending.drain(..) {
                    let newest = revoked.entry(block).or_insert(sequence);
                    if tid_geq(sequence, *newest) {
                        *newest = sequence;
                    }
                }
                transactions.push(Transaction {
                    sequence,
                    tags: std::mem::take(&mut tags),
                });
                sequence = sequence.wrapping_add(1);
            }
            REVOKE => {
                if !journal.tail_ok(buffer) {
                    break;
                }
                let end = journal.block_size - if journal.csum() { 4 } else { 0 };
                let count = usize::try_from(be32(buffer, 12)).unwrap_or(usize::MAX);
                if !(16..=end).contains(&count) {
                    break;
                }
                let record = if wide { 8 } else { 4 };
                let mut offset = 16;
                while offset + record <= count {
                    let block = if wide {
                        (u64::from(be32(buffer, offset)) << 32)
                            | u64::from(be32(buffer, offset + 4))
                    } else {
                        u64::from(be32(buffer, offset))
                    };
                    pending.push(block);
                    offset += record;
                }
            }
            _ => break,
        }
        at = journal.next(at);
    }
    Ok((transactions, revoked))
}

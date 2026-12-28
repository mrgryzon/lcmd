//! Group descriptors and inodes: where an inode lies (its group's inode table,
//! the descriptor found in the classic table or in its `meta_bg` group), the
//! checksums of both (`gdt_csum`, `metadata_csum`), and the fields the reader
//! uses (mode, owners, size, flags, the four times with nanoseconds, the
//! block map or extent root, in-inode extended attributes).
use std::io::{Read, Seek};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::archive::DeviceNumber;

use super::super::{DiskError, invalid, le16, le32};
use super::blocks::Blocks;
use super::checksum::{crc16, crc32c};
use super::superblock::{
    INCOMPAT_64BIT, INCOMPAT_META_BG, RO_COMPAT_GDT_CSUM, RO_COMPAT_HUGE_FILE, Superblock,
    checksum_refusal,
};

/// Unix file type bits of `i_mode`.
pub(super) const S_IFMT: u16 = 0o170_000;
pub(super) const S_IFDIR: u16 = 0o040_000;
pub(super) const S_IFREG: u16 = 0o100_000;
pub(super) const S_IFLNK: u16 = 0o120_000;

/// `i_flags` bits.
pub(super) const ENCRYPT_FL: u32 = 0x800;
pub(super) const INDEX_FL: u32 = 0x1000;
pub(super) const HUGE_FILE_FL: u32 = 0x4_0000;
pub(super) const EXTENTS_FL: u32 = 0x8_0000;
pub(super) const EA_INODE_FL: u32 = 0x20_0000;
pub(super) const INLINE_DATA_FL: u32 = 0x1000_0000;
pub(super) const CASEFOLD_FL: u32 = 0x4000_0000;

/// The bytes of `i_block`: the block map, extent root, inline data or fast
/// symbolic link target.
pub(super) const I_BLOCK_LEN: usize = 60;

/// The inode table of the group `group`: its first block, checked against the
/// file system, with the descriptor's checksum verified.
pub(super) fn inode_table<R: Read + Seek>(
    sb: &Superblock,
    blocks: &mut Blocks<R>,
    group: u64,
) -> Result<u64, DiskError> {
    if group >= sb.groups {
        return Err(invalid(crate::n_!("an ext inode number is invalid")));
    }
    let size = sb.desc_size as u64;
    let per_block = sb.block_size / size;
    let table_block = group / per_block;
    let block = if sb.incompat & INCOMPAT_META_BG == 0 || table_block < sb.first_meta_bg {
        // After the superblock (block 1 with 1 KiB blocks, else block 0).
        1024 / sb.block_size + 1 + table_block
    } else {
        let first = table_block * per_block;
        let mut has_super = u64::from(sb.has_super(first));
        if sb.block_size == 1024 && table_block == 0 && sb.first_data_block == 0 {
            has_super += 1;
        }
        sb.group_first_block(first) + has_super
    };
    let data = blocks.block(block)?;
    // Less than a block: fits usize.
    let at = usize::try_from((group % per_block) * size).unwrap_or(0);
    let descriptor = &data[at..at + sb.desc_size];
    let wide = sb.incompat & INCOMPAT_64BIT != 0 && sb.desc_size >= 64;
    let stored = le16(descriptor, 0x1E);
    let number = u32::try_from(group).unwrap_or(u32::MAX).to_le_bytes();
    if sb.metadata_csum() {
        let crc = crc32c(sb.csum_seed, &number);
        let crc = crc32c(crc, &descriptor[..0x1E]);
        let crc = crc32c(crc, &[0, 0]);
        let crc = crc32c(crc, &descriptor[0x20..]);
        let computed = (crc & 0xFFFF) as u16;
        if stored != computed {
            return Err(checksum_refusal(
                &format!("group descriptor {group}"),
                block,
                u32::from(stored),
                u32::from(computed),
            )
            .into());
        }
    } else if sb.ro_compat & RO_COMPAT_GDT_CSUM != 0 {
        let crc = crc16(!0, &sb.uuid);
        let crc = crc16(crc, &number);
        let crc = crc16(crc, &descriptor[..0x1E]);
        let crc = if wide {
            crc16(crc, &descriptor[0x20..])
        } else {
            crc
        };
        if stored != crc {
            return Err(checksum_refusal(
                &format!("group descriptor {group}"),
                block,
                u32::from(stored),
                u32::from(crc),
            )
            .into());
        }
    }
    let mut table = u64::from(le32(descriptor, 0x08));
    if wide {
        table |= u64::from(le32(descriptor, 0x28)) << 32;
    }
    let table_blocks = (u64::from(sb.inodes_per_group) * sb.inode_size).div_ceil(sb.block_size);
    if table < sb.first_data_block || !blocks.contains(table, table_blocks) {
        return Err(invalid(crate::n_!(
            "an ext inode table lies outside the file system"
        )));
    }
    Ok(table)
}

/// An inode as the reader uses it.
#[derive(Clone, Debug)]
pub(super) struct Inode {
    pub mode: u16,
    pub uid: u32,
    pub gid: u32,
    pub size: u64,
    pub links: u16,
    pub flags: u32,
    /// `i_blocks` in 512-byte units (blocks with `HUGE_FILE_FL`).
    pub sectors: u64,
    pub file_acl: u64,
    pub block: [u8; I_BLOCK_LEN],
    pub accessed: Option<SystemTime>,
    pub modified: Option<SystemTime>,
    pub changed: Option<SystemTime>,
    pub created: Option<SystemTime>,
    /// The seed of the checksums of the inode's blocks (extent blocks,
    /// folder blocks).
    pub csum_seed: u32,
    /// The in-inode extended attribute area (after `i_extra_isize`), empty
    /// for 128-byte inodes.
    pub xattrs: Box<[u8]>,
}

/// A time of an inode: `seconds` (signed, 32 bits) and the `extra` field
/// (two epoch bits extending the seconds, 30 bits of nanoseconds), if the
/// inode holds one.
fn time(seconds: u32, extra: Option<u32>) -> Option<SystemTime> {
    #[allow(clippy::cast_possible_wrap)]
    let mut seconds = i64::from(seconds as i32);
    let mut nanos = 0;
    if let Some(extra) = extra {
        seconds += i64::from(extra & 3) << 32;
        nanos = (extra >> 2).min(999_999_999);
    }
    let base = if seconds >= 0 {
        UNIX_EPOCH.checked_add(Duration::from_secs(seconds.unsigned_abs()))
    } else {
        UNIX_EPOCH.checked_sub(Duration::from_secs(seconds.unsigned_abs()))
    };
    base?.checked_add(Duration::from_nanos(u64::from(nanos)))
}

impl Inode {
    pub fn file_type(&self) -> u16 {
        self.mode & S_IFMT
    }

    pub fn is_dir(&self) -> bool {
        self.file_type() == S_IFDIR
    }

    pub fn has(&self, flag: u32) -> bool {
        self.flags & flag != 0
    }

    /// The device number of a character or block device: the old 16-bit
    /// encoding in the first word of `i_block`, else the new one in the second.
    pub fn device(&self) -> DeviceNumber {
        let old = le32(&self.block, 0);
        if old != 0 {
            return DeviceNumber {
                major: (old >> 8) & 0xFF,
                minor: old & 0xFF,
            };
        }
        let new = le32(&self.block, 4);
        DeviceNumber {
            major: (new & 0xF_FF00) >> 8,
            minor: (new & 0xFF) | ((new >> 12) & 0xF_FF00),
        }
    }

    /// Whether a symbolic link keeps its target in `i_block` (a fast link):
    /// no inline data and no data blocks besides an extended attribute block.
    pub fn is_fast_symlink(&self, sb: &Superblock) -> bool {
        if self.has(INLINE_DATA_FL) || self.size >= I_BLOCK_LEN as u64 {
            return false;
        }
        let ea = if self.file_acl == 0 {
            0
        } else if self.has(HUGE_FILE_FL) {
            1
        } else {
            sb.block_size / 512
        };
        self.sectors <= ea
    }
}

/// Reads the inode `number`, verifying its checksum.
pub(super) fn read_inode<R: Read + Seek>(
    sb: &Superblock,
    blocks: &mut Blocks<R>,
    number: u32,
) -> Result<Inode, DiskError> {
    if number == 0 || number > sb.inodes {
        return Err(invalid(crate::n_!("an ext inode number is invalid")));
    }
    let index = u64::from(number - 1);
    let per_group = u64::from(sb.inodes_per_group);
    let table = inode_table(sb, blocks, index / per_group)?;
    let offset = (index % per_group) * sb.inode_size;
    let block = table + offset / sb.block_size;
    let data = blocks.block(block)?;
    // The inode size divides the block size: within the block.
    let at = usize::try_from(offset % sb.block_size).unwrap_or(0);
    let size = usize::try_from(sb.inode_size).unwrap_or(128);
    let raw = &data[at..at + size];
    let extra_isize = if size > 128 {
        usize::from(le16(raw, 0x80))
    } else {
        0
    };
    if 128 + extra_isize > size || extra_isize % 4 != 0 {
        return Err(invalid(crate::n_!("an ext inode is damaged")));
    }
    let fits = |end: usize| extra_isize >= end - 128;
    let generation = le32(raw, 0x64);
    let csum_seed = crc32c(
        crc32c(sb.csum_seed, &number.to_le_bytes()),
        &generation.to_le_bytes(),
    );
    // Only Linux (creator OS 0) inodes have checksums in these fields.
    if sb.metadata_csum() && sb.creator_os == 0 {
        let mut copy = raw.to_vec();
        copy[0x7C..0x7E].fill(0);
        let has_high = size > 128 && fits(0x84);
        if has_high {
            copy[0x82..0x84].fill(0);
        }
        let computed = crc32c(csum_seed, &copy);
        let (stored, computed) = if has_high {
            (
                u32::from(le16(raw, 0x7C)) | (u32::from(le16(raw, 0x82)) << 16),
                computed,
            )
        } else {
            (u32::from(le16(raw, 0x7C)), computed & 0xFFFF)
        };
        if stored != computed {
            return Err(
                checksum_refusal(&format!("inode {number}"), block, stored, computed).into(),
            );
        }
    }
    let flags = le32(raw, 0x20);
    let mut sectors = u64::from(le32(raw, 0x1C));
    if sb.ro_compat & RO_COMPAT_HUGE_FILE != 0 {
        sectors |= u64::from(le16(raw, 0x74)) << 32;
    }
    let extra = |field: usize| fits(field + 4).then(|| le32(raw, field));
    let created = if fits(0x94) {
        let seconds = le32(raw, 0x90);
        let extra = extra(0x94);
        // Zero: not recorded.
        (seconds != 0 || extra.unwrap_or(0) != 0)
            .then(|| time(seconds, extra))
            .flatten()
    } else {
        None
    };
    let mut block_field = [0; I_BLOCK_LEN];
    block_field.copy_from_slice(&raw[0x28..0x28 + I_BLOCK_LEN]);
    Ok(Inode {
        mode: le16(raw, 0x00),
        uid: u32::from(le16(raw, 0x02)) | (u32::from(le16(raw, 0x78)) << 16),
        gid: u32::from(le16(raw, 0x18)) | (u32::from(le16(raw, 0x7A)) << 16),
        size: u64::from(le32(raw, 0x04)) | (u64::from(le32(raw, 0x6C)) << 32),
        links: le16(raw, 0x1A),
        flags,
        sectors,
        file_acl: u64::from(le32(raw, 0x68)) | (u64::from(le16(raw, 0x76)) << 32),
        block: block_field,
        accessed: time(le32(raw, 0x08), extra(0x8C)),
        modified: time(le32(raw, 0x10), extra(0x88)),
        changed: time(le32(raw, 0x0C), extra(0x84)),
        created,
        csum_seed,
        xattrs: raw[128 + extra_isize..].into(),
    })
}

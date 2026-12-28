//! The ext superblock: its checks ([`check_superblock`], geometry bounded by
//! the volume, features the reader cannot read refused by name), the fields
//! the reader uses ([`Superblock`]) and the facts a diagnosis shows.
use std::borrow::Cow;

use crate::i18n::{Fill, gettext};
use crate::n_;

use super::super::diagnosis::{Category, Fact, Item, Refusal};
use super::super::{DiskError, invalid, le16, le32};
use super::checksum::crc32c;

/// Where the superblock starts in the volume.
pub(super) const SUPERBLOCK_AT: u64 = 1024;
/// The bytes of the superblock.
pub(super) const SUPERBLOCK_LEN: usize = 1024;
/// Most block groups a volume may have (128 TiB with 4 KiB blocks).
pub(super) const MAX_GROUPS: u64 = 1 << 20;

/// `s_feature_compat` bits.
pub(super) const COMPAT_HAS_JOURNAL: u32 = 0x4;
pub(super) const COMPAT_DIR_INDEX: u32 = 0x20;
pub(super) const COMPAT_SPARSE_SUPER2: u32 = 0x200;
/// `s_feature_incompat` bits.
pub(super) const INCOMPAT_FILETYPE: u32 = 0x2;
pub(super) const INCOMPAT_RECOVER: u32 = 0x4;
pub(super) const INCOMPAT_JOURNAL_DEV: u32 = 0x8;
pub(super) const INCOMPAT_META_BG: u32 = 0x10;
pub(super) const INCOMPAT_EXTENTS: u32 = 0x40;
pub(super) const INCOMPAT_64BIT: u32 = 0x80;
pub(super) const INCOMPAT_FLEX_BG: u32 = 0x200;
pub(super) const INCOMPAT_CSUM_SEED: u32 = 0x2000;
pub(super) const INCOMPAT_INLINE_DATA: u32 = 0x8000;
/// `s_feature_ro_compat` bits.
pub(super) const RO_COMPAT_SPARSE_SUPER: u32 = 0x1;
pub(super) const RO_COMPAT_HUGE_FILE: u32 = 0x8;
pub(super) const RO_COMPAT_GDT_CSUM: u32 = 0x10;
pub(super) const RO_COMPAT_METADATA_CSUM: u32 = 0x400;

/// The `s_feature_incompat` bits the reader reads; the others are refused.
const INCOMPAT_READABLE: u32 = INCOMPAT_FILETYPE
    | INCOMPAT_RECOVER // the journal is replayed in memory
    | INCOMPAT_META_BG
    | INCOMPAT_EXTENTS
    | INCOMPAT_64BIT
    | 0x100 // mmp: nothing to do for a reader
    | INCOMPAT_FLEX_BG
    | 0x400 // ea_inode
    | INCOMPAT_CSUM_SEED
    | 0x4000 // large_dir
    | INCOMPAT_INLINE_DATA
    | 0x1_0000 // encrypt: encrypted folders (fscrypt), see `crypt`
    | 0x2_0000; // casefold: names are shown as stored
/// Names of the incompatible features the reader does not read.
const INCOMPAT_NAMES: &[(u32, &str)] = &[
    (0x1, "compression"),
    (INCOMPAT_JOURNAL_DEV, "journal_dev"),
    (0x1000, "dirdata"),
];
/// Names of the feature bits the reader accepts, for the diagnosis.
const INCOMPAT_READABLE_NAMES: &[(u32, &str)] = &[
    (0x2, "filetype"),
    (0x4, "recover"),
    (0x10, "meta_bg"),
    (0x40, "extents"),
    (0x80, "64bit"),
    (0x100, "mmp"),
    (0x200, "flex_bg"),
    (0x400, "ea_inode"),
    (0x2000, "csum_seed"),
    (0x4000, "large_dir"),
    (0x8000, "inline_data"),
    (0x1_0000, "encrypt"),
    (0x2_0000, "casefold"),
];
/// `s_feature_compat` names.
const COMPAT_NAMES: &[(u32, &str)] = &[
    (0x1, "dir_prealloc"),
    (0x2, "imagic_inodes"),
    (0x4, "has_journal"),
    (0x8, "ext_attr"),
    (0x10, "resize_inode"),
    (0x20, "dir_index"),
    (0x40, "lazy_bg"),
    (0x80, "exclude_bitmap"),
    (0x100, "exclude_inode"),
    (0x200, "sparse_super2"),
    (0x400, "fast_commit"),
    (0x800, "stable_inodes"),
    (0x1000, "orphan_file"),
];
/// `s_feature_ro_compat` names.
const RO_COMPAT_NAMES: &[(u32, &str)] = &[
    (0x1, "sparse_super"),
    (0x2, "large_file"),
    (0x4, "btree_dir"),
    (0x8, "huge_file"),
    (0x10, "gdt_csum"),
    (0x20, "dir_nlink"),
    (0x40, "extra_isize"),
    (0x80, "has_snapshot"),
    (0x100, "quota"),
    (0x200, "bigalloc"),
    (0x400, "metadata_csum"),
    (0x800, "replica"),
    (0x1000, "read-only"),
    (0x2000, "project"),
    (0x4000, "shared_blocks"),
    (0x8000, "verity"),
    (0x1_0000, "orphan_present"),
];

/// A feature word as the superblock stores it, with the names of its bits:
/// `0x8242 (filetype, extents, flex_bg, inline_data, 0x...)`.
fn feature_text(value: u32, tables: &[&[(u32, &str)]]) -> String {
    let mut names: Vec<String> = Vec::new();
    let mut known = 0;
    for table in tables {
        for (bit, name) in *table {
            known |= bit;
            if value & bit != 0 {
                names.push((*name).to_owned());
            }
        }
    }
    if value & !known != 0 {
        names.push(format!("unknown 0x{:X}", value & !known));
    }
    if names.is_empty() {
        format!("0x{value:X}")
    } else {
        format!("0x{value:X} ({})", names.join(", "))
    }
}

/// The version and feature fields of the superblock `superblock` (at least
/// 0x100 bytes), for the diagnosis.
pub(super) fn superblock_facts(superblock: &[u8]) -> Vec<Fact> {
    if superblock.len() < 0x100 {
        return Vec::new();
    }
    let block_size = 1024_u64 << le32(superblock, 0x18).min(6);
    vec![
        Fact::new(
            n_!("Revision"),
            format!("{}.{}", le32(superblock, 0x4C), le16(superblock, 0x3E)),
        ),
        Fact::new(n_!("Block size"), format!("{block_size} bytes")),
        Fact::new(
            n_!("Compatible features"),
            feature_text(le32(superblock, 0x5C), &[COMPAT_NAMES]),
        ),
        Fact::new(
            n_!("Incompatible features"),
            feature_text(
                le32(superblock, 0x60),
                &[INCOMPAT_NAMES, INCOMPAT_READABLE_NAMES],
            ),
        ),
        Fact::new(
            n_!("Read-only compatible features"),
            feature_text(le32(superblock, 0x64), &[RO_COMPAT_NAMES]),
        ),
    ]
}

/// The name of the ext file system whose superblock is `superblock`, as
/// [`super::super::Recognised`] names it: ext4 with extents, 64-bit block
/// numbers or flexible block groups, ext3 with a journal, ext2 otherwise.
pub(super) fn name(superblock: &[u8]) -> &'static str {
    let compat = le32(superblock, 0x5C);
    let incompat = le32(superblock, 0x60);
    if incompat & (INCOMPAT_EXTENTS | INCOMPAT_64BIT | INCOMPAT_FLEX_BG) != 0 {
        "ext4"
    } else if compat & COMPAT_HAS_JOURNAL != 0 {
        "ext3"
    } else {
        "ext2"
    }
}

/// Why the volume whose superblock is `superblock` and that is `len` bytes
/// long is not read, if it is not: a geometry that does not fit the volume
/// (damaged), a superblock checksum that does not match, or features the
/// reader cannot read (unsupported).
pub(in super::super) fn check_superblock(superblock: &[u8], len: u64) -> Result<(), DiskError> {
    if superblock.len() < SUPERBLOCK_LEN || le16(superblock, 0x38) != 0xEF53 {
        return Err(invalid(n_!("the ext superblock is missing")));
    }
    let log_block_size = le32(superblock, 0x18);
    if log_block_size > 6 {
        return Err(invalid(n_!("the ext block size is invalid")));
    }
    let block_size = 1024_u64 << log_block_size;
    let incompat = le32(superblock, 0x60);
    let ro_compat = le32(superblock, 0x64);
    let blocks = u64::from(le32(superblock, 0x04)) | (u64::from(le32(superblock, 0x150)) << 32);
    let first_data_block = u64::from(le32(superblock, 0x14));
    let blocks_per_group = u64::from(le32(superblock, 0x20));
    let inodes_per_group = u64::from(le32(superblock, 0x28));
    if blocks <= first_data_block {
        return Err(invalid(n_!("the ext block count is invalid")));
    }
    if blocks
        .checked_mul(block_size)
        .is_none_or(|bytes| bytes > len)
    {
        return Err(invalid(n_!(
            "the ext file system is larger than its volume"
        )));
    }
    // The inode bitmap of a group fills one block at most (the block bitmap
    // too, but it counts clusters with bigalloc).
    if blocks_per_group == 0 || inodes_per_group == 0 || inodes_per_group > 8 * block_size {
        return Err(invalid(n_!("the ext block group geometry is invalid")));
    }
    let groups = (blocks - first_data_block).div_ceil(blocks_per_group);
    let descriptor = if incompat & INCOMPAT_64BIT != 0 {
        u64::from(le16(superblock, 0xFE))
    } else {
        32
    };
    if groups > MAX_GROUPS || !(32..=1024).contains(&descriptor) || !descriptor.is_power_of_two() {
        return Err(invalid(n_!("the ext block group table is invalid")));
    }
    let inodes = u64::from(le32(superblock, 0x00));
    if inodes == 0 || inodes > groups.saturating_mul(inodes_per_group) {
        return Err(invalid(n_!("the ext inode count is invalid")));
    }
    let revision = le32(superblock, 0x4C);
    if revision > 0 {
        let inode_size = u64::from(le16(superblock, 0x58));
        if inode_size < 128 || inode_size > block_size || !inode_size.is_power_of_two() {
            return Err(invalid(n_!("the ext inode size is invalid")));
        }
        if le32(superblock, 0x54) < 11 {
            return Err(invalid(n_!("the ext inode size is invalid")));
        }
    }
    let unreadable = incompat & !INCOMPAT_READABLE;
    if unreadable != 0 {
        let mut names: Vec<Cow<'static, str>> = Vec::new();
        let mut items = Vec::new();
        for (bit, feature) in INCOMPAT_NAMES {
            if unreadable & bit != 0 {
                names.push(Cow::Borrowed(*feature));
                items.push(Item::new(*feature, format!("0x{bit:X}")));
            }
        }
        let known = INCOMPAT_NAMES.iter().fold(0, |all, (bit, _)| all | bit);
        if unreadable & !known != 0 {
            names.push(Cow::Owned(format!("0x{:X}", unreadable & !known)));
            items.push(Item::new(
                "unknown bits",
                format!("0x{:X}", unreadable & !known),
            ));
        }
        return Err(Refusal::features(
            // Translators: {file_system} is ext2, ext3 or ext4; {features} is a
            // list of feature names such as "dirdata, compression".
            gettext("this {file_system} volume uses features that are not supported: {features}")
                .fill(&[
                    ("file_system", &name(superblock)),
                    ("features", &names.join(", ")),
                ]),
            items,
        )
        .with_facts(superblock_facts(superblock))
        .into());
    }
    if ro_compat & RO_COMPAT_METADATA_CSUM != 0 {
        if superblock[0x175] != 1 {
            return Err(Refusal::features(
                gettext("this ext volume uses a checksum type that is not supported"),
                vec![Item::new(
                    "s_checksum_type",
                    format!("{}", superblock[0x175]),
                )],
            )
            .with_facts(superblock_facts(superblock))
            .into());
        }
        let stored = le32(superblock, 0x3FC);
        let computed = crc32c(!0, &superblock[..0x3FC]);
        if stored != computed {
            return Err(
                checksum_refusal("superblock", 1024 / block_size, stored, computed)
                    .with_facts(superblock_facts(superblock))
                    .into(),
            );
        }
    }
    Ok(())
}

/// The refusal for a checksum mismatch of the metadata `what` (`inode 12`,
/// `extent block`, …) at block `block`.
pub(super) fn checksum_refusal(what: &str, block: u64, stored: u32, computed: u32) -> Refusal {
    Refusal {
        category: Category::Damaged,
        // Translators: {what} names ext metadata in English (superblock,
        // inode 12, folder block, …); {block} is a block number.
        message: gettext("the checksum of the ext {what} in block {block} does not match")
            .fill(&[("what", &what), ("block", &block.to_string())]),
        items: vec![
            Item::new(what.to_owned(), format!("block {block}")),
            Item::new("stored checksum", format!("0x{stored:08X}")),
            Item::new("computed checksum", format!("0x{computed:08X}")),
        ],
        facts: Vec::new(),
    }
}

/// The fields of a checked superblock the reader uses.
#[derive(Clone, Debug)]
pub(super) struct Superblock {
    pub block_size: u64,
    pub blocks: u64,
    pub inodes: u32,
    pub first_data_block: u64,
    pub blocks_per_group: u64,
    pub inodes_per_group: u32,
    pub groups: u64,
    pub inode_size: u64,
    pub desc_size: usize,
    pub compat: u32,
    pub incompat: u32,
    pub ro_compat: u32,
    pub first_meta_bg: u64,
    pub backup_bgs: [u32; 2],
    pub uuid: [u8; 16],
    pub journal_inode: u32,
    /// The seed of the metadata checksums (`metadata_csum`).
    pub csum_seed: u32,
    /// `s_creator_os`: 0 for Linux (whose inodes carry checksums).
    pub creator_os: u32,
    pub label: Option<String>,
    pub name: &'static str,
    /// `s_hash_seed`, `s_def_hash_version` and whether names are hashed as
    /// unsigned bytes (`EXT2_FLAGS_UNSIGNED_HASH` in `s_flags`): the folder
    /// hashes of no-key names.
    pub hash_seed: [u32; 4],
    pub def_hash_version: u8,
    pub unsigned_hash: bool,
}

impl Superblock {
    /// Parses a superblock that [`check_superblock`] accepted.
    pub fn parse(superblock: &[u8], len: u64) -> Result<Self, DiskError> {
        check_superblock(superblock, len)?;
        let block_size = 1024_u64 << le32(superblock, 0x18);
        let blocks = u64::from(le32(superblock, 0x04)) | (u64::from(le32(superblock, 0x150)) << 32);
        let first_data_block = u64::from(le32(superblock, 0x14));
        let blocks_per_group = u64::from(le32(superblock, 0x20));
        let incompat = le32(superblock, 0x60);
        let revision = le32(superblock, 0x4C);
        let inode_size = if revision == 0 {
            128
        } else {
            u64::from(le16(superblock, 0x58))
        };
        let desc_size = if incompat & INCOMPAT_64BIT != 0 {
            usize::from(le16(superblock, 0xFE))
        } else {
            32
        };
        let mut uuid = [0; 16];
        uuid.copy_from_slice(&superblock[0x68..0x78]);
        let csum_seed = if incompat & INCOMPAT_CSUM_SEED != 0 {
            le32(superblock, 0x270)
        } else {
            crc32c(!0, &uuid)
        };
        let label = &superblock[0x78..0x88];
        let label = &label[..label.iter().position(|&byte| byte == 0).unwrap_or(16)];
        let label = String::from_utf8_lossy(label).trim().to_owned();
        Ok(Self {
            block_size,
            blocks,
            inodes: le32(superblock, 0x00),
            first_data_block,
            blocks_per_group,
            inodes_per_group: le32(superblock, 0x28),
            groups: (blocks - first_data_block).div_ceil(blocks_per_group),
            inode_size,
            desc_size,
            compat: le32(superblock, 0x5C),
            incompat,
            ro_compat: le32(superblock, 0x64),
            first_meta_bg: u64::from(le32(superblock, 0x104)),
            backup_bgs: [le32(superblock, 0x24C), le32(superblock, 0x250)],
            uuid,
            journal_inode: le32(superblock, 0xE0),
            csum_seed,
            creator_os: le32(superblock, 0x48),
            label: (!label.is_empty()).then_some(label),
            name: name(superblock),
            hash_seed: [
                le32(superblock, 0xEC),
                le32(superblock, 0xF0),
                le32(superblock, 0xF4),
                le32(superblock, 0xF8),
            ],
            def_hash_version: superblock[0xFC],
            unsigned_hash: le32(superblock, 0x160) & 0x2 != 0,
        })
    }

    pub fn metadata_csum(&self) -> bool {
        self.ro_compat & RO_COMPAT_METADATA_CSUM != 0
    }

    pub fn has(&self, incompat: u32) -> bool {
        self.incompat & incompat != 0
    }

    /// Whether the group `group` holds a copy of the superblock (and the
    /// group descriptors, without `meta_bg`).
    pub fn has_super(&self, group: u64) -> bool {
        if group == 0 {
            return true;
        }
        if self.compat & COMPAT_SPARSE_SUPER2 != 0 {
            return self
                .backup_bgs
                .iter()
                .any(|backup| u64::from(*backup) == group);
        }
        if group <= 1 || self.ro_compat & RO_COMPAT_SPARSE_SUPER == 0 {
            return true;
        }
        if group & 1 == 0 {
            return false;
        }
        [3_u64, 5, 7].iter().any(|base| {
            let mut power = *base;
            while power < group {
                power *= base;
            }
            power == group
        })
    }

    /// The first block of the group `group`.
    pub fn group_first_block(&self, group: u64) -> u64 {
        self.first_data_block + group * self.blocks_per_group
    }
}

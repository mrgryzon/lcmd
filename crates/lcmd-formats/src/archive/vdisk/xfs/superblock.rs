//! The XFS superblock: its checks ([`check_superblock`]: geometry bounded by
//! the volume, the checksum of version 5, features the reader cannot read
//! refused by name), the fields the reader uses ([`Superblock`]), where
//! blocks and inodes lie, and the facts a diagnosis shows.
use std::borrow::Cow;

use crate::i18n::{Fill, gettext};
use crate::n_;

use super::super::btrfs::checksum::crc32c_update;
use super::super::diagnosis::{Category, Fact, Item, Refusal};
use super::super::{DiskError, be32, be64, invalid, le32};

/// The magic at the start of the volume.
pub(super) const MAGIC: &[u8; 4] = b"XFSB";
/// The bytes of the superblock the reader looks at (its sector is at least
/// this long).
pub(super) const SUPERBLOCK_LEN: usize = 512;
/// The largest sector, which the checksum of version 5 covers.
const MAX_SECTOR: usize = 32768;
/// Where the checksum lies in the superblock.
const CRC_AT: usize = 224;

/// `sb_versionnum` bits of version 4 (the low four bits are the version).
const VERSION_SHARED: u16 = 0x200;
const VERSION_EXTFLG: u16 = 0x1000;
const VERSION_DIRV2: u16 = 0x2000;
const VERSION_BORG: u16 = 0x4000;
const VERSION_MOREBITS: u16 = 0x8000;
/// Names of the `sb_versionnum` bits, for the diagnosis.
const VERSION_NAMES: &[(u32, &str)] = &[
    (0x10, "attr"),
    (0x20, "nlink"),
    (0x40, "quota"),
    (0x80, "align"),
    (0x100, "dalign"),
    (0x200, "shared"),
    (0x400, "logv2"),
    (0x800, "sector"),
    (0x1000, "extflg"),
    (0x2000, "dirv2"),
    (0x4000, "ascii-ci"),
    (0x8000, "morebits"),
];
/// `sb_features2` of version 4: file types in folder entries.
const FEATURES2_FTYPE: u32 = 0x200;
/// The `sb_features2` bits version 4 may have.
const FEATURES2_READABLE: u32 = 0x2 | 0x8 | 0x80 | FEATURES2_FTYPE;
const FEATURES2_NAMES: &[(u32, &str)] = &[
    (0x2, "lazy-count"),
    (0x8, "attr2"),
    (0x10, "parent"),
    (0x80, "projid32bit"),
    (0x100, "crc"),
    (0x200, "ftype"),
];
/// `sb_features_ro_compat`: unknown bits only forbid writing.
const RO_COMPAT_NAMES: &[(u32, &str)] = &[
    (0x1, "finobt"),
    (0x2, "rmapbt"),
    (0x4, "reflink"),
    (0x8, "inobtcount"),
];
/// `sb_features_incompat` bits.
const INCOMPAT_FTYPE: u32 = 0x1;
const INCOMPAT_META_UUID: u32 = 0x4;
const INCOMPAT_NEEDSREPAIR: u32 = 0x10;
/// The incompatible features the reader reads (or that only the kernel's
/// writers care about: `exchange`, `parent`, whose attributes are ignored).
const INCOMPAT_READABLE: u32 = INCOMPAT_FTYPE | 0x2 | INCOMPAT_META_UUID | 0x8 | 0x20 | 0x40 | 0x80;
const INCOMPAT_NAMES: &[(u32, &str)] = &[
    (0x1, "ftype"),
    (0x2, "sparse"),
    (0x4, "meta_uuid"),
    (0x8, "bigtime"),
    (INCOMPAT_NEEDSREPAIR, "needsrepair"),
    (0x20, "nrext64"),
    (0x40, "exchange"),
    (0x80, "parent"),
    (0x100, "metadir"),
    (0x200, "zoned"),
    (0x400, "zone_gaps"),
];

fn be16(bytes: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([bytes[at], bytes[at + 1]])
}

/// The names of the bits of `value` (from `names`) and what is left of it.
fn named_bits(value: u32, names: &[(u32, &'static str)]) -> (Vec<(u32, &'static str)>, u32) {
    let found: Vec<_> = names
        .iter()
        .copied()
        .filter(|(bit, _)| value & bit != 0)
        .collect();
    let known = names.iter().fold(0, |all, (bit, _)| all | bit);
    (found, value & !known)
}

/// A feature word with the names of its bits: `0xB (ftype, sparse, bigtime)`.
fn feature_text(value: u32, names: &[(u32, &'static str)]) -> String {
    let (found, unknown) = named_bits(value, names);
    let mut texts: Vec<String> = found.iter().map(|(_, name)| (*name).to_owned()).collect();
    if unknown != 0 {
        texts.push(format!("unknown 0x{unknown:X}"));
    }
    if texts.is_empty() {
        format!("0x{value:X}")
    } else {
        format!("0x{value:X} ({})", texts.join(", "))
    }
}

/// The version, sizes and feature words of the superblock `bytes`, for the
/// diagnosis.
pub(super) fn superblock_facts(bytes: &[u8]) -> Vec<Fact> {
    if bytes.len() < SUPERBLOCK_LEN || !bytes.starts_with(MAGIC) {
        return Vec::new();
    }
    let version = be16(bytes, 100);
    let mut facts = vec![
        Fact::new(n_!("Version"), (version & 0xF).to_string()),
        Fact::new(
            n_!("Version field"),
            format!(
                "0x{version:04X} ({})",
                named_bits(u32::from(version & !0xF), VERSION_NAMES)
                    .0
                    .iter()
                    .map(|(_, name)| *name)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ),
        Fact::new(n_!("Block size"), format!("{} bytes", be32(bytes, 4))),
        Fact::new(n_!("Sector size"), format!("{} bytes", be16(bytes, 102))),
    ];
    if version & 0xF == 5 {
        facts.extend([
            Fact::new(
                n_!("Compatible features"),
                format!("0x{:X}", be32(bytes, 208)),
            ),
            Fact::new(
                n_!("Incompatible features"),
                feature_text(be32(bytes, 216), INCOMPAT_NAMES),
            ),
            Fact::new(
                n_!("Read-only compatible features"),
                feature_text(be32(bytes, 212), RO_COMPAT_NAMES),
            ),
        ]);
    } else {
        facts.push(Fact::new(
            n_!("Features"),
            feature_text(be32(bytes, 200), FEATURES2_NAMES),
        ));
    }
    facts
}

/// The CRC-32C of the metadata `bytes` whose checksum field (four bytes, taken
/// as zeros) lies at `at`.
fn metadata_crc(bytes: &[u8], at: usize) -> u32 {
    let crc = crc32c_update(!0, bytes.get(..at).unwrap_or_default());
    let crc = crc32c_update(crc, &[0; 4]);
    !crc32c_update(crc, bytes.get(at + 4..).unwrap_or_default())
}

/// Checks the checksum at `at` of the metadata `bytes` (at least `at + 4`
/// bytes), which `what` names, in block `block`.
pub(super) fn verify_crc(bytes: &[u8], at: usize, what: &str, block: u64) -> Result<(), DiskError> {
    // Checksums are the only little-endian fields.
    let stored = le32(bytes, at);
    let computed = metadata_crc(bytes, at);
    if stored == computed {
        return Ok(());
    }
    Err(Refusal {
        category: Category::Damaged,
        // Translators: {what} names XFS metadata in English (superblock,
        // inode 128, folder block, …); {block} is a block number.
        message: gettext("the checksum of the XFS {what} in block {block} does not match")
            .fill(&[("what", &what), ("block", &block.to_string())]),
        items: vec![
            Item::new(what.to_owned(), format!("block {block}")),
            Item::new("stored checksum", format!("0x{stored:08X}")),
            Item::new("computed checksum", format!("0x{computed:08X}")),
        ],
        facts: Vec::new(),
    }
    .into())
}

/// The refusal for metadata (`what`, in block `block`) whose record of itself
/// (`field`: its block, owner or file system) is not what it was read as.
pub(super) fn misplaced(what: &str, block: u64, field: &'static str) -> DiskError {
    Refusal {
        category: Category::Damaged,
        // Translators: {what} names XFS metadata in English (folder block,
        // extent block, …); {block} is a block number; {field} is what is
        // wrong, in English (block number, owner, UUID).
        message: gettext("the XFS {what} in block {block} belongs elsewhere (its {field} differs)")
            .fill(&[
                ("what", &what),
                ("block", &block.to_string()),
                ("field", &field),
            ]),
        items: vec![
            Item::new(what.to_owned(), format!("block {block}")),
            Item::named(field.to_owned()),
        ],
        facts: Vec::new(),
    }
    .into()
}

/// Where the self-describing fields of a metadata block of version 5 lie.
pub(super) struct SelfFields {
    pub crc: usize,
    pub block: usize,
    pub uuid: usize,
    pub owner: usize,
}

/// The features that keep a volume from being read, refused by name.
fn check_features(bytes: &[u8]) -> Result<(), DiskError> {
    let version = be16(bytes, 100);
    let mut items = Vec::new();
    let mut names: Vec<Cow<'static, str>> = Vec::new();
    let mut add = |value: u32, table: &[(u32, &'static str)]| {
        let (found, unknown) = named_bits(value, table);
        for (bit, name) in found {
            names.push(Cow::Borrowed(name));
            items.push(Item::new(name, format!("0x{bit:X}")));
        }
        if unknown != 0 {
            names.push(Cow::Owned(format!("0x{unknown:X}")));
            items.push(Item::new("unknown bits", format!("0x{unknown:X}")));
        }
    };
    if version & 0xF == 5 {
        let incompat = be32(bytes, 216);
        if incompat & INCOMPAT_NEEDSREPAIR != 0 {
            return Err(Refusal {
                category: Category::Damaged,
                message: gettext(
                    "this XFS volume is marked as damaged (needsrepair): it can be read after xfs_repair has repaired it",
                ),
                items: vec![Item::new(
                    "needsrepair",
                    format!("0x{INCOMPAT_NEEDSREPAIR:X}"),
                )],
                facts: superblock_facts(bytes),
            }
            .into());
        }
        add(incompat & !INCOMPAT_READABLE, INCOMPAT_NAMES);
    } else {
        add(u32::from(version & VERSION_SHARED), VERSION_NAMES);
        if version & VERSION_MOREBITS != 0 {
            add(be32(bytes, 200) & !FEATURES2_READABLE, FEATURES2_NAMES);
        }
        // Older volumes than any since 2002: folders of version 1, extents
        // without the unwritten flag.
        for (bit, name) in [
            (VERSION_DIRV2, "version 1 directories"),
            (VERSION_EXTFLG, "extents without flags"),
        ] {
            if version & bit == 0 {
                names.push(Cow::Borrowed(name));
                items.push(Item::named(name.to_owned()));
            }
        }
    }
    if items.is_empty() {
        return Ok(());
    }
    Err(Refusal::features(
        // Translators: {features} is a list of feature names such as "metadir,
        // zoned".
        gettext("this XFS volume uses features that are not supported: {features}")
            .fill(&[("features", &names.join(", "))]),
        items,
    )
    .with_facts(superblock_facts(bytes))
    .into())
}

/// Checks the superblock `bytes` (at least [`SUPERBLOCK_LEN`]) of a volume of
/// `len` bytes without its checksum: a geometry that is impossible or does
/// not fit the volume is damage, features the reader cannot read are refused.
pub(super) fn check_superblock(bytes: &[u8], len: u64) -> Result<(), DiskError> {
    Superblock::fields(bytes, len)?;
    check_features(bytes)
}

/// The fields of a checked superblock the reader uses.
#[derive(Clone, Debug)]
pub(super) struct Superblock {
    pub block_size: u64,
    pub blocks: u64,
    pub ag_blocks: u64,
    pub ag_count: u64,
    /// Bits of the block number within an allocation group.
    ag_block_log: u32,
    pub inode_size: usize,
    /// Bits of the inode number within a block.
    inode_log: u32,
    pub root: u64,
    /// Blocks of a folder block.
    pub dir_blocks: u64,
    /// Version 5: metadata has checksums and describes itself.
    pub v5: bool,
    /// The UUID metadata of version 5 carries.
    pub uuid: [u8; 16],
    /// Whether folder entries hold the file type.
    pub ftype: bool,
    /// Whether names match without ASCII case.
    pub ascii_ci: bool,
    /// The first block of the log (counted from the start of the volume);
    /// `None` when it is on another device.
    pub log: Option<u64>,
    pub log_blocks: u64,
    pub label: Option<String>,
}

impl Superblock {
    /// Reads and checks the superblock of `volume` (`len` bytes), its
    /// checksum included.
    pub fn read(volume: &mut dyn crate::vfs::ReadSeek, len: u64) -> Result<Self, DiskError> {
        let mut bytes = vec![0; SUPERBLOCK_LEN];
        super::super::read_at(volume, len, 0, &mut bytes)?;
        let parsed = Self::fields(&bytes, len)?;
        if parsed.v5 {
            // Checked: 512 to 32768.
            let sector = usize::from(be16(&bytes, 102)).min(MAX_SECTOR);
            bytes.resize(sector, 0);
            super::super::read_at(volume, len, 0, &mut bytes)?;
            verify_crc(&bytes, CRC_AT, "superblock", 0)?;
        }
        check_features(&bytes)?;
        Ok(parsed)
    }

    /// The fields of the superblock `bytes`, its geometry checked.
    fn fields(bytes: &[u8], len: u64) -> Result<Self, DiskError> {
        if bytes.len() < SUPERBLOCK_LEN || !bytes.starts_with(MAGIC) {
            return Err(invalid(n_!("the XFS superblock is missing")));
        }
        let geometry = || invalid(n_!("the XFS superblock is damaged"));
        let version = be16(bytes, 100);
        let v5 = version & 0xF == 5;
        // Sizes, each with its logarithm: block, sector, inode.
        let block_size = u64::from(be32(bytes, 4));
        let sector_size = u64::from(be16(bytes, 102));
        let inode_size = u64::from(be16(bytes, 104));
        let (block_log, sector_log, inode_size_log) = (bytes[120], bytes[121], bytes[122]);
        let sized = |size: u64, log: u8, logs: std::ops::RangeInclusive<u8>| {
            logs.contains(&log) && size == 1 << log
        };
        if !sized(block_size, block_log, 9..=16)
            || !sized(sector_size, sector_log, 9..=15)
            || !sized(inode_size, inode_size_log, 8..=11)
            || sector_size > block_size
            || inode_size * 2 > block_size
            || (v5 && (block_size < 1024 || inode_size < 512))
        {
            return Err(geometry());
        }
        // After the sizes, which every version keeps in the same place: other
        // data that starts with the magic is not a volume of another version.
        if !matches!(version & 0xF, 4 | 5) {
            let number = (version & 0xF).to_string();
            return Err(Refusal::features(
                // Translators: {version} is a number.
                gettext("version {version} of XFS is not supported").fill(&[("version", &number)]),
                vec![Item::new("version", number)],
            )
            .with_facts(superblock_facts(bytes))
            .into());
        }
        let inode_log = u32::from(block_log - inode_size_log);
        if u32::from(bytes[123]) != inode_log || u64::from(be16(bytes, 106)) != 1 << inode_log {
            return Err(geometry());
        }
        let blocks = be64(bytes, 8);
        let ag_blocks = u64::from(be32(bytes, 84));
        let ag_count = u64::from(be32(bytes, 88));
        let ag_block_log = u32::from(bytes[124]);
        // At most 2^32 groups of 2^31 blocks: no overflow.
        if ag_blocks == 0
            || ag_count == 0
            || ag_block_log > 31
            || ag_blocks > 1 << ag_block_log
            || blocks > ag_blocks * ag_count
            || blocks <= ag_blocks * (ag_count - 1)
        {
            return Err(geometry());
        }
        let dir_log = u32::from(bytes[192]);
        if dir_log + u32::from(block_log) > 16 {
            return Err(geometry());
        }
        if bytes[126] != 0 {
            return Err(invalid(n_!("the XFS file system was never finished")));
        }
        if blocks
            .checked_mul(block_size)
            .is_none_or(|bytes| bytes > len)
        {
            return Err(invalid(n_!(
                "the XFS file system is larger than its volume"
            )));
        }
        let features2 = if version & VERSION_MOREBITS == 0 {
            0
        } else {
            be32(bytes, 200)
        };
        let incompat = if v5 { be32(bytes, 216) } else { 0 };
        let mut uuid = [0; 16];
        uuid.copy_from_slice(if incompat & INCOMPAT_META_UUID != 0 {
            &bytes[248..264]
        } else {
            &bytes[32..48]
        });
        let label = &bytes[108..120];
        let label = &label[..label.iter().position(|&byte| byte == 0).unwrap_or(12)];
        let label = String::from_utf8_lossy(label).trim().to_owned();
        let mut parsed = Self {
            block_size,
            blocks,
            ag_blocks,
            ag_count,
            ag_block_log,
            inode_size: usize::try_from(inode_size).unwrap_or(512),
            inode_log,
            root: be64(bytes, 56),
            dir_blocks: 1 << dir_log,
            v5,
            uuid,
            ftype: if v5 {
                incompat & INCOMPAT_FTYPE != 0
            } else {
                features2 & FEATURES2_FTYPE != 0
            },
            ascii_ci: version & VERSION_BORG != 0,
            log: None,
            log_blocks: u64::from(be32(bytes, 96)),
            label: (!label.is_empty()).then_some(label),
        };
        parsed.inode_position(parsed.root).map_err(|_| geometry())?;
        let log = be64(bytes, 48);
        if log != 0 {
            if parsed.log_blocks == 0 {
                return Err(geometry());
            }
            parsed.log = Some(
                parsed
                    .extent(log, parsed.log_blocks)
                    .map_err(|_| geometry())?,
            );
        }
        Ok(parsed)
    }

    /// The block `block` of the group `group`, counted from the start of the
    /// volume, when `count` blocks from it lie inside the group.
    fn in_group(&self, group: u64, block: u64, count: u64) -> Option<u64> {
        if group >= self.ag_count {
            return None;
        }
        let first = group * self.ag_blocks;
        // The last group may be shorter.
        let size = self.ag_blocks.min(self.blocks - first);
        (block.checked_add(count)? <= size).then_some(first + block)
    }

    /// Where the extent of `count` blocks at the file system block number
    /// `number` (its group in the high bits) starts, counted in blocks from
    /// the start of the volume.
    pub fn extent(&self, number: u64, count: u64) -> Result<u64, DiskError> {
        let group = number >> self.ag_block_log;
        let block = number & ((1 << self.ag_block_log) - 1);
        self.in_group(group, block, count).ok_or(invalid(n_!(
            "an XFS block number lies outside the file system"
        )))
    }

    /// The block (from the start of the volume) and the byte within it of the
    /// inode `number`.
    pub fn inode_position(&self, number: u64) -> Result<(u64, usize), DiskError> {
        let group = number >> (self.ag_block_log + self.inode_log);
        let block = (number >> self.inode_log) & ((1 << self.ag_block_log) - 1);
        let index = usize::try_from(number & ((1 << self.inode_log) - 1)).unwrap_or(0);
        // Block 0 of a group holds its headers.
        self.in_group(group, block, 1)
            .filter(|_| block != 0)
            .map(|at| (at, index * self.inode_size))
            .ok_or(invalid(n_!("an XFS inode number is invalid")))
    }

    /// Checks what the metadata block `bytes` of version 5 (named `what`,
    /// read from `block`, belonging to the inode `owner`) says of itself:
    /// its checksum, place, file system and owner. `fields` lie inside it.
    pub fn verify(
        &self,
        bytes: &[u8],
        fields: &SelfFields,
        what: &str,
        block: u64,
        owner: u64,
    ) -> Result<(), DiskError> {
        verify_crc(bytes, fields.crc, what, block)?;
        // In 512-byte units.
        if be64(bytes, fields.block) != block * (self.block_size / 512) {
            return Err(misplaced(what, block, "block number"));
        }
        if bytes.get(fields.uuid..fields.uuid + 16) != Some(&self.uuid[..]) {
            return Err(misplaced(what, block, "UUID"));
        }
        if be64(bytes, fields.owner) != owner {
            return Err(misplaced(what, block, "owner"));
        }
        Ok(())
    }
}

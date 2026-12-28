//! The superblock: the first 96 bytes of an image, checked against its size,
//! and the variants that are refused by name.
use crate::i18n::{Fill, gettext};
use crate::n_;

use super::codec::Compression;
use crate::archive::vdisk::{DiskError, Fact, Item, Refusal, invalid, le16, le32, le64};

/// Length of the superblock.
pub const SUPERBLOCK_LEN: usize = 96;
/// The magic of little-endian images.
pub const MAGIC: &[u8; 4] = b"hsqs";
/// The magic of big-endian images (versions 1 to 3 only).
pub const MAGIC_BIG_ENDIAN: &[u8; 4] = b"sqsh";
/// Smallest and largest data block (`block_log`).
const BLOCK_LOG: std::ops::RangeInclusive<u16> = 12..=20;
/// The start of a table the image does not have.
pub const ABSENT: u64 = u64::MAX;

/// The bits of `flags`, as `unsquashfs -s` describes them.
const FLAG_NAMES: &[(u16, &str)] = &[
    (0x0001, "inodes uncompressed"),
    (0x0002, "data uncompressed"),
    (0x0008, "fragments uncompressed"),
    (0x0010, "no fragments"),
    (0x0020, "always fragments"),
    (0x0040, "duplicates removed"),
    (0x0080, "exportable"),
    (0x0100, "xattrs uncompressed"),
    (0x0200, "no xattrs"),
    (0x0400, "compressor options"),
    (0x0800, "ids uncompressed"),
];

/// The checked fields of the superblock.
#[derive(Clone, Debug)]
pub struct Superblock {
    pub block_size: usize,
    pub compression: Compression,
    pub fragments: u32,
    pub ids: u16,
    pub root_inode: u64,
    /// The length of the image (what follows is padding).
    pub bytes_used: u64,
    pub id_table: u64,
    pub xattr_table: Option<u64>,
    pub inode_table: u64,
    pub directory_table: u64,
    /// Where the directory table must end (the next table).
    pub directory_end: u64,
    pub fragment_table: u64,
}

/// The version `major.minor` of an image starting with `head`, or `None` when
/// it is not `SquashFS`. The fields lie at the same place in every version.
fn version(head: &[u8]) -> Option<(u16, u16, bool)> {
    let field = |at: usize| Some([*head.get(at)?, *head.get(at + 1)?]);
    if head.starts_with(MAGIC) {
        Some((
            u16::from_le_bytes(field(28)?),
            u16::from_le_bytes(field(30)?),
            false,
        ))
    } else if head.starts_with(MAGIC_BIG_ENDIAN) {
        Some((
            u16::from_be_bytes(field(28)?),
            u16::from_be_bytes(field(30)?),
            true,
        ))
    } else {
        None
    }
}

/// Whether `head` starts with the magic of an image, in either byte order.
pub fn has_magic(head: &[u8]) -> bool {
    head.starts_with(MAGIC) || head.starts_with(MAGIC_BIG_ENDIAN)
}

/// Whether `head` (the first bytes of a file or volume) starts like a
/// `SquashFS` image, of any version: the magic, a known version and, for the
/// version that is read, a valid block size (so that a text starting with
/// the magic is not one). A damaged image and one that is refused count: opening
/// it says why.
pub fn is_squashfs(head: &[u8]) -> bool {
    if head.len() < SUPERBLOCK_LEN {
        return false;
    }
    match version(head) {
        Some((4, _, false)) => {
            let log = le16(head, 22);
            BLOCK_LOG.contains(&log) && le32(head, 12) == 1 << log
        }
        Some((1..=3, _, _)) => true,
        _ => false,
    }
}

/// Refused: `SquashFS` version `major`.`minor`.
fn version_refusal(major: u16, minor: u16, big_endian: bool, facts: Vec<Fact>) -> DiskError {
    let version = format!("{major}.{minor}");
    let message = if big_endian {
        // Translators: {version} is a version number such as 3.1. Big-endian
        // is a byte order (images made on some older processors).
        gettext("big-endian SquashFS {version} images are not supported (only version 4.0 is)")
    } else {
        // Translators: {version} is a version number such as 3.1.
        gettext("SquashFS version {version} is not supported (only version 4.0 is)")
    }
    .fill(&[("version", &version)]);
    let mut items = vec![Item::new("s_major.s_minor", version)];
    if big_endian {
        items.push(Item::new("s_magic", "sqsh"));
    }
    Refusal::features(message, items).with_facts(facts).into()
}

impl Superblock {
    /// Checks the superblock `head` of an image in a file or volume of `len`
    /// bytes.
    pub fn parse(head: &[u8], len: u64) -> Result<Self, DiskError> {
        let Some((major, minor, big_endian)) =
            version(head).filter(|_| head.len() >= SUPERBLOCK_LEN)
        else {
            return Err(invalid(n_!("the SquashFS superblock is missing")));
        };
        if (major, minor, big_endian) != (4, 0, false) {
            return Err(version_refusal(major, minor, big_endian, facts(head)));
        }
        let id = le16(head, 20);
        let Some(compression) = Compression::from_id(id) else {
            // Translators: {id} is a number.
            let message = gettext("SquashFS compression method {id} is not supported")
                .fill(&[("id", &id.to_string())]);
            return Err(Refusal::features(
                message,
                vec![Item::new("s_compression", id.to_string())],
            )
            .with_facts(facts(head))
            .into());
        };
        let log = le16(head, 22);
        let block_size = le32(head, 12);
        if !BLOCK_LOG.contains(&log) || block_size != 1 << log {
            return Err(invalid(n_!("the SquashFS block size is invalid")));
        }
        let bytes_used = le64(head, 40);
        if bytes_used > len {
            return Err(invalid(n_!(
                "the SquashFS image is cut short: its end is missing"
            )));
        }
        let present = |at: usize| Some(le64(head, at)).filter(|start| *start != ABSENT);
        let table = |start: Option<u64>| {
            start
                .filter(|start| (SUPERBLOCK_LEN as u64..bytes_used).contains(start))
                .ok_or_else(|| invalid(n_!("a table of the SquashFS image lies outside the image")))
        };
        let id_table = table(present(48))?;
        let inode_table = table(present(64))?;
        let directory_table = table(present(72))?;
        let fragments = le32(head, 16);
        let fragment_table = if fragments == 0 {
            ABSENT
        } else {
            table(present(80))?
        };
        let xattr_table = match present(56) {
            None => None,
            start => Some(table(start)?),
        };
        // The tables follow each other in this order.
        let directory_end = [id_table, fragment_table]
            .into_iter()
            .chain(xattr_table)
            .chain(present(88))
            .fold(bytes_used, u64::min);
        if inode_table >= directory_table || directory_table >= directory_end {
            return Err(invalid(n_!(
                "the tables of the SquashFS image are out of order"
            )));
        }
        let ids = le16(head, 26);
        if ids == 0 {
            return Err(invalid(n_!("the SquashFS owner table is damaged")));
        }
        Ok(Self {
            // 4 KiB to 1 MiB.
            block_size: 1 << log,
            compression,
            fragments,
            ids,
            root_inode: le64(head, 32),
            bytes_used,
            id_table,
            xattr_table,
            inode_table,
            directory_table,
            directory_end,
            fragment_table,
        })
    }
}

/// The fields of the superblock `head` for a diagnosis, as far as its version
/// has them at a known place.
pub fn facts(head: &[u8]) -> Vec<Fact> {
    let Some((major, minor, big_endian)) = version(head).filter(|_| head.len() >= SUPERBLOCK_LEN)
    else {
        return Vec::new();
    };
    let mut facts = vec![Fact::new(n_!("Version"), format!("{major}.{minor}"))];
    if major != 4 || big_endian {
        return facts;
    }
    let id = le16(head, 20);
    let flags = le16(head, 24);
    let names: Vec<String> = FLAG_NAMES
        .iter()
        .filter(|(bit, _)| flags & bit != 0)
        .map(|(_, name)| (*name).to_owned())
        .collect();
    facts.push(Fact::new(
        n_!("Block size"),
        format!("{} bytes", le32(head, 12)),
    ));
    facts.push(Fact::new(
        n_!("Compression"),
        Compression::from_id(id).map_or_else(|| id.to_string(), |known| known.name().to_owned()),
    ));
    facts.push(Fact::new(
        n_!("Flags"),
        format!("{flags:#06x} ({})", names.join(", ")),
    ));
    facts
}

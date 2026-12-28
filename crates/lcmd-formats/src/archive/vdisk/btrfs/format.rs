//! On-disk structures of Btrfs: keys, the superblock and the items the reader
//! uses, each parsed from a slice whose length is checked first.
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::i18n::{Fill, gettext};

use super::super::diagnosis::{Fact, Item, Refusal};
use super::super::{DiskError, invalid, le16, le32, le64};
use super::checksum::CsumType;
use crate::archive::DeviceNumber;
use crate::n_;

/// Where the primary superblock lies, and its mirrors.
pub const SUPERBLOCK_OFFSETS: [u64; 3] = [0x1_0000, 0x400_0000, 0x40_0000_0000];
pub const SUPERBLOCK_SIZE: usize = 4096;
pub const MAGIC: &[u8; 8] = b"_BHRfS_M";
/// Bytes of the checksum at the start of a superblock or tree block.
pub const CSUM_SIZE: usize = 32;

/// Item types used by the reader.
pub const INODE_ITEM: u8 = 1;
pub const INODE_REF: u8 = 12;
pub const INODE_EXTREF: u8 = 13;
/// An extended attribute (or several whose names have one hash).
pub const XATTR_ITEM: u8 = 24;
/// A range of `DIR_ITEM` keys (name hashes) the log tree holds in full.
pub const DIR_LOG_ITEM: u8 = 60;
/// A range of `DIR_INDEX` keys (indexes) the log tree holds in full.
pub const DIR_LOG_INDEX: u8 = 72;
pub const DIR_ITEM: u8 = 84;
pub const DIR_INDEX: u8 = 96;
pub const EXTENT_DATA: u8 = 108;
pub const EXTENT_CSUM: u8 = 128;
pub const ROOT_ITEM: u8 = 132;
pub const ROOT_REF: u8 = 156;
pub const DEV_ITEM: u8 = 216;
pub const CHUNK_ITEM: u8 = 228;

/// The object id of the device items of the chunk tree.
pub const DEV_ITEMS_OBJECTID: u64 = 1;

/// The tree of the top-level subvolume.
pub const FS_TREE: u64 = 5;
/// The checksum tree.
pub const CSUM_TREE: u64 = 7;
/// The object id of the root items of the log root tree (-6).
pub const TREE_LOG: u64 = u64::MAX - 5;
/// The object id of data checksum items (-10).
pub const EXTENT_CSUM_OBJECTID: u64 = u64::MAX - 9;
/// The first object id of subvolumes and inodes.
pub const FIRST_FREE: u64 = 256;
/// The last object id of subvolumes.
pub const LAST_FREE: u64 = u64::MAX - 255;
/// Trees are at most this deep (levels 0 to 7).
pub const MAX_LEVEL: u8 = 8;

/// Incompatible features (`incompat_flags`) the reader handles: mixed back
/// references, a default subvolume, mixed block groups, LZO and zstd
/// compression, big metadata blocks, extended inode references, RAID5/6,
/// skinny metadata, no holes, a metadata UUID, RAID1C3/4, zoned devices and
/// simple quotas.
const INCOMPAT_READABLE: u64 = 0x1_1FFF;
/// Names of the incompatible features the reader lacks (translated where
/// shown). Both are experimental in Linux and btrfs-progs (only built with
/// `CONFIG_BTRFS_EXPERIMENTAL` / `--enable-experimental`), so their on-disk
/// format may still change; see "Decisions" in `docs/DISK_IMAGES.md`.
const INCOMPAT_NAMES: &[(u64, &str)] = &[
    // Translators: a Btrfs on-disk feature, shown in "uses features that are
    // not supported: {features}".
    (1 << 13, n_!("extent tree v2")),
    // Translators: a Btrfs on-disk feature, shown in "uses features that are
    // not supported: {features}".
    (1 << 14, n_!("RAID stripe tree")),
];
const INCOMPAT_METADATA_UUID: u64 = 1 << 10;
/// The names of the incompatible feature bits as the specification spells
/// them (for the diagnosis).
const INCOMPAT_FLAG_NAMES: &[(u64, &str)] = &[
    (1 << 0, "mixed_backref"),
    (1 << 1, "default_subvol"),
    (1 << 2, "mixed_groups"),
    (1 << 3, "compress_lzo"),
    (1 << 4, "compress_zstd"),
    (1 << 5, "big_metadata"),
    (1 << 6, "extended_iref"),
    (1 << 7, "raid56"),
    (1 << 8, "skinny_metadata"),
    (1 << 9, "no_holes"),
    (1 << 10, "metadata_uuid"),
    (1 << 11, "raid1c34"),
    (1 << 12, "zoned"),
    (1 << 13, "extent_tree_v2"),
    (1 << 14, "raid_stripe_tree"),
    (1 << 16, "simple_quota"),
];

/// The fields of the superblock `bytes` (at least 0xC8 bytes) for the
/// diagnosis: sizes, devices, checksum type and the feature words with the
/// names of their bits.
pub fn superblock_facts(bytes: &[u8]) -> Vec<Fact> {
    if bytes.len() < 0xC8 {
        return Vec::new();
    }
    let incompat = le64(bytes, 0xBC);
    let mut names: Vec<String> = INCOMPAT_FLAG_NAMES
        .iter()
        .filter(|(bit, _)| incompat & bit != 0)
        .map(|(_, name)| (*name).to_owned())
        .collect();
    let known = INCOMPAT_FLAG_NAMES
        .iter()
        .fold(0, |all, (bit, _)| all | bit);
    if incompat & !known != 0 {
        names.push(format!("unknown 0x{:X}", incompat & !known));
    }
    let checksum = match le16(bytes, 0xC4) {
        0 => "crc32c".to_owned(),
        1 => "xxhash64".to_owned(),
        2 => "sha256".to_owned(),
        3 => "blake2b".to_owned(),
        other => format!("unknown ({other})"),
    };
    vec![
        Fact::new(n_!("Sector size"), format!("{} bytes", le32(bytes, 0x90))),
        Fact::new(n_!("Node size"), format!("{} bytes", le32(bytes, 0x94))),
        Fact::new(n_!("Devices"), le64(bytes, 0x88).to_string()),
        Fact::new(n_!("Checksum type"), checksum),
        Fact::new(
            n_!("Log tree"),
            match le64(bytes, 0x60) {
                0 => "none".to_owned(),
                root => format!("{root} (level {})", bytes[0xC8]),
            },
        ),
        Fact::new(
            n_!("Compatible features"),
            format!("0x{:X}", le64(bytes, 0xAC)),
        ),
        Fact::new(
            n_!("Read-only compatible features"),
            format!("0x{:X}", le64(bytes, 0xB4)),
        ),
        Fact::new(
            n_!("Incompatible features"),
            if names.is_empty() {
                format!("0x{incompat:X}")
            } else {
                format!("0x{incompat:X} ({})", names.join(", "))
            },
        ),
    ]
}

/// The key of a tree item: sorted by object id, then type, then offset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Key {
    pub objectid: u64,
    pub kind: u8,
    pub offset: u64,
}

impl Key {
    pub const SIZE: usize = 17;

    pub const fn new(objectid: u64, kind: u8, offset: u64) -> Self {
        Self {
            objectid,
            kind,
            offset,
        }
    }

    /// The key in the first [`Key::SIZE`] bytes of `bytes` (at least that
    /// long).
    pub fn parse(bytes: &[u8]) -> Self {
        Self {
            objectid: le64(bytes, 0),
            kind: bytes[8],
            offset: le64(bytes, 9),
        }
    }
}

/// The checked superblock.
#[derive(Clone, Debug)]
pub struct Superblock {
    /// The UUID tree blocks carry (the metadata UUID when it differs).
    pub metadata_fsid: [u8; 16],
    pub root: u64,
    pub root_level: u8,
    pub chunk_root: u64,
    pub chunk_root_level: u8,
    /// The root of the log tree: changes synced with fsync after the last
    /// commit (the file system was not cleanly unmounted).
    pub log_root: Option<TreeRoot>,
    pub sectorsize: u32,
    pub nodesize: u32,
    pub csum: CsumType,
    /// The id of the file system (the UUID devices are matched by).
    pub fsid: [u8; 16],
    /// The transaction of the last commit.
    pub generation: u64,
    /// The devices of the file system (at least one).
    pub num_devices: u64,
    /// The id of this device and its UUID.
    pub devid: u64,
    pub dev_uuid: [u8; 16],
    /// The bootstrap chunks (`sys_chunk_array`).
    pub sys_chunks: Vec<u8>,
    pub label: Option<String>,
}

/// Why a superblock copy cannot be used.
pub enum SuperblockError {
    /// Damaged: try a mirror.
    Damaged(&'static str),
    /// Valid, but the reader cannot use it (features).
    Unsupported(DiskError),
}

impl Superblock {
    /// Parses and checks the superblock copy `bytes` read at `offset`.
    pub fn parse(bytes: &[u8; SUPERBLOCK_SIZE], offset: u64) -> Result<Self, SuperblockError> {
        use SuperblockError::Damaged;
        if &bytes[0x40..0x48] != MAGIC {
            return Err(Damaged("the Btrfs superblock signature is missing"));
        }
        let csum = CsumType::from_raw(le16(bytes, 0xC4))
            .ok_or(Damaged("the Btrfs checksum type is unknown"))?;
        if !csum.verify(&bytes[..CSUM_SIZE], &bytes[CSUM_SIZE..]) {
            return Err(Damaged("the Btrfs superblock checksum does not match"));
        }
        if le64(bytes, 0x30) != offset {
            return Err(Damaged("the Btrfs superblock is not where it says it is"));
        }
        let sectorsize = le32(bytes, 0x90);
        let nodesize = le32(bytes, 0x94);
        if !sectorsize.is_power_of_two() || !(4096..=65536).contains(&sectorsize) {
            return Err(Damaged("the Btrfs sector size is invalid"));
        }
        if !nodesize.is_power_of_two()
            || !(4096..=65536).contains(&nodesize)
            || nodesize < sectorsize
        {
            return Err(Damaged("the Btrfs node size is invalid"));
        }
        let sys_size = le32(bytes, 0xA0) as usize;
        if sys_size > 2048 {
            return Err(Damaged("the Btrfs bootstrap chunk array is too large"));
        }
        let root_level = bytes[0xC6];
        let chunk_root_level = bytes[0xC7];
        let log_root_level = bytes[0xC8];
        if root_level >= MAX_LEVEL || chunk_root_level >= MAX_LEVEL {
            return Err(Damaged("a Btrfs tree is too deep"));
        }
        let incompat = le64(bytes, 0xBC);
        let unreadable = incompat & !INCOMPAT_READABLE;
        if unreadable != 0 {
            let mut names: Vec<String> = Vec::new();
            let mut items = Vec::new();
            for (bit, name) in INCOMPAT_NAMES {
                if unreadable & bit != 0 {
                    names.push(gettext(name));
                    let spec = INCOMPAT_FLAG_NAMES
                        .iter()
                        .find(|(flag, _)| flag == bit)
                        .map_or(*name, |(_, spec)| *spec);
                    items.push(Item::new(spec, format!("0x{bit:X}")));
                }
            }
            let known = INCOMPAT_NAMES.iter().fold(0, |all, (bit, _)| all | bit);
            if unreadable & !known != 0 {
                names.push(format!("0x{:X}", unreadable & !known));
                items.push(Item::new(
                    "unknown bits",
                    format!("0x{:X}", unreadable & !known),
                ));
            }
            return Err(SuperblockError::Unsupported(
                Refusal::features(
                    // Translators: {features} is a list of feature names such as
                    // "extent tree v2".
                    gettext(
                        "this Btrfs file system uses features that are not supported: {features}",
                    )
                    .fill(&[("features", &names.join(", "))]),
                    items,
                )
                .with_facts(superblock_facts(bytes))
                .into(),
            ));
        }
        let num_devices = le64(bytes, 0x88);
        if num_devices == 0 {
            return Err(Damaged("the Btrfs superblock counts no devices"));
        }
        let mut fsid = [0; 16];
        fsid.copy_from_slice(&bytes[0x20..0x30]);
        let mut metadata_fsid = fsid;
        if incompat & INCOMPAT_METADATA_UUID != 0 {
            metadata_fsid.copy_from_slice(&bytes[0x23B..0x24B]);
        }
        let label = &bytes[0x12B..0x22B];
        let label = &label[..label
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(label.len())];
        let label = String::from_utf8_lossy(label).trim().to_owned();
        Ok(Self {
            metadata_fsid,
            root: le64(bytes, 0x50),
            root_level,
            chunk_root: le64(bytes, 0x58),
            chunk_root_level,
            // A bad level is the log's damage, not the superblock's: the log
            // reader refuses it and the committed state is shown.
            log_root: (le64(bytes, 0x60) != 0).then(|| TreeRoot {
                bytenr: le64(bytes, 0x60),
                level: log_root_level,
            }),
            sectorsize,
            nodesize,
            csum,
            fsid,
            generation: le64(bytes, 0x48),
            num_devices,
            devid: le64(bytes, 0xC9),
            dev_uuid: uuid(bytes, 0xC9 + DEV_UUID),
            sys_chunks: bytes[0x32B..0x32B + sys_size].to_vec(),
            label: (!label.is_empty()).then_some(label),
        })
    }
}

/// The 16 bytes at `at` of `bytes` (long enough).
fn uuid(bytes: &[u8], at: usize) -> [u8; 16] {
    let mut out = [0; 16];
    out.copy_from_slice(&bytes[at..at + 16]);
    out
}

/// Where the UUID of a device lies in its device item.
const DEV_UUID: usize = 66;
/// Bytes of a device item.
pub const DEV_ITEM_SIZE: usize = 98;

/// A device item of the chunk tree: one device of the file system.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DevItem {
    pub devid: u64,
    pub uuid: [u8; 16],
}

impl DevItem {
    pub fn parse(bytes: &[u8]) -> Result<Self, DiskError> {
        if bytes.len() < DEV_ITEM_SIZE {
            return Err(invalid(crate::n_!("a Btrfs device item is truncated")));
        }
        Ok(Self {
            devid: le64(bytes, 0),
            uuid: uuid(bytes, DEV_UUID),
        })
    }
}

/// A chunk item: where a range of logical addresses lies on the devices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChunkItem {
    pub length: u64,
    /// Bytes of a stripe unit (RAID0 and RAID10).
    pub stripe_len: u64,
    pub kind: u64,
    /// Stripes that hold the same bytes (2 for RAID10).
    pub sub_stripes: u16,
    /// (device id, physical offset) of each stripe.
    pub stripes: Vec<(u64, u64)>,
}

/// Bytes of a chunk item before its stripes.
pub const CHUNK_SIZE: usize = 48;
pub const STRIPE_SIZE: usize = 32;

impl ChunkItem {
    /// Parses the chunk item at the start of `bytes`; returns it and its size.
    pub fn parse(bytes: &[u8]) -> Result<(Self, usize), DiskError> {
        if bytes.len() < CHUNK_SIZE {
            return Err(invalid(crate::n_!("a Btrfs chunk item is truncated")));
        }
        let count = usize::from(le16(bytes, 44));
        let size = CHUNK_SIZE + count * STRIPE_SIZE;
        if count == 0 || bytes.len() < size {
            return Err(invalid(crate::n_!(
                "a Btrfs chunk item has a bad stripe count"
            )));
        }
        let stripes = (0..count)
            .map(|index| {
                let at = CHUNK_SIZE + index * STRIPE_SIZE;
                (le64(bytes, at), le64(bytes, at + 8))
            })
            .collect();
        Ok((
            Self {
                length: le64(bytes, 0),
                stripe_len: le64(bytes, 16),
                kind: le64(bytes, 24),
                sub_stripes: le16(bytes, 46),
                stripes,
            },
            size,
        ))
    }
}

/// The root of a tree: its top block and that block's level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TreeRoot {
    pub bytenr: u64,
    pub level: u8,
}

/// A root item: a tree of the root tree (a subvolume, or a system tree).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RootItem {
    pub root: TreeRoot,
    /// The inode of the root folder of a subvolume.
    pub root_dirid: u64,
    /// References: 0 for a deleted subvolume.
    pub refs: u32,
}

impl RootItem {
    pub fn parse(bytes: &[u8]) -> Result<Self, DiskError> {
        if bytes.len() < 239 {
            return Err(invalid(crate::n_!("a Btrfs root item is truncated")));
        }
        let level = bytes[238];
        if level >= MAX_LEVEL {
            return Err(invalid(crate::n_!("a Btrfs tree is too deep")));
        }
        Ok(Self {
            root: TreeRoot {
                bytenr: le64(bytes, 176),
                level,
            },
            root_dirid: le64(bytes, 168),
            refs: le32(bytes, 216),
        })
    }
}

/// File type bits of an inode mode.
pub const S_IFMT: u32 = 0o170_000;
pub const S_IFDIR: u32 = 0o040_000;
pub const S_IFREG: u32 = 0o100_000;
pub const S_IFLNK: u32 = 0o120_000;

/// Inode flag: the data of the inode has no checksums.
pub const NODATASUM: u64 = 1;

/// What the reader uses of an inode item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Inode {
    pub size: u64,
    pub uid: u32,
    pub gid: u32,
    pub mode: u32,
    pub flags: u64,
    pub modified: Option<SystemTime>,
    /// `atime`, `ctime` and `otime` (the creation time).
    pub accessed: Option<SystemTime>,
    pub changed: Option<SystemTime>,
    pub created: Option<SystemTime>,
    /// The device number of a device file, as the kernel stores it (its
    /// internal `dev_t`: the major number above the 20 bits of the minor
    /// one); 0 when unknown (`mkfs.btrfs --rootdir` stores no number).
    pub rdev: u64,
}

impl Inode {
    pub const SIZE: usize = 160;

    pub fn parse(bytes: &[u8]) -> Result<Self, DiskError> {
        if bytes.len() < Self::SIZE {
            return Err(invalid(crate::n_!("a Btrfs inode is truncated")));
        }
        Ok(Self {
            size: le64(bytes, 16),
            uid: le32(bytes, 44),
            gid: le32(bytes, 48),
            mode: le32(bytes, 52),
            flags: le64(bytes, 64),
            accessed: time(le64(bytes, 112), le32(bytes, 120)),
            changed: time(le64(bytes, 124), le32(bytes, 132)),
            modified: time(le64(bytes, 136), le32(bytes, 144)),
            // Zero when not recorded (`mkfs.btrfs --rootdir`, old kernels).
            created: Some((le64(bytes, 148), le32(bytes, 156)))
                .filter(|&stamp| stamp != (0, 0))
                .and_then(|(seconds, nanos)| time(seconds, nanos)),
            rdev: le64(bytes, 56),
        })
    }

    pub fn file_type(&self) -> u32 {
        self.mode & S_IFMT
    }

    /// The device number of a device file, `None` when it is unknown (0) or
    /// does not fit the kernel's encoding (12 bits major, 20 bits minor).
    pub fn device(&self) -> Option<DeviceNumber> {
        if self.rdev == 0 || self.rdev > u64::from(u32::MAX) {
            return None;
        }
        let major = u32::try_from(self.rdev >> 20).ok()?;
        let minor = u32::try_from(self.rdev & 0xF_FFFF).ok()?;
        Some(DeviceNumber { major, minor })
    }
}

/// One name of an inode (an `INODE_REF` or `INODE_EXTREF` item holds one or
/// more): the folder it is in, its index there and the name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InodeRef {
    pub parent: u64,
    pub index: u64,
    pub name: Vec<u8>,
}

impl InodeRef {
    /// The names of an `INODE_REF` item of the folder `parent` (`extended`
    /// false) or of an `INODE_EXTREF` item (`extended` true: each name says
    /// its folder).
    pub fn parse_all(
        mut bytes: &[u8],
        parent: u64,
        extended: bool,
    ) -> Result<Vec<Self>, DiskError> {
        let head = if extended { 18 } else { 10 };
        let mut refs = Vec::new();
        while !bytes.is_empty() {
            if bytes.len() < head {
                return Err(invalid(crate::n_!("a Btrfs inode reference is truncated")));
            }
            let (parent, index) = if extended {
                (le64(bytes, 0), le64(bytes, 8))
            } else {
                (parent, le64(bytes, 0))
            };
            let name = usize::from(le16(bytes, head - 2));
            if name == 0 || name > MAX_NAME || bytes.len() < head + name {
                return Err(invalid(crate::n_!(
                    "a Btrfs inode reference has a bad name"
                )));
            }
            refs.push(Self {
                parent,
                index,
                name: bytes[head..head + name].to_vec(),
            });
            bytes = &bytes[head + name..];
        }
        Ok(refs)
    }
}

/// A Btrfs time (signed seconds, nanoseconds) as a [`SystemTime`].
fn time(seconds: u64, nanos: u32) -> Option<SystemTime> {
    #[allow(clippy::cast_possible_wrap)]
    let seconds = seconds as i64;
    if nanos >= 1_000_000_000 {
        return None;
    }
    let base = if seconds >= 0 {
        UNIX_EPOCH.checked_add(Duration::from_secs(seconds.unsigned_abs()))
    } else {
        UNIX_EPOCH.checked_sub(Duration::from_secs(seconds.unsigned_abs()))
    };
    base?.checked_add(Duration::from_nanos(u64::from(nanos)))
}

/// One entry of a folder (`DIR_INDEX` or `DIR_ITEM`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub location: Key,
    pub name: Vec<u8>,
}

/// Bytes of a folder entry before its name.
const DIR_ENTRY_SIZE: usize = 30;
/// Names are at most this long.
const MAX_NAME: usize = 255;

impl DirEntry {
    /// The entries of a folder item (`DIR_INDEX` items hold one, `DIR_ITEM`
    /// items one per name with the same hash).
    pub fn parse_all(mut bytes: &[u8]) -> Result<Vec<Self>, DiskError> {
        let mut entries = Vec::new();
        while !bytes.is_empty() {
            if bytes.len() < DIR_ENTRY_SIZE {
                return Err(invalid(crate::n_!("a Btrfs folder entry is truncated")));
            }
            let data = usize::from(le16(bytes, 25));
            let name = usize::from(le16(bytes, 27));
            let end = DIR_ENTRY_SIZE + name + data;
            if name == 0 || name > MAX_NAME || bytes.len() < end {
                return Err(invalid(crate::n_!("a Btrfs folder entry has a bad name")));
            }
            entries.push(Self {
                location: Key::parse(bytes),
                name: bytes[DIR_ENTRY_SIZE..DIR_ENTRY_SIZE + name].to_vec(),
            });
            bytes = &bytes[end..];
        }
        Ok(entries)
    }
}

/// Compression of a file extent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compression {
    None,
    Zlib,
    Lzo,
    Zstd,
}

/// A file extent item (`EXTENT_DATA`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Extent<'a> {
    /// Data stored in the item (`ram_bytes` long once decompressed).
    Inline {
        compression: Compression,
        ram_bytes: u64,
        data: &'a [u8],
    },
    /// Data in a disk extent; `disk_bytenr` 0 is a hole.
    Regular {
        compression: Compression,
        ram_bytes: u64,
        disk_bytenr: u64,
        disk_num_bytes: u64,
        offset: u64,
        num_bytes: u64,
    },
    /// Allocated, never written: zeros.
    Prealloc { num_bytes: u64 },
}

/// Why a file extent cannot be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtentError {
    Damaged,
    Encrypted,
    UnknownCompression,
}

impl<'a> Extent<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<Self, ExtentError> {
        if bytes.len() < 21 {
            return Err(ExtentError::Damaged);
        }
        let ram_bytes = le64(bytes, 8);
        if bytes[17] != 0 || le16(bytes, 18) != 0 {
            return Err(ExtentError::Encrypted);
        }
        let compression = match bytes[16] {
            0 => Compression::None,
            1 => Compression::Zlib,
            2 => Compression::Lzo,
            3 => Compression::Zstd,
            _ => return Err(ExtentError::UnknownCompression),
        };
        match bytes[20] {
            0 => Ok(Self::Inline {
                compression,
                ram_bytes,
                data: &bytes[21..],
            }),
            kind @ (1 | 2) => {
                if bytes.len() < 53 {
                    return Err(ExtentError::Damaged);
                }
                let num_bytes = le64(bytes, 45);
                if kind == 2 {
                    return Ok(Self::Prealloc { num_bytes });
                }
                Ok(Self::Regular {
                    compression,
                    ram_bytes,
                    disk_bytenr: le64(bytes, 21),
                    disk_num_bytes: le64(bytes, 29),
                    offset: le64(bytes, 37),
                    num_bytes,
                })
            }
            _ => Err(ExtentError::Damaged),
        }
    }

    /// The bytes of the file the extent covers.
    pub fn len(&self) -> u64 {
        match self {
            Self::Inline {
                compression: Compression::None,
                data,
                ..
            } => data.len() as u64,
            Self::Inline { ram_bytes, .. } => *ram_bytes,
            Self::Regular { num_bytes, .. } | Self::Prealloc { num_bytes } => *num_bytes,
        }
    }
}

/// A root reference (`ROOT_REF`): the folder of the parent tree a subvolume is
/// linked in.
pub fn root_ref_dirid(bytes: &[u8]) -> Option<u64> {
    (bytes.len() >= 18).then(|| le64(bytes, 0))
}

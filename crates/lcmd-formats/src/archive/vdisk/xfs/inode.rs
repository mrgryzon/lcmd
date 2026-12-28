//! XFS inodes: the core (versions 1 to 3, large extent counters, both forms
//! of times) and the two forks behind it, the data fork and the fork of the
//! extended attributes.
use std::io::{Read, Seek};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::archive::DeviceNumber;

use super::super::{DiskError, be32, be64, invalid};
use super::blocks::{Blocks, Kind};
use super::superblock::{Superblock, misplaced, verify_crc};

/// Unix file type bits of the mode.
pub(super) const S_IFMT: u16 = 0o170_000;
pub(super) const S_IFDIR: u16 = 0o040_000;
pub(super) const S_IFREG: u16 = 0o100_000;
pub(super) const S_IFLNK: u16 = 0o120_000;

/// The magic of an inode.
const MAGIC: [u8; 2] = *b"IN";
/// The bytes before the forks: versions 1 and 2, version 3.
const CORE_LEN: usize = 100;
const CORE3_LEN: usize = 176;
/// `di_flags`: the data lies on the realtime device.
const FLAG_REALTIME: u16 = 0x1;
/// `di_flags2`: times count nanoseconds; extent counters of 64 bits.
const FLAG2_BIGTIME: u64 = 0x8;
const FLAG2_NREXT64: u64 = 0x10;
/// The second 0 of times that count nanoseconds, before 1970.
const BIGTIME_EPOCH: i64 = 1 << 31;

/// How a fork keeps what it holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Format {
    /// A device number.
    Device,
    /// In the fork itself.
    Local,
    /// In blocks listed in the fork.
    Extents,
    /// In blocks listed by a B+tree whose root is the fork.
    Tree,
}

/// One fork of an inode.
#[derive(Clone, Debug)]
pub(super) struct Fork {
    pub format: Format,
    /// Extents in it (or its tree).
    pub extents: u64,
    pub bytes: Box<[u8]>,
}

/// An inode as the reader uses it.
#[derive(Clone, Debug)]
pub(super) struct Inode {
    pub number: u64,
    pub mode: u16,
    pub uid: u32,
    pub gid: u32,
    pub links: u32,
    pub size: u64,
    pub realtime: bool,
    pub data: Fork,
    pub attributes: Option<Fork>,
    pub accessed: Option<SystemTime>,
    pub modified: Option<SystemTime>,
    pub changed: Option<SystemTime>,
    pub created: Option<SystemTime>,
}

fn be16(bytes: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([bytes[at], bytes[at + 1]])
}

/// A time of an inode: signed seconds and nanoseconds, or (`bigtime`) the
/// nanoseconds since 1901.
fn time(raw: u64, bigtime: bool) -> Option<SystemTime> {
    let (seconds, nanos) = if bigtime {
        // At most 2^64 / 10^9: fits i64.
        let seconds = i64::try_from(raw / 1_000_000_000).ok()?;
        (seconds - BIGTIME_EPOCH, raw % 1_000_000_000)
    } else {
        #[allow(clippy::cast_possible_wrap, clippy::cast_possible_truncation)]
        let seconds = i64::from((raw >> 32) as u32 as i32);
        (seconds, (raw & 0xFFFF_FFFF).min(999_999_999))
    };
    let distance = Duration::from_secs(seconds.unsigned_abs());
    let base = if seconds >= 0 {
        UNIX_EPOCH.checked_add(distance)
    } else {
        UNIX_EPOCH.checked_sub(distance)
    };
    base?.checked_add(Duration::from_nanos(nanos))
}

fn damaged() -> DiskError {
    invalid(crate::n_!("an XFS inode is damaged"))
}

fn format(raw: u8) -> Result<Format, DiskError> {
    Ok(match raw {
        0 => Format::Device,
        1 => Format::Local,
        2 => Format::Extents,
        3 => Format::Tree,
        _ => return Err(damaged()),
    })
}

impl Inode {
    pub fn file_type(&self) -> u16 {
        self.mode & S_IFMT
    }

    pub fn is_dir(&self) -> bool {
        self.file_type() == S_IFDIR
    }

    /// Whether the inode is not in use (its file was deleted, or its creation
    /// is only in the log).
    pub fn is_free(&self) -> bool {
        self.mode == 0 || self.links == 0
    }

    /// The device number of a character or block device: 14 bits of the major
    /// number, 18 of the minor one.
    pub fn device(&self) -> Option<DeviceNumber> {
        if self.data.format != Format::Device || self.data.bytes.len() < 4 {
            return None;
        }
        let raw = be32(&self.data.bytes, 0);
        Some(DeviceNumber {
            major: raw >> 18,
            minor: raw & 0x3_FFFF,
        })
    }

    /// The inode `number` from its bytes `raw` (an inode long).
    fn parse(number: u64, raw: &[u8]) -> Result<Self, DiskError> {
        let version = raw[4];
        let v3 = version == 3;
        let core = if v3 { CORE3_LEN } else { CORE_LEN };
        let literal = raw.get(core..).ok_or_else(damaged)?;
        let flags2 = if v3 { be64(raw, 120) } else { 0 };
        let bigtime = flags2 & FLAG2_BIGTIME != 0;
        let (extents, attribute_extents) = if flags2 & FLAG2_NREXT64 != 0 {
            (be64(raw, 24), u64::from(be32(raw, 76)))
        } else {
            (u64::from(be32(raw, 76)), u64::from(be16(raw, 80)))
        };
        let mode = be16(raw, 2);
        let size = be64(raw, 56);
        if size > i64::MAX.unsigned_abs() {
            return Err(damaged());
        }
        // In 8-byte units; 0: no attribute fork.
        let split = usize::from(raw[82]) * 8;
        let (data, attributes) = if split == 0 {
            (literal, None)
        } else {
            let (data, attributes) = literal.split_at_checked(split).ok_or_else(damaged)?;
            if attributes.is_empty() {
                return Err(damaged());
            }
            (data, Some(attributes))
        };
        let links = if version == 1 {
            u32::from(be16(raw, 6))
        } else {
            be32(raw, 16)
        };
        // The forks of a free inode mean nothing.
        let free = mode == 0 || links == 0;
        Ok(Self {
            number,
            mode,
            uid: be32(raw, 8),
            gid: be32(raw, 12),
            links,
            size,
            realtime: be16(raw, 90) & FLAG_REALTIME != 0,
            data: Fork {
                format: if free { Format::Local } else { format(raw[5])? },
                extents,
                bytes: data.into(),
            },
            attributes: attributes
                .filter(|_| !free)
                .map(|bytes| {
                    Ok::<_, DiskError>(Fork {
                        format: format(raw[83])?,
                        extents: attribute_extents,
                        bytes: bytes.into(),
                    })
                })
                .transpose()?,
            accessed: time(be64(raw, 32), bigtime),
            modified: time(be64(raw, 40), bigtime),
            changed: time(be64(raw, 48), bigtime),
            created: if v3 {
                time(be64(raw, 144), bigtime)
            } else {
                None
            },
        })
    }
}

/// Reads the inode `number`, checking what it says of itself.
pub(super) fn read_inode<R: Read + Seek>(
    sb: &Superblock,
    blocks: &mut Blocks<R>,
    number: u64,
) -> Result<Inode, DiskError> {
    let (block, at) = sb.inode_position(number)?;
    let data = blocks.block(block, Kind::Raw, |_| Ok(()))?;
    let raw = data.get(at..at + sb.inode_size).ok_or_else(damaged)?;
    if raw[..2] != MAGIC || (raw[4] == 3) != sb.v5 || !(1..=3).contains(&raw[4]) {
        return Err(damaged());
    }
    if sb.v5 {
        let what = format!("inode {number}");
        verify_crc(raw, 100, &what, block)?;
        if be64(raw, 152) != number {
            return Err(misplaced(&what, block, "inode number"));
        }
        if raw[160..176] != sb.uuid {
            return Err(misplaced(&what, block, "UUID"));
        }
    }
    Inode::parse(number, raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_in_both_forms() {
        let at = |seconds: i64, nanos: u32| {
            let distance = Duration::from_secs(seconds.unsigned_abs());
            let base = if seconds < 0 {
                UNIX_EPOCH - distance
            } else {
                UNIX_EPOCH + distance
            };
            Some(base + Duration::from_nanos(u64::from(nanos)))
        };
        // Signed 32-bit seconds, then nanoseconds.
        assert_eq!(time(0x6593_7B66_0000_0007, false), at(0x6593_7B66, 7));
        assert_eq!(time(0xFFFF_FFFF_0000_0000, false), at(-1, 0));
        // Nanoseconds that are too many are capped.
        assert_eq!(time(0xFFFF_FFFF, false), at(0, 999_999_999));
        // Nanoseconds since 1901-12-13 (-2^31).
        assert_eq!(time(0, true), at(-(1 << 31), 0));
        assert_eq!(time((1 << 31) * 1_000_000_000 + 5, true), at(0, 5));
        // 2486-07-02, the last one.
        assert_eq!(time(u64::MAX, true), at(16_299_260_425, 709_551_615));
    }
}

//! Inodes and directory listings. An inode is found by its reference (the
//! place of its metadata block in the inode table and the offset in it), which
//! directory entries carry; its type says which fields follow the common
//! header, and extended types have more of them.
use std::time::{Duration, SystemTime};

use crate::archive::index::{DeviceNumber, SpecialFile};
use crate::n_;
use crate::vfs::ReadSeek;

use super::Shared;
use super::metadata::{Cursor, METADATA_BLOCK};
use crate::archive::vdisk::{DiskError, invalid, le16, le32, le64};

/// Longest symbolic link target read (`PATH_MAX`).
const MAX_LINK_TARGET: u32 = 4096;
/// Longest name of a directory entry.
const MAX_NAME: usize = 256;
/// Most entries that follow one directory header.
const MAX_RUN: u32 = 256;
/// A directory's size counts its `.` and `..`, which are not stored.
const DOT_ENTRIES: u32 = 3;
/// An index that points to nothing (no fragment, no extended attributes).
const NONE: u32 = u32::MAX;

fn damaged() -> DiskError {
    invalid(n_!("an inode of the SquashFS image is damaged"))
}

/// The data of a regular file.
#[derive(Clone, Debug)]
pub struct FileData {
    /// Where its first block lies.
    pub start: u64,
    pub size: u64,
    /// The fragment block holding its tail and the offset in it.
    pub fragment: Option<(u32, u32)>,
    /// Where the list of its block sizes starts, and how many there are.
    pub list: Cursor,
    pub blocks: u64,
}

/// Where the listing of a folder starts.
#[derive(Clone, Copy, Debug)]
pub struct DirData {
    block: u32,
    offset: u16,
    /// Bytes of the listing.
    size: u32,
}

#[derive(Clone, Debug)]
pub enum InodeKind {
    Dir(DirData),
    File(FileData),
    Symlink(String),
    Special(SpecialFile),
}

#[derive(Clone, Debug)]
pub struct Inode {
    /// The file type and permission bits.
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub modified: SystemTime,
    pub kind: InodeKind,
    /// Its entry in the table of extended attributes.
    pub xattrs: Option<u32>,
}

/// The device number `rdev` as Linux encodes it in 32 bits.
fn device(rdev: u32) -> DeviceNumber {
    DeviceNumber {
        major: (rdev & 0xF_FF00) >> 8,
        minor: (rdev & 0xFF) | ((rdev >> 12) & 0xF_FF00),
    }
}

impl Shared {
    /// The inode `reference` points to.
    pub fn inode(&self, image: &mut dyn ReadSeek, reference: u64) -> Result<Inode, DiskError> {
        let sb = &self.sb;
        let offset = usize::from(u16::try_from(reference & 0xFFFF).unwrap_or(u16::MAX));
        let at = (reference >> 16)
            .checked_add(sb.inode_table)
            .ok_or_else(damaged)?;
        if offset >= METADATA_BLOCK {
            return Err(damaged());
        }
        let metadata = &self.metadata;
        let mut cursor = metadata.cursor(image, at, offset, sb.directory_table)?;
        let header: [u8; 16] = cursor.take(metadata, image)?;
        let kind = le16(&header, 0);
        if !(1..=14).contains(&kind) {
            return Err(damaged());
        }
        let extended = kind > 7;
        let base = if extended { kind - 7 } else { kind };
        let owner = |index: u16| {
            self.ids
                .get(usize::from(index))
                .copied()
                .ok_or_else(|| invalid(n_!("the SquashFS owner table is damaged")))
        };
        let uid = owner(le16(&header, 4))?;
        let gid = owner(le16(&header, 6))?;
        let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(u64::from(le32(&header, 8)));
        let mut xattrs = NONE;
        let (file_type, kind) = match base {
            1 => {
                let dir = if extended {
                    let fields: [u8; 24] = cursor.take(metadata, image)?;
                    xattrs = le32(&fields, 20);
                    DirData {
                        size: le32(&fields, 4),
                        block: le32(&fields, 8),
                        offset: le16(&fields, 18),
                    }
                } else {
                    let fields: [u8; 16] = cursor.take(metadata, image)?;
                    DirData {
                        block: le32(&fields, 0),
                        size: u32::from(le16(&fields, 8)),
                        offset: le16(&fields, 10),
                    }
                };
                let dir = DirData {
                    size: dir.size.saturating_sub(DOT_ENTRIES),
                    ..dir
                };
                (0o040_000, InodeKind::Dir(dir))
            }
            2 => {
                let (start, size, fragment, offset);
                if extended {
                    let fields: [u8; 40] = cursor.take(metadata, image)?;
                    start = le64(&fields, 0);
                    size = le64(&fields, 8);
                    fragment = le32(&fields, 28);
                    offset = le32(&fields, 32);
                    xattrs = le32(&fields, 36);
                } else {
                    let fields: [u8; 16] = cursor.take(metadata, image)?;
                    start = u64::from(le32(&fields, 0));
                    fragment = le32(&fields, 4);
                    offset = le32(&fields, 8);
                    size = u64::from(le32(&fields, 12));
                }
                (
                    0o100_000,
                    InodeKind::File(self.file_data(start, size, fragment, offset, &cursor)?),
                )
            }
            3 => {
                let fields: [u8; 8] = cursor.take(metadata, image)?;
                let size = le32(&fields, 4);
                if size > MAX_LINK_TARGET {
                    return Err(invalid(n_!("a symbolic link target is too long")));
                }
                // At most MAX_LINK_TARGET.
                let mut target = vec![0; usize::try_from(size).unwrap_or(0)];
                cursor.read(metadata, image, &mut target)?;
                if extended {
                    xattrs = le32(&cursor.take::<4>(metadata, image)?, 0);
                }
                let target = String::from_utf8_lossy(&target).into_owned();
                (0o120_000, InodeKind::Symlink(target))
            }
            4 | 5 => {
                let fields: [u8; 8] = cursor.take(metadata, image)?;
                if extended {
                    xattrs = le32(&cursor.take::<4>(metadata, image)?, 0);
                }
                let device = Some(device(le32(&fields, 4)));
                if base == 4 {
                    (
                        0o060_000,
                        InodeKind::Special(SpecialFile::BlockDevice(device)),
                    )
                } else {
                    (
                        0o020_000,
                        InodeKind::Special(SpecialFile::CharDevice(device)),
                    )
                }
            }
            _ => {
                let _links: [u8; 4] = cursor.take(metadata, image)?;
                if extended {
                    xattrs = le32(&cursor.take::<4>(metadata, image)?, 0);
                }
                if base == 6 {
                    (0o010_000, InodeKind::Special(SpecialFile::Fifo))
                } else {
                    (0o140_000, InodeKind::Special(SpecialFile::Socket))
                }
            }
        };
        Ok(Inode {
            mode: file_type | u32::from(le16(&header, 2) & 0o7777),
            uid,
            gid,
            modified,
            kind,
            xattrs: Some(xattrs).filter(|index| *index != NONE),
        })
    }

    /// Checks where the data of a file of `size` bytes lies; `list` is where
    /// its inode goes on with the sizes of its blocks.
    fn file_data(
        &self,
        start: u64,
        size: u64,
        fragment: u32,
        offset: u32,
        list: &Cursor,
    ) -> Result<FileData, DiskError> {
        let sb = &self.sb;
        let block_size = sb.block_size as u64;
        let (blocks, fragment) = if fragment == NONE {
            (size.div_ceil(block_size), None)
        } else {
            if fragment >= sb.fragments {
                return Err(damaged());
            }
            (size / block_size, Some((fragment, offset)))
        };
        // The list lies in the inode table, whose blocks (3 bytes at
        // least) hold at most 8 KiB each: a size that needs a longer list
        // is refused here, not after gigabytes of zeros.
        let table = sb.directory_table - sb.inode_table;
        let most = (table / 3 + 1).saturating_mul(METADATA_BLOCK as u64 / 4);
        if blocks > most || start > sb.bytes_used {
            return Err(damaged());
        }
        Ok(FileData {
            start,
            size,
            fragment,
            list: list.clone(),
            blocks,
        })
    }

    /// Reads the entries of the folder `dir` one after the other.
    pub fn listing(&self, image: &mut dyn ReadSeek, dir: DirData) -> Result<Listing, DiskError> {
        let cursor = if dir.size == 0 {
            None
        } else {
            let at = self
                .sb
                .directory_table
                .checked_add(u64::from(dir.block))
                .ok_or_else(damaged_listing)?;
            Some(
                self.metadata
                    .cursor(image, at, usize::from(dir.offset), self.sb.directory_end)?,
            )
        };
        Ok(Listing {
            cursor,
            left: dir.size,
            run: 0,
            block: 0,
        })
    }
}

fn damaged_listing() -> DiskError {
    invalid(n_!("a folder of the SquashFS image is damaged"))
}

/// The entries of a folder: runs of entries whose inodes share a metadata
/// block, each behind a header.
pub struct Listing {
    cursor: Option<Cursor>,
    /// Bytes not read yet.
    left: u32,
    /// Entries left in this run, and the metadata block of their inodes.
    run: u32,
    block: u32,
}

impl Listing {
    fn used(&mut self, bytes: u32) -> Result<(), DiskError> {
        self.left = self.left.checked_sub(bytes).ok_or_else(damaged_listing)?;
        Ok(())
    }

    /// The next entry: its name and the reference of its inode.
    pub fn next(
        &mut self,
        shared: &Shared,
        image: &mut dyn ReadSeek,
    ) -> Result<Option<(Vec<u8>, u64)>, DiskError> {
        let metadata = &shared.metadata;
        if self.run == 0 {
            if self.left == 0 {
                return Ok(None);
            }
            self.used(12)?;
            let cursor = self.cursor.as_mut().ok_or_else(damaged_listing)?;
            let header: [u8; 12] = cursor.take(metadata, image)?;
            self.run = le32(&header, 0)
                .checked_add(1)
                .filter(|run| *run <= MAX_RUN)
                .ok_or_else(damaged_listing)?;
            self.block = le32(&header, 4);
        }
        self.used(8)?;
        let cursor = self.cursor.as_mut().ok_or_else(damaged_listing)?;
        let entry: [u8; 8] = cursor.take(metadata, image)?;
        let length = usize::from(le16(&entry, 6)) + 1;
        if length > MAX_NAME {
            return Err(damaged_listing());
        }
        let mut name = vec![0; length];
        cursor.read(metadata, image, &mut name)?;
        // At most MAX_NAME.
        self.used(u32::try_from(length).unwrap_or(u32::MAX))?;
        self.run -= 1;
        if name == b"." || name == b".." || name.contains(&b'/') || name.contains(&0) {
            return Err(damaged_listing());
        }
        let reference = (u64::from(self.block) << 16) | u64::from(le16(&entry, 0));
        Ok(Some((name, reference)))
    }
}

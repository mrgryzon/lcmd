//! `SquashFS` 4.0 images, read-only, with a reader of our own (after the
//! kernel's `Documentation/filesystems/squashfs.rst` and the format as
//! `mksquashfs` writes it; no code of the kernel or squashfs-tools is used).
//! It serves both the archive format ([`super::SquashFsFormat`]: `.squashfs`
//! files, Snap packages, `AppImage` programs) and the file system driver of disk
//! images (`vdisk::squashfs_fs`).
//!
//! Opening an image checks the superblock ([`superblock`]) and reads the owner
//! numbers. Scanning walks the folders from the root: a folder's listing gives
//! the names and the places of the inodes ([`inode`]), which give everything
//! else. File data is streamed block by block ([`file`]); extended attributes
//! are read only on demand ([`xattr`]). Every compressor of `mksquashfs` is
//! read: gzip, lzma, lzo, xz (with its BCJ filters), lz4 and zstd ([`codec`]).
//! Versions 1 to 3, big-endian images and unknown compressors are refused,
//! naming them. Directory indexes and the export table only speed up what the
//! kernel does and are not needed.
//!
//! The image is hostile input:
//!
//! - offsets are checked against the image, and those of metadata against the
//!   end of their table; a chain of metadata blocks only goes forward, so it
//!   ends;
//! - a metadata block decompresses to at most 8 KiB, a data or fragment block to
//!   at most the block size (1 MiB at most), a data block to exactly the
//!   bytes of the file it stands for;
//! - at most [`METADATA_CACHE`] and [`FRAGMENT_CACHE`] bytes of decompressed
//!   blocks are kept, however many files are read at once;
//! - a folder is entered once (a second link to it is damage, so there are no
//!   loops), the depth and the number of entries are those of the
//!   [`ScanLimits`], link targets and paths are at most 4 KiB, and all of
//!   them together are bounded by the size of the image;
//! - a file whose list of blocks would not fit in the inode table is refused.
use std::collections::HashSet;
use std::io::{self, Read};
use std::sync::Arc;

use crate::n_;
use crate::vfs::{CancelToken, ReadSeek};

use super::vdisk::{
    DiskError, Extended, FileRef, ScanLimits, ScanSummary, VolumeEntry, VolumeEntryKind, VolumeFs,
    invalid, le32, read_at,
};

mod codec;
mod file;
mod inode;
pub(in crate::archive) mod lz4;
mod metadata;
mod superblock;
mod xattr;

#[cfg(test)]
mod tests;

use file::FileReader;
pub(super) use file::io_error;
use inode::{DirData, InodeKind};
use metadata::{Cache, Metadata};
use superblock::Superblock;
pub(super) use superblock::{SUPERBLOCK_LEN, facts, has_magic, is_squashfs};

/// Decompressed metadata blocks kept in memory (bytes).
const METADATA_CACHE: usize = 2 << 20;
/// Decompressed fragment blocks kept in memory (bytes): small files share
/// them, so unpacking reads each one once.
const FRAGMENT_CACHE: usize = 4 << 20;
/// Longest path of an entry (bytes), as for every archive.
const MAX_PATH_BYTES: usize = 4096;
/// Paths and link targets of a scan may take this many bytes in total besides
/// 16 times the size of the image.
const TEXT_BUDGET: u64 = 64 << 20;

/// An opened image: what every reader of it shares.
struct Shared {
    sb: Superblock,
    metadata: Metadata,
    fragments: Cache,
    /// The owner numbers inodes refer to.
    ids: Vec<u32>,
}

/// An opened `SquashFS` image.
#[derive(Clone)]
pub struct SquashFs {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for SquashFs {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SquashFs")
            .field("superblock", &self.shared.sb)
            .finish_non_exhaustive()
    }
}

/// A folder waiting to be listed.
struct Folder {
    dir: DirData,
    path: String,
    depth: usize,
}

/// Checks the superblock of the image `image` of `len` bytes.
pub(super) fn check(image: &mut dyn ReadSeek, len: u64) -> Result<(), DiskError> {
    read_superblock(image, len).map(|_| ())
}

fn read_superblock(image: &mut dyn ReadSeek, len: u64) -> Result<Superblock, DiskError> {
    let mut head = [0; SUPERBLOCK_LEN];
    if len < head.len() as u64 {
        return Err(invalid(n_!("the SquashFS superblock is missing")));
    }
    read_at(image, len, 0, &mut head)?;
    Superblock::parse(&head, len)
}

impl SquashFs {
    /// Opens the image `image`, which is `len` bytes long (with padding).
    pub fn open(image: &mut dyn ReadSeek, len: u64) -> Result<Self, DiskError> {
        let sb = read_superblock(image, len)?;
        let metadata = Metadata {
            compression: sb.compression,
            len: sb.bytes_used,
            cache: Cache::new(METADATA_CACHE),
        };
        // At most 65535 numbers, 2048 to a block.
        let mut ids = Vec::new();
        for first in (0..u32::from(sb.ids)).step_by(metadata::METADATA_BLOCK / 4) {
            let mut cursor = metadata.indexed(image, sb.id_table, first, 4)?;
            for _ in first..u32::from(sb.ids).min(first + 2048) {
                ids.push(le32(&cursor.take::<4>(&metadata, image)?, 0));
            }
        }
        let shared = Shared {
            metadata,
            fragments: Cache::new(FRAGMENT_CACHE),
            ids,
            sb,
        };
        let root = shared.inode(image, shared.sb.root_inode)?;
        if !matches!(root.kind, InodeKind::Dir(_)) {
            return Err(invalid(n_!("the SquashFS root folder is missing")));
        }
        Ok(Self {
            shared: Arc::new(shared),
        })
    }
}

impl VolumeFs for SquashFs {
    fn scan(
        &self,
        volume: &mut dyn ReadSeek,
        limits: ScanLimits,
        cancel: &CancelToken,
        visit: &mut dyn FnMut(VolumeEntry) -> Result<(), DiskError>,
    ) -> Result<ScanSummary, DiskError> {
        let shared = &*self.shared;
        let root = shared.sb.root_inode;
        let InodeKind::Dir(dir) = shared.inode(volume, root)?.kind else {
            return Err(invalid(n_!("the SquashFS root folder is missing")));
        };
        let mut entered = HashSet::from([root]);
        let mut folders = vec![Folder {
            dir,
            path: String::new(),
            depth: 0,
        }];
        let mut entries = 0_usize;
        let mut text_left = shared
            .sb
            .bytes_used
            .saturating_mul(16)
            .saturating_add(TEXT_BUDGET);
        let mut spend = |bytes: usize| {
            text_left = text_left
                .checked_sub(bytes as u64)
                .ok_or_else(|| invalid(n_!("the names of the SquashFS image are too long")))?;
            Ok::<_, DiskError>(())
        };
        while let Some(folder) = folders.pop() {
            let mut listing = shared.listing(volume, folder.dir)?;
            while let Some((name, reference)) = listing.next(shared, volume)? {
                if cancel.is_cancelled() {
                    return Err(DiskError::Cancelled);
                }
                entries += 1;
                if entries > limits.max_entries {
                    return Err(invalid(n_!("archive entry limit exceeded")));
                }
                // Names that are not UTF-8 are shown with replacement
                // characters (as those of ext volumes).
                let name = String::from_utf8_lossy(&name);
                let path = if folder.path.is_empty() {
                    name.into_owned()
                } else {
                    format!("{}/{name}", folder.path)
                };
                if path.len() > MAX_PATH_BYTES {
                    return Err(invalid(n_!("the names of the SquashFS image are too long")));
                }
                spend(path.len())?;
                let inode = shared.inode(volume, reference)?;
                let mut found = VolumeEntry::file(
                    path,
                    0,
                    FileRef {
                        offset: reference,
                        aux: 0,
                    },
                );
                found.modified = Some(inode.modified);
                found.mode = Some(inode.mode);
                found.uid = Some(u64::from(inode.uid));
                found.gid = Some(u64::from(inode.gid));
                match inode.kind {
                    InodeKind::File(file) => found.size = file.size,
                    InodeKind::Symlink(target) => {
                        spend(target.len())?;
                        found.kind = VolumeEntryKind::Symlink(target);
                    }
                    InodeKind::Special(special) => found.kind = VolumeEntryKind::Special(special),
                    InodeKind::Dir(dir) => {
                        if folder.depth >= limits.max_depth {
                            return Err(invalid(n_!("folders are nested too deeply")));
                        }
                        if !entered.insert(reference) {
                            return Err(invalid(n_!(
                                "a folder of the SquashFS image is linked more than once"
                            )));
                        }
                        found.kind = VolumeEntryKind::Dir;
                        folders.push(Folder {
                            dir,
                            path: found.path.clone(),
                            depth: folder.depth + 1,
                        });
                    }
                }
                visit(found)?;
            }
        }
        // SquashFS has no volume label.
        Ok(ScanSummary::default())
    }

    fn open_file<'a>(
        &self,
        mut volume: Box<dyn ReadSeek + Send + 'a>,
        file: FileRef,
        size: u64,
    ) -> io::Result<Box<dyn Read + Send + 'a>> {
        let inode = self
            .shared
            .inode(&mut *volume, file.offset)
            .map_err(io_error)?;
        match inode.kind {
            InodeKind::File(file) if file.size == size => {
                Ok(Box::new(FileReader::new(self.shared.clone(), volume, file)))
            }
            _ => Err(io_error(invalid(n_!(
                "an inode of the SquashFS image is damaged"
            )))),
        }
    }

    fn extended(&self, volume: &mut dyn ReadSeek, file: FileRef) -> Result<Extended, DiskError> {
        match self.shared.inode(volume, file.offset)?.xattrs {
            Some(index) => self.shared.xattrs(volume, index),
            None => Ok(Extended::default()),
        }
    }
}

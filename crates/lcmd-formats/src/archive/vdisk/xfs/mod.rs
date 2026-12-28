//! XFS volumes of disk images, read-only, with a reader of our own (after the
//! "XFS Algorithms & Data Structures" document; no code of the kernel or
//! xfsprogs is used).
//!
//! Opening a volume checks the superblock ([`superblock`]: geometry bounded
//! by the volume, its checksum, features the reader lacks refused by name),
//! looks whether the log holds changes ([`log`]), and reads the root folder.
//! A damaged primary superblock is damage: its copies are not used, as with
//! the other file systems. Scanning walks the folders from the root
//! ([`dir`]); every entry's inode ([`inode`]) gives its kind, size, mode,
//! owners, times and, for devices, the device number. File data is read
//! through extent lists or B+trees ([`map`], [`file`]); extended attributes,
//! ACLs included, only on demand ([`xattr`]).
//!
//! Supported: versions 4 and 5 (`crc`), sectors of 512 bytes to 32 KiB, blocks
//! of 512 bytes to 64 KiB, folder blocks up to 64 KiB, inodes of 256 bytes to
//! 2 KiB, `ftype`, `sparse`, `meta_uuid`, `bigtime`, `nrext64`, `exchange`,
//! `parent` (the pointers are not shown), `reflink`, `rmapbt`, `finobt`,
//! `inobtcount` and unknown read-only compatible features, `ascii-ci`, every
//! form of folders, links, forks and attributes. Refused: `needsrepair`,
//! `metadir`, `zoned`, `zone_gaps`, unknown incompatible features, versions 1
//! to 3 and folders of version 1. Files on a realtime device are listed and
//! fail with the reason. Metadata of version 5 is verified (checksum, block,
//! UUID, owner): a mismatch refuses, naming the block.
//!
//! The log is not replayed. A volume that was not cleanly unmounted shows what
//! its blocks hold, without the changes that are only in the log. Such blocks
//! need not agree with each other, so there (and where the log is on another
//! device, whose state is not known), but nowhere else, an entry
//! whose inode is unused or damaged, and a folder block that is damaged, are
//! left out instead of refusing the volume; [`FsDriver::notes`] says so.
//!
//! The volume is hostile input: every block and inode number is checked
//! against its allocation group, extent trees are bounded (levels, order of
//! the extents), folders are entered once, the records looked at are bounded
//! by the scan limits, link targets by the 1024 bytes XFS allows, attribute
//! values by [`super::filesystem::MAX_XATTR_BYTES`], and the metadata cache
//! by [`SCAN_CACHE`].
use std::collections::HashSet;
use std::io::{self, Read, Seek};
use std::sync::Arc;
use std::time::Duration;

use crate::archive::names::NameMatch;
use crate::archive::{SpecialFile, archive_traits};
use crate::i18n::gettext;
use crate::property::keys as standard_keys;
use crate::vfs::info::{FsTraits, NameRules, PermissionModel};
use crate::vfs::{CancelToken, ReadSeek};

use super::diagnosis::{Category, Fact};
use super::filesystem::{
    Extended, FileRef, FsDriver, ScanLimits, ScanSummary, VolumeEntry, VolumeEntryKind, VolumeFs,
    VolumeProbe,
};
use super::{DiskError, invalid};

mod blocks;
mod dir;
mod file;
mod inode;
mod log;
mod map;
mod superblock;
mod xattr;

use blocks::Blocks;
use dir::DirEntry;
use inode::{Format, Inode, S_IFDIR, S_IFLNK, S_IFREG, read_inode};
use log::LogState;
use map::Mapping;
use superblock::{MAGIC, Superblock, check_superblock, superblock_facts};

/// Metadata blocks a scan keeps in memory (bytes).
const SCAN_CACHE: usize = 8 << 20;
/// Metadata blocks a file reader keeps in memory (bytes).
const FILE_CACHE: usize = 1 << 20;

/// The XFS driver.
pub(super) struct XfsDriver;

/// The traits of XFS volumes: POSIX names and permissions, nanosecond times.
pub fn xfs_traits() -> FsTraits {
    let mut traits = archive_traits(PermissionModel::Posix, Duration::from_nanos(1));
    traits.names = NameRules::posix();
    traits
}

impl FsDriver for XfsDriver {
    fn id(&self) -> &'static str {
        "xfs"
    }

    fn identify(&self, probe: &mut VolumeProbe<'_>) -> io::Result<Option<&'static str>> {
        Ok(probe.head().starts_with(MAGIC).then_some("XFS"))
    }

    fn bare_volume(&self, head: &[u8], len: u64) -> bool {
        // The magic and a geometry that fits the image; a volume refused for
        // its features or a damaged checksum is still one, so that opening it
        // says why.
        matches!(
            check_superblock(head, len),
            Ok(()) | Err(DiskError::Refused(_))
        )
    }

    fn check(&self, volume: &mut dyn ReadSeek, len: u64) -> Result<(), DiskError> {
        Superblock::read(volume, len).map(|_| ())
    }

    fn facts(&self, probe: &mut VolumeProbe<'_>) -> io::Result<Vec<Fact>> {
        Ok(superblock_facts(probe.head()))
    }

    fn open(&self, volume: &mut dyn ReadSeek, len: u64) -> Result<Arc<dyn VolumeFs>, DiskError> {
        Ok(Arc::new(XfsFs::open(volume, len)?))
    }

    fn traits(&self) -> FsTraits {
        xfs_traits()
    }

    fn notes(&self, volume: &mut dyn ReadSeek, len: u64) -> Vec<String> {
        let Ok(sb) = Superblock::read(&mut *volume, len) else {
            return Vec::new();
        };
        match log::state(&sb, volume, len) {
            LogState::Clean => Vec::new(),
            LogState::Dirty => vec![gettext(
                "Not cleanly unmounted: the changes in the journal are not shown, so the newest files may be missing or incomplete",
            )],
            LogState::External => vec![gettext(
                "The journal is on another device: if the volume was not cleanly unmounted, its last changes are not shown",
            )],
        }
    }

    fn properties(&self) -> &'static [&'static str] {
        &[
            standard_keys::UNIX_MODE,
            standard_keys::UNIX_UID,
            standard_keys::UNIX_GID,
            standard_keys::CREATED,
            standard_keys::ACCESSED,
            standard_keys::UNIX_CTIME,
            crate::archive::keys::SPECIAL,
        ]
    }
}

/// An opened XFS volume: its checked superblock and the state of its log.
#[derive(Debug)]
pub struct XfsFs {
    sb: Arc<Superblock>,
    log: LogState,
    len: u64,
}

/// Whether `name` can be the name of a folder entry.
fn valid_name(name: &[u8]) -> bool {
    !name.is_empty() && name != b"." && name != b".." && !name.contains(&b'/') && !name.contains(&0)
}

/// Whether `error` says that metadata is damaged (not that reading failed,
/// was stopped or is not supported).
fn is_damage(error: &DiskError) -> bool {
    match error {
        DiskError::Invalid(_) => true,
        DiskError::Refused(refusal) => refusal.category == Category::Damaged,
        _ => false,
    }
}

/// A folder waiting to be listed.
struct Folder {
    inode: Inode,
    path: String,
    depth: usize,
}

/// One scan of a volume.
struct Scan<'a, R> {
    sb: &'a Superblock,
    /// Whether blocks may disagree, as the log was not replayed.
    dirty: bool,
    blocks: Blocks<R>,
    limits: ScanLimits,
    cancel: &'a CancelToken,
    /// Folder records and blocks looked at, and the most allowed.
    records: usize,
    max_records: usize,
}

impl<R: Read + Seek> Scan<'_, R> {
    fn count(&mut self, more: usize) -> Result<(), DiskError> {
        self.records = self.records.saturating_add(more);
        if self.records > self.max_records {
            return Err(invalid(crate::n_!("archive entry limit exceeded")));
        }
        if self.cancel.is_cancelled() {
            return Err(DiskError::Cancelled);
        }
        Ok(())
    }

    /// `result`, or `None` for damage on a volume whose log was not replayed.
    fn tolerate<T>(&self, result: Result<T, DiskError>) -> Result<Option<T>, DiskError> {
        match result {
            Ok(value) => Ok(Some(value)),
            Err(error) if self.dirty && is_damage(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// The entries of the folder `folder`.
    fn entries(&mut self, folder: &Inode) -> Result<Vec<DirEntry>, DiskError> {
        if folder.data.format == Format::Local {
            let found = self
                .tolerate(dir::parse_short(self.sb, folder))?
                .unwrap_or_default();
            self.count(found.len() + 1)?;
            return Ok(found);
        }
        let step = self.sb.dir_blocks;
        let block_bytes = step * self.sb.block_size;
        let mut found = Vec::new();
        if folder.size == 0
            || folder.size > dir::INDEX_AT
            || !folder.size.is_multiple_of(block_bytes)
        {
            self.tolerate(Err::<(), _>(dir::damaged()))?;
            return Ok(found);
        }
        let count = folder.size / self.sb.block_size;
        // At most 64 KiB.
        let mut buffer = vec![0; usize::try_from(block_bytes).unwrap_or(0)];
        let mut logical = 0;
        while logical < count {
            self.count(1)?;
            let mapped = map::map(
                self.sb,
                &mut self.blocks,
                folder.number,
                &folder.data,
                logical,
            );
            let Some(mapping) = self.tolerate(mapped)? else {
                // The map is damaged: nothing after this is found either.
                break;
            };
            // Folder blocks that were freed are holes.
            if let Mapping::Zeros { len } = mapping
                && len >= step
            {
                logical += len / step * step;
                continue;
            }
            let before = found.len();
            let read = self.folder_block(folder, logical, count == step, &mut buffer, &mut found);
            if self.tolerate(read)?.is_none() {
                found.truncate(before);
            }
            self.count(found.len() - before)?;
            logical += step;
        }
        Ok(found)
    }

    /// Reads the folder block at the block `logical` of `folder` into `buffer`
    /// and adds its entries to `found`.
    fn folder_block(
        &mut self,
        folder: &Inode,
        logical: u64,
        single: bool,
        buffer: &mut [u8],
        found: &mut Vec<DirEntry>,
    ) -> Result<(), DiskError> {
        // Its blocks need not be next to each other.
        let mut filled = 0;
        let mut first = None;
        while filled < buffer.len() {
            let at = logical + filled as u64 / self.sb.block_size;
            let mapping = map::map(self.sb, &mut self.blocks, folder.number, &folder.data, at)?;
            let Mapping::Data { block, len } = mapping else {
                return Err(dir::damaged());
            };
            let bytes = len.saturating_mul(self.sb.block_size);
            let take = usize::try_from(bytes)
                .unwrap_or(usize::MAX)
                .min(buffer.len() - filled);
            self.blocks
                .read(block, &mut buffer[filled..filled + take])?;
            filled += take;
            first.get_or_insert(block);
        }
        dir::parse_block(
            self.sb,
            buffer,
            first.unwrap_or(0),
            folder.number,
            single,
            found,
        )
    }

    /// The entry `name` of the folder at `folder_path`, whose inode is
    /// `inode`; `None` for kinds of files that do not exist.
    fn entry(&mut self, path: String, inode: &Inode) -> Result<Option<VolumeEntry>, DiskError> {
        let mut found = VolumeEntry::directory(path);
        found.modified = inode.modified;
        found.accessed = inode.accessed;
        found.changed = inode.changed;
        found.created = inode.created;
        found.mode = Some(u32::from(inode.mode));
        found.uid = Some(u64::from(inode.uid));
        found.gid = Some(u64::from(inode.gid));
        match inode.file_type() {
            S_IFDIR => {}
            S_IFREG => {
                found.kind = VolumeEntryKind::File;
                found.size = inode.size;
                found.file = FileRef {
                    offset: inode.number,
                    aux: 0,
                };
            }
            S_IFLNK => {
                let target = file::link_target(self.sb, &mut self.blocks, inode)?;
                found.kind =
                    VolumeEntryKind::Symlink(String::from_utf8_lossy(&target).into_owned());
            }
            // Devices, FIFOs and sockets: listed, they hold no data.
            kind => match SpecialFile::from_mode(u32::from(kind), inode.device()) {
                Some(special) => found.kind = VolumeEntryKind::Special(special),
                None => return Ok(None),
            },
        }
        Ok(Some(found))
    }

    /// Lists `start` and everything below it.
    fn run(
        &mut self,
        start: Folder,
        visit: &mut dyn FnMut(VolumeEntry) -> Result<(), DiskError>,
    ) -> Result<(), DiskError> {
        let mut entered = HashSet::from([start.inode.number]);
        let mut folders = vec![start];
        while let Some(folder) = folders.pop() {
            for entry in self.entries(&folder.inode)? {
                if self.cancel.is_cancelled() {
                    return Err(DiskError::Cancelled);
                }
                if entry.name == b"." || entry.name == b".." {
                    continue;
                }
                if !valid_name(&entry.name) {
                    return Err(invalid(crate::n_!(
                        "an XFS folder entry has an invalid name"
                    )));
                }
                // Names that are not UTF-8 are shown with replacement
                // characters (as those of ext volumes).
                let name = String::from_utf8_lossy(&entry.name);
                let path = if folder.path.is_empty() {
                    name.into_owned()
                } else {
                    format!("{}/{name}", folder.path)
                };
                let read = read_inode(self.sb, &mut self.blocks, entry.inode).and_then(|inode| {
                    if inode.is_free() {
                        return Err(invalid(crate::n_!(
                            "an XFS folder entry points to a deleted inode"
                        )));
                    }
                    let found = self.entry(path, &inode)?;
                    Ok((inode, found))
                });
                let Some((inode, Some(found))) = self.tolerate(read)? else {
                    continue;
                };
                if inode.is_dir() {
                    if folder.depth >= self.limits.max_depth {
                        return Err(invalid(crate::n_!("folders are nested too deeply")));
                    }
                    if !entered.insert(inode.number) {
                        // Without the log a renamed folder may be in both
                        // places.
                        self.tolerate(Err::<(), _>(invalid(crate::n_!(
                            "an XFS folder is linked more than once"
                        ))))?;
                        continue;
                    }
                    folders.push(Folder {
                        inode,
                        path: found.path.clone(),
                        depth: folder.depth + 1,
                    });
                }
                visit(found)?;
            }
        }
        Ok(())
    }
}

impl XfsFs {
    /// Opens the XFS file system of `volume` (`len` bytes).
    pub fn open(volume: &mut dyn ReadSeek, len: u64) -> Result<Self, DiskError> {
        let sb = Superblock::read(&mut *volume, len)?;
        let log = log::state(&sb, &mut *volume, len);
        let fs = Self {
            sb: Arc::new(sb),
            log,
            len,
        };
        fs.root(&mut fs.blocks(volume, FILE_CACHE))?;
        Ok(fs)
    }

    fn blocks<R: Read + Seek>(&self, volume: R, cache: usize) -> Blocks<R> {
        Blocks::new(volume, self.len, self.sb.block_size, cache)
    }

    fn root<R: Read + Seek>(&self, blocks: &mut Blocks<R>) -> Result<Inode, DiskError> {
        let root = read_inode(&self.sb, blocks, self.sb.root)?;
        if root.is_free() || !root.is_dir() {
            return Err(invalid(crate::n_!("the XFS root folder is missing")));
        }
        Ok(root)
    }

    /// The regular file `file` (a reference from a scan).
    fn file_inode<R: Read + Seek>(
        &self,
        blocks: &mut Blocks<R>,
        file: FileRef,
    ) -> Result<Inode, DiskError> {
        let bad = || invalid(crate::n_!("bad disk image member"));
        if file.aux != 0 {
            return Err(bad());
        }
        let inode = read_inode(&self.sb, blocks, file.offset)?;
        if inode.is_free() || inode.file_type() != S_IFREG {
            return Err(bad());
        }
        Ok(inode)
    }
}

impl VolumeFs for XfsFs {
    fn scan(
        &self,
        volume: &mut dyn ReadSeek,
        limits: ScanLimits,
        cancel: &CancelToken,
        visit: &mut dyn FnMut(VolumeEntry) -> Result<(), DiskError>,
    ) -> Result<ScanSummary, DiskError> {
        let mut blocks = self.blocks(volume, SCAN_CACHE);
        let root = self.root(&mut blocks)?;
        let mut scan = Scan {
            sb: &self.sb,
            dirty: self.log != LogState::Clean,
            blocks,
            limits,
            cancel,
            records: 0,
            max_records: limits.max_entries.saturating_mul(2).saturating_add(16),
        };
        scan.run(
            Folder {
                inode: root,
                path: String::new(),
                depth: 0,
            },
            visit,
        )?;
        Ok(ScanSummary {
            label: self.sb.label.clone(),
        })
    }

    fn name_match(&self) -> Option<NameMatch> {
        self.sb.ascii_ci.then_some(NameMatch::Ascii)
    }

    fn open_file<'a>(
        &self,
        volume: Box<dyn ReadSeek + Send + 'a>,
        file: FileRef,
        size: u64,
    ) -> io::Result<Box<dyn Read + Send + 'a>> {
        if size == 0 {
            return Ok(Box::new(io::empty()));
        }
        let mut blocks = self.blocks(volume, FILE_CACHE);
        let inode = self.file_inode(&mut blocks, file).map_err(file::io_error)?;
        if inode.realtime {
            // Unpack and Test skip such files and report them.
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                gettext("the data of this file is on the realtime device of the XFS volume"),
            ));
        }
        Ok(Box::new(file::FileReader::new(
            self.sb.clone(),
            blocks,
            inode,
        )))
    }

    fn extended(&self, volume: &mut dyn ReadSeek, file: FileRef) -> Result<Extended, DiskError> {
        let mut blocks = self.blocks(volume, FILE_CACHE);
        let inode = self.file_inode(&mut blocks, file)?;
        xattr::read(&self.sb, &mut blocks, &inode)
    }
}

#[cfg(test)]
mod tests;

//! Btrfs volumes of disk images, read-only, with a reader of our own (there is
//! no maintained pure-Rust one).
//!
//! Opening a volume reads the superblock at 64 KiB (or a mirror at 64 MiB or
//! 256 GiB inside the volume when the primary copy is damaged), checks its
//! checksum ([`checksum`]), refuses features the reader lacks, maps the
//! chunks of the bootstrap array, then the whole chunk tree ([`chunks`]:
//! SINGLE, DUP, RAID0, RAID1, RAID10, RAID1C3, RAID1C4, RAID5 and RAID6 block
//! groups), checks the devices found against its device items,
//! and finds the top-level subvolume (tree 5) in the root tree.
//!
//! A file system of several devices ([`devices`]) is opened from the volume
//! of its lowest device id in the image, with the other devices found in the
//! image and next to it ([`Devices`], [`open_devices`]); one opened from a
//! volume alone ([`BtrfsDriver`]) has only that device. Bytes on a device
//! that was not found are read from another copy where the profile keeps one,
//! or rebuilt from the parity of RAID5 and RAID6 rows ([`raid56`]); a folder
//! that cannot be read without it fails the scan, and such a file fails to
//! read, naming the missing devices. Scanning lists that subvolume from its root folder;
//! subvolumes and snapshots linked in it (a folder entry pointing to a root
//! item, with its root reference) are folders, entered like folders, listed
//! from their own trees. The default subvolume is one of them (or the top
//! level). The top level is shown at the root whatever the default subvolume
//! is. Files, folders and symbolic links are listed with their sizes,
//! modification, access, change and creation times, modes and owners;
//! devices, FIFOs and sockets are listed with their kind (they hold no data).
//! File data is read extent by extent ([`file`]); the extended attributes of
//! files (POSIX ACLs among them) are read for the properties and Unpack
//! ([`xattr`]).
//!
//! The volume is hostile input: every tree block is checked ([`tree`]),
//! every address is mapped through the chunks and checked against the volume,
//! walks keep keys strictly increasing, folders are entered once (a folder
//! reached again is refused), nesting and the items looked at are bounded by
//! the scan limits, and nothing is allocated by a declared size beyond small
//! bounds (tree blocks of at most 64 KiB, compressed extents of at most
//! 128 KiB).
//!
//! Data sectors are checked against the checksum tree ([`csum`]) as files are
//! read; a mismatch fails the read with the file's name. A file system that
//! was not cleanly unmounted after an fsync has a log tree: it is read when
//! the volume is opened and laid over the committed trees in memory, as the
//! kernel's replay would apply it ([`log`]); a damaged log is ignored as a
//! whole (the committed state is shown) and [`BtrfsFs::notes`] says so.
use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Seek};
use std::sync::Arc;
use std::time::Duration;

use crate::archive::{SpecialFile, archive_traits};
use crate::property::keys as standard_keys;
use crate::vfs::info::{FsTraits, NameRules, PermissionModel};
use crate::vfs::{CancelToken, ReadSeek};

use super::diagnosis::{Category, Fact, Item, Refusal};
use super::filesystem::{
    Extended, FileRef, FsDriver, ScanLimits, ScanSummary, VolumeEntry, VolumeEntryKind, VolumeFs,
    VolumeProbe, VolumeReader,
};
use super::{DEEP_AT, DEEP_BYTES, DiskError, invalid};

pub(super) mod checksum;
mod chunks;
mod csum;
pub mod devices;
mod file;
mod format;
mod log;
mod raid56;
mod tree;
mod xattr;

use chunks::{ChunkMap, DeviceSize};
use csum::Csums;
use devices::{DeviceReader, Layout};
pub use devices::{Devices, assemble, find_devices};
use format::{
    CSUM_TREE, ChunkItem, Compression, DEV_ITEM, DEV_ITEMS_OBJECTID, DIR_INDEX, DIR_ITEM, DevItem,
    DirEntry, EXTENT_DATA, Extent, FIRST_FREE, FS_TREE, INODE_ITEM, Inode, Key, LAST_FREE, MAGIC,
    NODATASUM, ROOT_ITEM, ROOT_REF, RootItem, S_IFDIR, S_IFLNK, S_IFREG, SUPERBLOCK_OFFSETS,
    SUPERBLOCK_SIZE, Superblock, SuperblockError, TreeRoot, superblock_facts,
};
use log::{LogOverlay, TreeLog};
use tree::{Geometry, TreeReader};

use crate::i18n::{Fill, gettext};

/// Tree blocks a scan keeps in memory (bytes).
const SCAN_CACHE: usize = 8 << 20;
/// Tree blocks a file reader keeps in memory (bytes).
const FILE_CACHE: usize = 1 << 20;
/// Items of the chunk tree looked at, at most.
const MAX_CHUNK_ITEMS: usize = 1 << 18;
/// Longest symbolic link target read.
const MAX_LINK_TARGET: u64 = 4096;
/// The inode of the placeholder folder a snapshot shows for a subvolume that
/// was nested in its source.
const EMPTY_SUBVOL_DIR: u64 = 2;

/// The Btrfs driver.
pub(super) struct BtrfsDriver;

/// The traits of Btrfs volumes: POSIX names and permissions, nanosecond times.
pub fn btrfs_traits() -> FsTraits {
    let mut traits = archive_traits(PermissionModel::Posix, Duration::from_nanos(1));
    traits.names = NameRules::posix();
    traits
}

impl FsDriver for BtrfsDriver {
    fn id(&self) -> &'static str {
        "btrfs"
    }

    fn identify(&self, probe: &mut VolumeProbe<'_>) -> io::Result<Option<&'static str>> {
        let mut start = [0; DEEP_BYTES];
        let found = probe.read_at(DEEP_AT, &mut start)? && signature(&start, probe.len());
        Ok(found.then_some("Btrfs"))
    }

    fn bare_volume_deep(&self, deep: &[u8], len: u64) -> bool {
        signature(deep, len)
    }

    fn open(&self, volume: &mut dyn ReadSeek, len: u64) -> Result<Arc<dyn VolumeFs>, DiskError> {
        Ok(Arc::new(BtrfsFs::open(volume, len)?))
    }

    fn check(&self, volume: &mut dyn ReadSeek, len: u64) -> Result<(), DiskError> {
        superblock(volume, len).map(|_| ())
    }

    fn facts(&self, probe: &mut VolumeProbe<'_>) -> io::Result<Vec<Fact>> {
        let mut bytes = [0; SUPERBLOCK_SIZE];
        Ok(if probe.read_at(SUPERBLOCK_OFFSETS[0], &mut bytes)? {
            superblock_facts(&bytes)
        } else {
            Vec::new()
        })
    }

    fn traits(&self) -> FsTraits {
        btrfs_traits()
    }

    fn notes(&self, volume: &mut dyn ReadSeek, len: u64) -> Vec<String> {
        // Only a volume with a log tree has anything to say.
        match superblock(volume, len) {
            Ok(superblock) if superblock.log_root.is_some() => BtrfsFs::open(volume, len)
                .map(|fs| fs.notes())
                .unwrap_or_default(),
            _ => Vec::new(),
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

const _: () = assert!(DEEP_AT == SUPERBLOCK_OFFSETS[0]);

/// Whether `start` (the first [`DEEP_BYTES`] bytes of the primary superblock
/// of a volume of `len` bytes) looks like a Btrfs superblock: the magic, the
/// superblock's own address, and room for the superblock in the volume.
fn signature(start: &[u8], len: u64) -> bool {
    start.len() >= DEEP_BYTES
        && &start[0x40..0x48] == MAGIC
        && start[0x30..0x38] == SUPERBLOCK_OFFSETS[0].to_le_bytes()
        && len >= SUPERBLOCK_OFFSETS[0] + SUPERBLOCK_SIZE as u64
}

/// What became of the log tree of a volume.
#[derive(Clone, Debug, PartialEq, Eq)]
enum LogState {
    /// There is none.
    None,
    /// It is laid over the committed trees.
    Replayed,
    /// It is damaged (the reason) and ignored.
    Ignored(String),
}

/// An opened Btrfs volume: its geometry, devices, chunks and top-level
/// subvolume.
#[derive(Debug)]
pub struct BtrfsFs {
    geometry: Geometry,
    /// How its devices are reached from the reader it is given.
    layout: Layout,
    chunks: Arc<ChunkMap>,
    root_tree: TreeRoot,
    top: RootItem,
    /// The checksum tree, if any.
    csum_root: Option<TreeRoot>,
    /// The log tree, when it is replayed.
    log: Option<Arc<LogOverlay>>,
    log_state: LogState,
    label: Option<String>,
}

/// The checked superblock: the primary copy, or the first good mirror inside
/// the volume.
fn superblock(volume: &mut dyn ReadSeek, len: u64) -> Result<Superblock, DiskError> {
    let mut first = None;
    for offset in SUPERBLOCK_OFFSETS {
        if offset
            .checked_add(SUPERBLOCK_SIZE as u64)
            .is_none_or(|end| end > len)
        {
            break;
        }
        let mut bytes = [0; SUPERBLOCK_SIZE];
        volume.seek(io::SeekFrom::Start(offset))?;
        volume.read_exact(&mut bytes)?;
        match Superblock::parse(&bytes, offset) {
            Ok(superblock) => return Ok(superblock),
            Err(SuperblockError::Unsupported(error)) => return Err(error),
            Err(SuperblockError::Damaged(reason)) => {
                first.get_or_insert(reason);
            }
        }
    }
    Err(invalid(
        first.unwrap_or("the Btrfs superblock lies outside the volume"),
    ))
}

/// Opens the Btrfs file system whose devices are `devices`, reading `disk`
/// (the bytes below the region of the volume they were found for).
pub fn open_devices(
    disk: &mut dyn ReadSeek,
    devices: &Arc<Devices>,
) -> Result<Arc<dyn VolumeFs>, DiskError> {
    Ok(Arc::new(BtrfsFs::open_devices(disk, devices)?))
}

/// Checks the device item `item` of the chunk tree against the devices of
/// `layout` (the volume opened is the device `own`, with its UUID): a device
/// found must be the one the file system lists.
fn check_device(layout: &Layout, own: (u64, [u8; 16]), item: &[u8]) -> Result<(), DiskError> {
    let listed = DevItem::parse(item)?;
    let found = match layout {
        Layout::Single { .. } => (listed.devid == own.0).then_some(own.1),
        Layout::Several(devices) => devices.get(listed.devid).map(|device| device.uuid),
    };
    match found {
        Some(uuid) if uuid != listed.uuid => Err(Refusal {
            category: Category::Damaged,
            // Translators: {devid} is the number of a device (a disk or
            // partition) of a Btrfs file system.
            message: gettext(
                "the device found as device {devid} is not the one this Btrfs file system lists",
            )
            .fill(&[("devid", &listed.devid)]),
            items: vec![Item::new("devid", listed.devid.to_string())],
            facts: Vec::new(),
        }
        .into()),
        _ => Ok(()),
    }
}

impl BtrfsFs {
    /// Opens the Btrfs file system of `volume` (`len` bytes): its other
    /// devices, if it has any, are missing.
    pub fn open(volume: &mut dyn ReadSeek, len: u64) -> Result<Self, DiskError> {
        let superblock = superblock(volume, len)?;
        let layout = Layout::Single {
            devid: superblock.devid,
            len,
        };
        Self::open_with(volume, &superblock, layout)
    }

    /// Opens the file system whose devices are `devices`, reading `disk`.
    pub fn open_devices(
        disk: &mut dyn ReadSeek,
        devices: &Arc<Devices>,
    ) -> Result<Self, DiskError> {
        let region = devices.primary_region().ok_or(invalid(crate::n_!(
            "a Btrfs file system has no device in this image"
        )))?;
        let superblock = superblock(&mut VolumeReader::new(&mut *disk, region), region.len)?;
        if superblock.fsid != devices.fsid || superblock.devid != devices.primary {
            return Err(invalid(crate::n_!(
                "a Btrfs device changed after the disk image was opened"
            )));
        }
        Self::open_with(disk, &superblock, Layout::Several(devices.clone()))
    }

    /// Opens the file system of `superblock`, its devices read from `volume`
    /// as `layout` says.
    fn open_with(
        volume: &mut dyn ReadSeek,
        superblock: &Superblock,
        layout: Layout,
    ) -> Result<Self, DiskError> {
        let geometry = Geometry {
            nodesize: superblock.nodesize,
            sectorsize: superblock.sectorsize,
            csum: superblock.csum,
            fsid: superblock.metadata_fsid,
        };
        // What chunks may say about devices: the size of those found;
        // others are missing, or are not devices at all in a file system of
        // one device.
        let sizes = layout.clone();
        let single = superblock.num_devices == 1;
        let device = move |devid: u64| match sizes.size(devid) {
            Some(size) => Ok(DeviceSize::Known(size)),
            None if single => Err(invalid(crate::n_!("a Btrfs chunk lies on another device"))),
            None => Ok(DeviceSize::Missing),
        };
        // The bootstrap chunks, then the chunk tree they hold.
        let mut bootstrap = ChunkMap::new(superblock.sectorsize);
        let mut array = superblock.sys_chunks.as_slice();
        while !array.is_empty() {
            if array.len() < Key::SIZE {
                return Err(invalid(crate::n_!(
                    "the Btrfs bootstrap chunk array is damaged"
                )));
            }
            let key = Key::parse(array);
            if key.kind != format::CHUNK_ITEM {
                return Err(invalid(crate::n_!(
                    "the Btrfs bootstrap chunk array is damaged"
                )));
            }
            let (item, size) = ChunkItem::parse(&array[Key::SIZE..])?;
            bootstrap.insert(key.offset, &item, &device)?;
            array = &array[Key::SIZE + size..];
        }
        let mut reader = TreeReader::new(
            DeviceReader::new(&mut *volume, layout.clone()),
            geometry,
            Arc::new(bootstrap.clone()),
            SCAN_CACHE,
        );
        let chunk_root = TreeRoot {
            bytenr: superblock.chunk_root,
            level: superblock.chunk_root_level,
        };
        let mut cursor = reader.seek(chunk_root, Key::new(0, 0, 0))?;
        let mut chunks = bootstrap;
        let mut looked_at = 0_usize;
        while let Some(item) = cursor.next(&mut reader)? {
            looked_at += 1;
            if looked_at > MAX_CHUNK_ITEMS {
                return Err(invalid(crate::n_!(
                    "the Btrfs file system has too many chunks"
                )));
            }
            if item.key.kind == format::CHUNK_ITEM {
                let (chunk, _) = ChunkItem::parse(item.data())?;
                chunks.insert(item.key.offset, &chunk, &device)?;
            } else if item.key.kind == DEV_ITEM && item.key.objectid == DEV_ITEMS_OBJECTID {
                check_device(
                    &layout,
                    (superblock.devid, superblock.dev_uuid),
                    item.data(),
                )?;
            }
        }
        drop(reader);
        let chunks = Arc::new(chunks);
        let mut reader = TreeReader::new(
            DeviceReader::new(&mut *volume, layout.clone()),
            geometry,
            chunks.clone(),
            SCAN_CACHE,
        );
        let root_tree = TreeRoot {
            bytenr: superblock.root,
            level: superblock.root_level,
        };
        let top = root_item(&mut reader, root_tree, FS_TREE)?.ok_or(invalid(crate::n_!(
            "the Btrfs top-level subvolume is missing"
        )))?;
        // Its root block must be readable.
        reader.node(top.root.bytenr, Some(top.root.level))?;
        let csum_root = root_item(&mut reader, root_tree, CSUM_TREE)?.map(|item| item.root);
        let (log, log_state) = match superblock.log_root {
            None => (None, LogState::None),
            Some(log_root) => {
                let committed = |reader: &mut TreeReader<&mut dyn ReadSeek>, tree: u64| {
                    if tree == FS_TREE {
                        return Ok(Some(top.root));
                    }
                    Ok(root_item(reader, root_tree, tree)?
                        .filter(|item| item.refs > 0)
                        .map(|item| item.root))
                };
                match log::read(&mut reader, log_root, superblock.csum.size(), committed) {
                    Ok(overlay) => (Some(Arc::new(overlay)), LogState::Replayed),
                    Err(error) => (None, LogState::Ignored(error.to_string())),
                }
            }
        };
        Ok(Self {
            geometry,
            layout,
            chunks,
            root_tree,
            top,
            csum_root,
            log,
            log_state,
            label: superblock.label.clone(),
        })
    }

    /// What a preview says about the volume (translated): whether its log
    /// tree was replayed or ignored.
    pub fn notes(&self) -> Vec<String> {
        match &self.log_state {
            LogState::None => Vec::new(),
            LogState::Replayed => vec![gettext(
                "Not cleanly unmounted: the changes in the log tree are shown",
            )],
            LogState::Ignored(reason) => vec![
                // Translators: {reason} says what is wrong with the log tree
                // (in English).
                gettext(
                    "Not cleanly unmounted: the log tree is damaged and was ignored ({reason}); the state of the last commit is shown",
                )
                .fill(&[("reason", reason)]),
            ],
        }
    }

    /// What the log says about the subvolume `tree`, if it is replayed.
    fn tree_log(&self, tree: u64) -> Option<&TreeLog> {
        self.log.as_ref()?.trees.get(&tree)
    }

    /// A reader of the trees of the file system, its devices read from
    /// `volume` (the volume, or for several devices the disk below them).
    fn reader<R: Read + Seek>(&self, volume: R, cache: usize) -> TreeReader<R> {
        TreeReader::new(
            DeviceReader::new(volume, self.layout.clone()),
            self.geometry,
            self.chunks.clone(),
            cache,
        )
    }
}

/// The root item of the tree `id` in the root tree, if any.
fn root_item<R: Read + Seek>(
    reader: &mut TreeReader<R>,
    root_tree: TreeRoot,
    id: u64,
) -> Result<Option<RootItem>, DiskError> {
    reader
        .first_of(root_tree, Key::new(id, ROOT_ITEM, 0))?
        .map(|item| RootItem::parse(item.data()))
        .transpose()
}

/// A folder waiting to be listed.
struct Folder {
    /// The tree (subvolume) and inode of the folder.
    tree: u64,
    root: TreeRoot,
    inode: u64,
    path: String,
    depth: usize,
}

/// One scan of a volume.
struct Scan<'a, 'v> {
    fs: &'a BtrfsFs,
    reader: TreeReader<&'v mut dyn ReadSeek>,
    limits: ScanLimits,
    cancel: &'a CancelToken,
    /// Folder entries looked at, and the most allowed.
    records: usize,
    max_records: usize,
    /// Folders listed or waiting, by tree and inode.
    entered: HashSet<(u64, u64)>,
    /// Subvolume roots looked up.
    subvolumes: HashMap<u64, Option<RootItem>>,
}

impl Scan<'_, '_> {
    /// The committed items of the kind `kind` of the folder `inode` of
    /// `root`: (key offset, entry).
    fn committed_entries(
        &mut self,
        root: TreeRoot,
        inode: u64,
        kind: u8,
    ) -> Result<Vec<(u64, DirEntry)>, DiskError> {
        let mut entries = Vec::new();
        let mut cursor = self.reader.seek(root, Key::new(inode, kind, 0))?;
        while let Some(item) = cursor.next(&mut self.reader)? {
            if item.key.objectid != inode || item.key.kind != kind {
                break;
            }
            if self.cancel.is_cancelled() {
                return Err(DiskError::Cancelled);
            }
            let found = DirEntry::parse_all(item.data())?;
            self.records += found.len().max(1);
            if self.records > self.max_records {
                return Err(invalid(crate::n_!("archive entry limit exceeded")));
            }
            entries.extend(found.into_iter().map(|entry| (item.key.offset, entry)));
        }
        Ok(entries)
    }

    /// The entries of the folder `inode` of the subvolume `tree` (`root`):
    /// its `DIR_INDEX` items, or its `DIR_ITEM` items when it has none, with
    /// the log laid over them.
    fn entries(
        &mut self,
        tree: u64,
        root: TreeRoot,
        inode: u64,
    ) -> Result<Vec<DirEntry>, DiskError> {
        let fs = self.fs;
        let log = fs.tree_log(tree).and_then(|log| log.dirs.get(&inode));
        let committed = self.committed_entries(root, inode, DIR_INDEX)?;
        if !committed.is_empty() || log.is_some_and(log::DirLog::has_index) {
            return Ok(match log {
                Some(log) => log.merge(DIR_INDEX, committed),
                None => committed.into_iter().map(|(_, entry)| entry).collect(),
            });
        }
        let committed = self.committed_entries(root, inode, DIR_ITEM)?;
        Ok(match log {
            Some(log) => log.merge(DIR_ITEM, committed),
            None => committed.into_iter().map(|(_, entry)| entry).collect(),
        })
    }

    fn inode(&mut self, tree: u64, root: TreeRoot, inode: u64) -> Result<Inode, DiskError> {
        if let Some(found) = self
            .fs
            .tree_log(tree)
            .and_then(|log| log.inodes.get(&inode))
        {
            return Ok(*found);
        }
        let item = self
            .reader
            .lookup(root, Key::new(inode, INODE_ITEM, 0))?
            .ok_or(invalid(crate::n_!(
                "a Btrfs folder entry points to a missing inode"
            )))?;
        Inode::parse(item.data())
    }

    /// The root item of the subvolume `id`, if it exists and is not deleted.
    fn subvolume(&mut self, id: u64) -> Result<Option<RootItem>, DiskError> {
        if let Some(found) = self.subvolumes.get(&id) {
            return Ok(*found);
        }
        let found =
            root_item(&mut self.reader, self.fs.root_tree, id)?.filter(|item| item.refs > 0);
        self.subvolumes.insert(id, found);
        Ok(found)
    }

    /// Whether the subvolume `child` is linked in the folder `folder` of the
    /// tree `parent` (its root reference says so).
    fn linked(&mut self, parent: u64, child: u64, folder: u64) -> Result<bool, DiskError> {
        Ok(self
            .reader
            .lookup(self.fs.root_tree, Key::new(parent, ROOT_REF, child))?
            .and_then(|item| format::root_ref_dirid(item.data()))
            == Some(folder))
    }

    /// The target of the symbolic link `inode` (`size` bytes) of the
    /// subvolume `tree` (`root`).
    fn link_target(
        &mut self,
        tree: u64,
        root: TreeRoot,
        inode: u64,
        size: u64,
    ) -> Result<String, DiskError> {
        if size > MAX_LINK_TARGET {
            return Err(invalid(crate::n_!("a symbolic link target is too long")));
        }
        let logged = self
            .fs
            .tree_log(tree)
            .and_then(|log| log.extents.get(&inode))
            .and_then(|extents| extents.first().filter(|extent| extent.start == 0))
            .map(|extent| extent.item.to_vec());
        let item = match logged {
            Some(item) => item,
            None => self
                .reader
                .lookup(root, Key::new(inode, EXTENT_DATA, 0))?
                .ok_or(invalid(crate::n_!("a Btrfs symbolic link has no target")))?
                .data()
                .to_vec(),
        };
        let Ok(Extent::Inline {
            compression,
            ram_bytes,
            data,
        }) = Extent::parse(&item)
        else {
            return Err(invalid(crate::n_!(
                "a Btrfs symbolic link target is damaged"
            )));
        };
        let target = if compression == Compression::None {
            data.to_vec()
        } else {
            file::decompress(compression, data, ram_bytes, self.fs.geometry.sectorsize)
                .map_err(|_| invalid(crate::n_!("a Btrfs symbolic link target is damaged")))?
        };
        // At most MAX_LINK_TARGET (checked above).
        let size = usize::try_from(size).unwrap_or(0);
        let target = &target[..target.len().min(size)];
        Ok(String::from_utf8_lossy(target).into_owned())
    }

    fn run(
        &mut self,
        visit: &mut dyn FnMut(VolumeEntry) -> Result<(), DiskError>,
    ) -> Result<(), DiskError> {
        let top = self.fs.top;
        let mut folders = vec![Folder {
            tree: FS_TREE,
            root: top.root,
            inode: top.root_dirid,
            path: String::new(),
            depth: 0,
        }];
        self.entered.insert((FS_TREE, top.root_dirid));
        while let Some(folder) = folders.pop() {
            for entry in self.entries(folder.tree, folder.root, folder.inode)? {
                if self.cancel.is_cancelled() {
                    return Err(DiskError::Cancelled);
                }
                if entry.name == b"."
                    || entry.name == b".."
                    || entry.name.contains(&b'/')
                    || entry.name.contains(&0)
                {
                    return Err(invalid(crate::n_!(
                        "a Btrfs folder entry has an invalid name"
                    )));
                }
                // Names that are not UTF-8 are shown with replacement
                // characters.
                let name = String::from_utf8_lossy(&entry.name);
                let path = if folder.path.is_empty() {
                    name.into_owned()
                } else {
                    format!("{}/{name}", folder.path)
                };
                let (tree, root, inode_number) = match entry.location.kind {
                    INODE_ITEM => (folder.tree, folder.root, entry.location.objectid),
                    ROOT_ITEM => {
                        let id = entry.location.objectid;
                        if !(FIRST_FREE..=LAST_FREE).contains(&id) {
                            return Err(invalid(crate::n_!(
                                "a Btrfs folder entry points to an invalid subvolume"
                            )));
                        }
                        let subvolume = match self.subvolume(id)? {
                            Some(subvolume) if self.linked(folder.tree, id, folder.inode)? => {
                                subvolume
                            }
                            // Deleted, or (in a snapshot) a subvolume that was
                            // nested in the source: an empty folder.
                            _ => {
                                let mut found = VolumeEntry::directory(path);
                                found.mode = Some(S_IFDIR | 0o755);
                                visit(found)?;
                                continue;
                            }
                        };
                        (id, subvolume.root, subvolume.root_dirid)
                    }
                    _ => return Err(invalid(crate::n_!("a Btrfs folder entry is damaged"))),
                };
                if inode_number == EMPTY_SUBVOL_DIR && entry.location.kind == INODE_ITEM {
                    let mut found = VolumeEntry::directory(path);
                    found.mode = Some(S_IFDIR | 0o755);
                    visit(found)?;
                    continue;
                }
                let inode = self.inode(tree, root, inode_number)?;
                let mut found = VolumeEntry::directory(path);
                found.modified = inode.modified;
                found.accessed = inode.accessed;
                found.changed = inode.changed;
                found.created = inode.created;
                found.mode = Some(inode.mode);
                found.uid = Some(u64::from(inode.uid));
                found.gid = Some(u64::from(inode.gid));
                match inode.file_type() {
                    S_IFDIR => {
                        if folder.depth >= self.limits.max_depth {
                            return Err(invalid(crate::n_!("folders are nested too deeply")));
                        }
                        if !self.entered.insert((tree, inode_number)) {
                            return Err(invalid(crate::n_!(
                                "a Btrfs folder is linked more than once"
                            )));
                        }
                        folders.push(Folder {
                            tree,
                            root,
                            inode: inode_number,
                            path: found.path.clone(),
                            depth: folder.depth + 1,
                        });
                    }
                    S_IFREG => {
                        found.kind = VolumeEntryKind::File;
                        found.size = inode.size;
                        found.file = FileRef {
                            offset: inode_number,
                            aux: tree,
                        };
                    }
                    S_IFLNK => {
                        let target = self.link_target(tree, root, inode_number, inode.size)?;
                        found.kind = VolumeEntryKind::Symlink(target);
                    }
                    // Devices, FIFOs and sockets: listed, they hold no data.
                    // Other file types (none exist) are left out.
                    kind => match SpecialFile::from_mode(kind, inode.device()) {
                        Some(special) => found.kind = VolumeEntryKind::Special(special),
                        None => continue,
                    },
                }
                visit(found)?;
            }
        }
        Ok(())
    }
}

impl VolumeFs for BtrfsFs {
    fn scan(
        &self,
        volume: &mut dyn ReadSeek,
        limits: ScanLimits,
        cancel: &CancelToken,
        visit: &mut dyn FnMut(VolumeEntry) -> Result<(), DiskError>,
    ) -> Result<ScanSummary, DiskError> {
        let mut scan = Scan {
            fs: self,
            reader: self.reader(volume, SCAN_CACHE),
            limits,
            cancel,
            records: 0,
            max_records: limits.max_entries.saturating_mul(2).saturating_add(16),
            entered: HashSet::new(),
            subvolumes: HashMap::new(),
        };
        scan.run(visit)?;
        Ok(ScanSummary {
            label: self.label.clone(),
        })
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
        let mut reader = self.reader(volume, FILE_CACHE);
        let (root, inode) = self.file_inode(&mut reader, file).map_err(open_error)?;
        let root = root
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad disk image member"))?;
        let log = self.tree_log(file.aux);
        let csums = inode
            .is_none_or(|inode| inode.flags & NODATASUM == 0)
            .then(|| {
                Csums::new(
                    self.csum_root,
                    self.log
                        .as_ref()
                        .map_or_else(|| Arc::from([]), |log| log.csums.clone()),
                    self.geometry.csum,
                    self.geometry.sectorsize,
                )
            });
        let extras = file::FileExtras {
            logged: log.and_then(|log| log.extents.get(&file.offset)).cloned(),
            csums,
            name: log.and_then(|log| log.names.get(&file.offset)).cloned(),
        };
        Ok(Box::new(file::FileReader::new(
            reader,
            root.root,
            file.offset,
            size,
            extras,
        )))
    }

    fn extended(&self, volume: &mut dyn ReadSeek, file: FileRef) -> Result<Extended, DiskError> {
        let mut reader = self.reader(volume, FILE_CACHE);
        let (root, inode) = self.file_inode(&mut reader, file)?;
        let (Some(root), Some(inode)) = (root, inode) else {
            return Err(invalid(crate::n_!("bad disk image member")));
        };
        if inode.file_type() != S_IFREG {
            return Err(invalid(crate::n_!("bad disk image member")));
        }
        xattr::read(&mut reader, root.root, file.offset, self.tree_log(file.aux))
    }
}

impl BtrfsFs {
    /// The root of the subvolume of the file `file` (a reference from a
    /// scan; `None` when the subvolume is gone) and its inode, laid over by
    /// the log (`None` when it has no inode item).
    fn file_inode<R: Read + Seek>(
        &self,
        reader: &mut TreeReader<R>,
        file: FileRef,
    ) -> Result<(Option<RootItem>, Option<Inode>), DiskError> {
        let root = if file.aux == FS_TREE {
            Some(self.top)
        } else {
            root_item(reader, self.root_tree, file.aux)?
        };
        let Some(root) = root else {
            return Ok((None, None));
        };
        let logged = self
            .tree_log(file.aux)
            .and_then(|log| log.inodes.get(&file.offset));
        let inode = match logged {
            Some(inode) => Some(*inode),
            None => reader
                .lookup(root.root, Key::new(file.offset, INODE_ITEM, 0))?
                .map(|item| Inode::parse(item.data()))
                .transpose()?,
        };
        Ok((Some(root), inode))
    }
}

fn open_error(error: DiskError) -> io::Error {
    match error {
        DiskError::Io(error) => error,
        other => io::Error::new(io::ErrorKind::InvalidData, other.to_string()),
    }
}

#[cfg(test)]
mod tests;

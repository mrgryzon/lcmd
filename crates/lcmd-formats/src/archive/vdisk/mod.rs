//! A bounded, read-only reader for virtual hard disk images, in three layers,
//! two of them plug-in points:
//!
//! 1. the container ([`Container`], registered in [`CONTAINERS`]): raw disk
//!    images, VHD (fixed and dynamic), VDI (normal and fixed), QCOW2, VHDX
//!    (fixed and dynamic) and VMDK (sparse, streamOptimized, flat and split)
//!    images, read as a virtual block device ([`DiskReader`]: the logical
//!    bytes of the disk, laid out by the container's [`BlockMap`]:
//!    unallocated ranges read as zeros, ranges of image files, compressed
//!    chunks);
//! 2. the partition table ([`partition`]): MBR with extended partitions, GPT;
//!    a disk without one (or holding a bare volume a driver claims,
//!    [`FsDriver::bare_volume`]) is a single volume;
//! 3. the file systems in the partitions ([`FsDriver`], registered in
//!    [`FILE_SYSTEMS`]): FAT12/16/32 through the reader of [`super::fat`],
//!    exFAT through the reader of [`super::exfat`], Btrfs through [`btrfs`],
//!    NTFS through its own reader (`ntfs`, driver `ntfs_fs`), `SquashFS` through
//!    the reader of [`super::squashfs`], XFS through [`xfs`];
//!    other file systems are recognised and named ([`Recognised`]) but cannot
//!    be browsed.
//!
//! Between the partition and its file system lie up to [`MAX_LAYERS`] volume
//! layers ([`volume_manager`]): encrypted volumes ([`crypt`]) and the logical
//! volumes of volume groups ([`VolumeManager`], registered in
//! [`VOLUME_MANAGERS`]: LVM2 in [`lvm`]). A partition holding a member of a
//! group lists the group's logical volumes, each one a volume of its own.
//!
//! Adding a container or a file system is one new file in this folder and one
//! registration line: see [`container`] and [`filesystem`]. Opening a disk
//! ([`DiskImage::open`]) reads the container's headers and block table, the
//! partition table and the first bytes of every partition (to name its file
//! system); file systems are opened and scanned only when a partition is
//! entered (`DiskFormat` defers each partition folder of the archive index).
//!
//! The image is hostile input. Every offset, length and block number read from
//! it is checked against the image size with checked arithmetic before it is
//! used: block tables must lie inside the image and outside its headers, and so
//! must every block they point to; partitions must not overlap, and those that
//! end past the disk are never read; extended partition chains may not loop.
//! Nothing is allocated by a declared size: block tables are read only as far
//! as the disk needs them, at most [`MAX_BLOCKS`] entries and never more than
//! the image holds, compressed chunks decode to at most
//! [`device::MAX_CHUNK_BYTES`], and the disk's data is read on demand, so
//! opening a huge sparse image reads only its headers, its block table and the
//! first bytes of its partitions.
//!
//! Test fixtures made with real tools (`qemu-img`, `mkfs.*`) live in
//! `crates/lcmd-formats/tests/fixtures/vdisk/` (see its README).
use std::borrow::Cow;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;

use crate::i18n::{Fill, gettext};
use crate::vfs::ReadSeek;

use super::fat::Region;

mod append;
mod btrfs;
pub mod container;
pub mod crypt;
pub mod describe;
pub mod device;
pub mod diagnosis;
mod exfat_fs;
mod ext;
mod fat_fs;
pub mod filesystem;
pub mod lvm;
mod ntfs;
mod ntfs_fs;
pub mod parent;
mod parity;
pub mod partition;
mod qcow2;
mod qcow2_rebuild;
mod qcow2_write;
pub mod readahead;
pub mod snapshot;
pub mod split;
mod squashfs_fs;
mod vdi;
mod vdi_crypt;
mod vhd;
mod vhdx;
mod vhdx_log;
mod vmdk;
mod vmdk_esx;
mod vmdk_extent_write;
mod vmdk_stream_write;
mod vmdk_write;
pub mod volume_manager;
mod xfs;

pub use btrfs::{Devices as BtrfsDevices, btrfs_traits, find_devices as find_btrfs_devices};
pub use container::{
    Container, ContainerInput, ContainerKind, ContainerProbe, SiblingFiles, Siblings,
};
pub use describe::{ContainerInfo, container_info};
pub use device::{
    Backing, BlockMap, ChainEntry, Chunk, Codec, Disk, DiskReader, DiskWriter, Extent, FileAccess,
    HiddenEncryption, Identity, ImageFile, ImageFiles, LinearMap, NoParent, ParentBytes,
    ParentDisk, ParentImage, ParentLink, PartitionDevice, SNAPSHOT_WRITE_MESSAGE, SharedDisk,
    SplitMap, WRITE_UNSUPPORTED_MESSAGE, WritableMap, WriteSupport,
};
pub use diagnosis::{
    Category, Evidence, Fact, ImageFacts, Item, ParentProblem, PartitionFacts, Probed, Refusal,
    Scope, SplitProblem, VolumeDiagnosis, diagnose, diagnose_image, encryption_facts, hex,
    image_facts,
};
pub use exfat_fs::exfat_traits;
pub use ext::{acl_text, ext_traits, xattr_text};
pub use fat_fs::{FatFs, fat_traits};
pub use filesystem::{
    Extended, FileRef, FileSystem, FsDriver, IDENTIFY_BYTES, MAX_STREAMS, MAX_XATTR_BYTES,
    NamedStream, Recognised, ScanLimits, ScanSummary, VolumeDevice, VolumeEntry, VolumeEntryKind,
    VolumeFs, VolumeProbe, VolumeReader, VolumeWriter, Xattr,
};
pub use partition::{Partition, PartitionType, Scheme, Table};
pub use snapshot::{InternalSnapshot, InternalSnapshots};
pub use squashfs_fs::{SQUASHFS_WRITE_MESSAGE, squashfs_properties, squashfs_traits};
pub use vhdx::LOG_MESSAGE;
pub use vmdk::{DEVICE_MESSAGE, ESX_EXTENT_MESSAGE, ESX_WRITE_MESSAGE, SPLIT_IN_ARCHIVE_MESSAGE};
pub use vmdk_esx::JOURNAL_MESSAGE as SESPARSE_JOURNAL_MESSAGE;
pub use volume_manager::{
    Group, Layer, LogicalFacts, MAX_LAYERS, MappedReader, RegionMap, VolumeManager, layered,
    layered_send,
};
pub use xfs::xfs_traits;

/// The containers, in probing order (raw disks last: an MBR is the weakest
/// signature).
pub static CONTAINERS: &[ContainerKind] = &[
    ContainerKind::VDI,
    qcow2::QCOW2,
    ContainerKind::VHD,
    ContainerKind::VHDX,
    ContainerKind::VMDK,
    ContainerKind::RAW,
];

/// The file systems that can be browsed, asked in this order before the
/// [`Recognised`] signatures.
pub static FILE_SYSTEMS: &[&dyn FsDriver] = &[
    &fat_fs::FatDriver,
    &ext::ExtDriver,
    &exfat_fs::ExFatDriver,
    &btrfs::BtrfsDriver,
    &ntfs_fs::NtfsDriver,
    &squashfs_fs::SquashFsDriver,
    &xfs::XfsDriver,
];

/// The volume managers, asked in this order after the encryption formats and
/// before the file systems.
pub static VOLUME_MANAGERS: &[&dyn VolumeManager] = &[&lvm::LVM2];

/// Bytes at the start of an image [`probe`] looks at: the boot sector, the
/// GPT header, the first four sectors (where an LVM2 label may lie) and the
/// ext superblock (bytes 1024 to 2047).
pub const HEAD_BYTES: usize = 2048;
/// Where the bytes [`probe_with`] also looks at lie: the superblock of Btrfs
/// (64 KiB into the volume).
pub const DEEP_AT: u64 = 0x1_0000;
/// How many of them (up to the Btrfs magic at 0x40).
pub const DEEP_BYTES: usize = 0x48;
/// Bytes at the end of an image [`probe`] looks at (the footer of fixed VHDs).
pub const TAIL_BYTES: usize = vhd::FOOTER;
/// Most entries of a block table (VHD, VDI): 64 MiB of table, disks of 32 TiB
/// with the default VHD block size.
pub const MAX_BLOCKS: u64 = 1 << 24;
/// Chunks in which block tables are read.
const TABLE_CHUNK: usize = 64 * 1024;

/// Whether `lowercase_name` ends with the suffix of a container after a
/// non-empty stem (`.img`, `.raw`, `.vhd`, `.vdi`).
pub fn has_disk_suffix(lowercase_name: &str) -> bool {
    CONTAINERS
        .iter()
        .any(|kind| has_suffix_of(*kind, lowercase_name))
}

fn has_suffix_of(kind: ContainerKind, lowercase_name: &str) -> bool {
    kind.container()
        .suffixes()
        .iter()
        .any(|suffix| lowercase_name.len() > suffix.len() && lowercase_name.ends_with(suffix))
}

/// Whether the last bytes of an image named `lowercase_name` inside another
/// archive should be read for [`probe`]: it has the suffix of a container that
/// [`Container::needs_tail`] (VHD).
pub fn wants_tail(lowercase_name: &str) -> bool {
    CONTAINERS
        .iter()
        .any(|kind| kind.container().needs_tail() && has_suffix_of(*kind, lowercase_name))
}

/// Why reading a disk image failed.
#[derive(Debug, thiserror::Error)]
pub enum DiskError {
    #[error("{0}")]
    Io(#[from] io::Error),
    /// The image is malformed, unsupported or exceeds a limit; the text says how
    /// (some texts are marked for translation: translate with `gettext`).
    #[error("{}", crate::i18n::gettext(.0))]
    Invalid(Cow<'static, str>),
    /// The image or file system uses something the reader does not support;
    /// the text says what (translated, or marked for translation).
    #[error("{}", crate::i18n::gettext(.0))]
    Unsupported(Cow<'static, str>),
    /// A refusal with what the reader knows of it: the category, the blocking
    /// items with their raw values and the fields it read ([`Refusal`]).
    #[error("{}", .0.message)]
    Refused(Box<Refusal>),
    #[error("{}", crate::i18n::gettext("disk image reading cancelled"))]
    Cancelled,
}

pub(super) fn invalid(reason: &'static str) -> DiskError {
    DiskError::Invalid(Cow::Borrowed(reason))
}

pub(super) fn le16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

pub(super) fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

pub(super) fn le64(bytes: &[u8], at: usize) -> u64 {
    let mut raw = [0; 8];
    raw.copy_from_slice(&bytes[at..at + 8]);
    u64::from_le_bytes(raw)
}

pub(super) fn be32(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

pub(super) fn be64(bytes: &[u8], at: usize) -> u64 {
    let mut raw = [0; 8];
    raw.copy_from_slice(&bytes[at..at + 8]);
    u64::from_be_bytes(raw)
}

/// Reads `buffer.len()` bytes at `offset` of something `len` bytes long, refusing
/// reads that would end past `len`.
pub(super) fn read_at<R: Read + Seek + ?Sized>(
    reader: &mut R,
    len: u64,
    offset: u64,
    buffer: &mut [u8],
) -> Result<(), DiskError> {
    if offset
        .checked_add(buffer.len() as u64)
        .is_none_or(|end| end > len)
    {
        return Err(invalid(crate::n_!(
            "disk image data lies outside the image"
        )));
    }
    reader.seek(SeekFrom::Start(offset))?;
    reader.read_exact(buffer)?;
    Ok(())
}

/// The kind of disk image whose first bytes are `head` (up to [`HEAD_BYTES`]),
/// whose last bytes are `tail` (up to [`TAIL_BYTES`]) and that is `len` bytes
/// long: the first of [`CONTAINERS`] whose probe accepts it (a VDI header, a
/// VHD footer at the end or its copy at the start of a dynamic disk, else an
/// MBR with at least one valid partition entry: a raw disk, also the
/// protective MBR of GPT disks).
pub fn probe(head: &[u8], tail: &[u8], len: u64) -> Option<ContainerKind> {
    probe_with(head, tail, &[], len)
}

/// [`probe`] that also sees the [`DEEP_BYTES`] bytes at [`DEEP_AT`] (`deep`,
/// empty when they were not read): bare volumes of file systems whose
/// signature lies there ([`FsDriver::bare_volume_deep`]: Btrfs).
pub fn probe_with(head: &[u8], tail: &[u8], deep: &[u8], len: u64) -> Option<ContainerKind> {
    let probe = ContainerProbe {
        head,
        tail,
        deep,
        len,
    };
    CONTAINERS
        .iter()
        .copied()
        .find(|kind| kind.container().probe(&probe))
}

fn fill<R: Read + ?Sized>(file: &mut R, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match file.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

/// [`probe`] for the local file at `path`. Reads its first 2 KiB, its last
/// 512 bytes and the [`DEEP_BYTES`] bytes at [`DEEP_AT`]. The first part of a
/// split raw image counts with the size of all its parts
/// ([`split::probe_len`]).
pub fn probe_file(path: &Path) -> Option<ContainerKind> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    probe_reader(&mut file, len, split::probe_len(path, len))
}

/// [`probe_file`] for any image `reader` of `len` bytes, read from its start
/// (`disk_len`: the size of the disk the image is part of, see
/// [`split::probe_len`]; `len` for a single file).
pub fn probe_reader<R: Read + Seek>(
    file: &mut R,
    len: u64,
    disk_len: u64,
) -> Option<ContainerKind> {
    let mut head = [0; HEAD_BYTES];
    let head_len = fill(file, &mut head).ok()?;
    let mut tail = [0; TAIL_BYTES];
    let mut tail_len = 0;
    if len >= TAIL_BYTES as u64 {
        file.seek(SeekFrom::Start(len - TAIL_BYTES as u64)).ok()?;
        tail_len = fill(file, &mut tail).ok()?;
    }
    let mut deep = [0; DEEP_BYTES];
    let mut deep_len = 0;
    if len >= DEEP_AT + DEEP_BYTES as u64 {
        file.seek(SeekFrom::Start(DEEP_AT)).ok()?;
        deep_len = fill(file, &mut deep).ok()?;
    }
    probe_with(
        &head[..head_len],
        &tail[..tail_len],
        &deep[..deep_len],
        disk_len,
    )
}

/// The disk in the image `reader` of `len` bytes, a `kind` image.
pub fn open_disk<R: Read + Seek>(
    reader: &mut R,
    len: u64,
    kind: ContainerKind,
) -> Result<Disk, DiskError> {
    open_disk_with(reader, len, kind, None)
}

/// [`open_disk`] for an image whose data may lie in files next to it.
pub fn open_disk_with<R: Read + Seek>(
    reader: &mut R,
    len: u64,
    kind: ContainerKind,
    siblings: Option<&Siblings>,
) -> Result<Disk, DiskError> {
    kind.container().open(&mut ContainerInput {
        image: reader,
        len,
        siblings,
    })
}

/// What [`read_block_table`] reads and checks.
pub(super) struct BlockTable<'a> {
    pub image_len: u64,
    /// Block data must end here (the start of a trailing footer).
    pub data_end: u64,
    pub disk_size: u64,
    pub block_bytes: u64,
    pub table_at: u64,
    pub declared_entries: u32,
    pub big_endian: bool,
    /// Block `n` with entry `e` starts at `base + e * stride` …
    pub base: u64,
    pub stride: u64,
    /// … preceded by `lead` bytes that belong to it (the sector bitmap).
    pub lead: u64,
    /// Ranges (offset, length) of the image headers.
    pub metadata: &'a [(u64, u64)],
    /// Entry values of blocks without data.
    pub unallocated: &'a [u32],
}

fn overlaps(a: (u64, u64), b: (u64, u64)) -> bool {
    a.0 < b.1 && b.0 < a.1
}

/// The block table described by `table`, as far as the disk needs it: entries of
/// blocks without data become [`device::UNALLOCATED`]; every other entry is
/// checked to point to a block inside the image that overlaps neither the headers
/// nor the table.
pub(super) fn read_block_table<R: Read + Seek + ?Sized>(
    reader: &mut R,
    table: &BlockTable<'_>,
) -> Result<Vec<u32>, DiskError> {
    let needed = table.disk_size.div_ceil(table.block_bytes);
    let entries = needed.min(u64::from(table.declared_entries));
    if entries > MAX_BLOCKS {
        return Err(invalid(crate::n_!(
            "the disk image block table is too large"
        )));
    }
    let table_end = table
        .table_at
        .checked_add(entries * 4)
        .filter(|end| *end <= table.data_end)
        .ok_or(invalid(crate::n_!(
            "the disk image block table lies outside the image"
        )))?;
    let table_range = (table.table_at, table_end);
    let headers: Vec<(u64, u64)> = table
        .metadata
        .iter()
        .filter(|(_, len)| *len > 0)
        .map(|&(at, len)| (at, at.saturating_add(len)))
        .collect();
    if entries > 0 && headers.iter().any(|range| overlaps(*range, table_range)) {
        return Err(invalid(crate::n_!(
            "the disk image block table overlaps the image headers"
        )));
    }
    let entries = usize::try_from(entries)
        .map_err(|_| invalid(crate::n_!("the disk image block table is too large")))?;
    let mut blocks = Vec::with_capacity(entries);
    let mut chunk = vec![0; TABLE_CHUNK];
    let mut offset = table.table_at;
    while blocks.len() < entries {
        let count = (entries - blocks.len()).min(TABLE_CHUNK / 4);
        let bytes = &mut chunk[..count * 4];
        read_at(reader, table.image_len, offset, bytes)?;
        offset += bytes.len() as u64;
        for raw in bytes.as_chunks::<4>().0 {
            let raw = *raw;
            let entry = if table.big_endian {
                u32::from_be_bytes(raw)
            } else {
                u32::from_le_bytes(raw)
            };
            let index = blocks.len() as u64;
            if table.unallocated.contains(&entry) {
                blocks.push(device::UNALLOCATED);
                continue;
            }
            let block_len = table
                .block_bytes
                .min(table.disk_size - index * table.block_bytes);
            let data = table
                .stride
                .checked_mul(u64::from(entry))
                .and_then(|offset| offset.checked_add(table.base));
            let range = data.and_then(|data| {
                Some((data.checked_sub(table.lead)?, data.checked_add(block_len)?))
            });
            let Some(range) = range.filter(|(_, end)| *end <= table.data_end) else {
                return Err(invalid(crate::n_!(
                    "a disk image block lies outside the image"
                )));
            };
            if overlaps(range, table_range) || headers.iter().any(|h| overlaps(*h, range)) {
                return Err(invalid(crate::n_!(
                    "a disk image block overlaps the image headers"
                )));
            }
            blocks.push(entry);
        }
    }
    Ok(blocks)
}

/// Whether an image whose first bytes are `head`, whose bytes at [`DEEP_AT`]
/// are `deep` (empty when not read) and that is `len` bytes long is a bare
/// volume of one of `drivers` ([`FsDriver::bare_volume`],
/// [`FsDriver::bare_volume_deep`]).
pub fn is_bare_volume(
    head: &[u8],
    deep: &[u8],
    len: u64,
    drivers: &[&'static dyn FsDriver],
) -> bool {
    drivers
        .iter()
        .any(|driver| driver.bare_volume(head, len) || driver.bare_volume_deep(deep, len))
        || crypt::is_bare_volume(head, len)
        || lvm::is_lvm(head)
}

/// Why a volume with this file system cannot be browsed (translated), or `None`
/// when a driver browses it.
pub fn refusal(file_system: &FileSystem) -> Option<String> {
    match file_system {
        FileSystem::Readable { .. } | FileSystem::Encrypted { .. } | FileSystem::Group { .. } => {
            None
        }
        FileSystem::Recognised(Recognised::Swap) => Some(gettext("swap partitions hold no files")),
        FileSystem::Recognised(Recognised::Luks | Recognised::BitLocker) => {
            Some(gettext("encrypted partitions are not supported"))
        }
        FileSystem::Unknown => Some(gettext(
            "the file system of this partition is not recognized",
        )),
        FileSystem::Recognised(other) => Some(
            // Translators: {file_system} is a file system name such as ext4 or NTFS.
            gettext("{file_system} partitions are not supported yet")
                .fill(&[("file_system", &other.name())]),
        ),
    }
}

/// The file system in `region` of `disk`, by the [`FILE_SYSTEMS`] drivers,
/// then the [`Recognised`] signatures.
pub fn identify<R: Read + Seek + ?Sized>(
    disk: &mut R,
    region: Region,
) -> Result<FileSystem, DiskError> {
    identify_with(disk, region, FILE_SYSTEMS)
}

/// [`identify`] with the drivers `drivers`.
pub fn identify_with<R: Read + Seek + ?Sized>(
    disk: &mut R,
    region: Region,
    drivers: &[&'static dyn FsDriver],
) -> Result<FileSystem, DiskError> {
    let len = usize::try_from(region.len.min(IDENTIFY_BYTES as u64)).unwrap_or(IDENTIFY_BYTES);
    let mut head = vec![0; len];
    let mut volume = VolumeReader::new(disk, region);
    volume.read_exact(&mut head)?;
    let mut probe = VolumeProbe::new(&head, region.len, &mut volume);
    // Encryption first: a BitLocker To Go volume starts with the boot sector
    // of a FAT32 volume (the "discovery volume" readers for Windows show).
    if let Some((format, name)) = crypt::identify(&mut probe)? {
        return Ok(FileSystem::Encrypted { format, name });
    }
    for manager in VOLUME_MANAGERS {
        if manager.identify(&mut probe) {
            return Ok(FileSystem::Group {
                manager: *manager,
                name: manager.name(),
            });
        }
    }
    for driver in drivers {
        if let Some(name) = driver.identify(&mut probe)? {
            return Ok(FileSystem::Readable {
                driver: *driver,
                name,
            });
        }
    }
    Ok(Recognised::identify(&mut probe)?.map_or(FileSystem::Unknown, FileSystem::Recognised))
}

/// A folder of an opened disk: a partition, the whole disk when it has no
/// partition table, or a logical volume of a volume group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Volume {
    /// The folder name (unique among the volumes; empty for the whole disk;
    /// for a logical volume, relative to its group's folder).
    pub folder: String,
    pub partition: Option<Partition>,
    /// Where the volume lies in its layers (on the disk without layers).
    pub region: Region,
    pub file_system: FileSystem,
    /// Why the volume cannot be browsed (translated), if it cannot.
    pub unreadable: Option<String>,
    /// The layers the volume lies in, over the logical disk (none for a
    /// partition; a logical volume's map).
    pub layers: Vec<Layer>,
    /// For a member of a volume group: the group, assembled from every
    /// member on the disk.
    pub group: Option<Arc<Group>>,
    /// What refused the volume, with its items, when a reader said more than
    /// `unreadable` (a group missing members, an unsupported segment type).
    pub refusal: Option<Box<Refusal>>,
    /// For a logical volume: what it is.
    pub logical: Option<Arc<LogicalFacts>>,
    /// For a Btrfs volume whose file system spans several devices (listed
    /// under this one): the devices found ([`btrfs::assemble`],
    /// [`find_btrfs_devices`]). The file system reads the bytes below the
    /// region ([`Volume::fs_layers`]).
    pub devices: Option<Arc<BtrfsDevices>>,
}

impl Volume {
    /// The encryption format of this volume, if it is an encrypted volume
    /// that can be unlocked.
    pub fn encryption(&self) -> Option<&'static dyn crypt::EncryptedVolume> {
        match (&self.unreadable, self.file_system) {
            (None, FileSystem::Encrypted { format, .. }) => Some(format),
            _ => None,
        }
    }

    /// The driver to browse this volume with, if it can be browsed.
    pub fn driver(&self) -> Option<&'static dyn FsDriver> {
        match &self.unreadable {
            None => self.file_system.driver(),
            Some(_) => None,
        }
    }

    /// The bytes of this volume, read from `disk` (the logical disk)
    /// through its layers.
    pub fn reader<'a, R: Read + Seek + 'a>(&self, disk: R) -> VolumeReader<Box<dyn ReadSeek + 'a>> {
        VolumeReader::new(layered(disk, &self.layers).0, self.region)
    }

    /// [`Volume::reader`] that can be sent to another thread (to
    /// [`VolumeFs::open_file`]).
    pub fn reader_send<'a, R: Read + Seek + Send + 'a>(
        &self,
        disk: R,
    ) -> VolumeReader<Box<dyn ReadSeek + Send + 'a>> {
        VolumeReader::new(layered_send(disk, &self.layers).0, self.region)
    }

    /// The layers the file system of this volume reads through: its layers
    /// and its region, or only its layers for a file system that spans
    /// devices in other regions ([`Volume::devices`]).
    pub fn fs_layers(&self) -> Vec<Layer> {
        let mut layers = self.layers.clone();
        if self.devices.is_none() {
            layers.push(Layer::Region(self.region));
        }
        layers
    }

    /// Opens the file system of this volume, if it can be browsed.
    pub fn open_fs<R: Read + Seek>(
        &self,
        disk: &mut R,
    ) -> Result<Option<Arc<dyn VolumeFs>>, DiskError> {
        let Some(driver) = self.driver() else {
            return Ok(None);
        };
        let (mut bytes, len) = layered(&mut *disk, &self.fs_layers());
        self.open_fs_on(driver, &mut *bytes, len).map(Some)
    }

    /// Opens the file system of this volume with `driver` from `bytes`, the
    /// bytes of [`Volume::fs_layers`] (`len` long).
    pub fn open_fs_on(
        &self,
        driver: &dyn FsDriver,
        bytes: &mut dyn ReadSeek,
        len: u64,
    ) -> Result<Arc<dyn VolumeFs>, DiskError> {
        match &self.devices {
            Some(devices) => btrfs::open_devices(bytes, devices),
            None => driver.open(bytes, len),
        }
    }

    /// The partition type, for display: its well-known name (translated) and
    /// its identifier.
    pub fn type_text(&self) -> Option<String> {
        let kind = self.partition.as_ref()?.kind;
        Some(match kind.known_name() {
            Some(name) => format!("{} ({})", gettext(name), kind.id()),
            None => kind.id(),
        })
    }

    /// The file system name, for display (translated): "encrypted (LUKS2)"
    /// for an encrypted volume (never unlocked for this).
    pub fn file_system_text(&self) -> String {
        if let FileSystem::Encrypted { name, .. } = self.file_system {
            // Translators: the file system of a locked partition; {format} is
            // an encryption format such as LUKS2 or BitLocker.
            return gettext("encrypted ({format})").fill(&[("format", &name)]);
        }
        if let (FileSystem::Group { name, .. }, Some(group)) = (self.file_system, &self.group) {
            // Translators: the file system of a partition that is a member of
            // a volume group; {manager} is a volume manager such as LVM2,
            // {group} the name of the group.
            return gettext("{manager} ({group})")
                .fill(&[("manager", &name), ("group", &group.name)]);
        }
        self.file_system
            .name()
            .map_or_else(|| gettext("Unknown"), gettext)
    }
}

/// An opened disk: its layout, partition table and volumes (file systems
/// identified, not opened).
#[derive(Clone, Debug)]
pub struct DiskImage {
    pub kind: ContainerKind,
    pub disk: Disk,
    /// `None` for a disk without a partition table.
    pub scheme: Option<Scheme>,
    /// The partitions in table order, or the whole disk.
    pub volumes: Vec<Volume>,
}

impl DiskImage {
    /// Opens the `kind` image `image` of `len` bytes: its container, partition
    /// table and the file system of every partition (identified from its
    /// first bytes). Returns the image and the reader of its disk.
    pub fn open<R: Read + Seek>(
        image: R,
        len: u64,
        kind: ContainerKind,
    ) -> Result<(Self, DiskReader<R>), DiskError> {
        Self::open_with(image, len, kind, None, FILE_SYSTEMS)
    }

    /// [`DiskImage::open`] for an image whose data may lie in files next to it
    /// (`siblings`), identifying file systems with `drivers`. An encrypted
    /// image ([`Disk::lock`]) is refused ([`crypt::locked_refusal`]): open its
    /// disk with [`open_disk_with`], unlock it ([`Disk::unlocked`]) and use
    /// [`DiskImage::from_disk`].
    pub fn open_with<R: Read + Seek>(
        mut image: R,
        len: u64,
        kind: ContainerKind,
        siblings: Option<&Siblings>,
        drivers: &[&'static dyn FsDriver],
    ) -> Result<(Self, DiskReader<R>), DiskError> {
        let disk = open_disk_with(&mut image, len, kind, siblings)?;
        Self::from_disk_with(image, kind, disk, drivers, siblings)
    }

    /// The opened `kind` image `image` whose disk is `disk` (from
    /// [`open_disk_with`], unlocked if it was locked): its partition table and
    /// the file system of every partition. A locked disk is refused.
    pub fn from_disk<R: Read + Seek>(
        image: R,
        kind: ContainerKind,
        disk: Disk,
        drivers: &[&'static dyn FsDriver],
    ) -> Result<(Self, DiskReader<R>), DiskError> {
        Self::from_disk_with(image, kind, disk, drivers, None)
    }

    /// [`DiskImage::from_disk`] for a local image whose volume groups may
    /// have members in other image files of its folder (`siblings`).
    pub fn from_disk_with<R: Read + Seek>(
        image: R,
        kind: ContainerKind,
        disk: Disk,
        drivers: &[&'static dyn FsDriver],
        siblings: Option<&Siblings>,
    ) -> Result<(Self, DiskReader<R>), DiskError> {
        if let Some(lock) = disk.lock() {
            return Err(crypt::locked_refusal(&**lock));
        }
        if let Some(link) = disk.parent_link()
            && disk.parent().is_none()
        {
            // The caller did not resolve the chain (`parent::resolve`).
            return Err(parent::unresolved(link));
        }
        let mut reader = disk.reader(image);
        let size = disk.size;
        // A bare volume (its boot sector may look like an MBR) has no table.
        let mut head = vec![0; usize::try_from(size.min(HEAD_BYTES as u64)).unwrap_or(0)];
        read_at(&mut reader, size, 0, &mut head)?;
        let mut deep = Vec::new();
        if size >= DEEP_AT + DEEP_BYTES as u64 {
            deep.resize(DEEP_BYTES, 0);
            read_at(&mut reader, size, DEEP_AT, &mut deep)?;
        }
        let table = if is_bare_volume(&head, &deep, size, drivers) {
            None
        } else {
            partition::read(&mut reader, size)?
        };
        let mut members = Vec::new();
        let (scheme, mut volumes) = if let Some(table) = table {
            let mut volumes = Vec::with_capacity(table.partitions.len());
            for partition in table.partitions {
                let (volume, member) = partition_volume(&mut reader, partition, &volumes, drivers)?;
                volumes.push(volume);
                members.push(member);
            }
            (Some(table.scheme), volumes)
        } else {
            let region = Region::whole(size);
            let file_system = identify_with(&mut reader, region, drivers)?;
            let unreadable = refusal(&file_system).map(|reason| {
                if file_system == FileSystem::Unknown {
                    gettext("the disk has no partition table and no file system that can be read")
                } else {
                    reason
                }
            });
            let mut volume = Volume {
                folder: String::new(),
                partition: None,
                region,
                file_system,
                unreadable,
                layers: Vec::new(),
                group: None,
                refusal: None,
                logical: None,
                devices: None,
            };
            members.push(open_member(&mut reader, &mut volume)?);
            (None, vec![volume])
        };
        assemble_groups(&mut reader, &mut volumes, &members, (drivers, siblings))?;
        btrfs::assemble(&mut reader, &mut volumes);
        Ok((
            Self {
                kind,
                disk,
                scheme,
                volumes,
            },
            reader,
        ))
    }
}

/// A size for folder names: a whole number of the largest unit it reaches when
/// exact (`512 MiB`), else as elsewhere (`1.41 MiB`).
pub fn size_text(bytes: u64) -> String {
    for (unit, name) in [
        (1_u64 << 40, "TiB"),
        (1 << 30, "GiB"),
        (1 << 20, "MiB"),
        (1 << 10, "KiB"),
    ] {
        if bytes >= unit {
            if bytes.is_multiple_of(unit) {
                return format!("{} {name}", bytes / unit);
            }
            break;
        }
    }
    crate::units::format_size_iec(bytes)
}

/// The group member in `volume` of `disk` (a [`FileSystem::Group`] volume),
/// read; a member that cannot be read makes the volume unreadable with the
/// reason.
fn open_member<R: Read + Seek + ?Sized>(
    disk: &mut R,
    volume: &mut Volume,
) -> Result<Option<volume_manager::GroupMember>, DiskError> {
    let FileSystem::Group { manager, .. } = volume.file_system else {
        return Ok(None);
    };
    if volume.unreadable.is_some() {
        return Ok(None);
    }
    let mut reader = volume.reader(&mut *disk);
    match manager.open(&mut reader, volume.region.len) {
        Ok(member) => Ok(Some(member)),
        Err(error @ (DiskError::Io(_) | DiskError::Cancelled)) => Err(error),
        Err(error) => {
            let refusal = diagnosis::classify(&error);
            volume.unreadable = Some(refusal.message.clone());
            volume.refusal = Some(Box::new(refusal));
            Ok(None)
        }
    }
}

/// Assembles the groups whose members (`members`, by volume) lie in
/// `volumes` of the disk `reader` (members missing there are looked for in
/// the image files `siblings`): each member's volume gets its group, or the
/// reason it cannot be assembled.
fn assemble_groups<R: Read + Seek + ?Sized>(
    reader: &mut R,
    volumes: &mut [Volume],
    members: &[Option<volume_manager::GroupMember>],
    (drivers, siblings): (&[&'static dyn FsDriver], Option<&Siblings>),
) -> Result<(), DiskError> {
    let found: Vec<(usize, volume_manager::Found<'_>)> = members
        .iter()
        .enumerate()
        .filter_map(|(index, member)| {
            Some((
                index,
                volume_manager::Found {
                    region: volumes.get(index)?.region,
                    member: member.as_ref()?,
                },
            ))
        })
        .collect();
    if found.is_empty() {
        return Ok(());
    }
    let items: Vec<volume_manager::Found<'_>> =
        found.iter().map(|(_, item)| item.clone()).collect();
    let results = volume_manager::assemble_with(reader, &[], &items, drivers, siblings)?;
    for ((index, _), result) in found.iter().zip(results) {
        let volume = &mut volumes[*index];
        match result {
            Ok(group) => volume.group = Some(group),
            Err(refusal) => {
                volume.unreadable = Some(refusal.message.clone());
                volume.refusal = Some(Box::new(refusal));
            }
        }
    }
    Ok(())
}

fn partition_volume<R: Read + Seek>(
    reader: &mut DiskReader<R>,
    partition: Partition,
    earlier: &[Volume],
    drivers: &[&'static dyn FsDriver],
) -> Result<(Volume, Option<volume_manager::GroupMember>), DiskError> {
    let region = Region {
        offset: partition.start,
        len: partition.len,
    };
    let (file_system, unreadable) = if partition.beyond_end {
        (
            FileSystem::Unknown,
            Some(gettext(
                "the partition extends past the end of the disk image",
            )),
        )
    } else {
        let file_system = identify_with(reader, region, drivers)?;
        let unreadable = refusal(&file_system);
        (file_system, unreadable)
    };
    let mut volume = Volume {
        folder: String::new(),
        partition: Some(partition),
        region,
        file_system,
        unreadable,
        layers: Vec::new(),
        group: None,
        refusal: None,
        logical: None,
        devices: None,
    };
    let member = open_member(reader, &mut volume)?;
    let Some(partition) = &volume.partition else {
        return Ok((volume, member));
    };
    // A member of a group is named by the group (`LVM2 (vg0)`), without a
    // size.
    let group = member
        .as_ref()
        .and_then(|member| member.layout.as_ref())
        .map(|layout| {
            // Translators: as above, the volume group a partition belongs to.
            gettext("{manager} ({group})").fill(&[
                ("manager", &volume.file_system.name().unwrap_or_default()),
                ("group", &layout.name),
            ])
        });
    let file_system = volume.file_system.name().map_or_else(
        || {
            partition
                .kind
                .known_name()
                .map_or_else(|| partition.kind.id(), gettext)
        },
        gettext,
    );
    let size = size_text(partition.len);
    let numbered = || match &group {
        // Translators: the name of a partition folder in a disk image that
        // holds a member of a volume group, e.g. "Partition 2 – LVM2 (vg0)".
        Some(group) => gettext("Partition {number} – {group}")
            .fill(&[("number", &partition.number), ("group", group)]),
        // Translators: the name of a partition folder in a disk image, e.g.
        // "Partition 1 – FAT32 – 512 MiB".
        None => gettext("Partition {number} – {file_system} – {size}").fill(&[
            ("number", &partition.number),
            ("file_system", &file_system),
            ("size", &size),
        ]),
    };
    let mut candidates = Vec::new();
    if let Some(name) = &partition.name {
        candidates.push(match &group {
            // Translators: the name of a partition folder in a disk image
            // named by its partition table that holds a member of a volume
            // group, e.g. "system – LVM2 (vg0)".
            Some(group) => gettext("{name} – {group}").fill(&[("name", name), ("group", group)]),
            // Translators: the name of a partition folder in a disk image
            // named by its partition table, e.g. "EFI system partition –
            // FAT32 – 512 MiB".
            None => gettext("{name} – {file_system} – {size}").fill(&[
                ("name", name),
                ("file_system", &file_system),
                ("size", &size),
            ]),
        });
    }
    let numbered = numbered();
    candidates.push(numbered.clone());
    // Names from the image may repeat: one of these is free (one more than there
    // are earlier folders).
    candidates.extend((2..=earlier.len() + 2).map(|n| format!("{numbered} ({n})")));
    volume.folder = candidates
        .into_iter()
        .find(|candidate| earlier.iter().all(|volume| volume.folder != *candidate))
        .unwrap_or_default();
    Ok((volume, member))
}

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[path = "../../../tests/support/vdisk_builder.rs"]
pub mod test_builder;

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[path = "../../../tests/support/vhdx_vmdk_builder.rs"]
pub mod vm_builder;

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[path = "../../../tests/support/fixtures.rs"]
pub mod test_fixtures;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod write_tests;

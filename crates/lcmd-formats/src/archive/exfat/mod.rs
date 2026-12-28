//! A bounded, read-only reader for exFAT file systems: bare exFAT volume
//! images (SD card dumps) and exFAT partitions of disk images, as any byte
//! range of a larger image ([`Region`]).
//!
//! Layout (Microsoft's exFAT specification): a boot region of 12 sectors (the
//! boot sector, eight extended boot sectors, OEM parameters, a reserved sector
//! and a checksum sector) and its backup in the next 12 sectors; one FAT, or
//! two with `TexFAT` (the volume flags say which one is active); the cluster
//! heap. Directories are streams of 32-byte entries: a file is an entry set of
//! a File entry (`0x85`: attributes, times), a Stream Extension (`0xC0`: name
//! length, first cluster, sizes, the `NoFatChain` flag) and File Name entries
//! (`0xC1`, 15 UTF-16 units each), protected by a set checksum. The root folder
//! also holds the allocation bitmap (`0x81`), the up-case table (`0x82`) and
//! the volume label (`0x83`). A file whose stream has `NoFatChain` set lies in
//! consecutive clusters and its FAT entries are not used.
//!
//! The image is hostile input. Every offset, length and cluster number read
//! from it is checked against the volume before it is used; nothing is
//! allocated by a declared size (directories are read in pieces of at most
//! [`DIR_CHUNK`] bytes, file data is streamed by [`ExFatFileReader`]); and the
//! work is bounded:
//!
//! - the boot region must pass its checksum (else the backup boot region is
//!   used, when it passes); sector and cluster shifts, the FAT, the cluster heap
//!   and the root folder must lie inside the volume;
//! - every directory cluster is read at most once per scan (a directory chain
//!   that loops, a folder that contains itself or two folders sharing clusters
//!   fail the scan), a folder holds at most [`MAX_DIR_BYTES`] (clusters its
//!   chain holds past its size are not read);
//! - a file chain may not visit a cluster twice, may not contain a free, bad or
//!   reserved cluster or one outside the heap, and must hold the file's valid
//!   data; bytes past the valid data length read as zeros;
//! - directories nest at most [`Limits::max_depth`] levels below the root;
//! - at most [`Limits::max_records`] directory entries are looked at;
//! - an entry path is at most [`MAX_PATH_BYTES`] long, and all paths together
//!   at most four times the volume size plus 64 MiB.
//!
//! Names are decoded from UTF-16 (unpaired surrogates become U+FFFD). Entry
//! sets must be complete, with a matching checksum, a Stream Extension and as
//! many name entries as the name length needs; a name that holds `/` or NUL, or
//! is `.` or `..`, fails the scan. Deleted entries and benign entries this
//! reader does not know are skipped. A volume marked dirty (not cleanly
//! unmounted) is read all the same ([`Geometry::dirty`]).
//!
//! The allocation bitmap is not needed for reading; its location is reported
//! ([`VolumeInfo`]). The up-case table is read on request
//! ([`ExFatVolume::upcase`]) for matching names as the volume does. The writer ([`write`], as
//! the FAT writer in `fat/`) reuses [`Geometry`], the entry set checks,
//! [`set_checksum`] and the entry layout constants.
use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Read, Seek, SeekFrom};
use std::time::SystemTime;

use crate::vfs::CancelToken;

pub use super::fat::Region;

pub mod upcase;
pub mod write;

pub use upcase::Upcase;

/// The file system name at byte 3 of the boot sector.
pub const SIGNATURE: &[u8; 8] = b"EXFAT   ";
/// Sectors in a boot region (the backup region follows it).
pub const BOOT_REGION_SECTORS: u64 = 12;
/// Directories may nest this deep below the root by default.
pub const MAX_DEPTH: usize = 64;
/// Longest entry path, in bytes (as for every archive).
pub const MAX_PATH_BYTES: usize = 4096;
/// Largest folder (the specification's limit).
pub const MAX_DIR_BYTES: u64 = 256 * 1024 * 1024;
/// Pieces in which folders are read.
pub const DIR_CHUNK: u64 = 64 * 1024;
/// Entry paths may take this many bytes in total besides four times the volume size.
const PATH_BUDGET_BASE: u64 = 64 * 1024 * 1024;
/// How much contiguous file data one read of [`ExFatFileReader`] covers at most.
const MAX_RUN_BYTES: u64 = 1024 * 1024;
/// Size of the blocks of the FAT kept in memory while following chains.
const FAT_BLOCK: u64 = 4096;
/// Highest cluster count the specification allows.
const MAX_CLUSTERS: u32 = 0xFFFF_FFF5;

pub const ATTR_READ_ONLY: u16 = 0x01;
pub const ATTR_HIDDEN: u16 = 0x02;
pub const ATTR_SYSTEM: u16 = 0x04;
pub const ATTR_DIRECTORY: u16 = 0x10;
pub const ATTR_ARCHIVE: u16 = 0x20;
/// The attribute bits an entry reports.
const ATTR_REPORTED: u16 =
    ATTR_READ_ONLY | ATTR_HIDDEN | ATTR_SYSTEM | ATTR_DIRECTORY | ATTR_ARCHIVE;

/// Volume flags of the boot sector.
pub const FLAG_ACTIVE_FAT: u16 = 0x01;
pub const FLAG_VOLUME_DIRTY: u16 = 0x02;
pub const FLAG_MEDIA_FAILURE: u16 = 0x04;

/// Bytes of a directory entry.
pub const ENTRY: usize = 32;
/// Directory entry types (in-use bit set).
pub const TYPE_END: u8 = 0x00;
pub const TYPE_BITMAP: u8 = 0x81;
pub const TYPE_UPCASE: u8 = 0x82;
pub const TYPE_LABEL: u8 = 0x83;
pub const TYPE_FILE: u8 = 0x85;
pub const TYPE_STREAM: u8 = 0xC0;
pub const TYPE_NAME: u8 = 0xC1;
/// The in-use bit of an entry type.
const IN_USE: u8 = 0x80;
/// The secondary bit (category) of an entry type.
const SECONDARY: u8 = 0x40;
/// Secondary entries of a File entry: at least a stream and a name entry, at
/// most a stream and 17 more.
pub const MIN_SECONDARY: u8 = 2;
pub const MAX_SECONDARY: u8 = 18;
/// Name characters per File Name entry, and in a name.
pub const NAME_UNITS_PER_ENTRY: usize = 15;
pub const MAX_NAME_UNITS: usize = 255;
/// Stream Extension flags.
pub const STREAM_ALLOCATION_POSSIBLE: u8 = 0x01;
pub const STREAM_NO_FAT_CHAIN: u8 = 0x02;
/// Characters of a volume label.
const MAX_LABEL_UNITS: usize = 11;

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    let mut raw = [0; 8];
    raw.copy_from_slice(&bytes[at..at + 8]);
    u64::from_le_bytes(raw)
}

/// Why reading an exFAT volume failed.
#[derive(Debug, thiserror::Error)]
pub enum ExFatError {
    #[error("{0}")]
    Io(#[from] io::Error),
    /// The volume is malformed or exceeds a limit; the text says how.
    #[error("{}", crate::i18n::gettext(.0))]
    Invalid(&'static str),
    #[error("{}", crate::i18n::gettext("disk image reading cancelled"))]
    Cancelled,
}

fn invalid(reason: &'static str) -> ExFatError {
    ExFatError::Invalid(reason)
}

/// Bounds of one scan.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Directory entries (32-byte entries of every kind) looked at.
    pub max_records: usize,
    /// Nesting of directories below the root.
    pub max_depth: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_records: 20_000_000,
            max_depth: MAX_DEPTH,
        }
    }
}

/// The layout of an exFAT volume, from a boot sector whose boot region passed
/// its checksum. Offsets are bytes from the start of the volume and lie
/// inside it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Geometry {
    pub bytes_per_sector_shift: u8,
    pub sectors_per_cluster_shift: u8,
    pub sector_bytes: u64,
    pub cluster_bytes: u64,
    /// The volume length the boot sector declares, in bytes.
    pub volume_bytes: u64,
    /// Byte offset of the first FAT and the length of one FAT.
    pub first_fat: u64,
    pub fat_bytes: u64,
    /// One FAT, or two with `TexFAT`.
    pub fat_count: u8,
    /// The FAT in use (0 or 1), from the volume flags.
    pub active_fat: u8,
    /// Byte offset of the cluster heap (cluster 2).
    pub heap_start: u64,
    /// Clusters in the heap (valid cluster numbers are 2 to `clusters + 1`).
    pub clusters: u32,
    pub root_cluster: u32,
    pub serial: u32,
    /// File system revision, major in the high byte (1.00 is `0x0100`).
    pub revision: u16,
    pub flags: u16,
    /// Whether the backup boot region was used (the main one failed its
    /// checks).
    pub from_backup: bool,
}

impl Geometry {
    /// The highest valid cluster number.
    pub fn max_cluster(&self) -> u32 {
        self.clusters + 1
    }

    pub fn valid_cluster(&self, cluster: u32) -> bool {
        (2..=self.max_cluster()).contains(&cluster)
    }

    /// Byte offset of `cluster` in the volume (for a valid cluster).
    pub fn cluster_offset(&self, cluster: u32) -> u64 {
        self.heap_start + u64::from(cluster - 2) * self.cluster_bytes
    }

    /// The bytes of the cluster heap.
    pub fn heap_bytes(&self) -> u64 {
        u64::from(self.clusters) * self.cluster_bytes
    }

    /// Byte offset of the FAT in use.
    pub fn fat_start(&self) -> u64 {
        self.first_fat + u64::from(self.active_fat) * self.fat_bytes
    }

    /// Whether the volume was not cleanly unmounted (`VolumeDirty`). Such a
    /// volume is read all the same; a writer should refuse it.
    pub fn dirty(&self) -> bool {
        self.flags & FLAG_VOLUME_DIRTY != 0
    }

    /// Clusters covering `bytes` bytes.
    pub fn clusters_for(&self, bytes: u64) -> u64 {
        bytes.div_ceil(self.cluster_bytes)
    }

    /// Whether `count` consecutive clusters from `first` lie in the heap.
    pub fn valid_run(&self, first: u32, count: u64) -> bool {
        self.valid_cluster(first)
            && count
                .checked_sub(1)
                .and_then(|more| u64::from(first).checked_add(more))
                .is_some_and(|last| last <= u64::from(self.max_cluster()))
    }
}

/// Whether `sector` (at least 512 bytes) looks like an exFAT boot sector: the
/// file system name, the zeroed BIOS parameter block area and the boot
/// signature. Nothing else is checked.
pub fn has_signature(sector: &[u8]) -> bool {
    sector.len() >= 512
        && sector[3..11] == *SIGNATURE
        && sector[11..64].iter().all(|byte| *byte == 0)
        && sector[510..512] == [0x55, 0xAA]
}

/// The layout described by the boot sector `sector` (at least 512 bytes) of a
/// volume of `len` bytes, checked: sector size 512 to 4096 bytes, clusters of
/// at most 32 MiB, one or two FATs, revision 1.x, the FATs before the cluster
/// heap, a FAT large enough for the clusters, the heap inside the volume and
/// the root folder in the heap.
pub fn parse_boot_sector(sector: &[u8], len: u64) -> Result<Geometry, &'static str> {
    if !has_signature(sector) {
        return Err("not an exFAT boot sector");
    }
    let bytes_per_sector_shift = sector[108];
    let sectors_per_cluster_shift = sector[109];
    if !(9..=12).contains(&bytes_per_sector_shift) {
        return Err("bad exFAT sector size");
    }
    if u32::from(bytes_per_sector_shift) + u32::from(sectors_per_cluster_shift) > 25 {
        return Err("bad exFAT cluster size");
    }
    let revision = u16_at(sector, 104);
    if revision >> 8 != 1 {
        return Err("unsupported exFAT version");
    }
    let fat_count = sector[110];
    if fat_count != 1 && fat_count != 2 {
        return Err("bad exFAT FAT count");
    }
    let flags = u16_at(sector, 106);
    let active_fat = u8::from(flags & FLAG_ACTIVE_FAT != 0);
    if active_fat >= fat_count {
        return Err("the active exFAT FAT does not exist");
    }
    let sector_bytes = 1_u64 << bytes_per_sector_shift;
    let cluster_bytes = sector_bytes << sectors_per_cluster_shift;
    let volume_sectors = u64_at(sector, 72);
    let fat_offset = u64::from(u32_at(sector, 80));
    let fat_length = u64::from(u32_at(sector, 84));
    let heap_offset = u64::from(u32_at(sector, 88));
    let clusters = u32_at(sector, 92);
    let root_cluster = u32_at(sector, 96);
    let volume_bytes = volume_sectors
        .checked_mul(sector_bytes)
        .ok_or("bad exFAT volume length")?;
    // Both boot regions come before the FAT.
    if fat_offset < 2 * BOOT_REGION_SECTORS || fat_length == 0 {
        return Err("bad exFAT FAT location");
    }
    if clusters == 0 || clusters > MAX_CLUSTERS {
        return Err("bad exFAT cluster count");
    }
    let fat_bytes = fat_length * sector_bytes;
    if (u64::from(clusters) + 2) * 4 > fat_bytes {
        return Err("the exFAT FAT is too small for its clusters");
    }
    let fats_end = fat_length
        .checked_mul(u64::from(fat_count))
        .and_then(|fats| fats.checked_add(fat_offset))
        .ok_or("bad exFAT FAT location")?;
    if fats_end > heap_offset {
        return Err("the exFAT FAT overlaps the cluster heap");
    }
    let heap_start = heap_offset * sector_bytes;
    let heap_end = u64::from(clusters)
        .checked_mul(cluster_bytes)
        .and_then(|heap| heap.checked_add(heap_start))
        .ok_or("bad exFAT cluster heap")?;
    if heap_end > volume_bytes {
        return Err("the exFAT cluster heap is larger than the volume");
    }
    if heap_end > len {
        return Err("the exFAT volume is larger than its partition");
    }
    let geometry = Geometry {
        bytes_per_sector_shift,
        sectors_per_cluster_shift,
        sector_bytes,
        cluster_bytes,
        volume_bytes,
        first_fat: fat_offset * sector_bytes,
        fat_bytes,
        fat_count,
        active_fat,
        heap_start,
        clusters,
        root_cluster,
        serial: u32_at(sector, 100),
        revision,
        flags,
        from_backup: false,
    };
    if !geometry.valid_cluster(root_cluster) {
        return Err("the exFAT root folder lies outside the cluster heap");
    }
    Ok(geometry)
}

/// Whether `head` (the first bytes of something `len` bytes long, at least
/// 512) is the boot sector of an exFAT volume filling it (or most of it): a
/// boot sector [`parse_boot_sector`] accepts. The checksum is not verified
/// (it needs more than the first sector).
pub fn probe(head: &[u8], len: u64) -> bool {
    parse_boot_sector(head, len).is_ok()
}

/// The checksum of a boot region of `sector_bytes`-byte sectors (its first 11
/// sectors, `region`), skipping the volume flags and the percent in use of the
/// boot sector, which change without the checksum being rewritten.
pub fn boot_checksum(region: &[u8]) -> u32 {
    let mut checksum = 0_u32;
    for (index, byte) in region.iter().enumerate() {
        if matches!(index, 106 | 107 | 112) {
            continue;
        }
        checksum = checksum.rotate_right(1).wrapping_add(u32::from(*byte));
    }
    checksum
}

/// The checksum of a directory entry set (`entries`, the File entry first),
/// skipping the checksum field itself (bytes 2 and 3).
pub fn set_checksum(entries: &[u8]) -> u16 {
    let mut checksum = 0_u16;
    for (index, byte) in entries.iter().enumerate() {
        if index == 2 || index == 3 {
            continue;
        }
        checksum = checksum.rotate_right(1).wrapping_add(u16::from(*byte));
    }
    checksum
}

/// Bounds-checked reads inside the volume.
fn read_at<R: Read + Seek + ?Sized>(
    reader: &mut R,
    region: Region,
    offset: u64,
    buffer: &mut [u8],
) -> Result<(), ExFatError> {
    let end = offset
        .checked_add(buffer.len() as u64)
        .ok_or(invalid(crate::n_!(
            "disk image data lies outside the image"
        )))?;
    if end > region.len {
        return Err(invalid(crate::n_!(
            "disk image data lies outside the image"
        )));
    }
    let start = region.offset.checked_add(offset).ok_or(invalid(crate::n_!(
        "disk image data lies outside the image"
    )))?;
    reader.seek(SeekFrom::Start(start))?;
    reader.read_exact(buffer)?;
    Ok(())
}

/// The boot region at `at` of the volume, read with the sector size its boot
/// sector declares (`shift`, when given, must match it), checked.
fn boot_region<R: Read + Seek + ?Sized>(
    reader: &mut R,
    region: Region,
    at: u64,
    shift: Option<u8>,
) -> Result<Geometry, ExFatError> {
    let mut sector = [0; 512];
    read_at(reader, region, at, &mut sector)?;
    let geometry = parse_boot_sector(&sector, region.len).map_err(invalid)?;
    if shift.is_some_and(|shift| shift != geometry.bytes_per_sector_shift) {
        return Err(invalid(crate::n_!("not an exFAT boot sector")));
    }
    let sector_bytes = usize::try_from(geometry.sector_bytes).unwrap_or(4096);
    // At most 12 sectors of 4 KiB.
    let mut bytes = vec![0; sector_bytes * 12];
    read_at(reader, region, at, &mut bytes)?;
    let (checked, checksums) = bytes.split_at(sector_bytes * 11);
    let checksum = boot_checksum(checked);
    if checksums
        .as_chunks::<4>()
        .0
        .iter()
        .any(|raw| u32::from_le_bytes(*raw) != checksum)
    {
        return Err(invalid(crate::n_!(
            "the exFAT boot region checksum does not match"
        )));
    }
    Ok(geometry)
}

/// The next link of a chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Link {
    Next(u32),
    End,
}

/// The FAT in use, read in blocks of [`FAT_BLOCK`] bytes as chains are followed.
#[derive(Debug, Default)]
pub struct FatTable {
    block: Vec<u8>,
    /// Offset of `block` in the FAT, if loaded.
    block_start: Option<u64>,
}

impl FatTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// The raw FAT entry of `cluster` (a valid cluster number).
    pub fn entry<R: Read + Seek + ?Sized>(
        &mut self,
        reader: &mut R,
        volume: &ExFatVolume,
        cluster: u32,
    ) -> Result<u32, ExFatError> {
        let geometry = &volume.geometry;
        let offset = u64::from(cluster) * 4;
        if offset + 4 > geometry.fat_bytes {
            return Err(invalid(crate::n_!(
                "exFAT chain points outside the cluster heap"
            )));
        }
        let cached = self
            .block_start
            .is_some_and(|start| offset >= start && offset + 4 <= start + self.block.len() as u64);
        if !cached {
            let start = offset / FAT_BLOCK * FAT_BLOCK;
            let len = FAT_BLOCK.min(geometry.fat_bytes - start);
            self.block.resize(usize::try_from(len).unwrap_or(0), 0);
            self.block_start = None;
            read_at(
                reader,
                volume.region,
                geometry.fat_start() + start,
                &mut self.block,
            )?;
            self.block_start = Some(start);
        }
        let at = usize::try_from(offset - self.block_start.unwrap_or(0))
            .map_err(|_| invalid(crate::n_!("exFAT chain points outside the cluster heap")))?;
        Ok(u32_at(&self.block, at))
    }

    /// The link after `cluster` (a valid cluster number), checked: free, bad
    /// and reserved values and clusters outside the heap are errors.
    pub fn next<R: Read + Seek + ?Sized>(
        &mut self,
        reader: &mut R,
        volume: &ExFatVolume,
        cluster: u32,
    ) -> Result<Link, ExFatError> {
        let value = self.entry(reader, volume, cluster)?;
        match value {
            // 0xFFFFFFFF ends a chain; 0xFFFFFFF8 to 0xFFFFFFFE are media
            // descriptors, read as an end too.
            0xFFFF_FFF8.. => Ok(Link::End),
            0xFFFF_FFF7 => Err(invalid(crate::n_!("bad cluster in an exFAT chain"))),
            0 | 1 => Err(invalid(crate::n_!("free cluster in an exFAT chain"))),
            next if volume.geometry.valid_cluster(next) => Ok(Link::Next(next)),
            _ => Err(invalid(crate::n_!(
                "exFAT chain points outside the cluster heap"
            ))),
        }
    }
}

/// The clusters visited, as runs of consecutive cluster numbers (start to end,
/// inclusive).
#[derive(Debug, Default)]
pub struct Visited {
    runs: BTreeMap<u32, u32>,
}

impl Visited {
    pub fn new() -> Self {
        Self::default()
    }

    /// Marks the `count` clusters from `first` (a run inside the heap);
    /// `false` when one of them was marked already.
    pub fn insert_run(&mut self, first: u32, count: u32) -> bool {
        let Some(last) = count
            .checked_sub(1)
            .and_then(|more| first.checked_add(more))
        else {
            return count == 0;
        };
        // The run starting at or before `last` that ends latest could overlap.
        if let Some((_, &end)) = self.runs.range(..=last).next_back()
            && end >= first
        {
            return false;
        }
        let mut start = first;
        let mut end = last;
        if let Some((&before, &before_end)) = self.runs.range(..first).next_back()
            && before_end.checked_add(1) == Some(first)
        {
            start = before;
            self.runs.remove(&before);
        }
        if let Some(next) = last.checked_add(1)
            && let Some(after_end) = self.runs.remove(&next)
        {
            end = after_end;
        }
        self.runs.insert(start, end);
        true
    }

    /// Marks `cluster`; `false` when it was marked already.
    pub fn insert(&mut self, cluster: u32) -> bool {
        self.insert_run(cluster, 1)
    }
}

/// Where the data of a file or folder lies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct DataRef {
    /// The first cluster (0 when nothing is allocated).
    pub first_cluster: u32,
    /// `NoFatChain`: the data lies in consecutive clusters, the FAT is not
    /// used.
    pub contiguous: bool,
    /// Bytes of valid data (`ValidDataLength`); the rest reads as zeros.
    pub valid: u64,
}

/// A run of clusters (the allocation bitmap, the up-case table).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Allocation {
    pub first_cluster: u32,
    pub length: u64,
}

/// One file or folder of a volume.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExFatEntry {
    /// The relative path, components joined with `/`.
    pub path: String,
    pub is_dir: bool,
    /// Data size in bytes (`DataLength`; 0 for folders).
    pub size: u64,
    pub data: DataRef,
    /// Read-only, hidden, system, directory and archive bits.
    pub attributes: u16,
    pub modified: Option<SystemTime>,
    pub created: Option<SystemTime>,
    pub accessed: Option<SystemTime>,
}

/// What the volume says about itself.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VolumeInfo {
    /// The volume label; `None` when empty.
    pub label: Option<String>,
    /// Whether the volume was not cleanly unmounted.
    pub dirty: bool,
    /// The allocation bitmap(s) of the root folder (one per FAT).
    pub bitmaps: Vec<Allocation>,
    pub upcase_table: Option<Allocation>,
    /// The `TableChecksum` of the up-case table's entry.
    pub upcase_checksum: u32,
}

/// An exFAT volume in a [`Region`] of an image: its checked geometry. Cheap to
/// clone; the image itself is passed to every call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExFatVolume {
    pub region: Region,
    pub geometry: Geometry,
}

/// Where a folder's entries are.
struct Pending {
    data: DataRef,
    /// Bytes of the folder; `None` for the root (its chain decides).
    len: Option<u64>,
    path: String,
    depth: usize,
}

impl ExFatVolume {
    /// The exFAT volume in `region` of `reader`: its main boot region, else the
    /// backup boot region when the main one fails its checks.
    pub fn open<R: Read + Seek + ?Sized>(
        reader: &mut R,
        region: Region,
    ) -> Result<Self, ExFatError> {
        let main = boot_region(reader, region, 0, None);
        let geometry = match main {
            Ok(geometry) => geometry,
            Err(ExFatError::Invalid(reason)) => {
                // The backup lies 12 sectors further; the sector size of a
                // damaged main boot sector cannot be trusted.
                let backup = (9..=12_u8).find_map(|shift| {
                    boot_region(reader, region, BOOT_REGION_SECTORS << shift, Some(shift)).ok()
                });
                let Some(mut geometry) = backup else {
                    return Err(invalid(reason));
                };
                geometry.from_backup = true;
                geometry
            }
            Err(error) => return Err(error),
        };
        Ok(Self { region, geometry })
    }

    /// Calls `visit` for every file and folder, parents before their children.
    /// Returns what the volume says about itself.
    ///
    /// `limits` bound the work and `cancel` stops it. Errors of `visit` stop the
    /// scan and are returned.
    pub fn scan<R, E>(
        &self,
        reader: &mut R,
        limits: Limits,
        cancel: &CancelToken,
        visit: &mut dyn FnMut(ExFatEntry) -> Result<(), E>,
    ) -> Result<VolumeInfo, E>
    where
        R: Read + Seek + ?Sized,
        E: From<ExFatError>,
    {
        let mut scan = Scan {
            volume: self,
            reader,
            fat: FatTable::new(),
            visited: Visited::new(),
            records: 0,
            limits,
            path_budget: self
                .region
                .len
                .saturating_mul(4)
                .saturating_add(PATH_BUDGET_BASE),
            info: VolumeInfo {
                dirty: self.geometry.dirty(),
                ..VolumeInfo::default()
            },
            cancel,
        };
        let mut pending = VecDeque::from([Pending {
            data: DataRef {
                first_cluster: self.geometry.root_cluster,
                contiguous: false,
                valid: 0,
            },
            len: None,
            path: String::new(),
            depth: 0,
        }]);
        while let Some(directory) = pending.pop_front() {
            scan.directory(&directory, &mut pending, visit)?;
        }
        Ok(scan.info)
    }

    /// The up-case table of the volume `info` describes (from
    /// [`ExFatVolume::scan`]), read from `reader` (the whole image) along its
    /// FAT chain: the standard table when it is missing, larger than a whole
    /// table, unreadable, damaged or incomplete ([`Upcase::of_volume`], as
    /// the Linux driver falls back). Reads at most
    /// [`upcase::MAX_TABLE_BYTES`].
    pub fn upcase<R: Read + Seek + ?Sized>(&self, reader: &mut R, info: &VolumeInfo) -> Upcase {
        let bytes = info.upcase_table.and_then(|table| {
            if table.length == 0
                || table.length > upcase::MAX_TABLE_BYTES
                || table.length % 2 != 0
                || !self.geometry.valid_cluster(table.first_cluster)
            {
                return None;
            }
            let data = DataRef {
                first_cluster: table.first_cluster,
                contiguous: false,
                valid: table.length,
            };
            let mut bytes = Vec::new();
            self.file_reader(&mut *reader, data, table.length)
                .read_to_end(&mut bytes)
                .ok()?;
            Some(bytes)
        });
        Upcase::of_volume(bytes.as_deref(), info.upcase_checksum).0
    }

    /// Streams the `size` bytes (`DataLength`) of the file whose data `data`
    /// describes from `reader` (the whole image): the valid data from its
    /// clusters, then zeros.
    pub fn file_reader<R: Read + Seek>(
        &self,
        reader: R,
        data: DataRef,
        size: u64,
    ) -> ExFatFileReader<R> {
        ExFatFileReader {
            inner: reader,
            volume: self.clone(),
            fat: FatTable::new(),
            visited: Visited::new(),
            data,
            started: false,
            last: 0,
            peeked: None,
            run_left: 0,
            valid_left: data.valid.min(size),
            remaining: size,
        }
    }
}

/// The 32-byte entries of a File entry set being collected.
struct EntrySet {
    bytes: [u8; ENTRY * (MAX_SECONDARY as usize + 1)],
    /// Entries collected.
    count: usize,
    /// Entries the set has (1 + its secondary count); 0 when none is open.
    expected: usize,
}

impl EntrySet {
    fn new() -> Self {
        Self {
            bytes: [0; ENTRY * (MAX_SECONDARY as usize + 1)],
            count: 0,
            expected: 0,
        }
    }

    fn is_open(&self) -> bool {
        self.expected > 0
    }

    fn push(&mut self, entry: &[u8; ENTRY]) {
        self.bytes[self.count * ENTRY..(self.count + 1) * ENTRY].copy_from_slice(entry);
        self.count += 1;
    }

    fn entry(&self, index: usize) -> &[u8] {
        &self.bytes[index * ENTRY..(index + 1) * ENTRY]
    }
}

/// A checked File entry set.
struct FileSet {
    name: String,
    attributes: u16,
    data: DataRef,
    size: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
    accessed: Option<SystemTime>,
}

/// The time of the timestamp at `at`, its 10 ms increment at `ten_ms` (if any)
/// and its UTC offset at `offset` of a File entry.
fn timestamp(entry: &[u8], at: usize, ten_ms: Option<usize>, offset: usize) -> Option<SystemTime> {
    crate::time::exfat_time(
        u32_at(entry, at),
        ten_ms.map_or(0, |ten_ms| entry[ten_ms]),
        entry[offset],
    )
}

/// The UTF-16 units of `units` as a string, unpaired surrogates replaced.
pub fn decode_name(units: &[u16]) -> String {
    char::decode_utf16(units.iter().copied())
        .map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

fn is_safe_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\0'])
}

impl EntrySet {
    /// The checked file of a complete set, against `geometry`.
    fn file(&self, geometry: &Geometry) -> Result<FileSet, ExFatError> {
        let all = &self.bytes[..self.count * ENTRY];
        if set_checksum(all) != u16_at(all, 2) {
            return Err(invalid(crate::n_!(
                "exFAT directory entry set checksum mismatch"
            )));
        }
        let file = self.entry(0);
        let stream = self.entry(1);
        if stream[0] != TYPE_STREAM {
            return Err(invalid(crate::n_!(
                "exFAT file entry without a stream extension"
            )));
        }
        let name_len = usize::from(stream[3]);
        let name_entries = name_len.div_ceil(NAME_UNITS_PER_ENTRY);
        if name_len == 0 || 2 + name_entries > self.count {
            return Err(invalid(crate::n_!("bad exFAT file name length")));
        }
        let mut units = [0_u16; MAX_NAME_UNITS + NAME_UNITS_PER_ENTRY];
        for index in 0..name_entries {
            let entry = self.entry(2 + index);
            if entry[0] != TYPE_NAME {
                return Err(invalid(crate::n_!("missing exFAT file name entry")));
            }
            for unit in 0..NAME_UNITS_PER_ENTRY {
                units[index * NAME_UNITS_PER_ENTRY + unit] = u16_at(entry, 2 + unit * 2);
            }
        }
        let name = decode_name(&units[..name_len]);
        if !is_safe_name(&name) {
            return Err(invalid(crate::n_!("unsafe name in exFAT volume")));
        }
        let attributes = u16_at(file, 4);
        let flags = stream[1];
        let valid = u64_at(stream, 8);
        let first_cluster = u32_at(stream, 20);
        let size = u64_at(stream, 24);
        let allocated = flags & STREAM_ALLOCATION_POSSIBLE != 0;
        if valid > size {
            return Err(invalid(crate::n_!(
                "exFAT valid data length exceeds the file size"
            )));
        }
        if size > geometry.heap_bytes() {
            return Err(invalid(crate::n_!("exFAT file is larger than the volume")));
        }
        let data = if !allocated || size == 0 {
            if size > 0 {
                return Err(invalid(crate::n_!("exFAT file without clusters")));
            }
            DataRef::default()
        } else {
            let contiguous = flags & STREAM_NO_FAT_CHAIN != 0;
            let count = geometry.clusters_for(size);
            let inside = if contiguous {
                geometry.valid_run(first_cluster, count)
            } else {
                geometry.valid_cluster(first_cluster)
            };
            if !inside {
                return Err(invalid(crate::n_!(
                    "exFAT file lies outside the cluster heap"
                )));
            }
            DataRef {
                first_cluster,
                contiguous,
                valid,
            }
        };
        Ok(FileSet {
            name,
            attributes,
            data,
            size,
            modified: timestamp(file, 12, Some(21), 23),
            created: timestamp(file, 8, Some(20), 22),
            accessed: timestamp(file, 16, None, 24),
        })
    }
}

struct Scan<'a, R: ?Sized> {
    volume: &'a ExFatVolume,
    reader: &'a mut R,
    fat: FatTable,
    /// Directory clusters read so far.
    visited: Visited,
    records: usize,
    limits: Limits,
    path_budget: u64,
    info: VolumeInfo,
    cancel: &'a CancelToken,
}

impl<R: Read + Seek + ?Sized> Scan<'_, R> {
    fn check_cancelled(&self) -> Result<(), ExFatError> {
        if self.cancel.is_cancelled() {
            Err(ExFatError::Cancelled)
        } else {
            Ok(())
        }
    }

    /// Reads the folder `directory`, visiting its entries and queueing its
    /// subfolders.
    fn directory<E: From<ExFatError>>(
        &mut self,
        directory: &Pending,
        pending: &mut VecDeque<Pending>,
        visit: &mut dyn FnMut(ExFatEntry) -> Result<(), E>,
    ) -> Result<(), E> {
        let volume = self.volume;
        let geometry = &volume.geometry;
        let cluster_bytes = geometry.cluster_bytes;
        let mut set = EntrySet::new();
        let mut buffer = Vec::new();
        let mut cluster = directory.data.first_cluster;
        if !geometry.valid_cluster(cluster) {
            return Err(invalid(crate::n_!("exFAT folder lies outside the cluster heap")).into());
        }
        if directory.data.contiguous {
            let count = geometry.clusters_for(directory.len.unwrap_or(0));
            let count = u32::try_from(count)
                .ok()
                .filter(|count| geometry.valid_run(cluster, u64::from(*count)))
                .ok_or(invalid(crate::n_!(
                    "exFAT folder lies outside the cluster heap"
                )))?;
            if !self.visited.insert_run(cluster, count) {
                return Err(invalid(crate::n_!("exFAT folder loop")).into());
            }
        }
        let root = directory.len.is_none();
        let mut left = directory.len.unwrap_or(MAX_DIR_BYTES);
        loop {
            self.check_cancelled()?;
            if !directory.data.contiguous && !self.visited.insert(cluster) {
                return Err(invalid(crate::n_!("exFAT folder loop")).into());
            }
            let cluster_start = geometry.cluster_offset(cluster);
            let in_cluster = cluster_bytes.min(left);
            let mut at = 0;
            while at < in_cluster {
                self.check_cancelled()?;
                let len = DIR_CHUNK.min(in_cluster - at);
                buffer.resize(usize::try_from(len).unwrap_or(0), 0);
                read_at(self.reader, volume.region, cluster_start + at, &mut buffer)?;
                if self.entries(&buffer, directory, &mut set, pending, visit)? {
                    return Ok(());
                }
                at += len;
            }
            left -= in_cluster;
            // A chain longer than the folder (an interrupted growth) holds
            // lost clusters past its size: they are not read.
            if left == 0 && !root {
                break;
            }
            if directory.data.contiguous {
                cluster += 1;
                continue;
            }
            match self.fat.next(self.reader, volume, cluster)? {
                Link::Next(next) => cluster = next,
                Link::End if root => break,
                Link::End => {
                    return Err(invalid(crate::n_!("exFAT folder chain ends early")).into());
                }
            }
        }
        if set.is_open() {
            return Err(invalid(crate::n_!("incomplete exFAT directory entry set")).into());
        }
        Ok(())
    }

    /// Handles the 32-byte entries in `bytes`; `true` at the end marker.
    fn entries<E: From<ExFatError>>(
        &mut self,
        bytes: &[u8],
        directory: &Pending,
        set: &mut EntrySet,
        pending: &mut VecDeque<Pending>,
        visit: &mut dyn FnMut(ExFatEntry) -> Result<(), E>,
    ) -> Result<bool, E> {
        for entry in bytes.as_chunks::<ENTRY>().0 {
            let kind = entry[0];
            if kind == TYPE_END {
                if set.is_open() {
                    return Err(invalid(crate::n_!("incomplete exFAT directory entry set")).into());
                }
                return Ok(true);
            }
            self.records += 1;
            if self.records > self.limits.max_records {
                return Err(invalid(crate::n_!("archive entry limit exceeded")).into());
            }
            if set.is_open() {
                if kind & (IN_USE | SECONDARY) != IN_USE | SECONDARY {
                    return Err(invalid(crate::n_!("incomplete exFAT directory entry set")).into());
                }
                set.push(entry);
                if set.count == set.expected {
                    set.expected = 0;
                    let file = set.file(&self.volume.geometry)?;
                    if let Some(found) = self.entry(file, directory, pending)? {
                        visit(found)?;
                    }
                }
                continue;
            }
            match kind {
                TYPE_FILE => {
                    let secondary = entry[1];
                    if !(MIN_SECONDARY..=MAX_SECONDARY).contains(&secondary) {
                        return Err(invalid(crate::n_!("bad exFAT secondary entry count")).into());
                    }
                    set.count = 0;
                    set.expected = usize::from(secondary) + 1;
                    set.push(entry);
                }
                TYPE_LABEL if directory.path.is_empty() => {
                    let count = usize::from(entry[1]).min(MAX_LABEL_UNITS);
                    let units: Vec<u16> = (0..count).map(|i| u16_at(entry, 2 + i * 2)).collect();
                    let label = decode_name(&units).trim().to_owned();
                    self.info.label = (!label.is_empty()).then_some(label);
                }
                TYPE_BITMAP if directory.path.is_empty() => {
                    self.info.bitmaps.push(Allocation {
                        first_cluster: u32_at(entry, 20),
                        length: u64_at(entry, 24),
                    });
                }
                TYPE_UPCASE if directory.path.is_empty() => {
                    self.info.upcase_table = Some(Allocation {
                        first_cluster: u32_at(entry, 20),
                        length: u64_at(entry, 24),
                    });
                    self.info.upcase_checksum = u32_at(entry, 4);
                }
                // Deleted entries, stray secondary entries, GUIDs, padding and
                // vendor entries.
                _ => {}
            }
        }
        Ok(false)
    }

    fn entry(
        &mut self,
        file: FileSet,
        directory: &Pending,
        pending: &mut VecDeque<Pending>,
    ) -> Result<Option<ExFatEntry>, ExFatError> {
        let path = if directory.path.is_empty() {
            file.name
        } else {
            format!("{}/{}", directory.path, file.name)
        };
        if path.len() > MAX_PATH_BYTES {
            return Err(invalid(crate::n_!("disk image path too long")));
        }
        self.path_budget = self
            .path_budget
            .checked_sub(path.len() as u64)
            .ok_or(invalid(crate::n_!(
                "disk image paths exceed the size limit"
            )))?;
        let is_dir = file.attributes & ATTR_DIRECTORY != 0;
        let mut size = file.size;
        if is_dir {
            if size == 0 || file.data.first_cluster == 0 {
                return Err(invalid(crate::n_!("exFAT folder without clusters")));
            }
            if size > MAX_DIR_BYTES {
                return Err(invalid(crate::n_!("exFAT folder is too large")));
            }
            if directory.depth >= self.limits.max_depth {
                return Err(invalid(crate::n_!(
                    "disk image folder nesting limit exceeded"
                )));
            }
            pending.push_back(Pending {
                data: file.data,
                len: Some(size),
                path: path.clone(),
                depth: directory.depth + 1,
            });
            size = 0;
        }
        Ok(Some(ExFatEntry {
            path,
            is_dir,
            size,
            data: if is_dir {
                DataRef::default()
            } else {
                file.data
            },
            attributes: file.attributes & ATTR_REPORTED,
            modified: file.modified,
            created: file.created,
            accessed: file.accessed,
        }))
    }
}

fn data_error(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, crate::i18n::gettext(reason))
}

fn chain_error(error: ExFatError) -> io::Error {
    match error {
        ExFatError::Io(error) => error,
        ExFatError::Invalid(reason) => data_error(reason),
        ExFatError::Cancelled => {
            io::Error::other(crate::i18n::gettext("disk image reading cancelled"))
        }
    }
}

/// Reads a file's data, a contiguous run of clusters at a time (along its
/// cluster chain, or from consecutive clusters for `NoFatChain` files), then
/// zeros from the valid data length to the size. Fails with `InvalidData` when
/// the chain loops, ends before the valid data or holds an invalid cluster,
/// and with `UnexpectedEof` when the image ends early. Stops after the size.
pub struct ExFatFileReader<R> {
    inner: R,
    volume: ExFatVolume,
    fat: FatTable,
    visited: Visited,
    data: DataRef,
    started: bool,
    /// The last cluster of the current run.
    last: u32,
    /// The link after `last`, read while looking for the end of the run.
    peeked: Option<Link>,
    run_left: u64,
    /// Bytes of valid data still to read from the clusters.
    valid_left: u64,
    remaining: u64,
}

impl<R: Read + Seek> ExFatFileReader<R> {
    fn mark(&mut self, cluster: u32) -> io::Result<()> {
        if self.visited.insert(cluster) {
            Ok(())
        } else {
            Err(data_error(crate::n_!("exFAT chain loop")))
        }
    }

    /// Finds the next run of contiguous clusters holding valid data.
    fn next_run(&mut self) -> io::Result<()> {
        let geometry = &self.volume.geometry;
        let cluster_bytes = geometry.cluster_bytes;
        let start = if self.started {
            if self.data.contiguous {
                return Err(data_error(crate::n_!(
                    "exFAT file lies outside the cluster heap"
                )));
            }
            let link = match self.peeked.take() {
                Some(link) => link,
                None => self
                    .fat
                    .next(&mut self.inner, &self.volume, self.last)
                    .map_err(chain_error)?,
            };
            match link {
                Link::Next(next) => next,
                Link::End => {
                    return Err(data_error(crate::n_!(
                        "exFAT chain ends before the end of the file"
                    )));
                }
            }
        } else {
            self.started = true;
            let first = self.data.first_cluster;
            if !geometry.valid_cluster(first) {
                return Err(data_error(crate::n_!(
                    "exFAT file lies outside the cluster heap"
                )));
            }
            first
        };
        let run = if self.data.contiguous {
            // The whole valid data, checked to lie in the heap.
            let count = geometry.clusters_for(self.valid_left);
            if !geometry.valid_run(start, count) {
                return Err(data_error(crate::n_!(
                    "exFAT file lies outside the cluster heap"
                )));
            }
            self.valid_left
        } else {
            self.mark(start)?;
            self.last = start;
            let mut run = cluster_bytes;
            while run < self.valid_left && run < MAX_RUN_BYTES {
                let link = self
                    .fat
                    .next(&mut self.inner, &self.volume, self.last)
                    .map_err(chain_error)?;
                match link {
                    Link::Next(next) if Some(next) == self.last.checked_add(1) => {
                        self.mark(next)?;
                        self.last = next;
                        run += cluster_bytes;
                    }
                    other => {
                        self.peeked = Some(other);
                        break;
                    }
                }
            }
            run.min(self.valid_left)
        };
        let geometry = &self.volume.geometry;
        let offset = geometry.cluster_offset(start);
        if offset
            .checked_add(run)
            .is_none_or(|end| end > self.volume.region.len)
        {
            return Err(data_error(crate::n_!(
                "disk image data lies outside the image"
            )));
        }
        self.run_left = run;
        self.inner
            .seek(SeekFrom::Start(self.volume.region.offset + offset))?;
        Ok(())
    }
}

impl<R: Read + Seek> Read for ExFatFileReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() || self.remaining == 0 {
            return Ok(0);
        }
        if self.valid_left == 0 {
            // Past the valid data: zeros.
            let len =
                usize::try_from(self.remaining).map_or(buffer.len(), |left| left.min(buffer.len()));
            buffer[..len].fill(0);
            self.remaining -= len as u64;
            return Ok(len);
        }
        if self.run_left == 0 {
            self.next_run()?;
        }
        let len = (buffer.len() as u64).min(self.run_left);
        let len = usize::try_from(len).unwrap_or(buffer.len());
        let count = self.inner.read(&mut buffer[..len])?;
        if count == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated disk image",
            ));
        }
        self.run_left -= count as u64;
        self.valid_left -= count as u64;
        self.remaining -= count as u64;
        Ok(count)
    }
}

/// The test image writer, shared by the unit tests of the crate.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[path = "../../../tests/support/exfat_builder.rs"]
pub mod test_builder;

#[cfg(test)]
mod tests;

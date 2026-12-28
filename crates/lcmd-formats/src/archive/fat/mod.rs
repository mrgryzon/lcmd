//! A bounded, read-only reader for FAT12, FAT16 and FAT32 file systems: floppy
//! disk images, "superfloppies" (a FAT volume without a partition table) and, for
//! disk images with partitions, any byte range of a larger image ([`Region`]).
//!
//! The image is hostile input. Every offset, length and cluster number read from
//! it is checked against the volume before it is used; nothing is allocated by a
//! declared size (directories are read one cluster at a time, file data is
//! streamed by [`FatFileReader`]); and the work is bounded:
//!
//! - every directory cluster is read at most once per scan (a directory chain
//!   that loops, a folder that contains itself or two folders sharing clusters
//!   fail the scan), so the directory bytes read are at most the volume size;
//! - a file chain may not visit a cluster twice ([`FatFileReader`] keeps the
//!   runs of clusters it visited), may not contain a free, bad or reserved cluster or one outside
//!   the data area, and must hold the file's declared size;
//! - directories nest at most [`Limits::max_depth`] levels below the root;
//! - at most [`Limits::max_records`] directory entries (32-byte slots) are looked
//!   at;
//! - an entry path is at most [`MAX_PATH_BYTES`] long, and all paths together at
//!   most four times the volume size plus 64 MiB.
//!
//! Names: a valid VFAT long name (a complete run of long-name slots in order,
//! each with the checksum of the short name that follows) is used, else the 8.3
//! name (code page 437, with the Windows NT lower-case flags). A long name that
//! is not a safe name (`/`, `\`, `:`, NUL, control characters, empty, `.`, `..`)
//! falls back to the 8.3 name; an unsafe 8.3 name fails the scan. Deleted
//! entries, the `.` and `..` entries and volume labels are skipped; the label of
//! the root folder (else the one in the boot sector) names the volume.
//!
//! Writing (creating, overwriting, deleting, renaming and moving files and
//! folders) is in [`write`] ([`FatWriter`]); formatting an empty floppy image
//! in [`format`].
use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Read, Seek, SeekFrom};
use std::time::SystemTime;

use crate::vfs::CancelToken;

pub mod format;
pub mod write;

pub use format::{FloppySize, LabelError, format_floppy, volume_label};
pub use write::{
    EntryTimes, FatWriteError, FatWriter, FileOptions, NameError, UnsafeVolume, Usage,
};

/// Bytes of the volume [`probe`] looks at: the boot sector and the start of the
/// first FAT of a 512-byte-sector image.
pub const HEAD_BYTES: usize = 1024;
/// Directories may nest this deep below the root by default.
pub const MAX_DEPTH: usize = 64;
/// Longest entry path, in bytes (as for every archive).
pub const MAX_PATH_BYTES: usize = 4096;
/// Entry paths may take this many bytes in total besides four times the volume size.
const PATH_BUDGET_BASE: u64 = 64 * 1024 * 1024;
/// Largest cluster accepted (bytes per sector times sectors per cluster).
const MAX_CLUSTER_BYTES: u64 = 256 * 1024;
/// How much contiguous file data one read of [`FatFileReader`] covers at most.
const MAX_RUN_BYTES: u64 = 1024 * 1024;
/// Size of the blocks of the FAT kept in memory while following chains.
const FAT_BLOCK: u64 = 4096;
/// File name suffixes of floppy disk images (lowercase, with the dot).
pub const FLOPPY_SUFFIXES: &[&str] = &[".img", ".ima", ".flp", ".vfd", ".dsk"];

pub const ATTR_READ_ONLY: u8 = 0x01;
pub const ATTR_HIDDEN: u8 = 0x02;
pub const ATTR_SYSTEM: u8 = 0x04;
pub const ATTR_VOLUME: u8 = 0x08;
pub const ATTR_DIRECTORY: u8 = 0x10;
pub const ATTR_ARCHIVE: u8 = 0x20;
const ATTR_LONG_NAME: u8 = 0x0F;
/// The attribute bits an entry reports.
const ATTR_REPORTED: u8 =
    ATTR_READ_ONLY | ATTR_HIDDEN | ATTR_SYSTEM | ATTR_DIRECTORY | ATTR_ARCHIVE;

const ENTRY: usize = 32;
const DELETED: u8 = 0xE5;
/// Long names hold at most 255 UTF-16 units in at most 20 slots of 13.
const MAX_LFN_SLOTS: usize = 20;
const MAX_LFN_UNITS: usize = 255;
/// Byte offsets of the 13 UTF-16 units in a long-name slot.
const LFN_UNITS: [usize; 13] = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];

/// Whether `lowercase_name` ends with a floppy image suffix after a non-empty stem.
pub fn has_floppy_suffix(lowercase_name: &str) -> bool {
    FLOPPY_SUFFIXES
        .iter()
        .any(|suffix| lowercase_name.len() > suffix.len() && lowercase_name.ends_with(suffix))
}

/// The FAT variant, by the boot sector and the number of clusters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FatType {
    Fat12,
    Fat16,
    Fat32,
}

impl FatType {
    /// Values from this one on end a chain.
    fn end_of_chain(self) -> u32 {
        match self {
            Self::Fat12 => 0xFF8,
            Self::Fat16 => 0xFFF8,
            Self::Fat32 => 0x0FFF_FFF8,
        }
    }
    fn bad(self) -> u32 {
        self.end_of_chain() - 1
    }
}

/// A byte range of an image holding one FAT volume (the whole file for a floppy
/// image, a partition of a disk image).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    pub offset: u64,
    pub len: u64,
}

impl Region {
    /// The whole of an image of `len` bytes.
    pub fn whole(len: u64) -> Self {
        Self { offset: 0, len }
    }
}

/// The layout of a FAT volume, as checked by [`probe`]. Offsets are relative to
/// the start of the volume and lie inside it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Geometry {
    pub fat_type: FatType,
    pub bytes_per_sector: u32,
    pub sectors_per_cluster: u32,
    pub fat_count: u32,
    /// Root folder entries (FAT12/16; 0 for FAT32).
    pub root_entries: u32,
    pub total_sectors: u64,
    pub media: u8,
    /// The boot sector has a BIOS parameter block (DOS 2.0 and later); `false` for
    /// DOS 1.x floppies, recognised by their size and the media byte of the FAT.
    pub has_bpb: bool,
    /// The volume label of the extended boot record, if any (not `NO NAME`).
    pub boot_label: Option<String>,
    /// Byte offset and length of the FAT in use.
    pub fat_start: u64,
    pub fat_bytes: u64,
    /// Byte offset and length of the fixed root folder (FAT12/16).
    pub root_start: u64,
    pub root_bytes: u64,
    /// First cluster of the root folder (FAT32).
    pub root_cluster: u32,
    /// Byte offset of cluster 2.
    pub data_start: u64,
    pub cluster_bytes: u64,
    /// Number of data clusters (valid cluster numbers are 2 to `clusters + 1`).
    pub clusters: u32,
}

impl Geometry {
    /// The highest valid cluster number.
    pub fn max_cluster(&self) -> u32 {
        self.clusters + 1
    }

    fn valid_cluster(&self, cluster: u32) -> bool {
        (2..=self.max_cluster()).contains(&cluster)
    }

    /// Byte offset of `cluster` in the volume (for a valid cluster).
    fn cluster_offset(&self, cluster: u32) -> u64 {
        self.data_start + u64::from(cluster - 2) * self.cluster_bytes
    }

    /// The bytes of the data area.
    pub fn data_bytes(&self) -> u64 {
        u64::from(self.clusters) * self.cluster_bytes
    }
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

/// The FAT volume whose first bytes are `head` (at least 512 of them; up to
/// [`HEAD_BYTES`]) and that is `len` bytes long, or `None` when it is not one: a
/// valid BIOS parameter block (bytes per sector 512 to 4096, sectors per cluster a
/// power of two, reserved sectors at least one, one or two FATs, a FAT media
/// descriptor, a jump instruction or the boot signature, every area inside the
/// volume), or, only when `floppy_name` says the file is named as a floppy image,
/// a DOS 1.x floppy of 160, 180, 320 or 360 KiB with the media byte at the start
/// of its FAT.
pub fn probe(head: &[u8], len: u64, floppy_name: bool) -> Option<Geometry> {
    bpb_geometry(head, len).or_else(|| {
        if floppy_name {
            dos1_geometry(head, len)
        } else {
            None
        }
    })
}

/// Whether the local file at `path` holds a FAT volume ([`probe`], with the file
/// name deciding whether DOS 1.x floppies count). Reads its first kilobyte.
pub fn probe_file(path: &std::path::Path) -> Option<Geometry> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    probe_reader(&mut file, len, has_floppy_suffix(&name))
}

/// [`probe`] for the volume `reader` of `len` bytes, from its first kilobyte
/// (`floppy_name`: see [`probe`]). The reader is read from its current position.
pub fn probe_reader<R: Read + ?Sized>(
    reader: &mut R,
    len: u64,
    floppy_name: bool,
) -> Option<Geometry> {
    let file = reader;
    let mut head = vec![0; HEAD_BYTES];
    let mut filled = 0;
    while filled < head.len() {
        match file.read(&mut head[filled..]) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
    probe(&head[..filled], len, floppy_name)
}

fn is_media(byte: u8) -> bool {
    byte == 0xF0 || byte >= 0xF8
}

#[allow(clippy::too_many_lines)]
fn bpb_geometry(head: &[u8], len: u64) -> Option<Geometry> {
    if head.len() < 512 {
        return None;
    }
    let jump = head[0] == 0xEB || head[0] == 0xE9;
    if !jump && head[510..512] != [0x55, 0xAA] {
        return None;
    }
    let bytes_per_sector = u32::from(u16_at(head, 11));
    if ![512, 1024, 2048, 4096].contains(&bytes_per_sector) {
        return None;
    }
    let sectors_per_cluster = u32::from(head[13]);
    if !sectors_per_cluster.is_power_of_two() || sectors_per_cluster > 128 {
        return None;
    }
    let cluster_bytes = u64::from(bytes_per_sector) * u64::from(sectors_per_cluster);
    if cluster_bytes > MAX_CLUSTER_BYTES {
        return None;
    }
    let reserved = u64::from(u16_at(head, 14));
    let fat_count = u32::from(head[16]);
    let root_entries = u32::from(u16_at(head, 17));
    let total16 = u64::from(u16_at(head, 19));
    let media = head[21];
    let fat16_sectors = u64::from(u16_at(head, 22));
    let total32 = u64::from(u32_at(head, 32));
    if reserved == 0 || !(1..=2).contains(&fat_count) || !is_media(media) {
        return None;
    }
    let total_sectors = if total16 == 0 { total32 } else { total16 };
    let sector = u64::from(bytes_per_sector);
    if total_sectors == 0 || total_sectors.checked_mul(sector)? > len {
        return None;
    }
    let fat32 = fat16_sectors == 0;
    let (fat_sectors, root_cluster, active_fat, label_at) = if fat32 {
        let fat_sectors = u64::from(u32_at(head, 36));
        let flags = u16_at(head, 40);
        let version = u16_at(head, 42);
        if fat_sectors == 0 || version != 0 || root_entries != 0 {
            return None;
        }
        // Bit 7: only one FAT is in use, the one in bits 0–3.
        let active = if flags & 0x80 != 0 {
            u32::from(flags & 0x0F)
        } else {
            0
        };
        if active >= fat_count {
            return None;
        }
        (fat_sectors, u32_at(head, 44), active, 0x42)
    } else {
        (fat16_sectors, 0, 0, 0x26)
    };
    let root_bytes = u64::from(root_entries) * ENTRY as u64;
    let root_sectors = root_bytes.div_ceil(sector);
    let fat_area = fat_sectors.checked_mul(u64::from(fat_count))?;
    let data_sector = reserved.checked_add(fat_area)?.checked_add(root_sectors)?;
    if data_sector >= total_sectors {
        return None;
    }
    let clusters = (total_sectors - data_sector) / u64::from(sectors_per_cluster);
    let fat_type = if fat32 {
        FatType::Fat32
    } else if clusters < 4085 {
        FatType::Fat12
    } else if clusters < 65525 {
        FatType::Fat16
    } else {
        return None;
    };
    // The highest cluster number must stay below the bad-cluster marker.
    let clusters = u32::try_from(clusters).ok()?;
    if clusters == 0 || clusters.checked_add(1)? >= fat_type.bad() {
        return None;
    }
    let fat_bytes = fat_sectors.checked_mul(sector)?;
    let entries = u64::from(clusters) + 2;
    let needed = match fat_type {
        FatType::Fat12 => (entries * 3).div_ceil(2),
        FatType::Fat16 => entries * 2,
        FatType::Fat32 => entries * 4,
    };
    if fat_bytes < needed {
        return None;
    }
    if fat_type == FatType::Fat32
        && !(2..=u64::from(clusters) + 1).contains(&u64::from(root_cluster))
    {
        return None;
    }
    let boot_label = (head.get(label_at) == Some(&0x29))
        .then(|| head.get(label_at + 5..label_at + 16))
        .flatten()
        .and_then(clean_label)
        .filter(|label| label != "NO NAME");
    Some(Geometry {
        fat_type,
        bytes_per_sector,
        sectors_per_cluster,
        fat_count,
        root_entries,
        total_sectors,
        media,
        has_bpb: true,
        boot_label,
        fat_start: (reserved + u64::from(active_fat) * fat_sectors) * sector,
        fat_bytes,
        root_start: (reserved + fat_area) * sector,
        root_bytes,
        root_cluster,
        data_start: data_sector * sector,
        cluster_bytes,
        clusters,
    })
}

/// DOS 1.x floppies: (sectors per cluster, root entries, total sectors, sectors per
/// FAT, media byte).
const DOS1_FLOPPIES: [(u32, u32, u64, u64, u8); 4] = [
    (1, 64, 320, 1, 0xFE),
    (1, 64, 360, 2, 0xFC),
    (2, 112, 640, 1, 0xFF),
    (2, 112, 720, 2, 0xFD),
];

fn dos1_geometry(head: &[u8], len: u64) -> Option<Geometry> {
    let &(sectors_per_cluster, root_entries, total_sectors, fat_sectors, media) = DOS1_FLOPPIES
        .iter()
        .find(|(_, _, total, _, _)| total * 512 == len)?;
    if head.len() < 515 || head[512] != media || head[513..515] != [0xFF, 0xFF] {
        return None;
    }
    let root_start = 512 + 2 * fat_sectors * 512;
    let root_bytes = u64::from(root_entries) * ENTRY as u64;
    let data_start = root_start + root_bytes;
    let cluster_bytes = u64::from(sectors_per_cluster) * 512;
    let clusters = u32::try_from((len - data_start) / cluster_bytes).ok()?;
    Some(Geometry {
        fat_type: FatType::Fat12,
        bytes_per_sector: 512,
        sectors_per_cluster,
        fat_count: 2,
        root_entries,
        total_sectors,
        media,
        has_bpb: false,
        boot_label: None,
        fat_start: 512,
        fat_bytes: fat_sectors * 512,
        root_start,
        root_bytes,
        root_cluster: 0,
        data_start,
        cluster_bytes,
        clusters,
    })
}

/// Why reading a FAT volume failed.
#[derive(Debug, thiserror::Error)]
pub enum FatError {
    #[error("{0}")]
    Io(#[from] io::Error),
    /// The volume is malformed or exceeds a limit; the text says how.
    #[error("{}", crate::i18n::gettext(.0))]
    Invalid(&'static str),
    #[error("{}", crate::i18n::gettext("disk image reading cancelled"))]
    Cancelled,
}

fn invalid(reason: &'static str) -> FatError {
    FatError::Invalid(reason)
}

/// Bounds of one scan.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Directory entries (32-byte slots, long-name slots included) looked at.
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

/// One file or folder of a volume.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FatEntry {
    /// The relative path, components joined with `/`, each a checked name.
    pub path: String,
    pub is_dir: bool,
    /// Data size in bytes (0 for folders).
    pub size: u64,
    /// The first cluster of the data (0 for empty files); valid when `size > 0`.
    pub first_cluster: u32,
    /// Read-only, hidden, system, directory and archive bits.
    pub attributes: u8,
    /// The modification time (local time, two-second resolution).
    pub modified: Option<SystemTime>,
    /// The creation time (local time, 10 ms resolution), when set.
    pub created: Option<SystemTime>,
    /// The last access date (local midnight), when set.
    pub accessed: Option<SystemTime>,
}

/// The creation and last access times of the 32-byte directory entry `raw`:
/// creation date and time at 16 and 14 with hundredths at 13 (0–199: the odd
/// second and the hundredths; larger values are ignored), access date at 18.
/// `None` for a zero (never set) or impossible date.
pub(crate) fn entry_times(raw: &[u8]) -> (Option<SystemTime>, Option<SystemTime>) {
    let hundredths = raw.get(13).copied().unwrap_or(0);
    let created = crate::time::dos_local_time(u16_at(raw, 16), u16_at(raw, 14)).and_then(|time| {
        let extra = if hundredths < 200 {
            std::time::Duration::from_millis(u64::from(hundredths) * 10)
        } else {
            std::time::Duration::ZERO
        };
        time.checked_add(extra)
    });
    let accessed = crate::time::dos_local_time(u16_at(raw, 18), 0);
    (created, accessed)
}

/// What the volume says about itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VolumeInfo {
    /// The label of the root folder, else of the boot sector; `None` when empty.
    pub label: Option<String>,
}

/// A FAT volume in a [`Region`] of an image: its checked geometry. Cheap to clone;
/// the image itself is passed to every call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FatVolume {
    pub region: Region,
    pub geometry: Geometry,
}

/// Bounds-checked reads inside the volume.
fn read_at<R: Read + Seek + ?Sized>(
    reader: &mut R,
    region: Region,
    offset: u64,
    buffer: &mut [u8],
) -> Result<(), FatError> {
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

/// The next link of a chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Link {
    Next(u32),
    End,
}

/// The FAT in use, read in blocks of [`FAT_BLOCK`] bytes as chains are followed.
struct FatTable {
    block: Vec<u8>,
    /// Offset of `block` in the FAT, if loaded.
    block_start: Option<u64>,
}

impl FatTable {
    fn new() -> Self {
        Self {
            block: Vec::new(),
            block_start: None,
        }
    }

    fn bytes<R: Read + Seek + ?Sized>(
        &mut self,
        reader: &mut R,
        volume: &FatVolume,
        offset: u64,
        out: &mut [u8],
    ) -> Result<(), FatError> {
        let geometry = &volume.geometry;
        let wanted = out.len() as u64;
        if offset + wanted > geometry.fat_bytes {
            return Err(invalid(crate::n_!(
                "FAT chain points outside the data area"
            )));
        }
        let cached = self.block_start.is_some_and(|start| {
            offset >= start && offset + wanted <= start + self.block.len() as u64
        });
        if !cached {
            let start = offset / FAT_BLOCK * FAT_BLOCK;
            let start = if offset + wanted > start + FAT_BLOCK {
                offset
            } else {
                start
            };
            let len = FAT_BLOCK.min(geometry.fat_bytes - start);
            self.block.resize(usize::try_from(len).unwrap_or(0), 0);
            read_at(
                reader,
                volume.region,
                geometry.fat_start + start,
                &mut self.block,
            )?;
            self.block_start = Some(start);
        }
        let at = usize::try_from(offset - self.block_start.unwrap_or(0))
            .map_err(|_| invalid(crate::n_!("FAT chain points outside the data area")))?;
        out.copy_from_slice(&self.block[at..at + out.len()]);
        Ok(())
    }

    /// The link after `cluster` (a valid cluster number), checked: free, bad and
    /// reserved values and clusters outside the data area are errors.
    fn next<R: Read + Seek + ?Sized>(
        &mut self,
        reader: &mut R,
        volume: &FatVolume,
        cluster: u32,
    ) -> Result<Link, FatError> {
        let geometry = &volume.geometry;
        let index = u64::from(cluster);
        let value = match geometry.fat_type {
            FatType::Fat12 => {
                let mut raw = [0; 2];
                self.bytes(reader, volume, index + index / 2, &mut raw)?;
                let raw = u32::from(u16::from_le_bytes(raw));
                if cluster % 2 == 1 {
                    raw >> 4
                } else {
                    raw & 0xFFF
                }
            }
            FatType::Fat16 => {
                let mut raw = [0; 2];
                self.bytes(reader, volume, index * 2, &mut raw)?;
                u32::from(u16::from_le_bytes(raw))
            }
            FatType::Fat32 => {
                let mut raw = [0; 4];
                self.bytes(reader, volume, index * 4, &mut raw)?;
                u32::from_le_bytes(raw) & 0x0FFF_FFFF
            }
        };
        let fat_type = geometry.fat_type;
        if value >= fat_type.end_of_chain() {
            Ok(Link::End)
        } else if value == fat_type.bad() {
            Err(invalid(crate::n_!("bad cluster in a FAT chain")))
        } else if value == 0 {
            Err(invalid(crate::n_!("free cluster in a FAT chain")))
        } else if !geometry.valid_cluster(value) {
            Err(invalid(crate::n_!(
                "FAT chain points outside the data area"
            )))
        } else {
            Ok(Link::Next(value))
        }
    }
}

/// The clusters visited, as runs of consecutive cluster numbers (start to end,
/// inclusive): a chain of a few contiguous runs takes a few entries whatever its
/// length, a fragmented one at most an entry per cluster it visited.
struct Visited {
    runs: BTreeMap<u32, u32>,
}

impl Visited {
    fn new() -> Self {
        Self {
            runs: BTreeMap::new(),
        }
    }

    /// Marks `cluster`; `false` when it was marked already.
    fn insert(&mut self, cluster: u32) -> bool {
        let before = self
            .runs
            .range(..=cluster)
            .next_back()
            .map(|(&start, &end)| (start, end));
        if let Some((_, end)) = before
            && end >= cluster
        {
            return false;
        }
        let after = cluster
            .checked_add(1)
            .and_then(|next| self.runs.get(&next).copied().map(|end| (next, end)));
        let start = match before {
            Some((start, end)) if end.checked_add(1) == Some(cluster) => start,
            _ => cluster,
        };
        let end = match after {
            Some((next, end)) => {
                self.runs.remove(&next);
                end
            }
            None => cluster,
        };
        self.runs.insert(start, end);
        true
    }
}

/// Where a folder's entries are.
#[derive(Clone, Copy)]
enum DirSource {
    /// The fixed root folder of FAT12/16.
    Fixed,
    /// A cluster chain from this cluster.
    Chain(u32),
}

struct Pending {
    source: DirSource,
    path: String,
    depth: usize,
}

/// The long-name slots seen before a short entry.
struct LongName {
    units: [u16; MAX_LFN_SLOTS * 13],
    slots: u8,
    /// The sequence number the next slot must have; 0 when the run is complete.
    next: u8,
    checksum: u8,
    active: bool,
}

impl LongName {
    fn new() -> Self {
        Self {
            units: [0xFFFF; MAX_LFN_SLOTS * 13],
            slots: 0,
            next: 0,
            checksum: 0,
            active: false,
        }
    }

    fn reset(&mut self) {
        self.active = false;
    }

    fn slot(&mut self, entry: &[u8]) {
        let order = entry[0];
        let sequence = order & 0x1F;
        if order & 0x40 != 0 {
            if sequence == 0 || usize::from(sequence) > MAX_LFN_SLOTS {
                self.reset();
                return;
            }
            self.units.fill(0xFFFF);
            self.slots = sequence;
            self.next = sequence;
            self.checksum = entry[13];
            self.active = true;
        } else if !self.active
            || sequence == 0
            || sequence != self.next
            || entry[13] != self.checksum
        {
            self.reset();
            return;
        }
        let base = usize::from(sequence - 1) * 13;
        for (index, &at) in LFN_UNITS.iter().enumerate() {
            self.units[base + index] = u16_at(entry, at);
        }
        self.next = sequence - 1;
    }

    /// The long name for the short entry `short` (its 11 name bytes), when the run
    /// is complete, its checksum matches and it decodes; resets the run.
    fn take(&mut self, short: &[u8]) -> Option<String> {
        let complete = self.active && self.next == 0 && self.checksum == short_checksum(short);
        self.reset();
        if !complete {
            return None;
        }
        let units = &self.units[..usize::from(self.slots) * 13];
        let end = units
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(units.len());
        if end == 0 || end > MAX_LFN_UNITS {
            return None;
        }
        char::decode_utf16(units[..end].iter().copied())
            .collect::<Result<String, _>>()
            .ok()
    }
}

/// The checksum of an 8.3 name that long-name slots carry.
pub fn short_checksum(short: &[u8]) -> u8 {
    short
        .iter()
        .take(11)
        .fold(0_u8, |sum, &byte| sum.rotate_right(1).wrapping_add(byte))
}

/// Code page 437, bytes 0x80 to 0xFF.
const CP437_HIGH: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{A0}";

fn cp437(byte: u8) -> char {
    if byte < 0x80 {
        char::from(byte)
    } else {
        CP437_HIGH
            .chars()
            .nth(usize::from(byte - 0x80))
            .unwrap_or(char::REPLACEMENT_CHARACTER)
    }
}

fn decode_short(bytes: &[u8], lowercase: bool) -> String {
    let end = bytes
        .iter()
        .rposition(|&byte| byte != b' ')
        .map_or(0, |last| last + 1);
    bytes[..end]
        .iter()
        .map(|&byte| {
            let c = cp437(byte);
            if lowercase { c.to_ascii_lowercase() } else { c }
        })
        .collect()
}

/// The upper-case form of the UTF-16 unit `unit` as FAT matches names: the
/// simple (one character for one) Unicode upper-case mapping within the Basic
/// Multilingual Plane, as Windows' up-case table maps long names (so `ß` stays
/// `ß`, not `SS`); surrogates and other units are themselves. 8.3 names hold
/// upper-case OEM characters already.
pub fn upper_unit(unit: u16) -> u16 {
    let Some(c) = char::from_u32(u32::from(unit)) else {
        return unit;
    };
    let mut upper = c.to_uppercase();
    match (upper.next(), upper.next()) {
        (Some(single), None) => u16::try_from(u32::from(single)).unwrap_or(unit),
        _ => unit,
    }
}

/// Whether `left` and `right` name the same entry of a FAT folder: equal once
/// each UTF-16 unit is upper-cased ([`upper_unit`]). The one name comparison
/// of FAT, for the writer's collision checks and for looking names up.
pub fn same_name(left: &str, right: &str) -> bool {
    let mut left = left.encode_utf16();
    let mut right = right.encode_utf16();
    loop {
        match (left.next(), right.next()) {
            (None, None) => return true,
            (Some(a), Some(b)) if a == b || upper_unit(a) == upper_unit(b) => {}
            _ => return false,
        }
    }
}

/// The 8.3 name of a directory entry: base and extension without padding, the
/// first byte 0x05 meaning 0xE5, with the NT lower-case flags (byte 12).
fn short_name(entry: &[u8]) -> String {
    let mut base = [0; 8];
    base.copy_from_slice(&entry[..8]);
    if base[0] == 0x05 {
        base[0] = DELETED;
    }
    let flags = entry[12];
    let base = decode_short(&base, flags & 0x08 != 0);
    let extension = decode_short(&entry[8..11], flags & 0x10 != 0);
    if extension.is_empty() {
        base
    } else {
        format!("{base}.{extension}")
    }
}

/// A label without padding and control characters; `None` when empty.
fn clean_label(raw: &[u8]) -> Option<String> {
    let text: String = decode_short(raw, false)
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    let text = text.trim().to_owned();
    (!text.is_empty()).then_some(text)
}

fn is_safe_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name
            .chars()
            .any(|c| c == '/' || c == '\\' || c == ':' || c.is_control())
}

impl FatVolume {
    /// The FAT volume in `region` of `reader`, checked by [`probe`] (`floppy_name`:
    /// whether DOS 1.x floppies without a parameter block are accepted).
    pub fn open<R: Read + Seek + ?Sized>(
        reader: &mut R,
        region: Region,
        floppy_name: bool,
    ) -> Result<Self, FatError> {
        let len = usize::try_from(region.len.min(HEAD_BYTES as u64)).unwrap_or(HEAD_BYTES);
        let mut head = vec![0; len];
        read_at(reader, region, 0, &mut head)?;
        let geometry = probe(&head, region.len, floppy_name)
            .ok_or(invalid(crate::n_!("not a FAT disk image")))?;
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
        visit: &mut dyn FnMut(FatEntry) -> Result<(), E>,
    ) -> Result<VolumeInfo, E>
    where
        R: Read + Seek + ?Sized,
        E: From<FatError>,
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
            label: None,
            cancel,
        };
        let root = if self.geometry.fat_type == FatType::Fat32 {
            DirSource::Chain(self.geometry.root_cluster)
        } else {
            DirSource::Fixed
        };
        let mut pending = VecDeque::from([Pending {
            source: root,
            path: String::new(),
            depth: 0,
        }]);
        while let Some(directory) = pending.pop_front() {
            scan.directory(&directory, &mut pending, visit)?;
        }
        Ok(VolumeInfo {
            label: scan.label.or_else(|| self.geometry.boot_label.clone()),
        })
    }

    /// Streams the `size` bytes of the file starting at `first_cluster` from
    /// `reader` (the whole image), following and checking its chain.
    pub fn file_reader<R: Read + Seek>(
        &self,
        reader: R,
        first_cluster: u32,
        size: u64,
    ) -> FatFileReader<R> {
        FatFileReader {
            inner: reader,
            volume: self.clone(),
            fat: FatTable::new(),
            visited: Visited::new(),
            first: Some(first_cluster),
            last: 0,
            peeked: None,
            run_left: 0,
            remaining: size,
        }
    }
}

struct Scan<'a, R: ?Sized> {
    volume: &'a FatVolume,
    reader: &'a mut R,
    fat: FatTable,
    /// Directory clusters read so far.
    visited: Visited,
    records: usize,
    limits: Limits,
    path_budget: u64,
    label: Option<String>,
    cancel: &'a CancelToken,
}

impl<R: Read + Seek + ?Sized> Scan<'_, R> {
    fn check_cancelled(&self) -> Result<(), FatError> {
        if self.cancel.is_cancelled() {
            Err(FatError::Cancelled)
        } else {
            Ok(())
        }
    }

    /// Reads the folder `directory`, visiting its entries and queueing its
    /// subfolders.
    fn directory<E: From<FatError>>(
        &mut self,
        directory: &Pending,
        pending: &mut VecDeque<Pending>,
        visit: &mut dyn FnMut(FatEntry) -> Result<(), E>,
    ) -> Result<(), E> {
        let volume = self.volume;
        let geometry = &volume.geometry;
        let mut long = LongName::new();
        let mut buffer = Vec::new();
        match directory.source {
            DirSource::Fixed => {
                // In pieces of one sector: at most 2 MiB in all.
                let sector = u64::from(geometry.bytes_per_sector);
                let mut at = 0;
                while at < geometry.root_bytes {
                    self.check_cancelled()?;
                    let len = sector.min(geometry.root_bytes - at);
                    buffer.resize(usize::try_from(len).unwrap_or(0), 0);
                    read_at(
                        self.reader,
                        volume.region,
                        geometry.root_start + at,
                        &mut buffer,
                    )?;
                    if self.entries(&buffer, directory, &mut long, pending, visit)? {
                        break;
                    }
                    at += len;
                }
            }
            DirSource::Chain(first) => {
                if !geometry.valid_cluster(first) {
                    return Err(invalid(crate::n_!("FAT folder lies outside the data area")).into());
                }
                buffer.resize(usize::try_from(geometry.cluster_bytes).unwrap_or(0), 0);
                let mut cluster = first;
                loop {
                    self.check_cancelled()?;
                    if !self.visited.insert(cluster) {
                        return Err(invalid(crate::n_!("FAT folder loop")).into());
                    }
                    read_at(
                        self.reader,
                        volume.region,
                        geometry.cluster_offset(cluster),
                        &mut buffer,
                    )?;
                    if self.entries(&buffer, directory, &mut long, pending, visit)? {
                        break;
                    }
                    match self.fat.next(self.reader, volume, cluster)? {
                        Link::Next(next) => cluster = next,
                        Link::End => break,
                    }
                }
            }
        }
        Ok(())
    }

    /// Handles the 32-byte entries in `bytes`; `true` at the end marker.
    fn entries<E: From<FatError>>(
        &mut self,
        bytes: &[u8],
        directory: &Pending,
        long: &mut LongName,
        pending: &mut VecDeque<Pending>,
        visit: &mut dyn FnMut(FatEntry) -> Result<(), E>,
    ) -> Result<bool, E> {
        for entry in bytes.as_chunks::<ENTRY>().0 {
            if entry[0] == 0 {
                return Ok(true);
            }
            self.records += 1;
            if self.records > self.limits.max_records {
                return Err(invalid(crate::n_!("archive entry limit exceeded")).into());
            }
            if entry[0] == DELETED {
                long.reset();
                continue;
            }
            let attributes = entry[11];
            if attributes == ATTR_LONG_NAME {
                long.slot(entry);
                continue;
            }
            let raw = &entry[..11];
            let long_name = long.take(raw);
            if attributes & ATTR_VOLUME != 0 {
                if directory.path.is_empty() && self.label.is_none() {
                    self.label = clean_label(raw);
                }
                continue;
            }
            if raw == b".          " || raw == b"..         " {
                continue;
            }
            if let Some(entry) = self.entry(entry, long_name, directory, pending)? {
                visit(entry)?;
            }
        }
        Ok(false)
    }

    fn entry(
        &mut self,
        entry: &[u8],
        long_name: Option<String>,
        directory: &Pending,
        pending: &mut VecDeque<Pending>,
    ) -> Result<Option<FatEntry>, FatError> {
        let volume = self.volume;
        let geometry = &volume.geometry;
        let name = if let Some(name) = long_name.filter(|name| is_safe_name(name)) {
            name
        } else {
            let name = short_name(entry);
            if !is_safe_name(&name) {
                return Err(invalid(crate::n_!("unsafe name in FAT disk image")));
            }
            name
        };
        let path = if directory.path.is_empty() {
            name
        } else {
            format!("{}/{name}", directory.path)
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
        let attributes = entry[11];
        let high = if geometry.fat_type == FatType::Fat32 {
            u32::from(u16_at(entry, 20)) << 16
        } else {
            0
        };
        let first_cluster = high | u32::from(u16_at(entry, 26));
        let modified = crate::time::dos_local_time(u16_at(entry, 24), u16_at(entry, 22));
        let (created, accessed) = entry_times(entry);
        let is_dir = attributes & ATTR_DIRECTORY != 0;
        let mut size = u64::from(u32_at(entry, 28));
        if is_dir {
            if !geometry.valid_cluster(first_cluster) {
                return Err(invalid(crate::n_!("FAT folder lies outside the data area")));
            }
            if directory.depth >= self.limits.max_depth {
                return Err(invalid(crate::n_!(
                    "disk image folder nesting limit exceeded"
                )));
            }
            pending.push_back(Pending {
                source: DirSource::Chain(first_cluster),
                path: path.clone(),
                depth: directory.depth + 1,
            });
            size = 0;
        } else if size > 0 {
            if !geometry.valid_cluster(first_cluster) {
                return Err(invalid(crate::n_!("FAT file lies outside the data area")));
            }
            if size > geometry.data_bytes() {
                return Err(invalid(crate::n_!(
                    "FAT file is larger than the disk image"
                )));
            }
        }
        Ok(Some(FatEntry {
            path,
            is_dir,
            size,
            first_cluster: if size > 0 { first_cluster } else { 0 },
            attributes: attributes & ATTR_REPORTED,
            modified,
            created,
            accessed,
        }))
    }
}

fn data_error(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, crate::i18n::gettext(reason))
}

fn chain_error(error: FatError) -> io::Error {
    match error {
        FatError::Io(error) => error,
        FatError::Invalid(reason) => data_error(reason),
        FatError::Cancelled => {
            io::Error::other(crate::i18n::gettext("disk image reading cancelled"))
        }
    }
}

/// Reads a file's data along its cluster chain, a contiguous run of clusters at
/// a time. Fails with `InvalidData` when the chain loops, ends before the
/// declared size or holds an invalid cluster, and with `UnexpectedEof` when the
/// image ends early. Stops after the declared size.
pub struct FatFileReader<R> {
    inner: R,
    volume: FatVolume,
    fat: FatTable,
    visited: Visited,
    /// The first cluster, until the first read.
    first: Option<u32>,
    /// The last cluster of the current run.
    last: u32,
    /// The link after `last`, read while looking for the end of the run.
    peeked: Option<Link>,
    run_left: u64,
    remaining: u64,
}

impl<R: Read + Seek> FatFileReader<R> {
    fn mark(&mut self, cluster: u32) -> io::Result<()> {
        if self.visited.insert(cluster) {
            Ok(())
        } else {
            Err(data_error(crate::n_!("FAT chain loop")))
        }
    }

    /// Finds the next run of contiguous clusters.
    fn next_run(&mut self) -> io::Result<()> {
        let geometry = &self.volume.geometry;
        let cluster_bytes = geometry.cluster_bytes;
        let start = if let Some(first) = self.first.take() {
            if !geometry.valid_cluster(first) {
                return Err(data_error(crate::n_!(
                    "FAT file lies outside the data area"
                )));
            }
            first
        } else {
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
                        "FAT chain ends before the end of the file"
                    )));
                }
            }
        };
        self.mark(start)?;
        self.last = start;
        let mut run = cluster_bytes;
        while run < self.remaining && run < MAX_RUN_BYTES {
            let link = self
                .fat
                .next(&mut self.inner, &self.volume, self.last)
                .map_err(chain_error)?;
            match link {
                Link::Next(next) if next == self.last + 1 => {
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
        let geometry = &self.volume.geometry;
        let offset = geometry.cluster_offset(start);
        if offset + run > self.volume.region.len {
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

impl<R: Read + Seek> Read for FatFileReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() || self.remaining == 0 {
            return Ok(0);
        }
        if self.run_left == 0 {
            self.next_run()?;
        }
        let len = (buffer.len() as u64).min(self.run_left).min(self.remaining);
        let len = usize::try_from(len).unwrap_or(buffer.len());
        let count = self.inner.read(&mut buffer[..len])?;
        if count == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated disk image",
            ));
        }
        self.run_left -= count as u64;
        self.remaining -= count as u64;
        Ok(count)
    }
}

/// The test image writer, shared by the unit tests of the crate.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[path = "../../../tests/support/fat_builder.rs"]
pub mod test_builder;

#[cfg(test)]
mod tests;

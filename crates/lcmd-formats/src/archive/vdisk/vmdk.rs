//! VMDK images (`VMware`): hosted sparse extents (`KDMV`, versions 1 to 3: a
//! grain directory of grain tables, read on demand; zero grains; compressed
//! grains of streamOptimized images with their footer), and text descriptors
//! (standalone, or embedded in a sparse extent) listing extents: `FLAT` and
//! `VMFS` (raw bytes of a file), `SPARSE` (a hosted sparse extent) and `ZERO`.
//! Extents in other files (monolithicFlat, twoGbMaxExtentSparse/Flat, vmfs)
//! are read only for a local image, and only from plain file names in its
//! folder. `ESXi` snapshot extents (`VMFSSPARSE`, `SESPARSE`: vmfsSparse and
//! seSparse delta disks) are read by `vmdk_esx.rs`; opened by themselves,
//! without their descriptor, they are refused (they have no parent link).
//! Raw device mappings are refused. All fields are little-endian.
//!
//! Delta links (`VMware` "Virtual Disk Format 5.0", the descriptor): a
//! descriptor whose `parentCID` is not `ffffffff` is a child of the image
//! whose own `CID` has that value, named by `parentFileNameHint` (an
//! untrusted path: only `parent.rs` resolves it). Its disk carries a
//! [`ParentLink`] with that CID as the identity, and every VMDK reports its
//! own `CID` as its [`Identity`]. In a child, a grain whose table entry is 0
//! and the grains of a missing grain table read through the parent
//! ([`Backing::Parent`]); zero grains stay zeros.
//!
//! Writing: a sparse extent opened as the image (monolithicSparse, a child
//! too) is written through `vmdk_write.rs`, a compressed one
//! (streamOptimized) through `vmdk_stream_write.rs`, and a descriptor whose
//! extents are flat or sparse files next to it (monolithicFlat,
//! twoGbMaxExtentFlat, twoGbMaxExtentSparse, vmfs) through
//! `vmdk_extent_write.rs`. Read-only: `ESXi` snapshots, descriptors with
//! compressed, read-only, inaccessible or zero extents, and descriptors
//! whose extent files are links or special files, overlap or are the
//! descriptor itself ([`super::vmdk_extent_write::ExtentFiles`]).
use std::collections::VecDeque;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, Mutex};

use crate::i18n::{Fill, gettext};
use crate::n_;
use crate::vfs::ReadSeek;

use super::container::{
    Container, ContainerInput, ContainerKind, ContainerProbe, SiblingFiles, Siblings,
};
use super::device::{
    Backing, BlockMap, Chunk, Codec, Disk, Extent, FileAccess, Identity, MAX_CHUNK_BYTES,
    MAX_IMAGE_FILES, MAX_STORED_CHUNK_BYTES, ParentLink, WriteSupport,
};
use super::{DiskError, MAX_BLOCKS, invalid, le32, le64, read_at};

const MAGIC: &[u8; 4] = b"KDMV";
pub(super) const SECTOR: u64 = 512;
/// The text a descriptor starts with.
const DESCRIPTOR_START: &[u8] = b"# Disk DescriptorFile";
/// Largest descriptor read (embedded or standalone).
pub(super) const MAX_DESCRIPTOR_BYTES: u64 = 1024 * 1024;
/// Most extents a descriptor may list.
pub(super) const MAX_EXTENTS: usize = MAX_IMAGE_FILES as usize;
/// Largest grain: compressed grains decode into a chunk of the disk reader.
pub(super) const MAX_GRAIN_BYTES: u64 = MAX_CHUNK_BYTES;
/// Most entries of a grain table (the format uses 512).
const MAX_GT_ENTRIES: u32 = 4096;
/// Grain tables a map keeps.
pub(super) const GT_CACHE: usize = 64;
/// Grain markers (stored sizes of compressed grains) a map keeps.
const MARKER_CACHE: usize = 64;
/// `gdOffset` of streamOptimized images whose grain directory is at the end.
pub(super) const GD_AT_END: u64 = u64::MAX;

const FLAG_NEWLINE_TEST: u32 = 1;
/// The extent has a redundant grain directory (at `rgdOffset`).
pub(super) const FLAG_REDUNDANT: u32 = 1 << 1;
const FLAG_ZERO_GRAIN: u32 = 1 << 2;
pub(super) const FLAG_COMPRESSED: u32 = 1 << 16;
/// Grains and tables are preceded by markers (streamOptimized).
pub(super) const FLAG_MARKERS: u32 = 1 << 17;
/// The grain table entry of a zero grain (with [`FLAG_ZERO_GRAIN`]).
const ZERO_GRAIN: u32 = 1;
/// The `parentCID` of an image without a parent.
const NO_PARENT: u32 = 0xFFFF_FFFF;
/// Longest `parentFileNameHint` accepted, in bytes.
const MAX_PARENT_HINT: usize = 4096;
/// What a VMDK's [`Identity`] is called (the descriptor's key).
const CID: &str = "CID";

/// Refused for the data file of an `ESXi` snapshot opened by itself.
pub const ESX_EXTENT_MESSAGE: &str =
    // Translators: ESXi is VMware's hypervisor; a descriptor is the small
    // .vmdk text file that names the data files of a disk.
    n_!(
        "this file holds the data of an ESXi snapshot disk: open the .vmdk descriptor file that names it instead"
    );
/// Why `ESXi` snapshot disks are read-only.
pub const ESX_WRITE_MESSAGE: &str =
    // Translators: ESXi is VMware's hypervisor; seSparse and vmfsSparse are
    // names of formats of its snapshot disks: keep them as they are.
    n_!("ESXi snapshot disks (seSparse, vmfsSparse) cannot be changed");
/// Refused for raw device mappings and physical disks.
pub const DEVICE_MESSAGE: &str =
    n_!("VMDK images of physical disks and raw device mappings are not supported");
/// Why compressed VMDK extents named by a descriptor file are read-only.
pub const STREAM_EXTENT_WRITE_MESSAGE: &str =
    // Translators: VMDK is the disk image format of VMware; extent files hold
    // the data of a disk described by a separate .vmdk text file.
    n_!("VMDK images whose separate extent files are compressed cannot be changed");
/// Why VMDK descriptors with read-only, inaccessible or zero extents are
/// read-only.
pub const EXTENT_ACCESS_WRITE_MESSAGE: &str =
    // Translators: VMDK is the disk image format of VMware; extents are the
    // parts of a disk, each kept in a file or left empty.
    n_!("VMDK images with read-only, inaccessible or empty extents cannot be changed");
/// Why VMDK descriptors whose extent files are not distinct regular files
/// are read-only.
pub const EXTENT_LINK_WRITE_MESSAGE: &str =
    // Translators: VMDK is the disk image format of VMware; extent files hold
    // the data of a disk described by a separate .vmdk text file.
    n_!(
        "VMDK images whose extent files are links, special files, the descriptor itself or used twice cannot be changed"
    );
/// Refused for images whose extents lie in other files, inside another archive.
pub const SPLIT_IN_ARCHIVE_MESSAGE: &str = n_!(
    "this VMDK image keeps its data in other files: it can be opened only from a folder, not inside another archive"
);

/// The fields of a sparse extent header.
#[derive(Clone, Copy, Debug)]
pub(super) struct Header {
    pub flags: u32,
    pub capacity: u64,
    pub grain: u64,
    pub descriptor_at: u64,
    pub descriptor_sectors: u64,
    pub gt_entries: u32,
    /// The sector of the redundant grain directory (with [`FLAG_REDUNDANT`]).
    pub rgd_at: u64,
    pub gd_at: u64,
}

pub(super) fn header(bytes: &[u8; 512]) -> Result<Header, DiskError> {
    if &bytes[..4] != MAGIC {
        return Err(invalid(crate::n_!("not a VMDK sparse extent")));
    }
    if !(1..=3).contains(&le32(bytes, 4)) {
        return Err(invalid(crate::n_!("unsupported VMDK version")));
    }
    let flags = le32(bytes, 8);
    if flags & FLAG_NEWLINE_TEST != 0 && bytes[73..77] != *b"\n \r\n" {
        return Err(invalid(crate::n_!(
            "the VMDK image was damaged by a text-mode file transfer"
        )));
    }
    Ok(Header {
        flags,
        capacity: le64(bytes, 12),
        grain: le64(bytes, 20),
        descriptor_at: le64(bytes, 28),
        descriptor_sectors: le64(bytes, 36),
        gt_entries: le32(bytes, 44),
        rgd_at: le64(bytes, 48),
        gd_at: le64(bytes, 56),
    })
}

/// A checked sparse extent: where its grain tables are.
#[derive(Clone, Debug)]
pub(super) struct Sparse {
    /// The image file it is in.
    pub file: u32,
    pub file_len: u64,
    pub capacity_bytes: u64,
    pub grain_bytes: u64,
    pub gt_entries: u32,
    /// The sector of each grain table (0: none, its grains read as zeros).
    pub gd: Arc<[u32]>,
    pub compressed: bool,
    pub zero_grains: bool,
    /// How unallocated grains read: zeros, or the parent disk's bytes (a
    /// delta link).
    pub unallocated: Backing,
    /// Grains must start at or after this byte (the end of the headers and
    /// grain directory of a vmfsSparse extent; 0: not checked).
    pub data_from: u64,
}

/// Reads and checks the sparse extent header of `reader` (`len` bytes, image
/// file `file`) and its grain directory. Returns the extent and its header.
pub(super) fn sparse<R: Read + Seek + ?Sized>(
    reader: &mut R,
    len: u64,
    file: u32,
) -> Result<(Sparse, Header), DiskError> {
    let mut bytes = [0; 512];
    read_at(reader, len, 0, &mut bytes)?;
    let mut header = header(&bytes)?;
    let compressed = header.flags & FLAG_COMPRESSED != 0;
    if header.gd_at == GD_AT_END {
        // streamOptimized: the header is repeated, with the grain directory, in
        // a footer before the end-of-stream marker.
        let footer_at = len
            .checked_sub(2 * SECTOR)
            .ok_or(invalid(crate::n_!("the VMDK footer is missing")))?;
        read_at(reader, len, footer_at, &mut bytes)?;
        let footer =
            self::header(&bytes).map_err(|_| invalid(crate::n_!("the VMDK footer is damaged")))?;
        if footer.gd_at == GD_AT_END {
            return Err(invalid(crate::n_!("the VMDK footer is damaged")));
        }
        header.gd_at = footer.gd_at;
    }
    let grain = header.grain;
    if !grain.is_power_of_two() || grain.saturating_mul(SECTOR) > MAX_GRAIN_BYTES {
        return Err(invalid(crate::n_!("unsupported VMDK grain size")));
    }
    let grain_bytes = grain * SECTOR;
    if !(1..=MAX_GT_ENTRIES).contains(&header.gt_entries) {
        return Err(invalid(crate::n_!("unsupported VMDK grain table size")));
    }
    let capacity_bytes = header
        .capacity
        .checked_mul(SECTOR)
        .ok_or(invalid(crate::n_!("the VMDK disk is too large")))?;
    let tables = header
        .capacity
        .div_ceil(grain)
        .div_ceil(u64::from(header.gt_entries));
    if tables > MAX_BLOCKS {
        return Err(invalid(crate::n_!(
            "the disk image block table is too large"
        )));
    }
    let gd = directory(reader, len, header.gd_at, tables, header.gt_entries)?;
    Ok((
        Sparse {
            file,
            file_len: len,
            capacity_bytes,
            grain_bytes,
            gt_entries: header.gt_entries,
            gd: Arc::from(gd),
            compressed,
            zero_grains: header.flags & FLAG_ZERO_GRAIN != 0,
            unallocated: Backing::Zero,
            data_from: 0,
        },
        header,
    ))
}

/// The grain directory of `tables` entries at sector `sector` of `reader`
/// (`len` bytes): the sector of each grain table, every one checked to lie
/// inside the file with its `gt_entries` entries.
pub(super) fn directory<R: Read + Seek + ?Sized>(
    reader: &mut R,
    len: u64,
    sector: u64,
    tables: u64,
    gt_entries: u32,
) -> Result<Vec<u32>, DiskError> {
    let gd_at = sector.checked_mul(SECTOR);
    let gd_end = gd_at.and_then(|at| at.checked_add(tables * 4));
    if sector == 0 || gd_end.is_none_or(|end| end > len) {
        return Err(invalid(crate::n_!(
            "the VMDK grain directory lies outside the image"
        )));
    }
    let gd_at = gd_at.unwrap_or_default();
    let tables = usize::try_from(tables)
        .map_err(|_| invalid(crate::n_!("the disk image block table is too large")))?;
    let mut gd = Vec::with_capacity(tables);
    let mut chunk = vec![0; super::TABLE_CHUNK];
    let gt_bytes = u64::from(gt_entries) * 4;
    while gd.len() < tables {
        let count = (tables - gd.len()).min(super::TABLE_CHUNK / 4);
        let bytes = &mut chunk[..count * 4];
        read_at(reader, len, gd_at + gd.len() as u64 * 4, bytes)?;
        for raw in bytes.as_chunks::<4>().0 {
            let sector = u32::from_le_bytes(*raw);
            let fits = u64::from(sector)
                .checked_mul(SECTOR)
                .and_then(|at| at.checked_add(gt_bytes))
                .is_some_and(|end| end <= len);
            if sector != 0 && !fits {
                return Err(invalid(crate::n_!(
                    "a VMDK grain table lies outside the image"
                )));
            }
            gd.push(sector);
        }
    }
    Ok(gd)
}

/// How one extent of the disk is stored.
#[derive(Debug)]
pub(super) enum Storage {
    Zero,
    /// The bytes of image file `file` from `offset` on.
    Flat {
        file: u32,
        offset: u64,
    },
    Sparse(Sparse),
    /// An `ESXi` seSparse extent (`vmdk_esx.rs`).
    SeSparse(super::vmdk_esx::SeSparse),
}

/// An extent of the disk: `len` bytes from logical byte `start`.
#[derive(Debug)]
pub(super) struct Part {
    pub start: u64,
    pub len: u64,
    pub storage: Storage,
}

/// Grain tables and grain markers read on demand, the most recent first.
/// A grain table: (part, table number) and its entries.
type CachedTable = ((usize, u32), Arc<[u32]>);

#[derive(Debug, Default)]
struct Cache {
    /// ((part, table), entries).
    tables: VecDeque<CachedTable>,
    /// ((file, sector), stored size of the compressed grain there).
    markers: VecDeque<((u32, u32), u32)>,
}

/// The map of a VMDK disk: its extents in order.
#[derive(Debug)]
pub(super) struct VmdkMap {
    pub(super) parts: Vec<Part>,
    cache: Mutex<Cache>,
}

fn damaged(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, crate::i18n::gettext(message))
}

impl VmdkMap {
    pub(super) fn new(parts: Vec<Part>) -> Self {
        Self {
            parts,
            cache: Mutex::new(Cache::default()),
        }
    }

    fn cache(&self) -> io::Result<std::sync::MutexGuard<'_, Cache>> {
        self.cache
            .lock()
            .map_err(|_| io::Error::other("disk image cache poisoned"))
    }

    /// Grain table `table` of the sparse extent of part `part`.
    fn table(
        &self,
        part: usize,
        sparse: &Sparse,
        table: u32,
        files: &mut dyn FileAccess,
    ) -> io::Result<Arc<[u32]>> {
        {
            let mut cache = self.cache()?;
            let at = cache
                .tables
                .iter()
                .position(|(key, _)| *key == (part, table));
            if let Some(entry) = at.and_then(|at| cache.tables.remove(at)) {
                let entries = Arc::clone(&entry.1);
                cache.tables.push_front(entry);
                return Ok(entries);
            }
        }
        let sector = usize::try_from(table)
            .ok()
            .and_then(|table| sparse.gd.get(table))
            .copied()
            .ok_or_else(|| damaged(crate::n_!("a VMDK grain lies outside the grain directory")))?;
        // Checked against the file size when the directory was read.
        let mut bytes = vec![0; sparse.gt_entries as usize * 4];
        let file = files.file(sparse.file)?;
        file.seek(SeekFrom::Start(u64::from(sector) * SECTOR))?;
        file.read_exact(&mut bytes)?;
        let entries: Arc<[u32]> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|raw| u32::from_le_bytes(*raw))
            .collect();
        let mut cache = self.cache()?;
        cache
            .tables
            .push_front(((part, table), Arc::clone(&entries)));
        cache.tables.truncate(GT_CACHE);
        Ok(entries)
    }

    /// The stored size of the compressed grain at `sector` of `sparse`'s file.
    fn marker(&self, sparse: &Sparse, sector: u32, files: &mut dyn FileAccess) -> io::Result<u32> {
        let key = (sparse.file, sector);
        if let Some((_, size)) = self.cache()?.markers.iter().find(|(seen, _)| *seen == key) {
            return Ok(*size);
        }
        let mut marker = [0; 12];
        let file = files.file(sparse.file)?;
        file.seek(SeekFrom::Start(u64::from(sector) * SECTOR))?;
        file.read_exact(&mut marker)?;
        let size = le32(&marker, 8);
        let mut cache = self.cache()?;
        cache.markers.push_front((key, size));
        cache.markers.truncate(MARKER_CACHE);
        Ok(size)
    }

    fn sparse_extent(
        &self,
        part: usize,
        sparse: &Sparse,
        within: u64,
        files: &mut dyn FileAccess,
    ) -> io::Result<Extent> {
        let grain = within / sparse.grain_bytes;
        let in_grain = within % sparse.grain_bytes;
        let gt_entries = u64::from(sparse.gt_entries);
        let table = u32::try_from(grain / gt_entries)
            .map_err(|_| damaged(crate::n_!("a VMDK grain lies outside the grain directory")))?;
        let zeros = |len| {
            Ok(Extent {
                len,
                backing: Backing::Zero,
            })
        };
        let unallocated = |len| {
            Ok(Extent {
                len,
                backing: sparse.unallocated,
            })
        };
        let has_table = usize::try_from(table)
            .ok()
            .and_then(|table| sparse.gd.get(table))
            .is_some_and(|sector| *sector != 0);
        if !has_table {
            // The whole grain table is unallocated.
            let table_end = (u64::from(table) + 1) * gt_entries * sparse.grain_bytes;
            return unallocated(table_end - within);
        }
        let entries = self.table(part, sparse, table, files)?;
        let first = usize::try_from(grain % gt_entries).unwrap_or(usize::MAX);
        let entry = entries.get(first).copied().unwrap_or(0);
        let is_zero = |entry: u32| entry == ZERO_GRAIN && sparse.zero_grains;
        // Grains after this one in the table that read the same way: also
        // unallocated, also zero, or (uncompressed) stored right after it.
        let grain_sectors = sparse.grain_bytes / SECTOR;
        let mut run = 1_u64;
        for (count, next) in (1_u64..).zip(entries.iter().skip(first.saturating_add(1))) {
            let follows = if entry == 0 {
                *next == 0
            } else if is_zero(entry) {
                is_zero(*next)
            } else {
                !sparse.compressed
                    && !is_zero(*next)
                    && u64::from(entry) + count * grain_sectors == u64::from(*next)
            };
            if !follows {
                break;
            }
            run = count + 1;
        }
        let left = run * sparse.grain_bytes - in_grain;
        if entry == 0 {
            return unallocated(left);
        }
        if is_zero(entry) {
            return zeros(left);
        }
        let at = u64::from(entry) * SECTOR;
        if at < sparse.data_from {
            return Err(damaged(crate::n_!(
                "a VMDK grain lies in the headers of the image"
            )));
        }
        if sparse.compressed {
            let stored = u64::from(self.marker(sparse, entry, files)?);
            let data = at + 12;
            if stored == 0
                || stored > MAX_STORED_CHUNK_BYTES
                || data
                    .checked_add(stored)
                    .is_none_or(|end| end > sparse.file_len)
            {
                return Err(damaged(crate::n_!(
                    "a compressed VMDK grain lies outside the image"
                )));
            }
            return Ok(Extent {
                len: sparse.grain_bytes - in_grain,
                backing: Backing::Compressed {
                    chunk: Chunk {
                        file: sparse.file,
                        offset: data,
                        stored,
                        decoded: sparse.grain_bytes,
                        codec: Codec::Zlib,
                    },
                    within: in_grain,
                },
            });
        }
        // The grain as far as the extent uses it must lie inside the file.
        let needed = left.min(sparse.capacity_bytes.saturating_sub(within));
        if at
            .checked_add(in_grain)
            .and_then(|start| start.checked_add(needed))
            .is_none_or(|end| end > sparse.file_len)
        {
            return Err(damaged(crate::n_!("a VMDK grain lies outside the image")));
        }
        Ok(Extent {
            len: left,
            backing: Backing::Image {
                file: sparse.file,
                offset: at + in_grain,
            },
        })
    }
}

impl BlockMap for VmdkMap {
    fn extent(&self, offset: u64, files: &mut dyn FileAccess) -> io::Result<Extent> {
        let index = self
            .parts
            .partition_point(|part| part.start + part.len <= offset);
        let part = self
            .parts
            .get(index)
            .filter(|part| part.start <= offset)
            .ok_or_else(|| damaged(crate::n_!("no VMDK extent holds this part of the disk")))?;
        let within = offset - part.start;
        let left = part.len - within;
        let mut extent = match &part.storage {
            Storage::Zero => Extent {
                len: left,
                backing: Backing::Zero,
            },
            Storage::Flat { file, offset } => Extent {
                len: left,
                backing: Backing::Image {
                    file: *file,
                    offset: offset + within,
                },
            },
            Storage::Sparse(sparse) => self.sparse_extent(index, sparse, within, files)?,
            Storage::SeSparse(sparse) => sparse.extent(within, files)?,
        };
        extent.len = extent.len.min(left);
        Ok(extent)
    }
}

/// An extent line of a descriptor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ExtentLine {
    pub sectors: u64,
    pub kind: ExtentKind,
    /// The file name (empty for `ZERO` extents).
    pub file: String,
    /// The first sector in the file (`FLAT`, `VMFS`).
    pub offset: u64,
    /// `NOACCESS` extents read as zeros.
    pub accessible: bool,
    /// `RW` extents (not `RDONLY` or `NOACCESS`) may be written.
    pub writable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ExtentKind {
    Flat,
    Sparse,
    /// `VMFSSPARSE`: an `ESXi` vmfsSparse (`COWD`) extent.
    VmfsSparse,
    /// `SESPARSE`: an `ESXi` seSparse extent.
    SeSparse,
    Zero,
}

/// A parsed descriptor.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Descriptor {
    pub create_type: String,
    pub extents: Vec<ExtentLine>,
    /// The content ID (`CID`), if it is a valid one.
    pub cid: Option<u32>,
    /// The `CID` of the parent (`parentCID`), unless it is `ffffffff`.
    pub parent_cid: Option<u32>,
    /// Where the parent was (`parentFileNameHint`): untrusted.
    pub parent_hint: Option<String>,
}

impl Descriptor {
    /// What identifies the image to its children: its `CID`.
    fn identities(&self) -> Vec<Identity> {
        self.cid.map(cid_identity).into_iter().collect()
    }

    /// The link to the parent of a delta image.
    fn parent_link(&self) -> Option<ParentLink> {
        let parent = self.parent_cid?;
        Some(ParentLink {
            paths: self.parent_hint.iter().cloned().collect(),
            identities: vec![cid_identity(parent)],
            format: Some(ContainerKind::VMDK),
        })
    }

    /// `disk` with the identity and parent link of this descriptor.
    fn apply(&self, disk: Disk) -> Disk {
        let disk = disk.with_identities(self.identities());
        match self.parent_link() {
            Some(link) => disk.with_parent_link(link),
            None => disk,
        }
    }
}

fn cid_identity(cid: u32) -> Identity {
    Identity::new(CID, format!("{cid:08x}"))
}

/// A content ID: one to eight hex digits.
fn parse_cid(value: &str) -> Option<u32> {
    if !(1..=8).contains(&value.len()) || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(value, 16).ok()
}

/// `value` without the double quotes around it.
fn unquoted(value: &str) -> &str {
    let value = value.trim();
    value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .unwrap_or(value)
}

/// Parses descriptor `text`: refuses raw devices, unsafe file
/// names, more than [`MAX_EXTENTS`] extents and damaged or repeated parent
/// fields; ignores other lines.
pub(super) fn parse_descriptor(text: &[u8]) -> Result<Descriptor, DiskError> {
    if text.len() as u64 > MAX_DESCRIPTOR_BYTES {
        return Err(invalid(crate::n_!("the VMDK descriptor is too large")));
    }
    let text = std::str::from_utf8(text)
        .map_err(|_| invalid(crate::n_!("the VMDK descriptor is not text")))?;
    let mut descriptor = Descriptor::default();
    let mut seen_cid = false;
    let mut seen_parent = false;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let first = line.split_ascii_whitespace().next().unwrap_or_default();
        if matches!(first, "RW" | "RDONLY" | "NOACCESS") {
            if descriptor.extents.len() >= MAX_EXTENTS {
                return Err(invalid(crate::n_!(
                    "the VMDK descriptor lists too many extents"
                )));
            }
            descriptor.extents.push(extent_line(line)?);
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = unquoted(value);
        match key.trim() {
            "CID" if !seen_cid => {
                seen_cid = true;
                descriptor.cid = parse_cid(value);
            }
            "parentCID" => {
                if seen_parent {
                    return Err(invalid(crate::n_!(
                        "the VMDK descriptor names its parent twice"
                    )));
                }
                seen_parent = true;
                let cid = parse_cid(value)
                    .ok_or(invalid(crate::n_!("the VMDK parent CID is damaged")))?;
                descriptor.parent_cid = (cid != NO_PARENT).then_some(cid);
            }
            "parentFileNameHint" => {
                if descriptor.parent_hint.is_some() {
                    return Err(invalid(crate::n_!(
                        "the VMDK descriptor names its parent twice"
                    )));
                }
                if value.len() > MAX_PARENT_HINT {
                    return Err(invalid(crate::n_!("the VMDK parent file name is too long")));
                }
                descriptor.parent_hint = Some(value.to_owned());
            }
            "createType" => {
                if [
                    "vmfsRaw",
                    "vmfsRawDeviceMap",
                    "vmfsPassthroughRawDeviceMap",
                    "fullDevice",
                    "partitionedDevice",
                ]
                .iter()
                .any(|kind| value.eq_ignore_ascii_case(kind))
                {
                    return Err(invalid(DEVICE_MESSAGE));
                }
                value.clone_into(&mut descriptor.create_type);
            }
            _ => {}
        }
    }
    Ok(descriptor)
}

/// `ACCESS SECTORS TYPE ["FILE" [OFFSET]]`.
fn extent_line(line: &str) -> Result<ExtentLine, DiskError> {
    let bad = || invalid(crate::n_!("a VMDK extent line is damaged"));
    let (access, rest) = line.split_once(char::is_whitespace).ok_or_else(bad)?;
    let rest = rest.trim_start();
    let (sectors, rest) = rest.split_once(char::is_whitespace).ok_or_else(bad)?;
    let sectors: u64 = sectors.parse().map_err(|_| bad())?;
    let rest = rest.trim_start();
    let (kind, rest) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let kind = match kind.to_ascii_uppercase().as_str() {
        "FLAT" | "VMFS" => ExtentKind::Flat,
        "SPARSE" => ExtentKind::Sparse,
        "ZERO" => ExtentKind::Zero,
        "VMFSSPARSE" => ExtentKind::VmfsSparse,
        "SESPARSE" => ExtentKind::SeSparse,
        "VMFSRDM" | "VMFSRAW" => return Err(invalid(DEVICE_MESSAGE)),
        _ => return Err(invalid(crate::n_!("unknown VMDK extent type"))),
    };
    let rest = rest.trim();
    let (file, rest) = if let Some(quoted) = rest.strip_prefix('"') {
        let (file, rest) = quoted.split_once('"').ok_or_else(bad)?;
        (file, rest.trim())
    } else {
        ("", rest)
    };
    let offset = match rest.split_ascii_whitespace().next() {
        Some(offset) => offset.parse().map_err(|_| bad())?,
        None => 0,
    };
    if kind != ExtentKind::Zero && !Siblings::is_plain_name(file) {
        return Err(invalid(crate::n_!(
            "a VMDK extent refers to a file outside the folder of the image"
        )));
    }
    Ok(ExtentLine {
        sectors,
        kind,
        file: file.to_owned(),
        offset,
        accessible: access != "NOACCESS",
        writable: access == "RW",
    })
}

/// Whether `head` starts with a text descriptor.
pub(super) fn is_descriptor(head: &[u8]) -> bool {
    head.get(..DESCRIPTOR_START.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(DESCRIPTOR_START))
}

/// The disk of the VMDK image `input`.
pub(super) fn open(input: &mut ContainerInput<'_>) -> Result<Disk, DiskError> {
    let len = input.len;
    let mut magic = [0; 8];
    let head = usize::try_from(len.min(8)).unwrap_or(0);
    read_at(input.image, len, 0, &mut magic[..head])?;
    if magic.starts_with(MAGIC) {
        return open_sparse(input.image, len);
    }
    if super::vmdk_esx::is_extent(&magic) {
        // Read only through its descriptor, which names the parent.
        return Err(invalid(ESX_EXTENT_MESSAGE));
    }
    if len > MAX_DESCRIPTOR_BYTES {
        return Err(invalid(crate::n_!("the VMDK descriptor is too large")));
    }
    // At most MAX_DESCRIPTOR_BYTES (checked above).
    let mut text = vec![0; usize::try_from(len).unwrap_or(0)];
    read_at(input.image, len, 0, &mut text)?;
    if !is_descriptor(&text) {
        return Err(invalid(crate::n_!("not a VMDK image")));
    }
    let descriptor = parse_descriptor(&text)?;
    let parent = descriptor.parent_cid.is_some();
    Ok(descriptor.apply(open_extents(&descriptor, input.siblings, parent)?))
}

/// The unallocated grains of a disk with a parent or without one.
pub(super) fn unallocated(parent: bool) -> Backing {
    if parent {
        Backing::Parent
    } else {
        Backing::Zero
    }
}

/// A sparse extent opened as the image: its own disk (an embedded descriptor
/// is checked for snapshots and gives the delta link; its extent is this
/// file).
fn open_sparse<R: Read + Seek + ?Sized>(reader: &mut R, len: u64) -> Result<Disk, DiskError> {
    let (mut sparse, header) = sparse(reader, len, 0)?;
    let mut descriptor = Descriptor::default();
    if header.descriptor_at != 0 && header.descriptor_sectors != 0 {
        let bytes = header
            .descriptor_sectors
            .checked_mul(SECTOR)
            .filter(|bytes| *bytes <= MAX_DESCRIPTOR_BYTES)
            .ok_or(invalid(crate::n_!("the VMDK descriptor is too large")))?;
        let at = header
            .descriptor_at
            .checked_mul(SECTOR)
            .ok_or(invalid(crate::n_!(
                "the VMDK descriptor lies outside the image"
            )))?;
        let mut text = vec![0; usize::try_from(bytes).unwrap_or(0)];
        read_at(reader, len, at, &mut text)
            .map_err(|_| invalid(crate::n_!("the VMDK descriptor lies outside the image")))?;
        let end = text
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(text.len());
        descriptor = parse_descriptor(&text[..end])?;
    }
    sparse.unallocated = unallocated(descriptor.parent_cid.is_some());
    let size = sparse.capacity_bytes;
    let write = if header.flags & (FLAG_COMPRESSED | FLAG_MARKERS) != 0 {
        WriteSupport::Writable(super::vmdk_stream_write::open)
    } else {
        WriteSupport::Writable(super::vmdk_write::open)
    };
    Ok(descriptor.apply(
        Disk::new(
            size,
            Arc::new(VmdkMap::new(vec![Part {
                start: 0,
                len: size,
                storage: Storage::Sparse(sparse),
            }])),
        )
        .writable(write),
    ))
}

/// Refused for a sparse extent smaller than its line in the descriptor.
const SMALL_EXTENT: &str = n_!("a VMDK extent is smaller than its descriptor says");

/// A file opened from the folder of the image, with its size.
fn sibling(siblings: &Siblings, name: &str) -> Result<(std::fs::File, u64), DiskError> {
    let missing = |_| {
        DiskError::Invalid(
            // Translators: {name} is a file name.
            gettext("the VMDK extent file {name} cannot be opened")
                .fill(&[("name", &name)])
                .into(),
        )
    };
    let mut file = siblings.open(name).map_err(missing)?;
    let len = file.seek(SeekFrom::End(0))?;
    Ok((file, len))
}

/// The extents of a descriptor as parts of the disk.
#[derive(Debug)]
pub(super) struct Layout {
    pub parts: Vec<Part>,
    /// The extent files: image file `n` is `names[n - 1]`.
    pub names: Vec<String>,
    /// An extent is an `ESXi` snapshot one.
    pub esx: bool,
    /// A sparse extent is compressed (streamOptimized).
    pub compressed: bool,
    /// An extent is read-only (`RDONLY`), inaccessible (`NOACCESS`) or
    /// `ZERO`.
    pub limited: bool,
}

/// Opens extent file `file` (1 and up) named `name`: the file and its size.
pub(super) type OpenExtent<'a> =
    dyn FnMut(u32, &str) -> Result<(Box<dyn ReadSeek + 'a>, u64), DiskError> + 'a;

/// The parts of the disk the extents of `descriptor` make, their files
/// opened through `open` and checked; unallocated grains of sparse extents
/// read through the parent disk when it has one (`parent`).
pub(super) fn layout(
    descriptor: &Descriptor,
    parent: bool,
    open: &mut OpenExtent<'_>,
) -> Result<Layout, DiskError> {
    if descriptor.extents.is_empty() {
        return Err(invalid(crate::n_!("the VMDK descriptor lists no extents")));
    }
    let mut layout = Layout {
        parts: Vec::with_capacity(descriptor.extents.len()),
        names: Vec::new(),
        esx: false,
        compressed: false,
        limited: false,
    };
    let mut start = 0_u64;
    for line in &descriptor.extents {
        let len = line
            .sectors
            .checked_mul(SECTOR)
            .filter(|_| line.sectors > 0)
            .ok_or(invalid(crate::n_!("a VMDK extent has a bad size")))?;
        let end = start
            .checked_add(len)
            .ok_or(invalid(crate::n_!("the VMDK disk is too large")))?;
        layout.limited |= line.kind == ExtentKind::Zero || !line.accessible || !line.writable;
        let storage = if line.kind == ExtentKind::Zero || !line.accessible {
            Storage::Zero
        } else {
            let names = &mut layout.names;
            let file = if let Some(index) = names.iter().position(|name| *name == line.file) {
                index
            } else {
                names.push(line.file.clone());
                names.len() - 1
            };
            // At most MAX_EXTENTS names: fits, and at most MAX_IMAGE_FILES.
            let file = u32::try_from(file + 1)
                .map_err(|_| invalid(crate::n_!("too many VMDK extents")))?;
            let (mut reader, file_len) = open(file, &line.file)?;
            match line.kind {
                ExtentKind::Flat => {
                    let offset = line
                        .offset
                        .checked_mul(SECTOR)
                        .ok_or(invalid(crate::n_!("a VMDK extent lies outside its file")))?;
                    if offset.checked_add(len).is_none_or(|end| end > file_len) {
                        return Err(invalid(crate::n_!("a VMDK extent lies outside its file")));
                    }
                    Storage::Flat { file, offset }
                }
                ExtentKind::Sparse | ExtentKind::VmfsSparse => {
                    // Both kinds by their magic, as qemu reads them.
                    let reader = &mut *reader;
                    let mut magic = [0; 4];
                    read_at(reader, file_len, 0, &mut magic)?;
                    let mut sparse = if &magic == super::vmdk_esx::COWD_MAGIC {
                        layout.esx = true;
                        super::vmdk_esx::vmfs_sparse(reader, file_len, file)?
                    } else {
                        sparse(reader, file_len, file)?.0
                    };
                    layout.compressed |= sparse.compressed;
                    sparse.unallocated = unallocated(parent);
                    if sparse.capacity_bytes < len {
                        return Err(invalid(SMALL_EXTENT));
                    }
                    Storage::Sparse(sparse)
                }
                ExtentKind::SeSparse => {
                    layout.esx = true;
                    let mut sparse = super::vmdk_esx::se_sparse(&mut *reader, file_len, file)?;
                    sparse.unallocated = unallocated(parent);
                    if sparse.capacity_bytes < len {
                        return Err(invalid(SMALL_EXTENT));
                    }
                    Storage::SeSparse(sparse)
                }
                ExtentKind::Zero => Storage::Zero,
            }
        };
        layout.parts.push(Part {
            start,
            len,
            storage,
        });
        start = end;
    }
    Ok(layout)
}

/// The disk of a descriptor's extents, in the files next to the image; the
/// unallocated grains of its sparse extents read through the parent disk
/// when it has one (`parent`). Writable through `vmdk_extent_write.rs`
/// unless the module documentation says otherwise.
fn open_extents(
    descriptor: &Descriptor,
    siblings: Option<&Siblings>,
    parent: bool,
) -> Result<Disk, DiskError> {
    let layout = layout(descriptor, parent, &mut |_, name| {
        let siblings = siblings.ok_or(invalid(SPLIT_IN_ARCHIVE_MESSAGE))?;
        let (file, len) = sibling(siblings, name)?;
        Ok((Box::new(file), len))
    })?;
    let mut write = WriteSupport::ReadOnly(if layout.esx {
        ESX_WRITE_MESSAGE
    } else if layout.compressed {
        STREAM_EXTENT_WRITE_MESSAGE
    } else if layout.limited {
        EXTENT_ACCESS_WRITE_MESSAGE
    } else {
        EXTENT_LINK_WRITE_MESSAGE
    });
    let mut files: Option<Arc<dyn super::device::ImageFiles>> = None;
    if let Some(siblings) = siblings.filter(|_| !layout.names.is_empty()) {
        let names: Arc<[String]> = Arc::from(layout.names.as_slice());
        if matches!(write, WriteSupport::ReadOnly(EXTENT_LINK_WRITE_MESSAGE)) {
            match super::vmdk_extent_write::ExtentFiles::new(siblings, &names, &layout.parts) {
                Ok(extents) => {
                    files = Some(Arc::new(extents));
                    write = WriteSupport::Writable(super::vmdk_extent_write::open);
                }
                Err(reason) => write = WriteSupport::ReadOnly(reason),
            }
        }
        if files.is_none() {
            files = Some(Arc::new(SiblingFiles {
                siblings: siblings.clone(),
                names,
            }));
        }
    }
    let size = layout.parts.last().map_or(0, |part| part.start + part.len);
    let disk = Disk::new(size, Arc::new(VmdkMap::new(layout.parts))).writable(write);
    Ok(match files {
        Some(files) => disk.with_files(files),
        None => disk,
    })
}

/// The version, subformat, grain size and compression of the VMDK image, for
/// previews.
pub(super) fn info<R: Read + Seek + ?Sized>(
    reader: &mut R,
    len: u64,
) -> super::describe::ContainerInfo {
    let mut info = super::describe::ContainerInfo::default();
    let mut bytes = [0; 512];
    let head = usize::try_from(len.min(512)).unwrap_or(0);
    if read_at(reader, len, 0, &mut bytes[..head]).is_err() {
        return info;
    }
    if head == 512 && &bytes[..4] == MAGIC {
        if let Ok(header) = header(&bytes) {
            info.version = Some(le32(&bytes, 4).to_string());
            info.block_bytes = header.grain.checked_mul(SECTOR);
            if header.flags & FLAG_COMPRESSED != 0 {
                info.compression = Some(n_!("Deflate"));
            }
            info.variant = Some(n_!("Sparse extent").to_owned());
        }
        return info;
    }
    if bytes[..head].starts_with(super::vmdk_esx::COWD_MAGIC) {
        info.variant = Some("vmfsSparse".to_owned());
        return info;
    }
    if super::vmdk_esx::is_extent(&bytes[..head]) {
        info.variant = Some("seSparse".to_owned());
        return info;
    }
    if len <= MAX_DESCRIPTOR_BYTES && is_descriptor(&bytes[..head]) {
        let mut text = vec![0; usize::try_from(len).unwrap_or(0)];
        if read_at(reader, len, 0, &mut text).is_ok()
            && let Ok(descriptor) = parse_descriptor(&text)
            && !descriptor.create_type.is_empty()
        {
            info.variant = Some(descriptor.create_type);
        }
    }
    info
}

/// VMDK images: a sparse extent header or a text descriptor at the start.
pub(super) struct VmdkContainer;

impl Container for VmdkContainer {
    fn kind(&self) -> &'static str {
        "archive/vmdk"
    }

    fn label(&self) -> &'static str {
        n_!("VMDK disk image")
    }

    fn suffixes(&self) -> &'static [&'static str] {
        &[".vmdk"]
    }

    fn probe(&self, probe: &ContainerProbe<'_>) -> bool {
        probe.head.starts_with(MAGIC)
            || super::vmdk_esx::is_extent(probe.head)
            || (probe.len <= MAX_DESCRIPTOR_BYTES && is_descriptor(probe.head))
    }

    fn open(&self, input: &mut ContainerInput<'_>) -> Result<Disk, DiskError> {
        open(input)
    }
}

#[cfg(test)]
#[path = "vmdk_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "vmdk_delta_tests.rs"]
mod delta_tests;

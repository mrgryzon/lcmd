//! VDI images (`VirtualBox`), version 1.1: normal (dynamic) and fixed images,
//! read through their block map, and differencing images (snapshots) and
//! undo images over a parent image. All fields are little-endian.
//!
//! The header (`VDICore.h`, `VDIHEADER1PLUS`) holds four UUIDs: `uuidCreate`
//! (0x188) identifies the image (every VDI reports it as its identity),
//! `uuidModify` (0x198) changes when the image is written, `uuidLinkage`
//! (0x1A8) is the `uuidCreate` of a differencing or undo image's parent and
//! `uuidParentModify` (0x1B8) the parent's `uuidModify` when the child was
//! made. The image stores no path of its parent: it is found through the
//! machine file (`*.vbox` next to the image or one folder up, whose media
//! registry has the parent's `location`: [`super::vdi_crypt::locations`]),
//! by its UUID among the `.vdi` files of the image's folder and the folder
//! above ([`ParentScan`]), and checked by its `uuidCreate` (`parent.rs`). A
//! parent whose `uuidModify` is another one than `uuidParentModify` is noted,
//! not refused. In a differencing or undo image a block map entry
//! `0xFFFFFFFF` (free) reads from the parent and `0xFFFFFFFE` (zero) reads as
//! zeros ([`DiffMap`]); in other images both read as zeros.
//!
//! Images encrypted by `VirtualBox` open locked when the machine file next to
//! them holds their key store (`vdi_crypt.rs`; a snapshot uses its base's);
//! once unlocked they are written like the others, new blocks encrypted with
//! the image's key as `VirtualBox` encrypts them (AES-XTS, IVs of the
//! logical 512-byte unit) and writes in place re-encrypting the sectors
//! they change.
//!
//! The VDI header has no flag for that encryption: an encrypted image copied
//! without its machine file reads as noise. So that nothing is written in
//! plain into such an image, a VDI is writable only when it is known not to
//! be encrypted (decided once, when it is opened; [`HiddenEncryption`]):
//!
//! - a machine file next to it (or one folder up) registers it by its UUID,
//!   or registers its base medium, without `CRYPT/` properties; or
//! - the image is a normal or fixed image whose own allocated blocks show a
//!   partition table (an MBR, also the protective MBR of GPT disks) or a
//!   volume lcmd recognises at the start of the disk (a file system it
//!   browses, LUKS, `BitLocker`, LVM), read from the first bytes of the disk
//!   that volume detection reads anyway ([`shows_plain`]); or
//! - it is a differencing or undo image that no machine file registers and
//!   whose parent is writable by these rules and not encrypted (its own
//!   blocks hold changes of the parent's content, which tells nothing).
//!
//! Otherwise it is read-only, with [`MAY_BE_ENCRYPTED_MESSAGE`]. Encrypted
//! images whose machine file holds their key store are writable once
//! unlocked. Reading is the same either way.
//!
//! Normal, fixed, differencing and undo images are written in place into the
//! blocks they have; a block without data gets a new one appended
//! ([`VdiWriter`]), which first holds the parent's bytes when the block read
//! from the parent.
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::Arc;

use crate::i18n::gettext;
use crate::n_;
use crate::vfs::ReadSeek;

use super::append::{AppendFormat, AppendMap, EntryTable, write_zeros};
use super::container::{Container, ContainerInput, ContainerKind, ContainerProbe};
use super::crypt::IvNumbers;
use super::describe::ContainerInfo;
use super::device::{
    Backing, BlockMap, Disk, Extent, FileAccess, HiddenEncryption, Identity, ImageFile, ParentLink,
    ParentScan, TableMap, WritableMap, WriteSupport,
};
use super::partition::guid_text;
use super::vdi_crypt::MachineFile;
use super::{
    BlockTable, DEEP_AT, DEEP_BYTES, DiskError, FILE_SYSTEMS, FileSystem, HEAD_BYTES, Region,
    invalid, le32, le64, read_at, read_block_table,
};

/// The header (pre-header and version 1.1 header) is this long.
pub(super) const HEADER: usize = 512;
const SIGNATURE: u32 = 0xBEDA_107F;
const NORMAL: u32 = 1;
const FIXED: u32 = 2;
const UNDO: u32 = 3;
const DIFFERENCING: u32 = 4;
/// Block map entries of blocks without data (never written, discarded).
const UNALLOCATED: u32 = 0xFFFF_FFFF;
const DISCARDED: u32 = 0xFFFF_FFFE;
/// Largest block accepted (the default is 1 MiB).
const MAX_BLOCK_BYTES: u32 = 256 * 1024 * 1024;

/// The number of allocated blocks in the header.
const ALLOCATED_AT: usize = 0x184;
/// The image's UUID.
const UUID_CREATE: usize = 0x188;
/// The UUID of the last change of the image.
const UUID_MODIFY: usize = 0x198;
/// The parent's `uuidCreate` (differencing and undo images).
const UUID_LINKAGE: usize = 0x1A8;
/// The parent's `uuidModify` when the child was made.
const UUID_PARENT_MODIFY: usize = 0x1B8;
/// What identifies an image to its children (as VHD names its Unique ID).
const IDENTITY: &str = "UUID";
/// What changes when an image is written.
const VERSION: &str = "uuidModify";
/// Why a VDI image that may be encrypted is read-only.
pub(super) const MAY_BE_ENCRYPTED_MESSAGE: &str =
    // Translators: VDI is a disk image format; VirtualBox keeps the key of
    // an encrypted VDI image in the .vbox file of its virtual machine.
    n_!(
        "This VDI image may be encrypted by VirtualBox; to change it, open it in the folder of its virtual machine's .vbox file"
    );
/// Bytes of the block map read at a time when looking for zero entries.
const MAP_CHUNK: usize = 64 * 1024;

/// Whether `head` (the first bytes of an image) starts with a VDI header.
pub(super) fn is_header(head: &[u8]) -> bool {
    head.len() >= 0x48 && le32(head, 0x40) == SIGNATURE
}

/// The UUID at `at` of `header`.
fn uuid_at(header: &[u8; HEADER], at: usize) -> [u8; 16] {
    let mut uuid = [0; 16];
    uuid.copy_from_slice(&header[at..at + 16]);
    uuid
}

/// The UUID at `at` of `header` as an identity of the kind `kind`; `None`
/// when it is all zeros (not set).
fn uuid_identity(header: &[u8; HEADER], at: usize, kind: &'static str) -> Option<Identity> {
    let uuid = uuid_at(header, at);
    (uuid != [0; 16]).then(|| Identity::new(kind, guid_text(&uuid)))
}

/// The checked layout of a VDI image.
struct Layout {
    header: [u8; HEADER],
    size: u64,
    map_at: u64,
    /// The block map; in a differencing or undo image, entries of zero
    /// blocks stay [`DISCARDED`] (in other images they are
    /// [`super::device::UNALLOCATED`] like free ones).
    map: TableMap,
    /// A differencing or undo image (it has a parent).
    differencing: bool,
}

/// The layout of the VDI image `reader` of `len` bytes.
fn layout<R: Read + Seek + ?Sized>(reader: &mut R, len: u64) -> Result<Layout, DiskError> {
    let mut header = [0; HEADER];
    read_at(reader, len, 0, &mut header)?;
    if !is_header(&header) {
        return Err(invalid(crate::n_!("not a VDI image")));
    }
    if le32(&header, 0x44) != 0x0001_0001 {
        return Err(invalid(crate::n_!("unsupported VDI version")));
    }
    let differencing = match le32(&header, 0x4C) {
        NORMAL | FIXED => false,
        UNDO | DIFFERENCING => true,
        _ => return Err(invalid(crate::n_!("unknown VDI image type"))),
    };
    let map_at = u64::from(le32(&header, 0x154));
    let data_at = u64::from(le32(&header, 0x158));
    let sector = le32(&header, 0x168);
    let size = le64(&header, 0x170);
    let block = le32(&header, 0x178);
    let extra = le32(&header, 0x17C);
    let declared_entries = le32(&header, 0x180);
    if sector != 512 {
        return Err(invalid(crate::n_!("unsupported VDI sector size")));
    }
    if !block.is_power_of_two() || !(512..=MAX_BLOCK_BYTES).contains(&block) || extra != 0 {
        return Err(invalid(crate::n_!("unsupported VDI block size")));
    }
    let block = u64::from(block);
    let metadata = [(0, HEADER as u64)];
    let mut blocks = read_block_table(
        reader,
        &BlockTable {
            image_len: len,
            data_end: len,
            disk_size: size,
            block_bytes: block,
            table_at: map_at,
            declared_entries,
            big_endian: false,
            base: data_at,
            stride: block,
            lead: 0,
            metadata: &metadata,
            unallocated: &[UNALLOCATED, DISCARDED],
        },
    )?;
    if differencing {
        mark_zero_blocks(reader, len, map_at, &mut blocks)?;
    }
    Ok(Layout {
        header,
        size,
        map_at,
        map: TableMap {
            block_bytes: block,
            base: data_at,
            stride: block,
            blocks: Arc::from(blocks),
        },
        differencing,
    })
}

/// Sets the entries of `blocks` (the checked block map at `map_at`, free and
/// zero entries both [`super::device::UNALLOCATED`]) that are zero blocks in
/// the image back to [`DISCARDED`]: in a differencing image they read as
/// zeros, not from the parent.
fn mark_zero_blocks<R: Read + Seek + ?Sized>(
    reader: &mut R,
    len: u64,
    map_at: u64,
    blocks: &mut [u32],
) -> Result<(), DiskError> {
    let mut chunk = vec![0; MAP_CHUNK.min(blocks.len() * 4)];
    let mut index = 0;
    while index < blocks.len() {
        let count = (blocks.len() - index).min(MAP_CHUNK / 4);
        let bytes = &mut chunk[..count * 4];
        let at = map_at
            .checked_add(index as u64 * 4)
            .ok_or_else(|| invalid(crate::n_!("bad disk image block table")))?;
        read_at(reader, len, at, bytes)?;
        for (entry, raw) in blocks[index..index + count]
            .iter_mut()
            .zip(bytes.as_chunks::<4>().0)
        {
            if u32::from_le_bytes(*raw) == DISCARDED {
                *entry = DISCARDED;
            }
        }
        index += count;
    }
    Ok(())
}

/// The map of a differencing or undo VDI: free blocks read from the parent,
/// zero blocks ([`DISCARDED`]) as zeros, the others from the image.
#[derive(Debug)]
struct DiffMap(TableMap);

impl BlockMap for DiffMap {
    fn extent(&self, offset: u64, files: &mut dyn FileAccess) -> io::Result<Extent> {
        let block = self.0.block_bytes;
        let entry = usize::try_from(offset / block)
            .ok()
            .and_then(|index| self.0.blocks.get(index))
            .copied()
            .unwrap_or(UNALLOCATED);
        let backing = match entry {
            UNALLOCATED => Backing::Parent,
            DISCARDED => Backing::Zero,
            _ => return self.0.extent(offset, files),
        };
        Ok(Extent {
            len: block - offset % block,
            backing,
        })
    }
}

/// The map of a VDI laid out by `map`.
fn block_map(map: TableMap, differencing: bool) -> Arc<dyn BlockMap> {
    if differencing {
        Arc::new(DiffMap(map))
    } else {
        Arc::new(map)
    }
}

/// What a differencing or undo image whose header is `header` says about its
/// parent: its `uuidCreate` (none when `uuidLinkage` is not set: the image
/// then names no parent) and where machine files next to the image place it.
fn parent_link(header: &[u8; HEADER], siblings: Option<&super::Siblings>) -> ParentLink {
    let identities: Vec<Identity> = uuid_identity(header, UUID_LINKAGE, IDENTITY)
        .into_iter()
        .collect();
    let paths = identities
        .first()
        .map(|identity| super::vdi_crypt::locations(siblings, &identity.value))
        .unwrap_or_default();
    ParentLink {
        paths,
        identities,
        format: Some(ContainerKind::VDI),
    }
}

/// The disk of the VDI image `reader` of `len` bytes (in the folder of
/// `siblings`, where its parent may be registered), and its header.
fn open_with_header<R: Read + Seek + ?Sized>(
    reader: &mut R,
    len: u64,
    siblings: Option<&super::Siblings>,
) -> Result<(Disk, [u8; HEADER]), DiskError> {
    let layout = layout(reader, len)?;
    let header = layout.header;
    let mut disk = Disk::new(layout.size, block_map(layout.map, layout.differencing))
        .writable(WriteSupport::Writable(open_writable))
        .with_identities(
            uuid_identity(&header, UUID_CREATE, IDENTITY)
                .into_iter()
                .collect(),
        );
    if let Some(version) = uuid_identity(&header, UUID_MODIFY, VERSION) {
        disk = disk.with_version(version);
    }
    if layout.differencing {
        let linkage = uuid_at(&header, UUID_LINKAGE);
        disk = disk.with_parent_link(parent_link(&header, siblings));
        if linkage != [0; 16] {
            disk = disk.with_parent_scan(ParentScan {
                suffix: ".vdi",
                at: UUID_CREATE,
                bytes: linkage.to_vec(),
            });
        }
        if let Some(version) = uuid_identity(&header, UUID_PARENT_MODIFY, VERSION) {
            disk = disk.with_parent_version(version);
        }
    }
    Ok((disk, header))
}

/// Opens the writable map of the VDI image `image` of `len` bytes (its
/// `disk` opened for reading before): see [`VdiWriter`].
fn open_writable(
    image: &mut dyn ReadSeek,
    len: u64,
    disk: &Disk,
) -> Result<Arc<dyn WritableMap>, DiskError> {
    let layout = layout(image, len)?;
    let identities: Vec<Identity> = uuid_identity(&layout.header, UUID_LINKAGE, IDENTITY)
        .into_iter()
        .collect();
    if layout.size != disk.size
        || layout.differencing != disk.parent_link().is_some()
        || disk
            .parent_link()
            .is_some_and(|link| link.identities != identities)
    {
        return Err(invalid(crate::n_!("the VDI image changed")));
    }
    if layout.differencing && disk.parent().is_none() {
        // New blocks would get zeros instead of the parent's bytes.
        return Err(invalid(crate::n_!(
            "the parent image of this disk image is not open"
        )));
    }
    let allocated = le32(&layout.header, ALLOCATED_AT);
    // New blocks go after every block in use, and after the count of
    // allocated blocks (blocks an interrupted writer left unreferenced).
    let next = layout
        .map
        .blocks
        .iter()
        .filter(|entry| **entry < DISCARDED)
        .map(|entry| u64::from(*entry) + 1)
        .max()
        .unwrap_or(0)
        .max(u64::from(allocated));
    // The next block starts inside the image or right at its end: a count
    // that puts it further out is damaged (a write would make a huge file).
    let next_at = next
        .checked_mul(layout.map.stride)
        .and_then(|at| at.checked_add(layout.map.base));
    if next_at.is_none_or(|at| at > len) {
        return Err(invalid(crate::n_!(
            "the VDI header counts more blocks than the image holds"
        )));
    }
    let map_end = layout
        .map_at
        .saturating_add(layout.map.blocks.len() as u64 * 4);
    // An unlocked encrypted image: new blocks are encrypted like the
    // reader decrypts them (logical 512-byte units), which needs blocks
    // and their places in whole encryption sectors.
    let seal = match disk.encryption() {
        None => None,
        Some((decryption, numbers)) => {
            let sector = u64::from(decryption.sector_size);
            let aligned = layout.map.block_bytes.is_multiple_of(sector)
                && layout.map.base.is_multiple_of(sector)
                && layout.map.stride.is_multiple_of(sector);
            if !aligned || numbers != IvNumbers::Logical || !decryption.can_encrypt() {
                return Err(invalid(crate::n_!(
                    "the blocks of this encrypted VDI image are not whole encryption sectors"
                )));
            }
            Some((decryption.clone(), numbers))
        }
    };
    Ok(Arc::new(AppendMap::sealed(
        VdiWriter {
            table: EntryTable::new(&layout.map, layout.map_at, false),
            metadata_end: map_end.max(HEADER as u64),
            allocated,
            header_dirty: false,
            next,
            differencing: layout.differencing,
        },
        seal,
    )))
}

/// Writing into a normal or fixed VDI (see [`super::append`]).
///
/// A new block gets the next block number after every block in use (the
/// number of allocated blocks in a consistent image, as `VirtualBox` and
/// qemu number them) and lies at `data offset + number * block size`, at the
/// end of the image; its zeros are written first, then, in a differencing
/// or undo image, the parent's bytes when the block was free (read from the
/// parent; a zero block stays zeros). On commit the header's
/// count of allocated blocks is raised first, then the block map entries are
/// written, each step synced: an interruption between them leaves a count
/// ahead of the map (a block number never used: a leaked block), never a
/// count that a later writer would number a block in use by.
#[derive(Debug)]
struct VdiWriter {
    table: EntryTable,
    /// The end of the header and the block map: new blocks lie after them.
    metadata_end: u64,
    /// The count of allocated blocks, as it is to be written.
    allocated: u32,
    header_dirty: bool,
    /// The number of the next new block.
    next: u64,
    /// A differencing or undo image: free blocks read from the parent.
    differencing: bool,
}

impl VdiWriter {
    /// The block map entry of block `index` as written so far.
    fn entry(&self, index: u64) -> u32 {
        usize::try_from(index)
            .ok()
            .and_then(|index| self.table.entries.get(index))
            .copied()
            .unwrap_or(UNALLOCATED)
    }
}

impl AppendFormat for VdiWriter {
    fn block_bytes(&self) -> u64 {
        self.table.block_bytes
    }

    fn absent_at(&mut self, index: u64, _: &mut dyn FileAccess) -> io::Result<Backing> {
        Ok(if self.differencing && self.entry(index) != DISCARDED {
            Backing::Parent
        } else {
            Backing::Zero
        })
    }

    fn lookup(&mut self, index: u64, _: &mut dyn FileAccess) -> io::Result<Option<u64>> {
        if self.entry(index) == DISCARDED {
            return Ok(None);
        }
        self.table.lookup(index)
    }

    fn append(&mut self, index: u64, image: &mut dyn ImageFile) -> io::Result<u64> {
        let number = u32::try_from(self.next)
            .ok()
            .filter(|number| *number < DISCARDED)
            .ok_or_else(full)?;
        let at = self
            .table
            .stride
            .checked_mul(self.next)
            .and_then(|at| at.checked_add(self.table.base))
            .filter(|at| at.checked_add(self.table.block_bytes).is_some())
            .ok_or_else(full)?;
        if at < self.metadata_end {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                crate::i18n::gettext("the VDI block map lies after its data"),
            ));
        }
        self.table.set(index, number)?;
        write_zeros(image, at, self.table.block_bytes)?;
        self.next += 1;
        self.allocated = self.allocated.saturating_add(1);
        self.header_dirty = true;
        Ok(at)
    }

    fn commit(&mut self, image: &mut dyn ImageFile) -> io::Result<()> {
        if self.header_dirty {
            image.seek(SeekFrom::Start(ALLOCATED_AT as u64))?;
            image.write_all(&self.allocated.to_le_bytes())?;
            image.sync()?;
            self.header_dirty = false;
        }
        if self.table.is_dirty() {
            self.table.write_dirty(image)?;
            image.sync()?;
        }
        Ok(())
    }

    fn snapshot(&self) -> Arc<dyn BlockMap> {
        if self.differencing {
            Arc::new(DiffMap(TableMap {
                block_bytes: self.table.block_bytes,
                base: self.table.base,
                stride: self.table.stride,
                blocks: Arc::from(self.table.entries.as_slice()),
            }))
        } else {
            self.table.map()
        }
    }
}

fn full() -> io::Error {
    io::Error::new(
        io::ErrorKind::StorageFull,
        // Translators: VDI is a disk image format.
        gettext("The VDI image cannot grow any more"),
    )
}

/// Whether the disk `disk` of a normal or fixed VDI image (read from
/// `image`) shows that it is not encrypted: its first bytes hold a partition
/// table (an MBR, also the protective MBR of GPT disks) or a volume that
/// lcmd recognises (a file system it browses, LUKS, `BitLocker`, LVM).
/// Encrypted data reads as noise, and blocks without data as zeros: neither
/// shows anything. Reads only the first [`HEAD_BYTES`] bytes, the
/// [`DEEP_BYTES`] at [`DEEP_AT`] and, for FAT and ext, the boot sector or
/// superblock (the bytes volume detection reads anyway). A read error shows
/// nothing.
fn shows_plain(disk: &Disk, image: &mut dyn ReadSeek) -> bool {
    let size = disk.size;
    let mut reader = disk.reader(&mut *image);
    let mut head = vec![0; usize::try_from(size.min(HEAD_BYTES as u64)).unwrap_or(0)];
    if read_at(&mut reader, size, 0, &mut head).is_err() {
        return false;
    }
    let mut deep = Vec::new();
    if size >= DEEP_AT + DEEP_BYTES as u64 {
        deep.resize(DEEP_BYTES, 0);
        if read_at(&mut reader, size, DEEP_AT, &mut deep).is_err() {
            deep.clear();
        }
    }
    if super::partition::is_mbr(&head, size)
        || super::is_bare_volume(&head, &deep, size, FILE_SYSTEMS)
    {
        return true;
    }
    // FAT and ext name no bare volumes; their signatures are checked with
    // the boot sector or superblock around them (the ext magic alone is
    // two bytes, which noise matches too often).
    match super::identify_with(&mut reader, Region::whole(size), FILE_SYSTEMS) {
        Ok(FileSystem::Readable { driver, .. }) => driver.check(&mut reader, size).is_ok(),
        Ok(FileSystem::Encrypted { .. } | FileSystem::Group { .. }) => true,
        Ok(_) | Err(_) => false,
    }
}

/// The version, variant and block size of the VDI image, for previews.
pub(super) fn info<R: Read + Seek + ?Sized>(reader: &mut R, len: u64) -> ContainerInfo {
    let mut info = ContainerInfo::default();
    let mut header = [0; HEADER];
    if read_at(reader, len, 0, &mut header).is_err() || !is_header(&header) {
        return info;
    }
    let version = le32(&header, 0x44);
    info.version = Some(format!("{}.{}", version >> 16, version & 0xFFFF));
    info.variant = match le32(&header, 0x4C) {
        NORMAL => Some(n_!("Normal")),
        FIXED => Some(n_!("Fixed")),
        UNDO => Some(n_!("Undo")),
        DIFFERENCING => Some(n_!("Differencing")),
        _ => None,
    }
    .map(str::to_owned);
    info.block_bytes = Some(u64::from(le32(&header, 0x178)));
    info
}

/// VDI images: a header at the start.
pub(super) struct VdiContainer;

impl Container for VdiContainer {
    fn kind(&self) -> &'static str {
        "archive/vdi"
    }

    fn label(&self) -> &'static str {
        n_!("VDI disk image")
    }

    fn suffixes(&self) -> &'static [&'static str] {
        &[".vdi"]
    }

    fn probe(&self, probe: &ContainerProbe<'_>) -> bool {
        is_header(probe.head)
    }

    fn open(&self, input: &mut ContainerInput<'_>) -> Result<Disk, DiskError> {
        let (disk, header) = open_with_header(input.image, input.len, input.siblings)?;
        // Encrypted by VirtualBox: the key store is in the machine file.
        Ok(match super::vdi_crypt::lock(input.siblings, &header)? {
            MachineFile::Encrypted(lock) => disk.locked(Arc::new(lock)),
            MachineFile::Plain => disk,
            // Nothing tells: see the module docs.
            MachineFile::Silent if disk.parent_link().is_some() => {
                disk.with_hidden_encryption(HiddenEncryption::AsParent(MAY_BE_ENCRYPTED_MESSAGE))
            }
            MachineFile::Silent if shows_plain(&disk, input.image) => disk,
            MachineFile::Silent => {
                disk.with_hidden_encryption(HiddenEncryption::Possible(MAY_BE_ENCRYPTED_MESSAGE))
            }
        })
    }
}

#[cfg(test)]
#[path = "vdi_tests.rs"]
mod tests;

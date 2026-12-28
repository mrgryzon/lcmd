//! The virtual block device of a disk image: the logical bytes of the disk,
//! read on demand from the image file through a checked [`BlockMap`].
//!
//! A container ([`super::Container`]) describes where the logical bytes of its
//! disk live with a [`BlockMap`]: asked for logical byte `offset`, it answers
//! with an [`Extent`] starting there: zeros, a range of an image file, or a
//! range of a compressed chunk. [`DiskReader`] turns that into `Read + Seek`
//! over the logical bytes, decoding compressed chunks into a small cache
//! ([`CHUNK_CACHE`] chunks of at most [`MAX_CHUNK_BYTES`]).
//!
//! Image files: file 0 is the image itself; containers whose data lies in
//! other files (VMDK extents next to their descriptor, the later parts of a
//! split raw image) number them from 1 and give the [`Disk`] an
//! [`ImageFiles`] that opens them ([`super::SiblingFiles`] for files next to
//! a local image). A reader or writer keeps at most [`MAX_OPEN_FILES`] of
//! them open.
//!
//! Writing: a container whose disk can be changed gives the [`Disk`] a
//! [`WriteSupport::Writable`] opener, which makes a [`WritableMap`] for one
//! writer from the image file. [`WritableMap::allocate`] makes the logical
//! range at an offset writable in place: it returns a [`Backing::Image`]
//! extent, first allocating a block for a range that reads as zeros or from a
//! compressed chunk (its current bytes copied there) and recording the new
//! table entries, which [`WritableMap::commit`] writes in a crash-safe order.
//! [`DiskWriter`] is the `Read + Write + Seek` device over the logical bytes
//! that does this, and [`PartitionDevice`] bounds it to one partition (writes
//! outside it fail; several partitions share one [`DiskWriter`]). Raw disks
//! and fixed VHDs write in place ([`LinearMap`]), split raw images in place
//! into the part that holds each range ([`SplitMap`]: the writer opens the
//! later parts with [`ImageFiles::open_writable`]); QCOW2 allocates clusters
//! (`qcow2_write.rs`); dynamic VHD, VDI, VHDX and sparse VMDK images append
//! blocks through `append.rs` (`AppendMap` over an `AppendFormat`: the shared
//! pattern for block-table formats); VMDK descriptors write into their extent
//! files (`vmdk_extent_write.rs`, through [`WritableMap::allocate_in`] and
//! [`WriteFiles`]: the files the [`DiskWriter`] opened), and compressed
//! streamOptimized VMDK images stage the grains written in a buffer of the
//! writer's own ([`WritableMap::files`]) and append them compressed on commit
//! (`vmdk_stream_write.rs`); every other disk is read-only with
//! [`WriteSupport::ReadOnly`] and its reason. Readers of the disk keep using
//! the [`BlockMap`]s: after a change, [`WritableMap::snapshot`] gives the map
//! of the disk as it is now.
//!
//! Parent chains (differencing and snapshot images, see `parent.rs`): a
//! container whose disk has a parent image says so with a [`ParentLink`]
//! ([`Disk::with_parent_link`]) and maps the ranges the image does not hold
//! to [`Backing::Parent`]. Once the chain is resolved, the disk holds its
//! parent ([`Disk::with_parent`]: the parent's [`Disk`] and its image file),
//! and [`DiskReader`] reads `Parent` extents through the parent's own reader,
//! recursively (chains are at most `parent::MAX_CHAIN` images long). Only the
//! top image of a chain is written: a block a [`WritableMap`] allocates gets
//! the disk's current bytes first, read through the chain ([`ParentBytes`]).
use std::collections::VecDeque;
use std::fmt;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::{Arc, Mutex, PoisonError};

use crate::n_;
use crate::vfs::ReadSeek;

use super::DiskError;
use super::crypt::{IvNumbers, LockedImage};
use super::snapshot::{InternalSnapshot, InternalSnapshots};

/// An entry of a block table that has no data: the block reads as zeros.
pub(super) const UNALLOCATED: u32 = u32::MAX;
/// Largest decoded size of a compressed chunk (QCOW2 clusters are at most 2 MiB).
pub const MAX_CHUNK_BYTES: u64 = 2 * 1024 * 1024;
/// Largest stored (compressed) size of a chunk.
pub const MAX_STORED_CHUNK_BYTES: u64 = MAX_CHUNK_BYTES + 64 * 1024;
/// Decoded chunks a [`DiskReader`] keeps.
pub const CHUNK_CACHE: usize = 4;
/// Largest zstd window accepted (8 MiB): a chunk needs no more than its size.
const ZSTD_WINDOW_LOG_MAX: u32 = 23;
/// Most image files a disk may use besides the image itself.
pub const MAX_IMAGE_FILES: u32 = 4096;
/// Most image files besides the image a reader or writer keeps open at a
/// time (the least recently used is closed first): a split image of a
/// thousand parts read from start to end must not run out of file handles.
pub const MAX_OPEN_FILES: usize = 16;

/// How a compressed chunk is encoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Codec {
    /// Raw deflate (QCOW2 zlib clusters).
    Deflate,
    /// Deflate with a zlib header (VMDK streamOptimized grains).
    Zlib,
    /// A zstd frame (QCOW2 zstd clusters).
    Zstd,
}

/// A compressed chunk of an image file: at most `stored` bytes at `offset` of
/// image file `file` that decode to exactly `decoded` bytes of the disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Chunk {
    pub file: u32,
    pub offset: u64,
    /// The bytes read from the image at most (the decoder may stop earlier).
    pub stored: u64,
    /// The bytes the chunk decodes to; decoding stops there, and a chunk that
    /// decodes to fewer is damaged. At most [`MAX_CHUNK_BYTES`].
    pub decoded: u64,
    pub codec: Codec,
}

/// Where the bytes of an [`Extent`] come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backing {
    /// Unallocated: the bytes read as zeros.
    Zero,
    /// Image file `file` (0: the image itself), from byte `offset` on.
    Image { file: u32, offset: u64 },
    /// The decoded bytes of `chunk`, from decoded byte `within` on.
    Compressed { chunk: Chunk, within: u64 },
    /// The bytes of the parent disk at the same logical offset (a
    /// differencing image's range it does not hold; zeros past the end of
    /// the parent). Only the maps of disks with a [`ParentLink`] return it.
    Parent,
}

/// A run of logical bytes, starting at the offset asked for, `len` bytes long
/// (at least one; the reader also stops at the end of the disk and of a
/// compressed chunk), all backed the same way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Extent {
    pub len: u64,
    pub backing: Backing,
}

/// Access to the image files while mapping (maps that load their tables on
/// demand read them through it).
pub trait FileAccess {
    /// Image file `file` (0: the image itself).
    fn file(&mut self, file: u32) -> io::Result<&mut dyn ReadSeek>;
}

/// Where the logical bytes of a disk live: one implementation per container
/// kind (or per layout a container uses). The map was checked when the image
/// was opened, or checks what it reads on demand; hostile values found while
/// mapping are `InvalidData` errors. Maps are shared by every reader of a disk
/// (`Arc`), so tables loaded on demand go behind a lock, bounded in size.
pub trait BlockMap: Send + Sync + fmt::Debug {
    /// The extent starting at logical byte `offset` (less than the disk size).
    fn extent(&self, offset: u64, files: &mut dyn FileAccess) -> io::Result<Extent>;
}

/// Opens the image files of a disk besides the image itself.
pub trait ImageFiles: Send + Sync + fmt::Debug {
    /// Opens image file `file` (1 and up).
    fn open(&self, file: u32) -> io::Result<Box<dyn ReadSeek + Send>>;

    /// Opens image file `file` (1 and up) for writing in place: for disks
    /// whose [`WritableMap`] returns extents in files other than the image
    /// (split raw images). Unsupported unless the files say otherwise.
    fn open_writable(&self, file: u32) -> io::Result<Box<dyn ImageFile>> {
        let _ = file;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            crate::i18n::gettext(WRITE_UNSUPPORTED_MESSAGE),
        ))
    }

    /// Fails when one of the files cannot be opened for writing, before a
    /// writer changes anything ([`DiskWriter::open`]); nothing to check
    /// unless the files say otherwise.
    fn check_writable(&self) -> io::Result<()> {
        Ok(())
    }

    /// The names of the files (file `n` is `names[n - 1]`), for a writer
    /// that checks that the image still names the files it was opened with
    /// (VMDK descriptors); `None` unless the files say.
    fn names(&self) -> Option<&[String]> {
        None
    }
}

/// Why a disk whose container gives no other reason ([`Disk::new`]) is
/// read-only.
pub const WRITE_UNSUPPORTED_MESSAGE: &str = n_!("Disk images of this kind cannot be changed");
/// Why the disk of an internal snapshot ([`Disk::snapshot`]) is read-only.
pub const SNAPSHOT_WRITE_MESSAGE: &str =
    // Translators: internal snapshots are earlier states of a disk image
    // kept inside it (QCOW2).
    n_!(
        "Snapshots of a disk image are read-only; change the files of its current state instead"
    );

/// An image file opened for writing: the image itself (file 0 of its disk).
pub trait ImageFile: ReadSeek + Write + Send {
    /// Makes everything written so far durable (`sync_data` for files).
    fn sync(&mut self) -> io::Result<()>;
}

impl ImageFile for std::fs::File {
    fn sync(&mut self) -> io::Result<()> {
        self.sync_data()
    }
}

/// A [`BlockMap`] that can make logical ranges writable in place: the
/// extension point for writing into containers. One is made per writer
/// ([`WriteSupport::Writable`]) from the image file as it is; it keeps the
/// table entries it changes, so [`BlockMap::extent`] answers for the disk as
/// written so far.
pub trait WritableMap: BlockMap {
    /// The extent starting at logical byte `offset` (less than the disk
    /// size), backed by [`Backing::Image`] (of file 0, unless the map writes
    /// other files through [`WritableMap::allocate_in`] or has files of its
    /// own, [`WritableMap::files`]), so it can be written in place. A range that read as zeros or from a compressed chunk gets a
    /// newly allocated block that holds its current bytes first; the table
    /// entries that point to it are kept for [`WritableMap::commit`]. Writing
    /// in place into a block that was already there after allocations that
    /// are not committed commits them first, so writes reach the disk in the
    /// order they were made.
    /// `parent` gives the current bytes of ranges that read through the
    /// parent disk ([`Backing::Parent`]): a new block holds them before the
    /// write lands.
    fn allocate(
        &self,
        offset: u64,
        image: &mut dyn ImageFile,
        parent: &mut dyn ParentBytes,
    ) -> io::Result<Extent>;
    /// Writes the table entries of the allocations made since the last
    /// commit, in an order that leaves at worst unreferenced blocks when it is
    /// interrupted (syncing between the steps); nothing when there are none.
    fn commit(&self, image: &mut dyn ImageFile) -> io::Result<()>;
    /// A map of the disk as it is now, for readers (`None`: the map never
    /// changes, readers keep theirs). Call it after [`WritableMap::commit`].
    fn snapshot(&self) -> Option<Arc<dyn BlockMap>>;
    /// [`WritableMap::allocate`] for maps that write into image files other
    /// than the image (`files`): the sparse extents of a VMDK descriptor.
    /// [`DiskWriter`] calls this one; by default it allocates in file 0.
    fn allocate_in(
        &self,
        offset: u64,
        files: &mut dyn WriteFiles,
        parent: &mut dyn ParentBytes,
    ) -> io::Result<Extent> {
        self.allocate(offset, files.file(0)?, parent)
    }
    /// [`WritableMap::commit`] for maps that write into image files other
    /// than the image (`files`). [`DiskWriter`] calls this one; by default
    /// it commits in file 0.
    fn commit_in(&self, files: &mut dyn WriteFiles) -> io::Result<()> {
        self.commit(files.file(0)?)
    }
    /// Image files of the writer's own (`None`: the disk's): a map whose
    /// extents lie in files the disk does not have (a staging buffer of
    /// grains that are compressed on commit) gives the opener of all of
    /// them; the [`DiskWriter`] reads and writes through it.
    fn files(&self) -> Option<Arc<dyn ImageFiles>> {
        None
    }
}

/// The image files of a disk being written, opened for writing (file 0: the
/// image itself).
pub trait WriteFiles {
    /// Image file `file`, opened for writing.
    fn file(&mut self, file: u32) -> io::Result<&mut dyn ImageFile>;
}

/// [`WriteFiles`] of the image alone.
pub(super) struct OneWrite<'a>(pub(super) &'a mut dyn ImageFile);

impl WriteFiles for OneWrite<'_> {
    fn file(&mut self, file: u32) -> io::Result<&mut dyn ImageFile> {
        if file == 0 {
            Ok(&mut *self.0)
        } else {
            Err(damaged(crate::n_!(
                "a writable disk image refers to another file"
            )))
        }
    }
}

/// The bytes of the parent disk of a disk being written (what its
/// [`Backing::Parent`] ranges read): what a newly allocated block gets before
/// the write lands in it.
pub trait ParentBytes {
    /// Whether the disk has a parent (otherwise reads give zeros).
    fn present(&self) -> bool;
    /// Fills `buffer` with the parent's bytes at logical byte `offset`: zeros
    /// past the end of the parent, and zeros when there is no parent.
    fn read_parent(&mut self, offset: u64, buffer: &mut [u8]) -> io::Result<()>;
}

/// [`ParentBytes`] of a disk without a parent: zeros.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoParent;

impl ParentBytes for NoParent {
    fn present(&self) -> bool {
        false
    }

    fn read_parent(&mut self, _: u64, buffer: &mut [u8]) -> io::Result<()> {
        buffer.fill(0);
        Ok(())
    }
}

/// Makes the [`WritableMap`] of a writable disk from its image file (of `len`
/// bytes) as it is now.
pub type OpenWritable =
    fn(image: &mut dyn ReadSeek, len: u64, disk: &Disk) -> Result<Arc<dyn WritableMap>, DiskError>;

/// Whether the logical bytes of a disk can be changed.
#[derive(Clone, Copy, Debug)]
pub enum WriteSupport {
    /// Read-only; why (a message id marked with `n_!`, sentence case).
    ReadOnly(&'static str),
    /// Writable through the [`WritableMap`] this makes.
    Writable(OpenWritable),
}

/// Whether an image may be encrypted without its header saying so (VDI:
/// `VirtualBox` keeps the key store in the machine file, `vdi_crypt.rs`):
/// such a disk is read-only, whatever its container says, so that nothing
/// is written in plain into an encrypted image.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HiddenEncryption {
    /// The image is not encrypted, or its encryption is known (every format
    /// whose header says, and images whose machine file or content tells).
    #[default]
    RuledOut,
    /// The image may be encrypted: read-only, for the reason given (a
    /// message id marked with `n_!`).
    Possible(&'static str),
    /// As its parent (a differencing image nothing else tells about): ruled
    /// out when the parent's is and the parent is not encrypted, else
    /// read-only for the reason given.
    AsParent(&'static str),
}

/// Logical byte `n` is image byte `base + n` (raw disks, fixed VHDs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinearMap {
    pub base: u64,
}

impl BlockMap for LinearMap {
    fn extent(&self, offset: u64, _: &mut dyn FileAccess) -> io::Result<Extent> {
        let at = self.base.checked_add(offset).ok_or_else(truncated)?;
        Ok(Extent {
            len: u64::MAX - offset,
            backing: Backing::Image {
                file: 0,
                offset: at,
            },
        })
    }
}

impl WritableMap for LinearMap {
    fn allocate(
        &self,
        offset: u64,
        image: &mut dyn ImageFile,
        _: &mut dyn ParentBytes,
    ) -> io::Result<Extent> {
        self.extent(offset, &mut OneFile(image))
    }

    fn commit(&self, _: &mut dyn ImageFile) -> io::Result<()> {
        Ok(())
    }

    fn snapshot(&self) -> Option<Arc<dyn BlockMap>> {
        None
    }
}

/// The disk of a split raw image: logical byte `n` is byte
/// `n % part_bytes` of image file `n / part_bytes` (file 0 is the first part,
/// the image itself; the later parts are files 1 and up, opened through the
/// disk's [`ImageFiles`]). Every part but the last holds `part_bytes` bytes;
/// the disk ends with the last one. Written in place, into the part that
/// holds each byte: an extent never reaches past the end of its part, so a
/// write that crosses into the next part is split, and nothing is appended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SplitMap {
    /// The size of every part but the last (the first part's size), not 0.
    pub part_bytes: u64,
}

impl BlockMap for SplitMap {
    fn extent(&self, offset: u64, _: &mut dyn FileAccess) -> io::Result<Extent> {
        if self.part_bytes == 0 {
            return Err(damaged(crate::n_!("empty disk image extent")));
        }
        let file = u32::try_from(offset / self.part_bytes)
            .ok()
            .filter(|file| *file <= MAX_IMAGE_FILES)
            .ok_or_else(|| damaged(crate::n_!("the disk image refers to too many files")))?;
        let within = offset % self.part_bytes;
        Ok(Extent {
            len: self.part_bytes - within,
            backing: Backing::Image {
                file,
                offset: within,
            },
        })
    }
}

impl WritableMap for SplitMap {
    fn allocate(
        &self,
        offset: u64,
        image: &mut dyn ImageFile,
        _: &mut dyn ParentBytes,
    ) -> io::Result<Extent> {
        self.extent(offset, &mut OneFile(image))
    }

    fn commit(&self, _: &mut dyn ImageFile) -> io::Result<()> {
        Ok(())
    }

    fn snapshot(&self) -> Option<Arc<dyn BlockMap>> {
        None
    }
}

/// The [`WritableMap`] of a split raw image whose first part (the image) is
/// `len` bytes long: parts of that size ([`SplitMap`]). The later parts are
/// checked as the writer opens them (their size and identity as when the
/// image was opened).
pub(super) fn open_split(
    _: &mut dyn ReadSeek,
    len: u64,
    disk: &Disk,
) -> Result<Arc<dyn WritableMap>, DiskError> {
    if len == 0 || disk.files.is_none() {
        return Err(super::invalid(crate::n_!(
            "a part of the split disk image changed after it was opened"
        )));
    }
    Ok(Arc::new(SplitMap { part_bytes: len }))
}

/// The [`WritableMap`] of a disk whose logical bytes are the image's from
/// [`LinearMap::base`] on (raw disks, fixed VHDs: written in place).
#[allow(clippy::unnecessary_wraps)]
pub(super) fn open_linear(
    _: &mut dyn ReadSeek,
    _: u64,
    disk: &Disk,
) -> Result<Arc<dyn WritableMap>, DiskError> {
    Ok(Arc::new(LinearMap { base: disk.base }))
}

/// [`FileAccess`] to the image alone.
pub(super) struct OneFile<'a>(pub(super) &'a mut dyn ImageFile);

impl FileAccess for OneFile<'_> {
    fn file(&mut self, file: u32) -> io::Result<&mut dyn ReadSeek> {
        if file == 0 {
            Ok(&mut *self.0)
        } else {
            Err(damaged(crate::n_!(
                "a writable disk image refers to another file"
            )))
        }
    }
}

/// The disk is cut into blocks of `block_bytes`; block `n` lies at image
/// offset `base + blocks[n] * stride`, or reads as zeros when `blocks[n]` is
/// [`UNALLOCATED`] or `n` is past the end of the table (dynamic VHDs: sector
/// numbers past the sector bitmap; VDI images: block numbers in the data
/// area). The table holds the entries as stored (4 bytes each), so it takes no
/// more memory than it takes in the image; every entry was checked by
/// [`super::read_block_table`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TableMap {
    pub block_bytes: u64,
    pub base: u64,
    pub stride: u64,
    pub blocks: Arc<[u32]>,
}

impl BlockMap for TableMap {
    fn extent(&self, offset: u64, _: &mut dyn FileAccess) -> io::Result<Extent> {
        let block = offset / self.block_bytes;
        let within = offset % self.block_bytes;
        let len = self.block_bytes - within;
        let entry = usize::try_from(block)
            .ok()
            .and_then(|block| self.blocks.get(block))
            .copied()
            .unwrap_or(UNALLOCATED);
        if entry == UNALLOCATED {
            return Ok(Extent {
                len,
                backing: Backing::Zero,
            });
        }
        let at = self
            .stride
            .checked_mul(u64::from(entry))
            .and_then(|at| at.checked_add(self.base))
            .and_then(|at| at.checked_add(within))
            .ok_or_else(truncated)?;
        Ok(Extent {
            len,
            backing: Backing::Image {
                file: 0,
                offset: at,
            },
        })
    }
}

/// The checked layout of a disk image: its logical size and where its bytes
/// are. Cheap to clone; the image itself is passed to [`Disk::reader`].
#[derive(Clone, Debug)]
pub struct Disk {
    /// The logical size of the disk in bytes.
    pub size: u64,
    map: Arc<dyn BlockMap>,
    files: Option<Arc<dyn ImageFiles>>,
    write: WriteSupport,
    /// The image offset of logical byte 0, for [`open_linear`].
    base: u64,
    /// Decrypts what is read from the image (encrypted containers), with IV
    /// numbers counted as it says.
    decryption: Option<(super::crypt::Decryption, IvNumbers)>,
    /// The encryption of an image not unlocked yet: its data cannot be read.
    lock: Option<Arc<dyn LockedImage>>,
    /// What the image says about its parent, if it is a differencing image.
    link: Option<Arc<ParentLink>>,
    /// The parent disk, once the chain is resolved.
    parent: Option<ParentDisk>,
    /// When the image says its parent file was last modified (VHD): a
    /// parent modified at another time is noted, not refused.
    parent_modified: Option<std::time::SystemTime>,
    /// What identifies this image to its children (UUIDs, write GUIDs …).
    identities: Arc<[Identity]>,
    /// Where else to look for the parent image (see [`ParentScan`]).
    parent_scan: Option<Arc<ParentScan>>,
    /// What changes each time the image is written (VDI: `uuidModify`).
    version: Option<Identity>,
    /// The parent's [`Disk::version`] when this image was made (VDI:
    /// `uuidParentModify`): another one is noted, not refused.
    parent_version: Option<Identity>,
    /// The internal snapshots the image holds (QCOW2), listed on demand.
    snapshots: Option<Arc<dyn InternalSnapshots>>,
    /// Whether the image may be encrypted without saying so.
    hidden: HiddenEncryption,
}

/// What a differencing image says about its parent: where it was (the
/// paths stored in the image, hostile: `parent.rs` checks them), what
/// identifies it, and its format when the image says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParentLink {
    /// The stored paths, as the image holds them (relative or absolute, with
    /// `/` or `\\` separators), in the order the format prefers them.
    pub paths: Vec<String>,
    /// What the parent must report as its own ([`Disk::identities`]): of the
    /// identities of one kind (alternatives) one must match, and one of every
    /// kind present.
    pub identities: Vec<Identity>,
    /// The parent's format, when the image names it.
    pub format: Option<super::ContainerKind>,
}

/// Where to look for a parent image that the stored paths of its
/// [`ParentLink`] do not lead to: formats that name their parent by identity
/// only (`VirtualBox` finds a snapshot's parent by UUID) look for files
/// named with `suffix` in the child's folder and the folder above whose
/// first bytes hold `bytes` at `at` (the identity in their header; at most
/// [`super::HEAD_BYTES`] are read). Each file found is then checked like a
/// stored path (`parent.rs`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParentScan {
    /// The lowercase file name suffix with its dot (`.vdi`).
    pub suffix: &'static str,
    /// Where the identity lies in the file.
    pub at: usize,
    /// The identity's bytes.
    pub bytes: Vec<u8>,
}

/// A value that identifies an image (a UUID, CID, write GUID or time
/// stamp), as text.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Identity {
    /// What it is, as the format's specification names it (never
    /// translated): `UUID`, `CID`, `DataWriteGuid`, `timestamp`.
    pub kind: &'static str,
    pub value: String,
}

impl Identity {
    pub fn new(kind: &'static str, value: impl Into<String>) -> Self {
        Self {
            kind,
            value: value.into(),
        }
    }
}

impl fmt::Display for Identity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} {}", self.kind, self.value)
    }
}

/// Opens the image file of a parent disk for reading (the file was checked
/// and opened once when the chain was resolved; every reader gets its own
/// position in it).
pub trait ParentImage: Send + Sync + fmt::Debug {
    fn open(&self) -> io::Result<Box<dyn ReadSeek + Send>>;
}

/// One image of a parent chain, for display: what it is and where.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainEntry {
    /// The format (English, marked for translation: "VHD disk image").
    pub format: &'static str,
    /// The archive kind (`archive/vhd`).
    pub kind: &'static str,
    /// The image file.
    pub path: std::path::PathBuf,
    /// The size of the image file.
    pub file_size: u64,
    /// The size of its disk.
    pub disk_size: u64,
    /// What identifies it, if its format says.
    pub identity: Option<Identity>,
}

/// The parent of a disk: its own disk (with its parent in turn) and its
/// image file.
#[derive(Clone, Debug)]
pub struct ParentDisk {
    pub disk: Arc<Disk>,
    pub image: Arc<dyn ParentImage>,
    /// The parent image, for display.
    pub entry: Arc<ChainEntry>,
}

impl Disk {
    /// A disk of `size` bytes laid out by `map`.
    /// Read-only ([`WRITE_UNSUPPORTED_MESSAGE`]) until [`Disk::writable`] says
    /// otherwise.
    pub fn new(size: u64, map: Arc<dyn BlockMap>) -> Self {
        Self {
            size,
            map,
            files: None,
            write: WriteSupport::ReadOnly(WRITE_UNSUPPORTED_MESSAGE),
            base: 0,
            decryption: None,
            lock: None,
            link: None,
            parent: None,
            parent_modified: None,
            identities: Arc::from([]),
            parent_scan: None,
            version: None,
            parent_version: None,
            snapshots: None,
            hidden: HiddenEncryption::RuledOut,
        }
    }

    /// The opener of the image files besides the image, if the disk has
    /// any.
    pub(super) fn files(&self) -> Option<&Arc<dyn ImageFiles>> {
        self.files.as_ref()
    }

    /// A disk that is the image itself (a raw disk image of `size` bytes),
    /// written in place.
    pub fn raw(size: u64) -> Self {
        Self::linear(size, 0)
    }

    /// A disk whose logical bytes are the image's from `base` on, `size` of
    /// them (raw disks, fixed VHDs), written in place: writes never reach past
    /// `base + size` (the footer of a fixed VHD stays as it is).
    pub fn linear(size: u64, base: u64) -> Self {
        Self {
            write: WriteSupport::Writable(open_linear),
            base,
            ..Self::new(size, Arc::new(LinearMap { base }))
        }
    }

    /// This disk, writable as `write` says.
    #[must_use]
    pub fn writable(mut self, write: WriteSupport) -> Self {
        self.write = write;
        self
    }

    /// Whether (and how) the disk can be changed: read-only while it is
    /// locked ([`Disk::locked`]) or may be encrypted without saying so
    /// ([`Disk::with_hidden_encryption`]), whatever its container says.
    pub fn write_support(&self) -> WriteSupport {
        if self.lock.is_some() {
            return WriteSupport::ReadOnly(super::crypt::IMAGE_WRITE_MESSAGE);
        }
        if let Some(reason) = self.hidden_refusal() {
            return WriteSupport::ReadOnly(reason);
        }
        self.write
    }

    /// This disk whose image may be encrypted without its header saying so,
    /// as `hidden` says.
    #[must_use]
    pub fn with_hidden_encryption(mut self, hidden: HiddenEncryption) -> Self {
        self.hidden = hidden;
        self
    }

    /// What is known about an encryption the image does not declare.
    pub fn hidden_encryption(&self) -> HiddenEncryption {
        self.hidden
    }

    /// Why the disk is read-only because it may be encrypted without saying
    /// so ([`HiddenEncryption`]), or `None`. A differencing image that
    /// follows its parent whose chain is not resolved yet is not refused
    /// here: it cannot be written without its parent anyway.
    fn hidden_refusal(&self) -> Option<&'static str> {
        let mut disk = self;
        // Chains are bounded (`parent::MAX_CHAIN`): this ends.
        loop {
            match disk.hidden {
                HiddenEncryption::RuledOut => return None,
                HiddenEncryption::Possible(reason) => return Some(reason),
                HiddenEncryption::AsParent(reason) => {
                    let parent = &disk.parent.as_ref()?.disk;
                    if parent.lock.is_some() || parent.decryption.is_some() {
                        // Its data is encrypted too, without a key here.
                        return Some(reason);
                    }
                    disk = parent;
                }
            }
        }
    }

    /// This disk laid out by `map` (the [`WritableMap::snapshot`] after a
    /// change).
    #[must_use]
    pub fn with_map(&self, map: Arc<dyn BlockMap>) -> Self {
        Self {
            map,
            ..self.clone()
        }
    }

    /// This disk with image files besides the image (numbered from 1).
    #[must_use]
    pub fn with_files(mut self, files: Arc<dyn ImageFiles>) -> Self {
        self.files = Some(files);
        self
    }

    /// This disk with its image data encrypted (QCOW2 encryption): every
    /// [`Backing::Image`] extent is decrypted, with IV numbers counted from
    /// the start of the logical disk; [`Backing::Zero`] extents stay zeros,
    /// and compressed chunks fail. Extents must cover whole encryption
    /// sectors (see [`super::crypt`]).
    #[must_use]
    pub fn with_decryption(mut self, decryption: super::crypt::Decryption) -> Self {
        self.decryption = Some((decryption, IvNumbers::Logical));
        self
    }

    /// This disk with its image data encrypted by `lock`, not unlocked yet:
    /// the container-level unlock hook. A container whose image is encrypted
    /// (QCOW2 encryption, VDI) returns its disk so from
    /// [`super::Container::open`]; the disk keeps its size and map, reads of
    /// its data fail until [`Disk::unlocked`], and it is read-only until
    /// then (afterwards writable as the container said with
    /// [`Disk::writable`]: its [`WritableMap`] encrypts what it writes,
    /// [`Disk::encryption`]). Its encryption is known then: no longer
    /// hidden ([`Disk::with_hidden_encryption`]).
    #[must_use]
    pub fn locked(mut self, lock: Arc<dyn LockedImage>) -> Self {
        self.lock = Some(lock);
        self.hidden = HiddenEncryption::RuledOut;
        self
    }

    /// The encryption of a disk that must be unlocked before it is read.
    pub fn lock(&self) -> Option<&Arc<dyn LockedImage>> {
        self.lock.as_ref()
    }

    /// The locked disk unlocked with `decryption` (from
    /// [`LockedImage::unlock`]): every [`Backing::Image`] extent is
    /// decrypted with IV numbers counted as the lock says, and writes (where
    /// the container allows them) are encrypted the same way. A disk that
    /// is not locked is returned as it is.
    #[must_use]
    pub fn unlocked(&self, decryption: super::crypt::Decryption) -> Self {
        let Some(lock) = &self.lock else {
            return self.clone();
        };
        Self {
            decryption: Some((decryption, lock.iv_numbers())),
            lock: None,
            ..self.clone()
        }
    }

    /// The map of the disk.
    pub fn map(&self) -> &Arc<dyn BlockMap> {
        &self.map
    }

    /// This disk with a parent image named by `link`: the container's hook
    /// for differencing images (its map returns [`Backing::Parent`] for the
    /// ranges it does not hold). Reading those fails until the chain is
    /// resolved (`parent.rs`) and the parent set with [`Disk::with_parent`].
    #[must_use]
    pub fn with_parent_link(mut self, link: ParentLink) -> Self {
        self.link = Some(Arc::new(link));
        self
    }

    /// What the image says about its parent, if it has one.
    pub fn parent_link(&self) -> Option<&ParentLink> {
        self.link.as_deref()
    }

    /// This disk with a parent image that was last modified at `time`, as
    /// the image says (VHD: the parent time stamp). Tools rewrite parents
    /// and copies change their times, so a parent modified at another time
    /// is only noted (`parent.rs`), never refused.
    #[must_use]
    pub fn with_parent_modified(mut self, time: std::time::SystemTime) -> Self {
        self.parent_modified = Some(time);
        self
    }

    /// When the image says its parent was last modified, if it says.
    pub fn parent_modified(&self) -> Option<std::time::SystemTime> {
        self.parent_modified
    }

    /// This disk reading its [`Backing::Parent`] ranges from `parent`.
    #[must_use]
    pub fn with_parent(mut self, parent: ParentDisk) -> Self {
        self.parent = Some(parent);
        self
    }

    /// The parent disk, once the chain is resolved.
    pub fn parent(&self) -> Option<&ParentDisk> {
        self.parent.as_ref()
    }

    /// The parent images below this disk, the nearest first.
    pub fn chain(&self) -> Vec<Arc<ChainEntry>> {
        let mut chain = Vec::new();
        let mut parent = self.parent.as_ref();
        while let Some(found) = parent {
            chain.push(found.entry.clone());
            parent = found.disk.parent.as_ref();
        }
        chain
    }

    /// This disk identified to its children by `identities`.
    #[must_use]
    pub fn with_identities(mut self, identities: Vec<Identity>) -> Self {
        self.identities = Arc::from(identities);
        self
    }

    /// What identifies this image to its children.
    pub fn identities(&self) -> &[Identity] {
        &self.identities
    }

    /// This disk with a parent image that may also be found by `scan`.
    #[must_use]
    pub fn with_parent_scan(mut self, scan: ParentScan) -> Self {
        self.parent_scan = Some(Arc::new(scan));
        self
    }

    /// Where else to look for the parent image, if the format says.
    pub fn parent_scan(&self) -> Option<&ParentScan> {
        self.parent_scan.as_deref()
    }

    /// This disk with `version`, which changes each time the image is
    /// written (VDI: `uuidModify`).
    #[must_use]
    pub fn with_version(mut self, version: Identity) -> Self {
        self.version = Some(version);
        self
    }

    /// What changes each time the image is written, if the format says.
    pub fn version(&self) -> Option<&Identity> {
        self.version.as_ref()
    }

    /// This disk made when its parent had the [`Disk::version`] `version`
    /// (VDI: `uuidParentModify`). A parent with another version is only
    /// noted (`parent.rs`): it may have changed after the snapshot.
    #[must_use]
    pub fn with_parent_version(mut self, version: Identity) -> Self {
        self.parent_version = Some(version);
        self
    }

    /// The parent's version when this image was made, if the format says.
    pub fn parent_version(&self) -> Option<&Identity> {
        self.parent_version.as_ref()
    }

    /// The decryption of an unlocked (or decrypted) disk.
    pub fn decryption(&self) -> Option<&super::crypt::Decryption> {
        self.decryption.as_ref().map(|(decryption, _)| decryption)
    }

    /// The decryption of an unlocked disk and how its IV numbers are
    /// counted: what a [`WritableMap`] of an encrypted image encrypts new
    /// blocks with.
    pub fn encryption(&self) -> Option<(&super::crypt::Decryption, IvNumbers)> {
        self.decryption
            .as_ref()
            .map(|(decryption, numbers)| (decryption, *numbers))
    }

    /// This disk with internal snapshots: the container's hook (QCOW2).
    #[must_use]
    pub fn with_snapshots(mut self, snapshots: Arc<dyn InternalSnapshots>) -> Self {
        self.snapshots = Some(snapshots);
        self
    }

    /// The internal snapshots of the image `image` (none for most images),
    /// or why their table cannot be read.
    pub fn snapshots(&self, image: &mut dyn ReadSeek) -> Result<Vec<InternalSnapshot>, DiskError> {
        match &self.snapshots {
            Some(snapshots) => snapshots.list(image),
            None => Ok(Vec::new()),
        }
    }

    /// The disk of `snapshot` (from [`Disk::snapshots`]), read from the image
    /// `image`: read-only ([`SNAPSHOT_WRITE_MESSAGE`]), its size the
    /// snapshot's, sharing everything else with this disk (its parent chain,
    /// image files and decryption: unallocated ranges read through the parent
    /// as this disk's do).
    pub fn snapshot(
        &self,
        snapshot: &InternalSnapshot,
        image: &mut dyn ReadSeek,
    ) -> Result<Self, DiskError> {
        let Some(snapshots) = &self.snapshots else {
            return Err(super::invalid(crate::n_!(
                "the disk image has no such snapshot"
            )));
        };
        let map = snapshots.open(snapshot, image)?;
        Ok(Self {
            size: snapshot.size,
            map,
            write: WriteSupport::ReadOnly(SNAPSHOT_WRITE_MESSAGE),
            snapshots: None,
            ..self.clone()
        })
    }

    /// The logical bytes of this disk, read from `image`.
    pub fn reader<R: Read + Seek>(&self, image: R) -> DiskReader<R> {
        DiskReader {
            image,
            disk: self.clone(),
            position: 0,
            extra: OpenFiles::default(),
            chunks: VecDeque::new(),
            parent: None,
        }
    }
}

/// `Read` and `Seek` over the logical bytes of a [`Disk`]: unallocated ranges
/// read as zeros, compressed chunks are decoded (and the last few kept),
/// nothing is read past the end of the disk, and a short image is an
/// `UnexpectedEof` error. `Send` when the image is.
pub struct DiskReader<R> {
    image: R,
    disk: Disk,
    position: u64,
    /// Image files 1 and up, opened when first read.
    extra: OpenFiles<Box<dyn ReadSeek + Send>>,
    /// Decoded chunks, the most recently used first.
    chunks: VecDeque<(Chunk, Vec<u8>)>,
    /// The reader of the parent disk, opened when first read.
    parent: Option<Box<ParentReader>>,
}

/// The reader of a parent disk.
type ParentReader = DiskReader<Box<dyn ReadSeek + Send>>;

/// [`ParentBytes`] through the parent of a disk (`parent`), opening its
/// reader in `reader` when first needed.
struct Below<'a> {
    parent: Option<&'a ParentDisk>,
    reader: &'a mut Option<Box<ParentReader>>,
}

impl Below<'_> {
    /// The parent's reader.
    fn reader(&mut self) -> io::Result<Option<&mut ParentReader>> {
        let Some(parent) = self.parent else {
            return Ok(None);
        };
        if self.reader.is_none() {
            *self.reader = Some(Box::new(parent.disk.reader(parent.image.open()?)));
        }
        Ok(self.reader.as_deref_mut())
    }

    /// Reads parent bytes at `offset` into `buffer` (at least one byte, at
    /// most its length): zeros past the end of the parent. Fails when the
    /// disk has no parent.
    fn read_some(&mut self, offset: u64, buffer: &mut [u8]) -> io::Result<usize> {
        let Some(reader) = self.reader()? else {
            return Err(damaged(crate::n_!(
                "the parent image of this disk image is not open"
            )));
        };
        if offset >= reader.disk.size {
            buffer.fill(0);
            return Ok(buffer.len());
        }
        reader.seek(SeekFrom::Start(offset))?;
        let count = reader.read(buffer)?;
        if count == 0 {
            return Err(truncated());
        }
        Ok(count)
    }
}

impl ParentBytes for Below<'_> {
    fn present(&self) -> bool {
        self.parent.is_some()
    }

    fn read_parent(&mut self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        if self.parent.is_none() {
            buffer.fill(0);
            return Ok(());
        }
        let mut done = 0;
        while done < buffer.len() {
            let at = offset.checked_add(done as u64).ok_or_else(truncated)?;
            done += self.read_some(at, &mut buffer[done..])?;
        }
        Ok(())
    }
}

impl<R> DiskReader<R> {
    /// The disk this reader reads.
    pub fn disk(&self) -> &Disk {
        &self.disk
    }

    /// The image it reads from.
    pub fn get_ref(&self) -> &R {
        &self.image
    }
}

fn truncated() -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, "truncated disk image")
}

fn damaged(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, crate::i18n::gettext(message))
}

/// Image files besides the image, opened when first used and kept open, at
/// most [`MAX_OPEN_FILES`] of them: opening another closes the least
/// recently used one.
struct OpenFiles<T> {
    /// By file number, the most recently used last.
    open: Vec<(u32, T)>,
}

impl<T> Default for OpenFiles<T> {
    fn default() -> Self {
        Self { open: Vec::new() }
    }
}

impl<T> OpenFiles<T> {
    /// Image file `file` (1 to [`MAX_IMAGE_FILES`]), opened with `open` if
    /// it is not open; a file closed to make room is handed to `close`
    /// first.
    fn get(
        &mut self,
        file: u32,
        open: impl FnOnce() -> io::Result<T>,
        close: impl FnOnce(T) -> io::Result<()>,
    ) -> io::Result<&mut T> {
        if file == 0 || file > MAX_IMAGE_FILES {
            return Err(damaged(crate::n_!(
                "the disk image refers to too many files"
            )));
        }
        if let Some(at) = self.open.iter().position(|(number, _)| *number == file) {
            let entry = self.open.remove(at);
            self.open.push(entry);
        } else {
            if self.open.len() >= MAX_OPEN_FILES {
                let (_, oldest) = self.open.remove(0);
                close(oldest)?;
            }
            self.open.push((file, open()?));
        }
        match self.open.last_mut() {
            Some((_, opened)) => Ok(opened),
            None => Err(damaged(crate::n_!("bad disk image file"))),
        }
    }

    /// The open files.
    fn all(&mut self) -> impl Iterator<Item = &mut T> {
        self.open.iter_mut().map(|(_, opened)| opened)
    }
}

/// The image files of one reader.
struct Files<'a, R> {
    image: &'a mut R,
    extra: &'a mut OpenFiles<Box<dyn ReadSeek + Send>>,
    opener: Option<&'a Arc<dyn ImageFiles>>,
}

impl<R: Read + Seek> FileAccess for Files<'_, R> {
    fn file(&mut self, file: u32) -> io::Result<&mut dyn ReadSeek> {
        if file == 0 {
            return Ok(self.image);
        }
        if file > MAX_IMAGE_FILES {
            return Err(damaged(crate::n_!(
                "the disk image refers to too many files"
            )));
        }
        let opener = self.opener.ok_or_else(|| {
            damaged(crate::n_!(
                "the disk image refers to a file it does not have"
            ))
        })?;
        let reader = self.extra.get(
            file,
            || opener.open(file),
            |closed| {
                drop(closed);
                Ok(())
            },
        )?;
        Ok(&mut **reader)
    }
}

/// Decodes `chunk` from its image file: exactly `chunk.decoded` bytes, never
/// more (decoding stops there), reading at most `chunk.stored` bytes.
pub(super) fn decode(chunk: Chunk, files: &mut dyn FileAccess) -> io::Result<Vec<u8>> {
    if chunk.decoded == 0
        || chunk.decoded > MAX_CHUNK_BYTES
        || chunk.stored == 0
        || chunk.stored > MAX_STORED_CHUNK_BYTES
    {
        return Err(damaged(crate::n_!(
            "a compressed disk image block has a bad size"
        )));
    }
    let file = files.file(chunk.file)?;
    file.seek(SeekFrom::Start(chunk.offset))?;
    let input = file.take(chunk.stored);
    let decoder: Box<dyn Read + '_> = match chunk.codec {
        Codec::Deflate => Box::new(flate2::read::DeflateDecoder::new(input)),
        Codec::Zlib => Box::new(flate2::read::ZlibDecoder::new(input)),
        Codec::Zstd => {
            let mut decoder = zstd::stream::read::Decoder::new(input)?;
            decoder.window_log_max(ZSTD_WINDOW_LOG_MAX)?;
            Box::new(decoder)
        }
    };
    // `decoded` is at most MAX_CHUNK_BYTES (checked above).
    let capacity = usize::try_from(chunk.decoded).unwrap_or(0);
    let mut out = Vec::with_capacity(capacity);
    decoder
        .take(chunk.decoded)
        .read_to_end(&mut out)
        .map_err(|error| match error.kind() {
            io::ErrorKind::UnexpectedEof => truncated(),
            _ => damaged(crate::n_!("a compressed disk image block is damaged")),
        })?;
    if out.len() as u64 != chunk.decoded {
        return Err(damaged(crate::n_!(
            "a compressed disk image block is damaged"
        )));
    }
    Ok(out)
}

impl<R: Read + Seek> Read for DiskReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let size = self.disk.size;
        if buffer.is_empty() || self.position >= size {
            return Ok(0);
        }
        let left = size - self.position;
        let mut files = Files {
            image: &mut self.image,
            extra: &mut self.extra,
            opener: self.disk.files.as_ref(),
        };
        let extent = self.disk.map.extent(self.position, &mut files)?;
        if extent.len == 0 {
            return Err(damaged(crate::n_!("empty disk image extent")));
        }
        let mut len = (buffer.len() as u64).min(left).min(extent.len);
        if let Backing::Compressed { chunk, within } = extent.backing {
            if within >= chunk.decoded {
                return Err(damaged(crate::n_!(
                    "a compressed disk image block is damaged"
                )));
            }
            len = len.min(chunk.decoded - within);
        }
        let len = usize::try_from(len).unwrap_or(buffer.len());
        let buffer = &mut buffer[..len];
        match extent.backing {
            Backing::Zero => buffer.fill(0),
            Backing::Parent => {
                let mut below = Below {
                    parent: self.disk.parent.as_ref(),
                    reader: &mut self.parent,
                };
                let count = below.read_some(self.position, buffer)?;
                self.position += count as u64;
                return Ok(count);
            }
            Backing::Image { file, offset } => {
                if self.disk.lock.is_some() {
                    return Err(damaged(crate::n_!("the disk image is encrypted")));
                }
                let file = files.file(file)?;
                if let Some((decryption, numbers)) = &self.disk.decryption {
                    // IV numbers: the logical offset, or the image offset.
                    let position = match numbers {
                        IvNumbers::Logical => self.position,
                        IvNumbers::Image => offset,
                    };
                    let count = decryption.read_at(file, offset, position, buffer)?;
                    self.position += count as u64;
                    return Ok(count);
                }
                file.seek(SeekFrom::Start(offset))?;
                file.read_exact(buffer).map_err(|error| {
                    if error.kind() == io::ErrorKind::UnexpectedEof {
                        truncated()
                    } else {
                        error
                    }
                })?;
            }
            Backing::Compressed { .. }
                if self.disk.decryption.is_some() || self.disk.lock.is_some() =>
            {
                return Err(damaged(crate::n_!(
                    "an encrypted disk image has a compressed block"
                )));
            }
            Backing::Compressed { chunk, within } => {
                let cached = self.chunks.iter().position(|(cached, _)| *cached == chunk);
                let entry = match cached.and_then(|at| self.chunks.remove(at)) {
                    Some(entry) => entry,
                    None => (chunk, decode(chunk, &mut files)?),
                };
                self.chunks.push_front(entry);
                self.chunks.truncate(CHUNK_CACHE);
                // `within + len` is at most `decoded`, the length of the data.
                let start = usize::try_from(within).unwrap_or(usize::MAX);
                let data = self
                    .chunks
                    .front()
                    .and_then(|(_, data)| data.get(start..start.checked_add(len)?))
                    .ok_or_else(|| {
                        damaged(crate::n_!("a compressed disk image block is damaged"))
                    })?;
                buffer.copy_from_slice(data);
            }
        }
        self.position += len as u64;
        Ok(len)
    }
}

impl<R: Read + Seek> Seek for DiskReader<R> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let target = match from {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => self.disk.size.checked_add_signed(delta),
        };
        let target =
            target.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid seek"))?;
        self.position = target;
        Ok(target)
    }
}

/// `Read + Write + Seek` over the logical bytes of a writable [`Disk`]: reads
/// as [`DiskReader`] does, writes go in place through the disk's
/// [`WritableMap`] (allocating blocks where needed). Writes past the end of
/// the disk fail. [`Write::flush`] commits the allocations made so far
/// ([`WritableMap::commit`]); [`DiskWriter::sync`] also makes them durable.
/// After a write, flush or sync fails, every later one fails too: nothing is
/// written after an error, so what reached the image is a prefix of the writes
/// made, in order.
pub struct DiskWriter {
    reader: DiskReader<Box<dyn ImageFile>>,
    map: Arc<dyn WritableMap>,
    /// Image files 1 and up written so far (split raw images, VMDK extents),
    /// opened for writing when first written; one closed to make room is
    /// synced first.
    parts: OpenFiles<Box<dyn ImageFile>>,
    failed: bool,
}

/// The [`WriteFiles`] of a [`DiskWriter`]: its image and the parts it opened
/// for writing.
struct Writing<'a> {
    image: &'a mut Box<dyn ImageFile>,
    parts: &'a mut OpenFiles<Box<dyn ImageFile>>,
    opener: Option<Arc<dyn ImageFiles>>,
}

impl WriteFiles for Writing<'_> {
    fn file(&mut self, file: u32) -> io::Result<&mut dyn ImageFile> {
        if file == 0 {
            return Ok(&mut **self.image);
        }
        // Another file of the disk (a later part of a split image, a VMDK
        // extent).
        let opener = self
            .opener
            .as_ref()
            .ok_or_else(|| damaged(crate::n_!("a writable disk image refers to another file")))?;
        Ok(&mut **self.parts.get(
            file,
            || opener.open_writable(file),
            |mut closed| closed.sync(),
        )?)
    }
}

impl fmt::Debug for DiskWriter {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DiskWriter")
            .field("size", &self.reader.disk.size)
            .field("map", &self.map)
            .finish_non_exhaustive()
    }
}

impl DiskWriter {
    /// Opens `disk` (as read from `image`, `len` bytes) for writing; refused
    /// with the reason for a disk that cannot be written.
    pub fn open(mut image: Box<dyn ImageFile>, len: u64, disk: &Disk) -> Result<Self, DiskError> {
        let open = match disk.write_support() {
            WriteSupport::Writable(open) => open,
            WriteSupport::ReadOnly(reason) => {
                return Err(DiskError::Unsupported(std::borrow::Cow::Borrowed(reason)));
            }
        };
        if let Some((decryption, _)) = disk.encryption()
            && !decryption.can_encrypt()
        {
            return Err(DiskError::Unsupported(std::borrow::Cow::Borrowed(
                super::crypt::ENCRYPT_UNSUPPORTED,
            )));
        }
        let map = open(&mut *image, len, disk)?;
        if let Some(files) = &disk.files {
            // Every file that may be written can be, before anything is.
            files.check_writable()?;
        }
        let mut writing = disk.with_map(map.clone());
        if let Some(files) = map.files() {
            writing = writing.with_files(files);
        }
        let reader = writing.reader(image);
        Ok(Self {
            reader,
            map,
            parts: OpenFiles::default(),
            failed: false,
        })
    }

    /// Runs `step` unless an earlier one failed; a failure stops every later
    /// one.
    fn guarded<T>(&mut self, step: impl FnOnce(&mut Self) -> io::Result<T>) -> io::Result<T> {
        if self.failed {
            return Err(io::Error::other(crate::i18n::gettext(
                "an earlier write to the disk image failed; nothing more is written",
            )));
        }
        let result = step(self);
        if result.is_err() {
            self.failed = true;
        }
        result
    }

    /// The size of the disk.
    pub fn size(&self) -> u64 {
        self.reader.disk.size
    }

    /// Commits the allocations made so far and makes everything written
    /// durable.
    pub fn sync(&mut self) -> io::Result<()> {
        self.guarded(|disk| {
            let map = disk.map.clone();
            map.commit_in(&mut disk.writing())?;
            disk.reader.image.sync()?;
            disk.parts.all().try_for_each(|part| part.sync())
        })
    }

    /// The files written through.
    fn writing(&mut self) -> Writing<'_> {
        Writing {
            image: &mut self.reader.image,
            parts: &mut self.parts,
            opener: self.reader.disk.files.clone(),
        }
    }

    /// The map of the disk as it is now, when it differs from the one it was
    /// opened with ([`WritableMap::snapshot`]).
    pub fn snapshot(&self) -> Option<Arc<dyn BlockMap>> {
        self.map.snapshot()
    }

    /// Writes `buffer` (or its start) at logical byte `offset`.
    fn write_at(&mut self, offset: u64, buffer: &[u8]) -> io::Result<usize> {
        let size = self.reader.disk.size;
        if buffer.is_empty() {
            return Ok(0);
        }
        if offset >= size {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                crate::i18n::gettext("write past the end of the disk"),
            ));
        }
        let reader = &mut self.reader;
        let mut below = Below {
            parent: reader.disk.parent.as_ref(),
            reader: &mut reader.parent,
        };
        let mut writing = Writing {
            image: &mut reader.image,
            parts: &mut self.parts,
            opener: reader.disk.files.clone(),
        };
        let extent = self.map.allocate_in(offset, &mut writing, &mut below)?;
        let Backing::Image { file, offset: at } = extent.backing else {
            return Err(damaged(crate::n_!(
                "a disk image block cannot be written in place"
            )));
        };
        if extent.len == 0 {
            return Err(damaged(crate::n_!("empty disk image extent")));
        }
        let len = (buffer.len() as u64).min(size - offset).min(extent.len);
        let len = usize::try_from(len).unwrap_or(buffer.len());
        if let Some((decryption, numbers)) = &reader.disk.decryption {
            if file != 0 {
                return Err(damaged(crate::n_!(
                    "a writable disk image refers to another file"
                )));
            }
            let position = match numbers {
                IvNumbers::Logical => offset,
                IvNumbers::Image => at,
            };
            let place = Sealed {
                at,
                position,
                extent: extent.len,
            };
            return write_sealed(writing.file(0)?, decryption, place, &buffer[..len]);
        }
        let target = writing.file(file)?;
        target.seek(SeekFrom::Start(at))?;
        target.write_all(&buffer[..len])?;
        Ok(len)
    }
}

/// Where encrypted bytes are written ([`write_sealed`]).
/// Also used by encrypted volumes ([`super::crypt::encrypting`]), whose
/// "image" is the volume below the encryption.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Sealed {
    /// The image offset of the first byte written.
    pub(crate) at: u64,
    /// The byte of the encrypted range it is (its IV numbers count from it:
    /// the logical offset or `at` itself).
    pub(crate) position: u64,
    /// The bytes from `at` on that belong to the same extent (whole sectors
    /// at its end, as extents of encrypted disks are).
    pub(crate) extent: u64,
}

/// Writes `buffer` (or its start, at most [`super::crypt::MAX_READ`]) at
/// `place.at` of the encrypted `image`: the sectors it covers are read and
/// decrypted where it covers them in part, changed, encrypted again with
/// their own IVs and written back as whole sectors (in place: a torn write
/// spoils at worst the sectors written, as it would unencrypted). Returns
/// how many bytes of `buffer` were written.
pub(crate) fn write_sealed(
    image: &mut dyn ImageFile,
    decryption: &super::crypt::Decryption,
    place: Sealed,
    buffer: &[u8],
) -> io::Result<usize> {
    let size = u64::from(decryption.sector_size);
    let head = place.position % size;
    if !decryption.is_valid() || place.at % size != head {
        // The sectors of the image and of the encrypted range must be the
        // same (they are for clusters and blocks).
        return Err(damaged(crate::n_!(
            "an encrypted disk image block is not aligned to its sectors"
        )));
    }
    let wanted = (buffer.len() as u64)
        .min(super::crypt::MAX_READ as u64)
        .min(place.extent);
    // The extent ends with a whole sector, so every sector written is in it.
    if wanted == 0
        || place
            .at
            .checked_add(place.extent)
            .is_none_or(|end| !end.is_multiple_of(size))
    {
        return Err(damaged(crate::n_!(
            "an encrypted disk image block is not aligned to its sectors"
        )));
    }
    let span = (head + wanted).div_ceil(size) * size;
    let start = place.at - head;
    let first = place.position - head;
    // At most MAX_READ plus a sector.
    let len = usize::try_from(span).map_err(|_| truncated())?;
    let mut sectors = zeroize::Zeroizing::new(vec![0; len]);
    let head = usize::try_from(head).map_err(|_| truncated())?;
    let count = usize::try_from(wanted).map_err(|_| truncated())?;
    let unit = usize::try_from(size).map_err(|_| truncated())?;
    // The first and the last sector keep bytes the write does not cover.
    let last = len / unit - 1;
    let mut partial = Vec::with_capacity(2);
    if head != 0 || count < unit {
        partial.push(0);
    }
    if (head + count) % unit != 0 && partial.last() != Some(&last) {
        partial.push(last);
    }
    for index in partial {
        let sector = &mut sectors[index * unit..(index + 1) * unit];
        let offset = index as u64 * size;
        image.seek(SeekFrom::Start(start + offset))?;
        image.read_exact(sector).map_err(|error| {
            if error.kind() == io::ErrorKind::UnexpectedEof {
                truncated()
            } else {
                error
            }
        })?;
        decryption.decrypt_at(first + offset, sector);
    }
    sectors[head..head + count].copy_from_slice(&buffer[..count]);
    decryption.encrypt_at(first, &mut sectors)?;
    image.seek(SeekFrom::Start(start))?;
    image.write_all(&sectors)?;
    Ok(count)
}

impl Read for DiskWriter {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.reader.read(buffer)
    }
}

impl Seek for DiskWriter {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.reader.seek(from)
    }
}

impl Write for DiskWriter {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let at = self.reader.position;
        let written = self.guarded(|disk| disk.write_at(at, buffer))?;
        self.reader.position += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.guarded(|disk| {
            let map = disk.map.clone();
            map.commit_in(&mut disk.writing())?;
            disk.reader.image.flush()?;
            disk.parts.all().try_for_each(Write::flush)
        })
    }
}

/// A [`DiskWriter`] shared by the partitions written through it.
pub type SharedDisk = Arc<Mutex<DiskWriter>>;

/// One partition (`region`) of a shared [`DiskWriter`] as a device of its own:
/// offset 0 is the start of the partition, reads stop at its end, and writes
/// that would reach past it fail before anything is written, so a file system
/// written through it never touches bytes outside its partition.
#[derive(Debug)]
pub struct PartitionDevice {
    disk: SharedDisk,
    region: super::Region,
    position: u64,
}

impl PartitionDevice {
    /// The partition `region` of `disk` (it must lie on the disk).
    pub fn new(disk: SharedDisk, region: super::Region) -> io::Result<Self> {
        let size = disk.lock().unwrap_or_else(PoisonError::into_inner).size();
        if region
            .offset
            .checked_add(region.len)
            .is_none_or(|end| end > size)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                crate::i18n::gettext("the partition extends past the end of the disk"),
            ));
        }
        Ok(Self {
            disk,
            region,
            position: 0,
        })
    }

    /// The disk written to.
    pub fn disk(&self) -> &SharedDisk {
        &self.disk
    }

    /// Commits and syncs the disk ([`DiskWriter::sync`]).
    pub fn sync(&mut self) -> io::Result<()> {
        self.disk
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .sync()
    }
}

impl Read for PartitionDevice {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() || self.position >= self.region.len {
            return Ok(0);
        }
        let len = (buffer.len() as u64).min(self.region.len - self.position);
        let len = usize::try_from(len).unwrap_or(buffer.len());
        let mut disk = self.disk.lock().unwrap_or_else(PoisonError::into_inner);
        disk.seek(SeekFrom::Start(self.region.offset + self.position))?;
        let count = disk.read(&mut buffer[..len])?;
        self.position += count as u64;
        Ok(count)
    }
}

impl Write for PartitionDevice {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        // Nothing outside the partition, not even part of a write.
        if self
            .position
            .checked_add(buffer.len() as u64)
            .is_none_or(|end| end > self.region.len)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                crate::i18n::gettext("write outside the partition"),
            ));
        }
        let mut disk = self.disk.lock().unwrap_or_else(PoisonError::into_inner);
        disk.seek(SeekFrom::Start(self.region.offset + self.position))?;
        let count = disk.write(buffer)?;
        self.position += count as u64;
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.disk
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .flush()
    }
}

impl Seek for PartitionDevice {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let target = match from {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => self.region.len.checked_add_signed(delta),
        };
        let target =
            target.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid seek"))?;
        self.position = target;
        Ok(target)
    }
}

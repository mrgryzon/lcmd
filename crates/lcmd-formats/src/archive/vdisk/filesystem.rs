//! The file-system plug-in point: one [`FsDriver`] per file system that can be
//! browsed (FAT, …), registered in [`super::FILE_SYSTEMS`].
//!
//! A driver recognises its file system from the first bytes of a volume
//! ([`FsDriver::identify`], cheap: it runs for every partition when a disk is
//! opened, and names the partition folder), opens it with every check it needs
//! ([`FsDriver::open`], when the partition is first entered), and the opened
//! [`VolumeFs`] lists every entry ([`VolumeFs::scan`]) and streams one file
//! ([`VolumeFs::open_file`]). Drivers only see the bytes of their volume,
//! through a `Read + Seek` whose offset 0 is the start of the volume
//! ([`VolumeReader`]); they never see the partition table or the container.
//!
//! Adding a file system: a new file in this folder with a unit struct that
//! implements [`FsDriver`] and the [`VolumeFs`] it opens, a `mod` line and one
//! entry in [`super::FILE_SYSTEMS`]. A file system that can be changed also
//! answers [`FsDriver::writable`] and opens a [`VolumeWriter`] on a
//! [`VolumeDevice`] (the partition of a writable disk) with
//! [`FsDriver::open_writer`]; `DiskFormat` does the rest (FAT does this in
//! `fat_fs.rs`, over `fat/write.rs`, exFAT in `exfat_fs.rs`, over
//! `exfat/write.rs`). Browsing (lazily, one partition at a
//! time), the archive properties and Unpack then use it. A file system that is
//! only recognised (a name and a reason why it cannot be browsed) is a
//! [`Recognised`] signature instead.
//!
//! The volume is hostile input: check every value read from it against the
//! volume, bound the work (the [`ScanLimits`], at most a few reads of each
//! metadata block, nothing allocated by a declared size without a bound),
//! honour the cancel token in long loops, return [`DiskError::Invalid`] for
//! damaged structures, and make file readers stop at the declared size and
//! fail with `InvalidData` on a damaged chain or extent map.
use std::fmt;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::Arc;
use std::time::SystemTime;

use crate::archive::writable::{FileWrite, WriteFailure};
use crate::vfs::FreeSpace;
use crate::vfs::info::FsTraits;
use crate::vfs::{CancelToken, ReadSeek};

use super::crypt::efs::Certificates;
use super::crypt::fscrypt::{FolderKey, LockedFolder};
use super::diagnosis::Fact;
use super::{DiskError, invalid};
use crate::archive::SpecialFile;
use crate::archive::fat::Region;
use crate::archive::names::NameMatch;

/// Bytes at the start of a volume [`VolumeProbe::head`] holds (fewer for
/// smaller volumes).
pub const IDENTIFY_BYTES: usize = 4096;

/// A [`Region`] of a disk as a `Read + Seek` of its own: offset 0 is the start
/// of the region, reads stop at its end.
#[derive(Debug)]
pub struct VolumeReader<R> {
    inner: R,
    region: Region,
    position: u64,
}

impl<R> VolumeReader<R> {
    pub fn new(inner: R, region: Region) -> Self {
        Self {
            inner,
            region,
            position: 0,
        }
    }

    /// The region read.
    pub fn region(&self) -> Region {
        self.region
    }

    pub fn into_inner(self) -> R {
        self.inner
    }
}

impl<R: Read + Seek> Read for VolumeReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() || self.position >= self.region.len {
            return Ok(0);
        }
        let len = (buffer.len() as u64).min(self.region.len - self.position);
        let len = usize::try_from(len).unwrap_or(buffer.len());
        let at = self
            .region
            .offset
            .checked_add(self.position)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "volume offset overflow"))?;
        self.inner.seek(SeekFrom::Start(at))?;
        let count = self.inner.read(&mut buffer[..len])?;
        self.position += count as u64;
        Ok(count)
    }
}

impl<R: Read + Seek> Seek for VolumeReader<R> {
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

/// What [`FsDriver::identify`] looks at.
pub struct VolumeProbe<'a> {
    head: &'a [u8],
    len: u64,
    volume: &'a mut dyn ReadSeek,
}

impl<'a> VolumeProbe<'a> {
    /// A probe of the volume `volume` of `len` bytes whose first bytes are `head`.
    pub fn new(head: &'a [u8], len: u64, volume: &'a mut dyn ReadSeek) -> Self {
        Self { head, len, volume }
    }

    /// The first [`IDENTIFY_BYTES`] bytes (fewer for smaller volumes).
    pub fn head(&self) -> &[u8] {
        self.head
    }

    /// The size of the volume.
    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Reads `buffer.len()` bytes at `offset` of the volume (for signatures
    /// past the head, such as the Btrfs superblock at 64 KiB); `false` when
    /// they lie past the end of the volume.
    pub fn read_at(&mut self, offset: u64, buffer: &mut [u8]) -> io::Result<bool> {
        if offset
            .checked_add(buffer.len() as u64)
            .is_none_or(|end| end > self.len)
        {
            return Ok(false);
        }
        self.volume.seek(SeekFrom::Start(offset))?;
        self.volume.read_exact(buffer)?;
        Ok(true)
    }
}

/// Bounds of one [`VolumeFs::scan`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScanLimits {
    /// Entries reported at most (the caller fails the scan after that many);
    /// drivers bound their own work by it (directory records looked at).
    pub max_entries: usize,
    /// Nesting of directories below the root.
    pub max_depth: usize,
}

/// The kind of a [`VolumeEntry`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VolumeEntryKind {
    File,
    Dir,
    /// A symbolic link with its target as stored (never followed).
    Symlink(String),
    /// A device, FIFO or socket: listed with its kind, never read, copied
    /// or created (Unpack reports it as skipped).
    Special(SpecialFile),
}

/// A driver-defined reference to the data of a file (FAT: the first cluster;
/// ext4: the inode number; NTFS: the file record number), kept in the archive
/// index (`Member::offset` and `Member::aux`) and handed back to
/// [`VolumeFs::open_file`]. Partition numbers are not part of it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct FileRef {
    pub offset: u64,
    pub aux: u64,
}

/// One file, folder or link of a volume.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VolumeEntry {
    /// The relative path, components joined with `/`, each a safe name (the
    /// index checks them again).
    pub path: String,
    pub kind: VolumeEntryKind,
    /// Data size in bytes (0 for folders).
    pub size: u64,
    pub modified: Option<SystemTime>,
    /// Creation (birth) time.
    pub created: Option<SystemTime>,
    /// Last access time.
    pub accessed: Option<SystemTime>,
    /// Last change of the inode or MFT record (not of the data).
    pub changed: Option<SystemTime>,
    /// Windows attribute bits (`win.*` properties, hidden flag).
    pub attributes: Option<u32>,
    /// Unix file type and permission bits (`unix.mode`; reported only).
    pub mode: Option<u32>,
    pub uid: Option<u64>,
    pub gid: Option<u64>,
    /// What a reparse point other than a link makes of the entry, as the
    /// properties show it (NTFS: "App execution alias of …", "Cloud file,
    /// online-only: …"; translated).
    pub reparse: Option<String>,
    pub file: FileRef,
    /// An encrypted folder whose contents need a password (ext fscrypt
    /// folders with a passphrase protector): the scan lists the folder but
    /// not its contents. [`VolumeFs::folder_lock`] with [`VolumeEntry::file`]
    /// gives its lock; [`VolumeFs::open_folder`] the file system of its
    /// contents once unlocked.
    pub locked: bool,
}

impl VolumeEntry {
    /// A file of `size` bytes whose data `file` refers to.
    pub fn file(path: String, size: u64, file: FileRef) -> Self {
        Self {
            path,
            kind: VolumeEntryKind::File,
            size,
            modified: None,
            created: None,
            accessed: None,
            changed: None,
            attributes: None,
            mode: None,
            uid: None,
            gid: None,
            reparse: None,
            file,
            locked: false,
        }
    }

    /// A folder.
    pub fn directory(path: String) -> Self {
        Self {
            kind: VolumeEntryKind::Dir,
            ..Self::file(path, 0, FileRef::default())
        }
    }

    pub fn is_dir(&self) -> bool {
        self.kind == VolumeEntryKind::Dir
    }
}

/// Extended attributes a file may carry at most, in bytes of names and values
/// together ([`Extended::add_xattr`]).
pub const MAX_XATTR_BYTES: usize = 64 * 1024;
/// Named streams a file may carry at most ([`Extended::add_stream`]).
pub const MAX_STREAMS: usize = 256;
/// Names of left-out streams kept at most ([`Extended::omit_stream`]; NTFS
/// files have at most 4096 attributes, so all of theirs fit).
pub const MAX_OMITTED_STREAMS: usize = 4096;
/// Names of left-out extended attributes kept at most
/// ([`Extended::omit_xattr`]).
pub const MAX_OMITTED_XATTRS: usize = 4096;

/// One extended attribute: its full name with the namespace (`user.comment`,
/// `security.selinux`) and its value as stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Xattr {
    pub name: String,
    pub value: Vec<u8>,
}

/// One named data stream of a file (an NTFS alternate data stream such as
/// `Zone.Identifier`): its name and size. Read with
/// [`VolumeFs::open_stream`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamedStream {
    pub name: String,
    pub size: u64,
}

/// What a file has besides its data and the metadata of its
/// [`VolumeEntry`]: extended attributes and named streams, read only for the
/// properties dialog and for Unpack, never during a scan
/// ([`VolumeFs::extended`]). Bounded by [`MAX_XATTR_BYTES`] and
/// [`MAX_STREAMS`]: drivers add through [`Extended::add_xattr`] and
/// [`Extended::add_stream`], which refuse more. Streams a driver leaves out
/// (past the bound, a second stream of one name, a name that cannot be one)
/// are named through [`Extended::omit_stream`], so that the properties say
/// so and Unpack reports them as skipped instead of failing. Extended
/// attributes a driver leaves out (past the bound, a second one of one name)
/// are named the same way through [`Extended::omit_xattr`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Extended {
    xattrs: Vec<Xattr>,
    streams: Vec<NamedStream>,
    xattr_bytes: usize,
    omitted: Vec<String>,
    omitted_count: usize,
    omitted_xattrs: Vec<String>,
    omitted_xattr_count: usize,
}

impl Extended {
    /// The extended attributes, in the order the file system holds them.
    pub fn xattrs(&self) -> &[Xattr] {
        &self.xattrs
    }

    /// The named streams, in the order the file system holds them.
    pub fn streams(&self) -> &[NamedStream] {
        &self.streams
    }

    /// The names of the named streams left out (at most
    /// [`MAX_OMITTED_STREAMS`]), in the order the file system holds them.
    pub fn omitted_streams(&self) -> &[String] {
        &self.omitted
    }

    /// How many named streams were left out (also those whose names were
    /// not kept).
    pub fn omitted_count(&self) -> usize {
        self.omitted_count
    }

    /// The names of the extended attributes left out (at most
    /// [`MAX_OMITTED_XATTRS`]), in the order the file system holds them.
    pub fn omitted_xattrs(&self) -> &[String] {
        &self.omitted_xattrs
    }

    /// How many extended attributes were left out (also those whose names
    /// were not kept).
    pub fn omitted_xattr_count(&self) -> usize {
        self.omitted_xattr_count
    }

    pub fn is_empty(&self) -> bool {
        self.xattrs.is_empty()
            && self.streams.is_empty()
            && self.omitted_count == 0
            && self.omitted_xattr_count == 0
    }

    /// Adds an extended attribute; fails with [`DiskError::Invalid`] when the
    /// names and values of the file would exceed [`MAX_XATTR_BYTES`], or
    /// the name is empty.
    pub fn add_xattr(&mut self, name: String, value: Vec<u8>) -> Result<(), DiskError> {
        if name.is_empty() || name.contains('\0') {
            return Err(invalid(crate::n_!("an extended attribute name is invalid")));
        }
        let bytes = self
            .xattr_bytes
            .checked_add(name.len())
            .and_then(|bytes| bytes.checked_add(value.len()))
            .filter(|bytes| *bytes <= MAX_XATTR_BYTES)
            .ok_or(invalid(crate::n_!(
                "a file has too many extended attributes"
            )))?;
        self.xattr_bytes = bytes;
        self.xattrs.push(Xattr { name, value });
        Ok(())
    }

    /// Adds a named stream; fails with [`DiskError::Invalid`] past
    /// [`MAX_STREAMS`], or for an empty name or one with a path separator.
    pub fn add_stream(&mut self, name: String, size: u64) -> Result<(), DiskError> {
        if name.is_empty() || name.contains(['/', '\\', ':', '\0']) {
            return Err(invalid(crate::n_!("a stream name is invalid")));
        }
        if self.streams.len() >= MAX_STREAMS {
            return Err(invalid(crate::n_!("a file has too many named streams")));
        }
        self.streams.push(NamedStream { name, size });
        Ok(())
    }

    /// Names a stream the driver leaves out (see [`Extended`]); a name with
    /// a path separator or NUL gets replacement characters instead. Names
    /// past [`MAX_OMITTED_STREAMS`] are only counted.
    pub fn omit_stream(&mut self, name: &str) {
        self.omitted_count = self.omitted_count.saturating_add(1);
        if self.omitted.len() < MAX_OMITTED_STREAMS {
            self.omitted
                .push(name.replace(['/', '\\', '\0'], "\u{FFFD}"));
        }
    }

    /// Names an extended attribute the driver leaves out (see [`Extended`]);
    /// a name with a path separator or NUL gets replacement characters
    /// instead. Names past [`MAX_OMITTED_XATTRS`] are only counted.
    pub fn omit_xattr(&mut self, name: &str) {
        self.omitted_xattr_count = self.omitted_xattr_count.saturating_add(1);
        if self.omitted_xattrs.len() < MAX_OMITTED_XATTRS {
            self.omitted_xattrs
                .push(name.replace(['/', '\\', '\0'], "\u{FFFD}"));
        }
    }
}

/// What a scan says about the volume.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScanSummary {
    /// The volume label, if any.
    pub label: Option<String>,
}

/// A file system that can be browsed.
pub trait FsDriver: Send + Sync {
    /// Stable id (`fat`).
    fn id(&self) -> &'static str;
    /// The display name of the file system in the volume (`FAT32`, `ext4`), or
    /// `None` when it is not this file system. Reads [`VolumeProbe::head`] and
    /// at most a few more small ranges.
    fn identify(&self, probe: &mut VolumeProbe<'_>) -> io::Result<Option<&'static str>>;
    /// Whether an image whose first bytes are `head` (up to
    /// [`super::HEAD_BYTES`]) and that is `len` bytes long is one whole volume
    /// of this file system without a partition table (a bare volume image, such
    /// as an SD card dump) that raw disk images open: a strict check of the
    /// first bytes alone. The default says no (FAT volume images are opened by
    /// `FatFormat`).
    fn bare_volume(&self, head: &[u8], len: u64) -> bool {
        let _ = (head, len);
        false
    }
    /// [`FsDriver::bare_volume`] for file systems whose signature lies past
    /// the head: `deep` holds the [`super::DEEP_BYTES`] bytes at
    /// [`super::DEEP_AT`] (empty when the image is shorter or they were not
    /// read: inside other archives only for names of disk images). The
    /// default says no.
    fn bare_volume_deep(&self, deep: &[u8], len: u64) -> bool {
        let _ = (deep, len);
        false
    }
    /// Opens the file system of the volume `volume` of `len` bytes, checking
    /// its superblock or boot sector.
    fn open(&self, volume: &mut dyn ReadSeek, len: u64) -> Result<Arc<dyn VolumeFs>, DiskError>;
    /// Checks that the volume can be opened, as cheaply as the driver can (for
    /// previews that do not browse it); the default opens it.
    fn check(&self, volume: &mut dyn ReadSeek, len: u64) -> Result<(), DiskError> {
        self.open(volume, len).map(|_| ())
    }
    /// The fields of the superblock or boot sector for a diagnosis (version,
    /// revision, feature flags with their raw values), read from
    /// [`VolumeProbe::head`] and a few more bytes. The default has none.
    fn facts(&self, probe: &mut VolumeProbe<'_>) -> io::Result<Vec<Fact>> {
        let _ = probe;
        Ok(Vec::new())
    }
    /// The traits of the file system (names, case, times, permissions).
    fn traits(&self) -> FsTraits;
    /// Notes about a readable volume for previews (translated), such as a
    /// state the reader shows differently from how the file system would be
    /// mounted. Reading errors give none.
    fn notes(&self, volume: &mut dyn ReadSeek, len: u64) -> Vec<String> {
        let _ = (volume, len);
        Vec::new()
    }
    /// The keys of the properties its entries carry (standard keys such as
    /// `win.hidden` or `unix.mode`).
    fn properties(&self) -> &'static [&'static str];
    /// Whether volumes of this file system can be changed
    /// ([`FsDriver::open_writer`]). The default says no: the volume is
    /// read-only ("This file system cannot be changed yet").
    fn writable(&self) -> bool {
        false
    }
    /// Why volumes that are not [`FsDriver::writable`] are read-only (a
    /// message id). The default says that they cannot be changed yet; a file
    /// system that is never changed in place says so.
    fn read_only_message(&self) -> &'static str {
        crate::archive::vdisk_format::FILE_SYSTEM_WRITE_MESSAGE
    }
    /// Opens the volume `volume` (`len` bytes, offset 0 its first byte;
    /// writes outside it fail) for changes, checking first that it is safe to
    /// change ([`WriteFailure::NeedsCheck`] or [`WriteFailure::Refused`]
    /// otherwise), within `limits` and
    /// stoppable with `cancel`. Only asked when [`FsDriver::writable`] says
    /// yes. The writer of a disk image keeps it across operations while the
    /// image file stays as it left it.
    fn open_writer(
        &self,
        volume: Box<dyn VolumeDevice>,
        len: u64,
        limits: ScanLimits,
        cancel: &CancelToken,
    ) -> Result<Box<dyn VolumeWriter>, WriteFailure> {
        let _ = (volume, len, limits, cancel);
        Err(WriteFailure::Io(io::ErrorKind::Unsupported.into()))
    }
}

/// The bytes of a volume opened for writing ([`super::PartitionDevice`]).
pub trait VolumeDevice: Read + Write + Seek + Send + fmt::Debug {
    /// Makes everything written so far durable (and commits the container's
    /// table changes).
    fn sync(&mut self) -> io::Result<()>;
}

impl VolumeDevice for super::PartitionDevice {
    fn sync(&mut self) -> io::Result<()> {
        super::PartitionDevice::sync(self)
    }
}

/// Changes to one volume ([`FsDriver::open_writer`]), as
/// [`crate::archive::ArchiveWriter`] makes them to an archive, with
/// `/`-separated paths relative to the root of the volume (the root is "").
/// Each operation either completes or fails leaving the file system
/// consistent; after a failure the writer is dropped.
pub trait VolumeWriter: Send {
    /// Creates the folder `path`; its parent must exist.
    fn create_dir(&mut self, path: &str, now: SystemTime) -> Result<(), WriteFailure>;
    /// Stores the file `path` with the data `data` yields (`size`, when
    /// known, is checked against the free space first).
    fn write_file(
        &mut self,
        path: &str,
        data: &mut dyn Read,
        size: Option<u64>,
        options: FileWrite,
        cancel: &CancelToken,
    ) -> Result<(), WriteFailure>;
    /// Deletes the file `path`.
    fn remove_file(&mut self, path: &str) -> Result<(), WriteFailure>;
    /// Deletes the empty folder `path`.
    fn remove_dir(&mut self, path: &str) -> Result<(), WriteFailure>;
    /// Renames or moves `from` to `to` within the volume.
    fn rename(&mut self, from: &str, to: &str) -> Result<(), WriteFailure>;
    /// Sets the modification time of `path`.
    fn set_modified(&mut self, path: &str, modified: SystemTime) -> Result<(), WriteFailure>;
    /// The file or folder `path` as a scan reports it (its path as stored).
    fn entry(&mut self, path: &str) -> Result<VolumeEntry, WriteFailure>;
    /// The free and total space of the volume.
    fn space(&self) -> FreeSpace;
    /// Writes everything back and syncs the volume (its device).
    fn sync(&mut self) -> Result<(), WriteFailure>;
}

/// An opened file system: checked metadata, cheap to share. The volume itself
/// is passed to every call.
pub trait VolumeFs: Send + Sync + fmt::Debug {
    /// Calls `visit` for every entry, parents before their children, and
    /// returns what the volume says about itself. Errors of `visit` stop the
    /// scan and are returned.
    fn scan(
        &self,
        volume: &mut dyn ReadSeek,
        limits: ScanLimits,
        cancel: &CancelToken,
        visit: &mut dyn FnMut(VolumeEntry) -> Result<(), DiskError>,
    ) -> Result<ScanSummary, DiskError>;
    /// How the file system matches names when it ignores case (FAT, exFAT:
    /// as its writer compares them), for looking names up; `None` (the
    /// default) matches them exactly. Asked after [`VolumeFs::scan`].
    fn name_match(&self) -> Option<NameMatch> {
        None
    }
    /// Streams the `size` bytes of the file `file` (a [`VolumeEntry::file`]
    /// reference from a scan). The caller stops after `size` bytes and fails on
    /// a short stream.
    fn open_file<'a>(
        &self,
        volume: Box<dyn ReadSeek + Send + 'a>,
        file: FileRef,
        size: u64,
    ) -> io::Result<Box<dyn Read + Send + 'a>>;
    /// The extended attributes and named streams of the file `file` (a
    /// [`VolumeEntry::file`] reference of a file from a scan), within the
    /// bounds of [`Extended`]. Read for the properties and for Unpack only,
    /// never during a scan. The default has none.
    fn extended(&self, volume: &mut dyn ReadSeek, file: FileRef) -> Result<Extended, DiskError> {
        let _ = (volume, file);
        Ok(Extended::default())
    }
    /// Streams the named stream `name` of the file `file` (one that
    /// [`VolumeFs::extended`] listed, with its size). The caller stops after
    /// that size and fails on a short stream. The default finds none
    /// (`NotFound`).
    fn open_stream<'a>(
        &self,
        volume: Box<dyn ReadSeek + Send + 'a>,
        file: FileRef,
        name: &str,
    ) -> io::Result<Box<dyn Read + Send + 'a>> {
        let _ = (volume, file, name);
        Err(io::ErrorKind::NotFound.into())
    }
    /// The lock of the encrypted folder `folder` (the [`VolumeEntry::file`]
    /// of a [`VolumeEntry::locked`] entry of a scan): what unlocking it with
    /// a password needs, read from the volume. The default has none.
    fn folder_lock(
        &self,
        volume: &mut dyn ReadSeek,
        folder: FileRef,
    ) -> Result<Box<dyn LockedFolder>, DiskError> {
        let _ = (volume, folder);
        Err(invalid(crate::n_!(
            "this file system has no encrypted folders"
        )))
    }
    /// The contents of the encrypted folder `folder` (as for
    /// [`VolumeFs::folder_lock`]) decrypted with `key`: a file system whose
    /// scan lists them (paths relative to the folder) and whose files read
    /// decrypted. The default has none.
    fn open_folder(
        &self,
        volume: &mut dyn ReadSeek,
        folder: FileRef,
        key: &FolderKey,
    ) -> Result<Arc<dyn VolumeFs>, DiskError> {
        let _ = (volume, folder, key);
        Err(invalid(crate::n_!(
            "this file system has no encrypted folders"
        )))
    }
    /// The file system reading its encrypted files (NTFS EFS) with the
    /// certificates of `certificates` (shared: certificates added later are
    /// used too). `None` when it has no such files (the default).
    fn with_certificates(&self, certificates: &Arc<Certificates>) -> Option<Arc<dyn VolumeFs>> {
        let _ = certificates;
        None
    }
}

/// File systems recognised by their signature only: they cannot be browsed
/// (yet), and say why.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recognised {
    ExFat,
    Ntfs,
    Ext2,
    Ext3,
    Ext4,
    Btrfs,
    HfsPlus,
    Swap,
    Luks,
    F2fs,
    Zfs,
    ReiserFs,
    Jfs,
    Ufs,
    Iso9660,
    Apfs,
    BitLocker,
    Lvm2,
    Hfs,
    RaidMember,
    ReFs,
}

impl Recognised {
    /// The display name (marked for translation where it is a word).
    pub fn name(self) -> &'static str {
        match self {
            Self::ExFat => "exFAT",
            Self::Ntfs => "NTFS",
            Self::Ext2 => "ext2",
            Self::Ext3 => "ext3",
            Self::Ext4 => "ext4",
            Self::Btrfs => "Btrfs",
            Self::HfsPlus => "HFS+",
            Self::Swap => crate::n_!("swap"),
            Self::Luks => "LUKS",
            Self::F2fs => "F2FS",
            Self::Zfs => "ZFS",
            Self::ReiserFs => "ReiserFS",
            Self::Jfs => "JFS",
            Self::Ufs => "UFS",
            Self::Iso9660 => "ISO 9660",
            Self::Apfs => "APFS",
            Self::BitLocker => "BitLocker",
            Self::Lvm2 => "LVM2",
            Self::Hfs => "HFS",
            Self::RaidMember => crate::n_!("Linux RAID member"),
            Self::ReFs => "ReFS",
        }
    }

    /// The file system whose signature is in the volume, if any.
    pub fn identify(probe: &mut VolumeProbe<'_>) -> io::Result<Option<Self>> {
        let head = probe.head();
        let at =
            |offset: usize, magic: &[u8]| head.get(offset..offset + magic.len()) == Some(magic);
        let le32 = |at: usize| {
            head.get(at..at + 4).map_or(0, |bytes| {
                u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
            })
        };
        if at(3, b"NTFS    ") {
            return Ok(Some(Self::Ntfs));
        }
        if at(3, b"EXFAT   ") {
            return Ok(Some(Self::ExFat));
        }
        if at(0, b"LUKS\xBA\xBE") {
            return Ok(Some(Self::Luks));
        }
        if at(1080, &[0x53, 0xEF]) {
            let compat = le32(1024 + 0x5C);
            let incompat = le32(1024 + 0x60);
            // Extents, 64-bit, flexible block groups.
            return Ok(Some(if incompat & (0x40 | 0x80 | 0x200) != 0 {
                Self::Ext4
            } else if compat & 0x4 != 0 {
                Self::Ext3
            } else {
                Self::Ext2
            }));
        }
        if at(1024, b"H+") || at(1024, b"HX") {
            return Ok(Some(Self::HfsPlus));
        }
        if at(4086, b"SWAPSPACE2") || at(4086, b"SWAP-SPACE") {
            return Ok(Some(Self::Swap));
        }
        if super::lvm::is_lvm(head) {
            return Ok(Some(Self::Lvm2));
        }
        let mut btrfs = [0; 8];
        if probe.read_at(0x1_0040, &mut btrfs)? && &btrfs == b"_BHRfS_M" {
            return Ok(Some(Self::Btrfs));
        }
        super::diagnosis::recognise_more(probe)
    }
}

/// The file system found in a volume.
#[derive(Clone, Copy)]
pub enum FileSystem {
    /// A file system `driver` browses; `name` as it identified it.
    Readable {
        driver: &'static dyn FsDriver,
        name: &'static str,
    },
    /// Recognised, but cannot be browsed.
    Recognised(Recognised),
    /// An encrypted volume of `format` (named `name`, e.g. `LUKS2`): browsed
    /// once unlocked ([`super::crypt`]).
    Encrypted {
        format: &'static dyn super::crypt::EncryptedVolume,
        name: &'static str,
    },
    /// A member of a volume group of `manager` (an LVM2 physical volume,
    /// `name` `LVM2`): lists the group's logical volumes
    /// ([`super::volume_manager`]).
    Group {
        manager: &'static dyn super::volume_manager::VolumeManager,
        name: &'static str,
    },
    Unknown,
}

impl PartialEq for FileSystem {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Readable { driver, name },
                Self::Readable {
                    driver: other_driver,
                    name: other_name,
                },
            ) => driver.id() == other_driver.id() && name == other_name,
            (Self::Recognised(a), Self::Recognised(b)) => a == b,
            (
                Self::Encrypted { format, name },
                Self::Encrypted {
                    format: other_format,
                    name: other_name,
                },
            ) => format.id() == other_format.id() && name == other_name,
            (
                Self::Group { manager, name },
                Self::Group {
                    manager: other_manager,
                    name: other_name,
                },
            ) => manager.id() == other_manager.id() && name == other_name,
            (Self::Unknown, Self::Unknown) => true,
            _ => false,
        }
    }
}

impl Eq for FileSystem {}

impl fmt::Debug for FileSystem {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Readable { driver, name } => formatter
                .debug_struct("Readable")
                .field("driver", &driver.id())
                .field("name", name)
                .finish(),
            Self::Recognised(recognised) => formatter
                .debug_tuple("Recognised")
                .field(recognised)
                .finish(),
            Self::Encrypted { format, name } => formatter
                .debug_struct("Encrypted")
                .field("format", &format.id())
                .field("name", name)
                .finish(),
            Self::Group { manager, name } => formatter
                .debug_struct("Group")
                .field("manager", &manager.id())
                .field("name", name)
                .finish(),
            Self::Unknown => formatter.write_str("Unknown"),
        }
    }
}

impl FileSystem {
    /// The name of the file system (`FAT32`, `ext4`), or `None` when unknown.
    pub fn name(&self) -> Option<&'static str> {
        match self {
            Self::Readable { name, .. }
            | Self::Encrypted { name, .. }
            | Self::Group { name, .. } => Some(name),
            Self::Recognised(recognised) => Some(recognised.name()),
            Self::Unknown => None,
        }
    }

    /// The driver that browses it.
    pub fn driver(&self) -> Option<&'static dyn FsDriver> {
        match self {
            Self::Readable { driver, .. } => Some(*driver),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Extended attributes and named streams stay within their bounds: a
    /// hostile volume cannot make a file carry more.
    #[test]
    fn extended_metadata_is_bounded() {
        let mut extended = Extended::default();
        assert!(extended.is_empty());
        extended
            .add_xattr("user.half".into(), vec![0; MAX_XATTR_BYTES / 2])
            .unwrap();
        assert!(
            extended
                .add_xattr("user.more".into(), vec![0; MAX_XATTR_BYTES / 2])
                .is_err()
        );
        assert!(extended.add_xattr(String::new(), Vec::new()).is_err());
        assert!(extended.add_xattr("user.\0".into(), Vec::new()).is_err());
        assert_eq!(extended.xattrs().len(), 1);
        for index in 0..MAX_STREAMS {
            extended.add_stream(format!("s{index}"), 1).unwrap();
        }
        assert!(extended.add_stream("one more".into(), 1).is_err());
        let mut names = Extended::default();
        for name in ["", "a/b", "a\\b", "a:b", "a\0b"] {
            assert!(names.add_stream(name.into(), 1).is_err(), "{name:?}");
        }
        names.add_stream("Zone.Identifier".into(), 26).unwrap();
        // Left-out streams are named (path separators replaced) and
        // counted, their names bounded too.
        let mut omitted = Extended::default();
        assert!(omitted.is_empty());
        omitted.omit_stream("a/b");
        assert!(!omitted.is_empty());
        for index in 0..MAX_OMITTED_STREAMS + 10 {
            omitted.omit_stream(&format!("s{index}"));
        }
        assert_eq!(omitted.omitted_streams()[0], "a\u{FFFD}b");
        assert_eq!(omitted.omitted_streams().len(), MAX_OMITTED_STREAMS);
        assert_eq!(omitted.omitted_count(), MAX_OMITTED_STREAMS + 11);
        assert_eq!(omitted.streams(), &[]);
        assert_eq!(
            names.streams(),
            [NamedStream {
                name: "Zone.Identifier".into(),
                size: 26
            }]
        );
    }

    #[test]
    fn special_files_from_unix_modes() {
        use crate::archive::DeviceNumber;
        let device = Some(DeviceNumber { major: 1, minor: 3 });
        assert_eq!(
            SpecialFile::from_mode(0o20_666, device),
            Some(SpecialFile::CharDevice(device))
        );
        assert_eq!(
            SpecialFile::from_mode(0o60_660, None),
            Some(SpecialFile::BlockDevice(None))
        );
        assert_eq!(
            SpecialFile::from_mode(0o10_644, None),
            Some(SpecialFile::Fifo)
        );
        assert_eq!(
            SpecialFile::from_mode(0o140_755, None),
            Some(SpecialFile::Socket)
        );
        for mode in [0o100_644, 0o40_755, 0o120_777, 0] {
            assert_eq!(SpecialFile::from_mode(mode, None), None);
        }
        assert_eq!(
            SpecialFile::CharDevice(device).text(),
            "Character device 1:3"
        );
    }
}

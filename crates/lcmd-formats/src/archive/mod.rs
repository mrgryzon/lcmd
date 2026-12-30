//! Read-only, bounded archive browsing. Archive paths are never extracted to disk.
//!
//! Each archive format is an [`ArchiveFormat`]: a stable [`FsKind`] id
//! (`archive/zip`, `archive/tar.gz`, …), a label, the file-name suffixes it is known
//! by, detection from the name and the first bytes, indexing into an
//! [`IndexBuilder`] and streaming one member. [`ArchiveVfs`] holds an ordered list of
//! formats (the built-ins of [`builtin_formats`], plus any added with
//! [`ArchiveVfs::with_format`]) and does everything else: caching indexes, path and
//! size limits, cancellation, invalidation when the archive changes, bounded and
//! CRC-checked member reads.
//!
//! A format may defer folders whose contents are costly to list (the partitions of
//! a disk image): [`IndexBuilder::add_deferred`] adds the folder, and
//! [`ArchiveFormat::index_deferred`] indexes its contents the first time the folder
//! is listed or a path inside it is looked up; the result is cached and invalidated
//! with the archive's index.
//!
//! Formats that parse the container themselves read it through a seekable reader
//! ([`ArchiveAccess::Reader`]; this also works for archives inside archives). Formats
//! backed by an external tool need a native path ([`ArchiveAccess::LocalPath`]);
//! they only open archives that are local files.
//!
//! Encrypted archives: reading an encrypted member (or listing an archive whose
//! names are encrypted) needs the archive's password. Without one the read fails
//! with [`VfsError::Password`] (`wrong: false`); the UI asks for it and hands it
//! to [`ArchiveVfs::remember_password`] (usually after [`ArchiveVfs::check_password`]).
//! Passwords are kept in memory only, per archive location and fingerprint (a
//! changed archive asks again), shared by every clone of the file system, and
//! dropped by [`ArchiveVfs::forget_passwords`]. A password that turns out wrong
//! while reading (a failed CRC, authentication code or decoder, or a tool that
//! refuses it) fails the read with `wrong: true` before the last bytes are
//! returned, so a wrong password never yields data that looks complete.
use std::any::Any;
use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, SystemTime};

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

use crate::VfsError;
use crate::config::ArchivesConfig;
use crate::entry::{Attrs, Entry, EntryKind};
use crate::location::{ArchivePath, Location};
use crate::n_;
use crate::property::{self, PropertyDescriptor, PropertyType, win_attr};
use crate::rar;
use crate::vfs::info::{
    CaseSensitivity, DirectoryModel, FsInfo, FsKind, FsTraits, HiddenModel, NameRules, PathStyle,
    PermissionModel, ReadOnlyReason,
};
use crate::vfs::{CancelToken, ReadSeek, Vfs, VfsCaps, WriteOpts};
use crate::{Password, PasswordError};

pub mod cue;
mod cue_format;
pub mod exfat;
pub mod fat;
mod fat_format;
mod index;
pub mod iso;
mod iso_format;
mod lzo;
mod mail;
mod mailbox_format;
pub mod member_names;
mod message_format;
pub mod names;
pub mod plugin;
mod rar_format;
pub mod rewritable;
mod seven_zip_format;
pub mod sfx;
mod squashfs;
mod squashfs_format;
mod streams;
pub mod summary;
mod tar_format;
pub mod tool;
mod tool_pass;
mod udf_format;
pub mod vdisk;
mod vdisk_format;
pub mod volumes;
pub mod writable;
mod zip_format;

pub use cue_format::CueFormat;
pub use fat_format::FatFormat;
pub use index::{
    DeviceNumber, IndexBuilder, LinkRoot, MAX_LINK_TARGET_BYTES, Member, Owner, PartitionMember,
    SpecialFile, safe_path, safe_volume_path, set_entry_delay_for_tests, volume_name_representable,
};
pub use iso_format::IsoFormat;
pub use mail::summary::{MessageFields, may_be_message, message_fields};
pub use mailbox_format::MailboxFormat;
pub use message_format::{MessageFormat, may_be_outlook_message, outlook_text};
pub use rar_format::RarFormat;
pub use seven_zip_format::{SevenZipFormat, SpannedZipFormat};
pub use squashfs::SquashFs;
pub use squashfs_format::{SquashFsFormat, has_squashfs_name, is_squashfs_file, open_squashfs};
pub use streams::{VIEW_DECODER_MEMORY, is_memory_limit, is_trailing_data};
pub use tar_format::{Codec, CompressedFormat, TarFormat, single_compressed};
pub use udf_format::UdfFormat;
pub use vdisk_format::DiskFormat;
pub use writable::{ArchiveWriter, FileWrite, WriteFailure, WriterContext};
pub use zip_format::ZipFormat;
pub use zip_format::{zip_member_is_dir, zip_member_name};

use mail::mailbox::{self, MailboxName};
use mail::names::MessageName;
use rewritable::ArchiveRewriter;

use index::{Deferred, Index, MAX_LINK_HOPS, Node, NotIndexed, lookup_path};

const CACHE_SIZE: usize = 8;
/// How often an archive that changes while it is indexed is read before the
/// listing fails, and the wait before the next attempt (times the attempt).
const INDEX_ATTEMPTS: u32 = 5;
const INDEX_RETRY_WAIT: Duration = Duration::from_millis(20);
/// How many leading bytes of an archive [`Probe::magic`] holds (fewer for short files).
pub const PROBE_BYTES: usize = 64;
/// How many leading bytes of an archive [`Probe::head`] holds (fewer for short
/// files): the boot sector of a disk image, the start of its first FAT, the
/// superblock of a bare ext volume, the first headers of a TAR archive
/// ([`vdisk::HEAD_BYTES`]).
pub const HEAD_BYTES: usize = vdisk::HEAD_BYTES;

/// Keys of the `archive.*` properties archive members carry.
pub mod keys {
    pub const COMPRESSED_SIZE: &str = "archive.compressed_size";
    pub const METHOD: &str = "archive.method";
    pub const CRC32: &str = "archive.crc32";
    pub const ENCRYPTED: &str = "archive.encrypted";
    pub const COMMENT: &str = "archive.comment";
    pub const USER: &str = "archive.user";
    pub const GROUP: &str = "archive.group";
    pub const PARTITION_TYPE: &str = "archive.partition_type";
    pub const FILE_SYSTEM: &str = "archive.file_system";
    pub const PARTITION_START: &str = "archive.partition_start";
    pub const PARTITION_SIZE: &str = "archive.partition_size";
    pub const SPECIAL: &str = "archive.special";
    pub const REPARSE_POINT: &str = "archive.reparse_point";
    pub const STORED_NAME: &str = "archive.stored_name";
}

static ARCHIVE_PROPERTIES: &[PropertyDescriptor] = &[
    PropertyDescriptor::new_static(
        keys::COMPRESSED_SIZE,
        n_!("Compressed size"),
        PropertyType::Size,
        n_!("Bytes the member occupies in the archive"),
    ),
    PropertyDescriptor::new_static(
        keys::METHOD,
        n_!("Method"),
        PropertyType::Text,
        n_!("Compression method, e.g. deflate or stored"),
    ),
    PropertyDescriptor::new_static(
        keys::CRC32,
        n_!("CRC-32"),
        PropertyType::UInt,
        n_!("CRC-32 checksum of the uncompressed data stored in the archive"),
    ),
    PropertyDescriptor::new_static(
        keys::ENCRYPTED,
        n_!("Encrypted"),
        PropertyType::Bool,
        n_!("The member's data is encrypted"),
    ),
    PropertyDescriptor::new_static(
        keys::COMMENT,
        n_!("Comment"),
        PropertyType::Text,
        n_!("Comment stored with the member"),
    ),
    PropertyDescriptor::new_static(
        keys::USER,
        n_!("Owner name"),
        PropertyType::Text,
        n_!("User name of the owner stored in the archive"),
    ),
    PropertyDescriptor::new_static(
        keys::GROUP,
        n_!("Group name"),
        PropertyType::Text,
        n_!("Group name stored in the archive"),
    ),
    PropertyDescriptor::new_static(
        keys::PARTITION_TYPE,
        n_!("Partition type"),
        PropertyType::Text,
        n_!("Type of the partition in the partition table of the disk image"),
    ),
    PropertyDescriptor::new_static(
        keys::FILE_SYSTEM,
        n_!("File system"),
        PropertyType::Text,
        n_!("File system found in the partition"),
    ),
    PropertyDescriptor::new_static(
        keys::PARTITION_START,
        n_!("Partition start"),
        PropertyType::Size,
        n_!("Where the partition starts on the disk, in bytes"),
    ),
    PropertyDescriptor::new_static(
        keys::PARTITION_SIZE,
        n_!("Partition size"),
        PropertyType::Size,
        n_!("Size of the partition"),
    ),
    PropertyDescriptor::new_static(
        keys::SPECIAL,
        n_!("Special file"),
        PropertyType::Text,
        n_!("Device, named pipe or socket listed by the file system; never read or created"),
    ),
    PropertyDescriptor::new_static(
        keys::REPARSE_POINT,
        n_!("Reparse point"),
        PropertyType::Text,
        n_!(
            "What an NTFS reparse point that is not a link makes of the file, such as an app execution alias or a cloud file"
        ),
    ),
    PropertyDescriptor::new_static(
        keys::STORED_NAME,
        n_!("Name in archive"),
        PropertyType::Text,
        n_!("The name stored in the archive, where it is shown under another name to be safe"),
    ),
];

/// Descriptors of all `archive.*` properties.
pub fn archive_properties() -> &'static [PropertyDescriptor] {
    ARCHIVE_PROPERTIES
}

/// Descriptors for `keys`, each an `archive.*` key or a standard key, in that order.
/// Unknown keys are skipped.
pub fn property_descriptors(keys: &[&str]) -> Arc<[PropertyDescriptor]> {
    keys.iter()
        .filter_map(|key| {
            ARCHIVE_PROPERTIES
                .iter()
                .find(|descriptor| descriptor.key.as_str() == *key)
                .or_else(|| property::standard_descriptor(key))
                .cloned()
        })
        .collect()
}

/// Traits shared by archive formats: case-sensitive `/`-separated member names with
/// the characters [`safe_path`] refuses (`\`, `:`) forbidden and no length limit per
/// name (whole paths are limited to 4096 bytes), real directories (directories the
/// archive only implies, as parents of members, are listed like stored ones),
/// dot-prefix hidden names.
pub fn archive_traits(permissions: PermissionModel, mtime_resolution: Duration) -> FsTraits {
    FsTraits {
        case: CaseSensitivity::Sensitive,
        path_style: PathStyle::Posix,
        names: NameRules {
            forbidden_chars: Cow::Borrowed("/\0\\:"),
            ..NameRules::permissive()
        },
        directories: DirectoryModel::Real,
        hidden: HiddenModel::DotPrefix,
        permissions,
        mtime_resolution,
        max_file_size: None,
    }
}

/// How a format reads its archive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveAccess {
    /// Through a seekable reader; works for local files and archives in archives.
    Reader,
    /// Through a native path (external tools). Archives inside other archives are
    /// refused with [`ArchiveFormat::nested_message`].
    LocalPath,
    /// Through a seekable reader, and by its native path where it has one (plugins).
    ReaderAndPath,
}

/// The archive handed to [`ArchiveFormat::index`] and [`ArchiveFormat::open_member`],
/// matching the format's [`ArchiveFormat::access`].
pub enum ArchiveInput<'a> {
    Reader(Box<dyn ReadSeek + Send>),
    LocalPath(&'a Path),
    ReaderAndPath(Box<dyn ReadSeek + Send>, Option<&'a Path>),
}

/// The suffixes of a format ([`ArchiveFormat::suffixes`]).
#[derive(Clone, Copy, Debug)]
pub enum Suffixes<'a> {
    Static(&'static [&'static str]),
    Owned(&'a [String]),
}

impl<'a> Suffixes<'a> {
    pub fn iter(self) -> impl Iterator<Item = &'a str> {
        let (fixed, owned): (&[&str], &[String]) = match self {
            Self::Static(suffixes) => (suffixes, &[]),
            Self::Owned(suffixes) => (&[], suffixes),
        };
        fixed
            .iter()
            .copied()
            .chain(owned.iter().map(String::as_str))
    }
}

impl ArchiveInput<'_> {
    pub fn into_reader(self) -> Option<Box<dyn ReadSeek + Send>> {
        match self {
            Self::Reader(reader) | Self::ReaderAndPath(reader, _) => Some(reader),
            Self::LocalPath(_) => None,
        }
    }

    pub fn local_path(&self) -> Option<&Path> {
        match self {
            Self::Reader(_) => None,
            Self::LocalPath(path) => Some(path),
            Self::ReaderAndPath(_, path) => *path,
        }
    }
}

/// What detection looks at.
#[derive(Clone, Copy, Debug)]
pub struct Probe<'a> {
    /// The archive's file name, ASCII-lowercased.
    pub name: &'a str,
    /// The first [`PROBE_BYTES`] bytes (fewer for short files).
    pub magic: &'a [u8],
    /// The archive's size in bytes.
    pub size: u64,
    /// The size of the disk if the archive is a raw disk image: `size`, or
    /// for the first part of a local split raw image (`name.001`) the size
    /// of all its parts ([`vdisk::split::probe_len`]), so that partitions
    /// past the first part count as on the disk.
    pub disk_size: u64,
    /// The type byte and five-byte standard identifier of the sectors from sector 16
    /// on (2048-byte sectors, up to [`iso::MAX_DESCRIPTORS`], stopping after the
    /// first unknown one): the volume descriptors of ISO 9660 and UDF disc images
    /// (see [`iso::classify`]). Empty for short files.
    pub descriptors: &'a [[u8; 6]],
    /// What the image is by its volume descriptors and, for UDF bridges, the
    /// root folders of its ISO 9660 trees ([`iso::disc_kind`]): which of
    /// [`IsoFormat`] and [`UdfFormat`] reads it.
    pub disc: Option<iso::DiscKind>,
    /// The first [`HEAD_BYTES`] bytes (fewer for short files): the boot sector of a
    /// FAT disk image (see [`fat::probe`]), the header or partition table of a
    /// virtual disk image (see [`vdisk::probe`]).
    pub head: &'a [u8],
    /// The last [`vdisk::TAIL_BYTES`] bytes (empty for shorter files): the footer
    /// of a fixed VHD image.
    pub tail: &'a [u8],
    /// The [`vdisk::DEEP_BYTES`] bytes at [`vdisk::DEEP_AT`] (empty for shorter
    /// files, and inside other archives for names that are not disk images):
    /// the superblock signature of a bare Btrfs volume image.
    pub deep: &'a [u8],
    /// The archive after the program of a self-extracting archive: a local
    /// file that starts like a program ([`sfx::scan`]); `None` for other
    /// files and inside other archives.
    pub sfx: Option<sfx::Payload>,
    /// The kind of multipart set ([`volumes`]) the archive is the main
    /// volume of; `None` for archives in one file.
    pub volumes: Option<volumes::VolumeKind>,
    /// The file is an e-mail message by its name and content, and no plugin reads files
    /// with its name.
    pub message: bool,
    /// The file is a mailbox by its content, whatever its name, and no message.
    pub mailbox: bool,
}

impl Probe<'_> {
    /// Whether the name ends with `suffix` (lowercase, with its dot) after a
    /// non-empty stem.
    pub fn has_suffix(&self, suffix: &str) -> bool {
        name_has_suffix(self.name, suffix)
    }
}

fn name_has_suffix(lowercase_name: &str, suffix: &str) -> bool {
    lowercase_name.len() > suffix.len() && lowercase_name.ends_with(suffix)
}

/// What [`ArchiveFormat::open_member`] gets besides the archive and the member.
pub struct OpenContext<'a> {
    pub cancel: &'a CancelToken,
    /// The data the format kept with [`IndexBuilder::set_state`] while indexing.
    pub state: Option<&'a (dyn Any + Send + Sync)>,
    /// For a member inside a deferred folder ([`IndexBuilder::add_deferred`]):
    /// the data the format kept with [`IndexBuilder::set_state`] while indexing
    /// that folder ([`ArchiveFormat::index_deferred`]).
    pub subtree_state: Option<&'a (dyn Any + Send + Sync)>,
    /// The archive (for [`PasswordError`]s).
    pub archive: &'a Location,
    /// The member's path inside the archive (a disk image finds the volume
    /// of a member of a folder that holds several, such as the logical
    /// volumes of an encrypted partition).
    pub inner: &'a Path,
    /// The archive's password: given for encrypted members (and for every member of
    /// an archive whose listing needed one), `None` otherwise.
    pub password: Option<&'a Password>,
}

impl OpenContext<'_> {
    /// The error for a missing (`wrong` false) or refused password.
    pub fn password_error(&self, wrong: bool) -> io::Error {
        PasswordError {
            archive: self.archive.clone(),
            wrong,
        }
        .into_io()
    }
}

/// How long [`ArchiveVfs::check_password`] reads the member it checks a password
/// with: a whole member up to this size (its CRC or authentication code then
/// confirms the password), else its first bytes (a decoder fed with data
/// decrypted with a wrong password fails early in almost all cases).
pub const PASSWORD_CHECK_BYTES: u64 = 64 * 1024 * 1024;

/// One archive format. Implementations must treat the archive as hostile: report
/// malformed input as errors, never allocate by declared sizes without a bound, and
/// honour cancellation in long loops. Path, size, ratio and entry-count limits are
/// enforced by [`IndexBuilder::add`] and the member reader of [`ArchiveVfs`].
pub trait ArchiveFormat: Send + Sync {
    /// Stable id, `archive/<format>` (`archive/zip`, `archive/tar.gz`, `archive/rar`).
    fn kind(&self) -> FsKind;
    /// User-facing name in sentence case ("ZIP archive").
    fn label(&self) -> Cow<'static, str>;
    /// Lowercase file-name suffixes with their leading dot (`.tar.gz`, `.tgz`) that
    /// mark a file as this format for [`is_archive_name`].
    fn suffixes(&self) -> Suffixes<'_>;
    /// Whether this format reads the archive at `probe`. Formats are asked in order;
    /// the first that answers `true` indexes the archive.
    fn detect(&self, probe: &Probe<'_>) -> bool;
    fn access(&self) -> ArchiveAccess {
        ArchiveAccess::Reader
    }
    /// Whether a plugin reads the archives ([`plugin`]).
    fn is_plugin(&self) -> bool {
        false
    }

    /// The id of the plugin that provides the format, if one does.
    fn plugin_id(&self) -> Option<&str> {
        None
    }

    /// `reason` why something read through the format is wrong, naming who
    /// reads it where that is not lcmd.
    fn blamed(&self, reason: String) -> String {
        reason
    }
    /// Adds every member of the archive to `builder` (folders whose contents
    /// are costly to list may be deferred with [`IndexBuilder::add_deferred`]).
    /// A format that finds only now that the archive is not one of its own
    /// returns [`IndexBuilder::decline`]; the next format is then asked.
    fn index(
        &self,
        input: ArchiveInput<'_>,
        builder: &mut IndexBuilder<'_>,
    ) -> Result<(), VfsError>;
    /// Adds the members inside the folder deferred with `key` to `builder`
    /// (whole paths, inside the folder), the first time the folder is listed or
    /// something inside it is looked up. `state` is what [`ArchiveFormat::index`]
    /// kept with [`IndexBuilder::set_state`]; what this call keeps is handed to
    /// [`ArchiveFormat::open_member`] as [`OpenContext::subtree_state`]. The
    /// result is cached with the archive's index: an invalid-archive error is
    /// kept and reported whenever the folder is listed (the rest of the archive
    /// stays readable); cancellation and I/O errors are not kept.
    fn index_deferred(
        &self,
        input: ArchiveInput<'_>,
        key: u64,
        state: Option<&(dyn Any + Send + Sync)>,
        builder: &mut IndexBuilder<'_>,
    ) -> Result<(), VfsError> {
        let _ = (input, key, state);
        Err(builder.invalid(crate::n_!("this archive format defers no folders")))
    }
    /// The traits of the files at `inner` (a path inside the archive) when they
    /// differ from [`ArchiveFormat::traits`] (the partitions of a disk image
    /// hold different file systems). `state` as for
    /// [`ArchiveFormat::index_deferred`].
    fn traits_at(&self, state: Option<&(dyn Any + Send + Sync)>, inner: &Path) -> Option<FsTraits> {
        let _ = (state, inner);
        None
    }
    /// How the file system holding `inner` (a path inside the archive) matches
    /// names, when it ignores case: lookups then find "big.bin" as the stored
    /// `BIG.BIN`, as the format's writer would. `state` and `subtree_state` as
    /// for [`ArchiveFormat::open_member`] ([`OpenContext::state`],
    /// [`OpenContext::subtree_state`]). `None` (the default): names are
    /// matched exactly.
    fn name_match(
        &self,
        state: Option<&(dyn Any + Send + Sync)>,
        subtree_state: Option<&(dyn Any + Send + Sync)>,
        inner: &Path,
    ) -> Option<names::NameMatch> {
        let _ = (state, subtree_state, inner);
        None
    }
    /// Streams the uncompressed data of `member` from its start. The caller limits the
    /// stream to `member.size` bytes, fails on a short stream, checks `member.crc32`
    /// and re-opens the member to seek backwards.
    fn open_member(
        &self,
        input: ArchiveInput<'_>,
        member: &Member,
        context: &OpenContext<'_>,
    ) -> io::Result<Box<dyn Read + Send>>;
    /// The extended attributes and named streams of the regular file `member`
    /// (as [`vdisk::VolumeFs::extended`]: read for the properties only, never
    /// while listing). `context` as for [`ArchiveFormat::open_member`]. The
    /// default has none.
    fn member_extended(
        &self,
        input: ArchiveInput<'_>,
        member: &Member,
        context: &OpenContext<'_>,
    ) -> io::Result<vdisk::Extended> {
        let _ = (input, member, context);
        Ok(vdisk::Extended::default())
    }
    /// Whether members can only be read one after the other, so that reading many
    /// needs [`ArchiveFormat::start_pass`] to be fast.
    fn reads_in_order(&self) -> bool {
        false
    }
    /// Whether reading many members in the order of the archive with
    /// [`ArchiveFormat::start_pass`] saves work, although each can be read alone
    /// (a tool that runs once for all).
    fn gains_from_order(&self) -> bool {
        false
    }
    /// Prepares for reading `files` (in the order of the archive; `all`: every file
    /// it has) for the work that `cancel` cancels: until the result is dropped,
    /// [`ArchiveFormat::open_member`] with the same token may serve them from one
    /// pass over the archive. `state` as for [`OpenContext::state`].
    fn start_pass(
        &self,
        state: Option<&(dyn Any + Send + Sync)>,
        files: &[&Member],
        all: bool,
        cancel: &CancelToken,
    ) -> Option<Arc<dyn Any + Send + Sync>> {
        let _ = (state, files, all, cancel);
        None
    }
    /// As [`ArchiveFormat::start_pass`], for work that reads `files` in an
    /// order of its own. Only for archives where that saves much, although each
    /// member can be read alone (solid ones, read by a tool); `None` otherwise.
    fn start_pass_in_any_order(
        &self,
        state: Option<&(dyn Any + Send + Sync)>,
        files: &[&Member],
        cancel: &CancelToken,
    ) -> Option<Arc<dyn Any + Send + Sync>> {
        let _ = (state, files, cancel);
        None
    }
    /// Traits of archives of this format.
    fn traits(&self) -> FsTraits {
        archive_traits(PermissionModel::None, Duration::from_secs(1))
    }
    /// Descriptors of the properties this format fills (see [`property_descriptors`]).
    fn properties(&self) -> Arc<[PropertyDescriptor]> {
        property::standard_subset(&[])
    }
    /// Why an encrypted member of an archive indexed with `state` (see
    /// [`IndexBuilder::set_state`]) cannot be read, even with a password; `None`
    /// when [`ArchiveFormat::open_member`] decrypts members with
    /// [`OpenContext::password`]. Checked before a password is asked for.
    fn encrypted_message(
        &self,
        state: Option<&(dyn Any + Send + Sync)>,
    ) -> Option<Cow<'static, str>> {
        let _ = state;
        Some(Cow::Borrowed(crate::n_!(
            "encrypted archive members are not supported"
        )))
    }
    /// Why an archive of an [`ArchiveAccess::LocalPath`] format inside another archive
    /// cannot be opened.
    fn nested_message(&self) -> Cow<'static, str> {
        Cow::Owned(format!(
            "{} inside another archive must be unpacked first",
            self.label()
        ))
    }
    /// Whether the files at `inner` (a path inside the archive; `state` as for
    /// [`ArchiveFormat::index_deferred`]) can be changed in place through
    /// [`ArchiveFormat::open_writer`]. Formats opt in; the default is `false`
    /// (read-only). [`ArchiveVfs`] still changes only archives that are local
    /// files the user can write (see [`writable`]). Asked with no `state` for
    /// an archive not indexed yet: `true` there means "may be writable", and
    /// the archive is indexed to ask again with its state.
    fn writable_at(&self, state: Option<&(dyn Any + Send + Sync)>, inner: &Path) -> bool {
        let _ = (state, inner);
        false
    }
    /// Why the files at `inner` cannot be changed, for a format that changes
    /// some of its archives (or some parts of them) in place but not these
    /// ([`ArchiveFormat::writable_at`] says `false`): a message id (sentence
    /// case, marked with `n_!`) that becomes [`ReadOnlyReason::Image`]. `None`
    /// (the default) means the format is read-only ([`ReadOnlyReason::Format`]).
    fn write_refusal_at(
        &self,
        state: Option<&(dyn Any + Send + Sync)>,
        inner: &Path,
    ) -> Option<&'static str> {
        let _ = (state, inner);
        None
    }
    /// Opens the archive `device` (the local archive file, opened for reading and
    /// writing, or only for reading when [`ArchiveVfs`] merely checks whether the
    /// volume is safe to change) for changes to the files at `inner`. Called with
    /// the archive's write lock held, for one operation; the writer is finished
    /// with [`ArchiveWriter::finish`]. Only called where
    /// [`ArchiveFormat::writable_at`] says `true`. A volume that is not safe to
    /// change is [`WriteFailure::NeedsCheck`].
    fn open_writer(
        &self,
        device: fs::File,
        inner: &Path,
        context: &WriterContext<'_>,
    ) -> Result<Box<dyn ArchiveWriter>, WriteFailure> {
        let _ = (device, inner, context);
        Err(WriteFailure::Io(io::ErrorKind::Unsupported.into()))
    }
    /// What [`ArchiveFormat::writable_at`] allows.
    fn write_caps(&self) -> VfsCaps {
        writable::WRITE_CAPS
    }
    /// How archives of the format are written anew, for one that is not changed
    /// in place through [`ArchiveFormat::open_writer`].
    fn rewriter(&self) -> Option<&dyn ArchiveRewriter> {
        None
    }
    /// Whether `name` ends with one of [`ArchiveFormat::suffixes`] (ASCII case
    /// ignored) after a non-empty stem.
    fn matches_name(&self, name: &str) -> bool {
        let name = name.to_ascii_lowercase();
        self.suffixes()
            .iter()
            .any(|suffix| name_has_suffix(&name, suffix))
    }
}

/// The built-in formats in detection order: e-mail messages (told by their names,
/// and before the compressed files, as servers compress them), mailboxes, RAR, 7z, spanned ZIP (7-Zip), ZIP, compressed TAR (gzip,
/// bzip2, xz, zstd), single compressed files, `SquashFS` images (also `AppImage`
/// programs), CD images (CUE sheets, raw
/// sectors), disc images (UDF, ISO 9660), disk
/// images with a container signature (VDI, VHD; [`vdisk::CONTAINERS`]), FAT disk
/// images, raw disks with a partition table, plain TAR (the fallback for content
/// without a known signature).
pub fn builtin_formats() -> &'static [Arc<dyn ArchiveFormat>] {
    static FORMATS: LazyLock<Vec<Arc<dyn ArchiveFormat>>> = LazyLock::new(|| {
        let mut formats: Vec<Arc<dyn ArchiveFormat>> = vec![
            Arc::new(MessageFormat),
            Arc::new(MailboxFormat),
            Arc::new(RarFormat::default()),
            Arc::new(SevenZipFormat::default()),
            Arc::new(SpannedZipFormat::default()),
            Arc::new(ZipFormat),
        ];
        for codec in Codec::COMPRESSED {
            formats.push(Arc::new(TarFormat::new(codec)));
        }
        for codec in Codec::COMPRESSED {
            formats.push(Arc::new(CompressedFormat::new(codec)));
        }
        // Before the disc and disk images: its magic starts the file, and a
        // disk image holding nothing else is one, too.
        formats.push(Arc::new(SquashFsFormat));
        // CD images: CUE sheets and raw sectors (sync pattern), then 2048-byte ones.
        formats.push(Arc::new(CueFormat::SHEET));
        formats.push(Arc::new(CueFormat::RAW));
        formats.push(Arc::new(UdfFormat::default()));
        formats.push(Arc::new(IsoFormat));
        // Disk image containers with a signature, then FAT volume images, then
        // the others (raw disks: a FAT boot sector also has the MBR signature).
        for after in [false, true] {
            if after {
                formats.push(Arc::new(FatFormat));
            }
            for container in vdisk::CONTAINERS {
                if container.container().after_volume_images() == after {
                    formats.push(Arc::new(DiskFormat::new(*container)));
                }
            }
        }
        formats.push(Arc::new(TarFormat::new(Codec::None)));
        formats
    });
    &FORMATS
}

/// Whether `name` is the file name of an archive the built-in formats can browse (by
/// suffix, ASCII case ignored: `a.zip`, `a.TAR.GZ`, `a.tgz`, `a.gz`, `a.rar`, `a.7z`,
/// `a.iso`, …), or by a name only messages in a Maildir have (`1700000000.M1P2.host,S=1234:2,S`).
/// The one place the app and search decide whether to treat a file as an archive.
pub fn is_archive_name(name: &str) -> bool {
    builtin_formats()
        .iter()
        .any(|format| format.matches_name(name))
}

/// What a container is called on the loading page while it is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadingKind {
    /// A disk image (the root of a container with a disk image name).
    DiskImage,
    /// A partition or folder inside a disk image.
    Partition,
    /// An archive with a known archive name.
    Archive,
    /// A file recognised by its content, whose format is not known by name.
    Unknown,
}

/// The kind of container named `name` (any case), read at `inner_is_root`
/// (its root) or deeper, decided by the name only, so without reading the file.
/// A disk image name wins over an archive name (`.img`); a name that is neither
/// (a file recognised by content, such as `disk.bin`) gives
/// [`LoadingKind::Unknown`], never [`LoadingKind::Archive`].
#[must_use]
pub fn loading_kind(name: &str, inner_is_root: bool) -> LoadingKind {
    let lowercase = name.to_lowercase();
    if vdisk::has_disk_suffix(&lowercase) {
        if inner_is_root {
            LoadingKind::DiskImage
        } else {
            LoadingKind::Partition
        }
    } else if is_archive_name(&lowercase) {
        LoadingKind::Archive
    } else {
        LoadingKind::Unknown
    }
}

/// Whether a file named `name` is browsed like a folder: an archive name
/// ([`is_archive_name`]), a `.img` file (a name many raw disk images share) that
/// is a disc image by its volume descriptors, a file with a floppy image name
/// (`.img`, `.ima`, `.flp`, `.vfd`, `.dsk`) that holds a FAT file system, or a
/// file with a disk image name (`.img`, `.raw`, `.vhd`, `.vdi`) or the name of a
/// part of a split raw image (`.001`, `.000`) that is a disk image by content
/// (a VHD footer, a VDI header, a partition table, a bare volume such as an
/// ext, exFAT, NTFS or Btrfs file system; `.vhd` also names VHDL
/// sources), a `.snap` or `.sfs` file that is a `SquashFS` image, or a `.bin` file that is a raw CD image with an ISO 9660
/// volume, or a volume of a multipart archive ([`volumes::is_set_member`]:
/// `name.7z.002`, `name.r00`, `name.z01`, `name.tar.gz.001`, …, also later
/// volumes, whose set is opened through its main volume,
/// [`volumes::main_volume`]). Only for those names, and only when `path`
/// (the local file) is given, the file is read (its first 2 KiB, its last
/// 512 bytes and a few bytes of its first 100 KiB) or its folder looked at.
/// A message (`.eml`, `.msg`, the files of a Maildir) must also be one by its content, and a file
/// that is only named like those of a Maildir (`1700000000.M1P2.host`) must be in a
/// folder `cur` or `new`.
/// A mailbox is told by its content, and read for that only if its name or folder is one
/// that mailboxes have ([`may_be_mailbox`]).
/// Programs (`.exe`) are never archives here, even self-extracting ones:
/// those are opened on request only ([`sfx`]).
pub fn is_archive_file(name: &str, path: Option<&Path>) -> bool {
    if let (Some(named), Some(path)) = (MessageName::of(name), path) {
        // No other format knows such a name (`is_named_like_other_formats`).
        return named.fits(folder_name(path)) && mail::names::probe_file(path);
    }
    if is_archive_name(name) {
        return true;
    }
    let Some(path) = path else {
        return false;
    };
    if volumes::is_volume_name(name) && volumes::is_set_member(path) {
        return true;
    }
    let lowercase = name.to_ascii_lowercase();
    (has_squashfs_suffix(&lowercase) && squashfs_format::probe_file(path))
        || (name_has_suffix(&lowercase, ".img") && iso::probe_file(path).is_some())
        || (fat::has_floppy_suffix(&lowercase) && fat::probe_file(path).is_some())
        || ((vdisk::has_disk_suffix(&lowercase) || vdisk::split::is_part_name(&lowercase))
            && vdisk::probe_file(path).is_some())
        || (name_has_suffix(&lowercase, ".bin") && cue::probe_raw_file(path))
        || mailbox::probe_file(path)
}

/// Whether a file called `name` in the folder called `folder` may be a mailbox in one
/// file, by these names alone: `.mbox`, `.mbx`, no ending, or any name in a folder of
/// mailboxes (`/var/mail`). [`is_mailbox_file`] and [`ArchiveVfs::is_mailbox`] look.
#[must_use]
pub fn may_be_mailbox(name: &str, folder: Option<&str>) -> bool {
    MailboxName::of(name, folder).is_some()
}

/// Whether the local file `path` is a mailbox by its name, its folder and its first
/// bytes. Files that cannot be one by their names are not read.
#[must_use]
pub fn is_mailbox_file(path: &Path) -> bool {
    mailbox::probe_file(path)
}

fn folder_name(path: &Path) -> Option<&str> {
    path.parent()?.file_name()?.to_str()
}

/// Whether a file called `name` in the folder called `folder` cannot be a message
/// although its name is one [`needs_content_probe`] knows from a Maildir: such files
/// are messages only in a folder `cur` or `new`. For callers that have no local path.
#[must_use]
pub fn is_outside_maildir(name: &str, folder: Option<&str>) -> bool {
    MessageName::of(name).is_some_and(|named| !named.fits(folder))
}

/// Whether the local file `path` is an e-mail message by its name and its first
/// bytes, in whatever folder it is.
#[must_use]
pub fn is_message_file(path: &Path) -> bool {
    mail::names::probe_file(path)
}

/// [`is_archive_file`]'s rule for a message, for a caller that has already read the
/// start of the file: `head` is its first bytes, `folder` the name of its folder.
#[must_use]
pub fn is_message_content(name: &str, folder: Option<&str>, head: &[u8]) -> bool {
    MessageName::of(name).is_some_and(|named| named.fits(folder))
        && mail::names::is_message(&head[..head.len().min(HEAD_BYTES)])
}

/// Whether the local file `path` is a message that its name alone does not show
/// ([`is_archive_name`] is false), in a Maildir or saved by Outlook: the file is read
/// only if its name and its folder fit.
#[must_use]
pub fn is_unmarked_message(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| MessageName::of(&name.to_string_lossy()))
        .is_some_and(|named| named != MessageName::Message && named.fits(folder_name(path)))
        && is_message_file(path)
}

/// Whether a file called `name` is an e-mail message, or may be one, by its name alone
/// (`.eml`, `.msg`, `.oft`, the names of a Maildir), whatever folder it is in.
#[must_use]
pub fn is_message_name(name: &str) -> bool {
    MessageName::of(name).is_some()
}

/// Whether a file called `name` may be a message saved by Outlook (`.msg`, `.oft`) and
/// only its content tells: for a file inside an archive, [`ArchiveVfs::is_message`]
/// looks.
#[must_use]
pub fn is_outlook_name(name: &str) -> bool {
    MessageName::of(name) == Some(MessageName::Outlook)
}

/// Whether `lowercase_name` is a name `SquashFS` images share with other files:
/// `.snap` (Snap packages, but also the snapshots of test tools) and `.sfs`.
fn has_squashfs_suffix(lowercase_name: &str) -> bool {
    [".snap", ".sfs"]
        .iter()
        .any(|suffix| name_has_suffix(lowercase_name, suffix))
}

/// Whether a file named `lowercase_name` is recognised by its content only
/// (the names [`is_archive_file`] reads the file for).
fn probed_by_content(lowercase_name: &str) -> bool {
    matches!(
        MessageName::of(lowercase_name),
        Some(MessageName::InMaildir | MessageName::Outlook)
    ) || is_image_or_volume_name(lowercase_name)
}

/// Whether `name` is one that a format other than messages reads files of, by itself or
/// after a look at the content: `1700000000.backup.tar.gz` is no message.
fn is_named_like_other_formats(name: &str) -> bool {
    let lowercase = name.to_ascii_lowercase();
    is_image_or_volume_name(&lowercase)
        || builtin_formats().iter().any(|format| {
            format
                .suffixes()
                .iter()
                .any(|suffix| name_has_suffix(&lowercase, suffix))
        })
}

/// The names of images, volumes and mailboxes that [`probed_by_content`] knows.
fn is_image_or_volume_name(lowercase_name: &str) -> bool {
    volumes::is_volume_name(lowercase_name)
        || mailbox::is_marked(lowercase_name)
        || has_squashfs_suffix(lowercase_name)
        || name_has_suffix(lowercase_name, ".img")
        || fat::has_floppy_suffix(lowercase_name)
        || vdisk::has_disk_suffix(lowercase_name)
        || vdisk::split::is_part_name(lowercase_name)
        || name_has_suffix(lowercase_name, ".bin")
}

/// [`is_archive_file`], telling when the answer depends on content that could
/// not be read: `Err` when `name` has an image suffix ([`is_archive_file`]
/// reads those files) and the local file cannot be opened, typically for lack
/// of permission. The caller can then open it as an archive anyway, so the
/// user sees why it cannot be browsed instead of nothing happening. A mailbox without
/// an ending does not count here: most files with such a name are none.
///
/// # Errors
///
/// The error of opening `path` for reading.
pub fn probe_archive_file(name: &str, path: Option<&Path>) -> Result<bool, io::Error> {
    // A message is one by its name only as long as its content does not say otherwise.
    if is_archive_name(name) && (path.is_none() || MessageName::of(name).is_none()) {
        return Ok(true);
    }
    let Some(path) = path else {
        return Ok(false);
    };
    if MessageName::of(name).is_none() && !probed_by_content(&name.to_ascii_lowercase()) {
        return Ok(mailbox::probe_file(path));
    }
    fs::File::open(path)?;
    Ok(is_archive_file(name, Some(path)))
}

/// Whether a file named `name` that is no archive by name is recognised by
/// its content ([`is_archive_file`] reads it): what a caller that cannot give
/// a local path ([`probe_archive_reader`]) has to open and read.
#[must_use]
pub fn needs_content_probe(name: &str) -> bool {
    !is_archive_name(name) && probed_by_content(&name.to_ascii_lowercase())
}

/// [`is_archive_file`] for a file that is not local (or not in a folder this
/// can look at): `reader` is the file, `len` its size. Decides as the local
/// check does by the same content checks (the first 2 KiB, the last 512 bytes
/// and a few bytes at 64 KiB for disk images, the volume descriptors of disc
/// images from 32 KiB on, a few sectors at most), with seeks, so about 64 KiB
/// at most are read, of a message saved by Outlook mostly less and never more than
/// 512 pieces of 4 KiB; only the multipart sets of [`volumes`], which need the
/// folder, are not recognised, and the caller looks at the folder of a message
/// ([`is_outside_maildir`]). A read error counts as "not an archive", as
/// locally.
pub fn probe_archive_reader<R: Read + Seek>(name: &str, reader: &mut R, len: u64) -> bool {
    if let Some(named) = MessageName::of(name) {
        return mail::names::holds_message(named, reader, &CancelToken::default()).unwrap_or(false);
    }
    if is_archive_name(name) {
        return true;
    }
    if may_be_mailbox(name, None) {
        return mailbox::holds_messages(reader).unwrap_or(false);
    }
    let lowercase = name.to_ascii_lowercase();
    if !probed_by_content(&lowercase) {
        return false;
    }
    let start = |reader: &mut R| reader.seek(SeekFrom::Start(0)).is_ok();
    if has_squashfs_suffix(&lowercase) && squashfs_format::probe_reader(reader, len) {
        return true;
    }
    if name_has_suffix(&lowercase, ".img")
        && start(reader)
        && iso::probe_reader(reader, len).is_some()
    {
        return true;
    }
    if fat::has_floppy_suffix(&lowercase)
        && start(reader)
        && fat::probe_reader(reader, len, true).is_some()
    {
        return true;
    }
    if (vdisk::has_disk_suffix(&lowercase) || vdisk::split::is_part_name(&lowercase))
        && start(reader)
        && vdisk::probe_reader(reader, len, len).is_some()
    {
        return true;
    }
    name_has_suffix(&lowercase, ".bin") && start(reader) && cue::probe_raw_reader(&mut *reader, len)
}

/// Shown when adding to or deleting from a multipart archive.
pub const VOLUMES_READ_ONLY_MESSAGE: &str = n_!("Multipart archives are read-only");
/// Shown when adding to or deleting from a self-extracting archive.
pub const SFX_READ_ONLY_MESSAGE: &str = n_!("Self-extracting archives are read-only");

/// Why the local archive `path` cannot be changed by adding or deleting
/// members although its format can (a ZIP or TAR archive stored as a
/// multipart set, or a ZIP archive after a program): rewriting it would
/// write the whole archive into one volume or drop the program. A message
/// id (marked with `n_!`) or `None`.
pub fn update_refusal(path: &Path) -> Option<&'static str> {
    let name = path.file_name()?.to_str()?;
    if volumes::is_volume_name(name) || volumes::is_set_member(path) {
        return Some(VOLUMES_READ_ONLY_MESSAGE);
    }
    let mut magic = [0; 4];
    let read = fs::File::open(path)
        .and_then(|mut file| file.read(&mut magic))
        .unwrap_or(0);
    sfx::is_program(&magic[..read]).then_some(SFX_READ_ONLY_MESSAGE)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Fingerprint {
    size: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    change: (i64, i64, u64, u64),
    /// Changes lcmd made to the file ([`writable::generation`]): a change within
    /// the resolution of the file times still invalidates the index.
    generation: u64,
    /// The size and modification time of the other volumes of a multipart
    /// archive ([`volumes::stamps`]): a changed volume invalidates the index.
    volumes: Vec<(u64, Option<SystemTime>)>,
}

#[derive(Clone)]
struct Cached {
    location: Location,
    fingerprint: Fingerprint,
    index: Arc<Index>,
}

/// The most deferred folders inside each other.
const MAX_DEFERRED_DEPTH: usize = 64;

/// Forgets the indexes of the deferred folders of `index` (and of those
/// inside them) that were listed with a password.
fn forget_deferred(index: &Index) {
    for deferred in index.deferred.values() {
        let Ok(mut loaded) = deferred.loaded.lock() else {
            continue;
        };
        match &*loaded {
            Some(Ok(inner)) if inner.needs_password => deferred.keep(&mut loaded, None),
            Some(Ok(inner)) => forget_deferred(inner),
            _ => {}
        }
    }
}

/// How far [`ArchiveVfs::resolve`] goes into deferred folders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reach {
    /// Only into folders indexed already (never reads the archive).
    Cached,
    /// Into the folder a path is inside of (stat, read); a deferred folder
    /// itself is found in the outer index without indexing it.
    Inside,
    /// Also into a deferred folder that is the path itself (listing it).
    Contents,
}

/// Where a path's node lives.
struct Found {
    /// The index holding the node.
    holder: Arc<Index>,
    /// The index holding its children (for a deferred folder listed with
    /// [`Reach::Contents`]: its own index).
    contents: Arc<Index>,
    /// The deferred folder's index the path is in or is, when it was used.
    subtree: Option<Arc<Index>>,
    /// How the file system holding the path matches names, when it ignores
    /// case ([`ArchiveFormat::name_match`]).
    names: Option<names::NameMatch>,
}

impl Found {
    /// The node of `path`, found as the file system matches names.
    fn node(&self, path: &Path) -> Option<&Node> {
        self.find(path).map(|(_, node)| node)
    }

    /// The node of `path` and its path as stored ([`Index::find`]).
    fn find(&self, path: &Path) -> Option<(PathBuf, &Node)> {
        self.holder.find(path, self.names.as_ref())
    }
}

/// One remembered archive password.
struct Remembered {
    archive: Location,
    fingerprint: Fingerprint,
    password: Password,
}

impl std::fmt::Debug for Remembered {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Remembered")
            .field("archive", &self.archive)
            .field("password", &self.password)
            .finish_non_exhaustive()
    }
}

/// The most passwords remembered at once (the oldest is forgotten first).
const MAX_PASSWORDS: usize = 64;

type Passwords = Arc<Mutex<VecDeque<Remembered>>>;

/// The file system that reads an archive file that is a `Remote` location
/// (in the registry: the provider of its URI scheme), if any.
pub type RemoteFiles = Arc<dyn Fn(&Location) -> Option<Arc<dyn Vfs>> + Send + Sync>;

/// The files of an archive that are read together ([`ArchiveVfs::start_pass`]);
/// drop it when they were.
pub struct ArchivePass {
    places: HashMap<PathBuf, usize>,
    _pass: Arc<dyn Any + Send + Sync>,
}

impl ArchivePass {
    /// Where the file `inner` comes in the archive: reading in this order is
    /// fastest.
    pub fn place(&self, inner: &Path) -> Option<usize> {
        self.places.get(inner).copied()
    }
}

/// Archive indexes are shared between clones and invalidated when the outer file changes.
/// So are the remembered passwords (also across [`ArchiveVfs::with_config`] and
/// [`ArchiveVfs::with_format`]): they live as long as the running program, in memory
/// only.
#[derive(Clone)]
pub struct ArchiveVfs {
    config: ArchivesConfig,
    formats: Arc<[Arc<dyn ArchiveFormat>]>,
    cache: Arc<Mutex<VecDeque<Cached>>>,
    passwords: Passwords,
    /// Unlocked encrypted volumes of disk images, forgotten with the passwords.
    keys: Arc<vdisk::crypt::KeyCache>,
    /// Unlocked encrypted folders of disk images, forgotten with the
    /// passwords.
    folder_keys: Arc<vdisk::crypt::fscrypt::FolderKeys>,
    /// Certificates the user gave for files encrypted with EFS (NTFS of disk
    /// images), forgotten with the passwords.
    certificates: Arc<vdisk::crypt::efs::Certificates>,
    /// Reads archive files that are `Remote` locations (`admin:///…`); without
    /// it only local archive files can be opened.
    remote: Option<RemoteFiles>,
}

impl std::fmt::Debug for ArchiveVfs {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let passwords = self.passwords.lock().map_or(0, |passwords| passwords.len());
        formatter
            .debug_struct("ArchiveVfs")
            .field("formats", &self.formats.len())
            .field("passwords", &passwords)
            .finish_non_exhaustive()
    }
}

impl Default for ArchiveVfs {
    fn default() -> Self {
        Self::new(ArchivesConfig::default())
    }
}

impl ArchiveVfs {
    /// The built-in formats with `config`.
    pub fn new(config: ArchivesConfig) -> Self {
        Self {
            config,
            formats: builtin_formats().iter().cloned().collect(),
            cache: Arc::new(Mutex::new(VecDeque::new())),
            passwords: Passwords::default(),
            keys: Arc::default(),
            folder_keys: Arc::default(),
            certificates: Arc::default(),
            remote: None,
        }
    }

    /// The same file system, reading archive files that are `Remote` locations
    /// through the file system `remote` returns for them (read-only: such
    /// archives and disk images are never changed in place). Shares the cache.
    #[must_use]
    pub fn with_remote_files(&self, remote: RemoteFiles) -> Self {
        Self {
            remote: Some(remote),
            ..self.clone()
        }
    }

    /// The configuration archives are read with.
    pub fn config(&self) -> &ArchivesConfig {
        &self.config
    }

    /// The same formats with another configuration (and an empty cache; the
    /// remembered passwords are kept).
    #[must_use]
    pub fn with_config(&self, config: ArchivesConfig) -> Self {
        Self {
            config,
            formats: self.formats.clone(),
            cache: Arc::new(Mutex::new(VecDeque::new())),
            passwords: self.passwords.clone(),
            keys: self.keys.clone(),
            folder_keys: self.folder_keys.clone(),
            certificates: self.certificates.clone(),
            remote: self.remote.clone(),
        }
    }

    /// Adds `format` in front of the others, so it is asked first in detection and
    /// replaces a format of the same kind. The result has an empty cache.
    #[must_use]
    pub fn with_format(&self, format: Arc<dyn ArchiveFormat>) -> Self {
        let kind = format.kind();
        let formats = std::iter::once(format)
            .chain(
                self.formats
                    .iter()
                    .filter(|existing| existing.kind() != kind)
                    .cloned(),
            )
            .collect();
        Self {
            config: self.config.clone(),
            formats,
            cache: Arc::new(Mutex::new(VecDeque::new())),
            passwords: self.passwords.clone(),
            keys: self.keys.clone(),
            folder_keys: self.folder_keys.clone(),
            certificates: self.certificates.clone(),
            remote: self.remote.clone(),
        }
    }

    /// The same file system with `formats` as its only formats of plugins
    /// ([`ArchiveFormat::is_plugin`]), asked after all others. Indexes made by
    /// plugins are dropped, and those of archives inside other archives, which may
    /// have been read through one; the others are kept.
    #[must_use]
    pub fn with_plugin_formats(
        &self,
        formats: impl IntoIterator<Item = Arc<dyn ArchiveFormat>>,
    ) -> Self {
        let kept = {
            let mut cache = self
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // Here as well: whoever still holds this one needs them no more, and
            // they may keep temporary copies.
            cache.retain(|cached| {
                !cached.index.format.is_plugin()
                    && !matches!(cached.location, Location::Archive { .. })
            });
            cache.clone()
        };
        Self {
            formats: self
                .formats
                .iter()
                .filter(|format| !format.is_plugin())
                .cloned()
                .chain(formats)
                .collect(),
            // Not shared: a listing that is under way may still add one.
            cache: Arc::new(Mutex::new(kept)),
            ..self.clone()
        }
    }

    /// Whether the archive `container` is read by a plugin: by its index, else by
    /// what detection says, which starts no plugin.
    ///
    /// # Errors
    ///
    /// The file cannot be read.
    pub fn is_plugin_archive(
        &self,
        container: &Location,
        cancel: &CancelToken,
    ) -> Result<bool, VfsError> {
        if !self.formats.iter().any(|format| format.is_plugin()) {
            return Ok(false);
        }
        if let Some(index) = self.cached(container, &self.fingerprint(container)?)? {
            return Ok(index.format.is_plugin());
        }
        Ok(self
            .detected(container, cancel)?
            .is_some_and(|format| format.is_plugin()))
    }

    /// Prepares for reading the files at or below `inner` (paths inside the archive
    /// `container`; an empty one is everything) with `cancel`, for formats that read
    /// members in order only or faster that way: as long as the result lives, opening
    /// them one after the other in the order of [`ArchivePass::place`] needs one pass
    /// over the archive. `None` for other formats, and when there is nothing to gain.
    /// Reading works the same without it, but slower.
    pub fn start_pass<'a>(
        &self,
        container: &Location,
        inner: impl IntoIterator<Item = &'a Path>,
        cancel: &CancelToken,
    ) -> Option<ArchivePass> {
        self.pass_if(container, inner, cancel, false)
    }

    fn pass_if<'a>(
        &self,
        container: &Location,
        inner: impl IntoIterator<Item = &'a Path>,
        cancel: &CancelToken,
        own_order: bool,
    ) -> Option<ArchivePass> {
        let helps =
            |format: &dyn ArchiveFormat| format.reads_in_order() || format.gains_from_order();
        if !self.formats.iter().any(|format| helps(format.as_ref())) {
            return None;
        }
        let index = self.index(container, cancel).ok()?;
        if !helps(index.format.as_ref()) {
            return None;
        }
        let roots: std::collections::HashSet<&Path> = inner.into_iter().collect();
        let (mut files, mut count) = (Vec::new(), 0_usize);
        for (path, node) in &index.nodes {
            let member = &node.member;
            if member.is_dir || member.link_target.is_some() || member.special.is_some() {
                continue;
            }
            count += 1;
            if path.ancestors().any(|folder| roots.contains(folder)) {
                files.push((path, member));
            }
        }
        if files.len() < 2 {
            return None;
        }
        files.sort_by_key(|(_, member)| member.offset);
        let members: Vec<&Member> = files.iter().map(|(_, member)| *member).collect();
        let state = index.state.as_deref();
        let pass = if own_order && !index.format.reads_in_order() {
            index
                .format
                .start_pass_in_any_order(state, &members, cancel)?
        } else {
            index
                .format
                .start_pass(state, &members, members.len() == count, cancel)?
        };
        Some(ArchivePass {
            places: files
                .iter()
                .enumerate()
                .map(|(place, (path, _))| ((*path).clone(), place))
                .collect(),
            _pass: pass,
        })
    }

    /// [`ArchiveVfs::start_pass`] for `sources`, the items a job reads, when they
    /// are all in one archive. The job reads them in an order of its own, so
    /// only for formats that read members in order only, and for solid archives
    /// ([`ArchiveFormat::start_pass_in_any_order`]).
    pub fn start_pass_for(
        &self,
        sources: &[Location],
        cancel: &CancelToken,
    ) -> Option<ArchivePass> {
        let mut container = None;
        let mut paths = Vec::with_capacity(sources.len());
        for source in sources {
            let Location::Archive {
                container: own,
                inner,
            } = source
            else {
                return None;
            };
            if *container.get_or_insert(own) != own {
                return None;
            }
            paths.push(inner.0.as_path());
        }
        self.pass_if(container?, paths, cancel, true)
    }

    /// The unlocked encrypted volumes and images of the running program (for
    /// jobs that unlock them themselves, see `ops::archive`).
    pub fn key_cache(&self) -> &Arc<vdisk::crypt::KeyCache> {
        &self.keys
    }

    /// The unlocked encrypted folders of the running program (for jobs that
    /// unlock them themselves, see `ops::archive`).
    pub fn folder_key_cache(&self) -> &Arc<vdisk::crypt::fscrypt::FolderKeys> {
        &self.folder_keys
    }

    /// The certificates (with their private keys) the user gave in this
    /// session to read files encrypted with EFS: shared by every disk image
    /// opened, so one added later reads the files of images listed before.
    pub fn certificates(&self) -> &Arc<vdisk::crypt::efs::Certificates> {
        &self.certificates
    }

    /// Loads the certificates of the PKCS #12 file `bytes` (`.pfx`, `.p12`)
    /// opened with `password` for the files encrypted with EFS, and returns
    /// how many it holds.
    ///
    /// # Errors
    ///
    /// A wrong password, a file that is not a certificate file or holds no
    /// private key, or cancellation.
    pub fn load_certificate(
        &self,
        bytes: &[u8],
        password: &str,
        cancel: &CancelToken,
    ) -> Result<usize, vdisk::crypt::efs::CertificateError> {
        let loaded = vdisk::crypt::efs::load_pkcs12(bytes, password, cancel)?;
        let count = loaded.len();
        self.certificates.add(loaded);
        Ok(count)
    }

    /// The formats in detection order.
    pub fn formats(&self) -> &[Arc<dyn ArchiveFormat>] {
        &self.formats
    }

    /// The first format whose suffixes match `name`.
    pub fn format_for_name(&self, name: &str) -> Option<&Arc<dyn ArchiveFormat>> {
        self.formats.iter().find(|format| format.matches_name(name))
    }

    /// Like [`is_archive_name`], with this file system's formats.
    pub fn is_archive_name(&self, name: &str) -> bool {
        self.format_for_name(name).is_some()
    }

    /// Whether `name` has a suffix of an archive type of a plugin: such files are
    /// archives by name, too, which [`is_archive_name`] does not know.
    pub fn is_plugin_name(&self, name: &str) -> bool {
        self.formats
            .iter()
            .any(|format| format.is_plugin() && format.matches_name(name))
    }

    /// Looks for the RAR tools (7z, unrar) in `path` instead of `PATH`.
    #[must_use]
    pub fn with_rar_search_path(self, path: impl Into<std::ffi::OsString>) -> Self {
        self.with_format(Arc::new(RarFormat::with_search_path(path)))
    }

    /// Looks for the 7-Zip programs (7zz, 7z, 7za) of 7z archives and UDF disc images
    /// in `path` instead of `PATH`.
    #[must_use]
    pub fn with_seven_zip_search_path(self, path: impl Into<std::ffi::OsString>) -> Self {
        let path = path.into();
        self.with_format(Arc::new(UdfFormat::with_search_path(path.clone())))
            .with_format(Arc::new(SpannedZipFormat::with_search_path(path.clone())))
            .with_format(Arc::new(SevenZipFormat::with_search_path(path)))
    }

    /// The volume label of the archive `container` (disc images), from its index.
    pub fn volume_label(
        &self,
        container: &Location,
        cancel: &CancelToken,
    ) -> Result<Option<Arc<str>>, VfsError> {
        Ok(self.index(container, cancel)?.label.clone())
    }

    /// Which member names of the archive `container` are shown changed to be
    /// safe, and which members are skipped for their names
    /// ([`member_names`]). Reads the archive when it is not indexed yet.
    pub fn name_report(
        &self,
        container: &Location,
        cancel: &CancelToken,
    ) -> Result<Arc<member_names::NameReport>, VfsError> {
        Ok(self.index(container, cancel)?.names.clone())
    }

    fn passwords(&self) -> Result<std::sync::MutexGuard<'_, VecDeque<Remembered>>, VfsError> {
        self.passwords
            .lock()
            .map_err(|_| VfsError::LockPoisoned("archive passwords"))
    }

    /// The password remembered for the archive `archive` (a local archive file or an
    /// archive inside another one), if the archive has not changed since.
    pub fn password_for(&self, archive: &Location) -> Option<Password> {
        let fingerprint = self.fingerprint(archive).ok()?;
        let passwords = self.passwords().ok()?;
        passwords
            .iter()
            .find(|entry| entry.archive == *archive && entry.fingerprint == fingerprint)
            .map(|entry| entry.password.clone())
    }

    /// Whether a password is remembered for `archive`.
    pub fn has_password(&self, archive: &Location) -> bool {
        self.password_for(archive).is_some()
    }

    /// Remembers `password` for `archive` until the program ends, the archive
    /// changes or the password is forgotten. In memory only: never written anywhere.
    pub fn remember_password(&self, archive: &Location, password: Password) {
        let Ok(fingerprint) = self.fingerprint(archive) else {
            return;
        };
        let Ok(mut passwords) = self.passwords() else {
            return;
        };
        passwords.retain(|entry| entry.archive != *archive);
        passwords.push_front(Remembered {
            archive: archive.clone(),
            fingerprint,
            password,
        });
        passwords.truncate(MAX_PASSWORDS);
    }

    /// Forgets the password of `archive` (it turned out wrong), and the index of
    /// the archive when listing it needed the password.
    pub fn forget_password(&self, archive: &Location) {
        if let Ok(mut passwords) = self.passwords() {
            passwords.retain(|entry| entry.archive != *archive);
        }
        if let Ok(mut cache) = self.cache.lock() {
            cache.retain(|cached| !(cached.location == *archive && cached.index.needs_password));
        }
    }

    /// Forgets every remembered password, the unlocked encrypted volumes and the
    /// indexes (and folders of disk images) that were listed with one: encrypted
    /// archives and volumes ask again.
    pub fn forget_passwords(&self) {
        if let Ok(mut passwords) = self.passwords() {
            passwords.clear();
        }
        self.keys.clear();
        writable::forget_writers();
        self.folder_keys.clear();
        self.certificates.clear();
        if let Ok(mut cache) = self.cache.lock() {
            cache.retain(|cached| !cached.index.needs_password);
            for cached in cache.iter() {
                forget_deferred(&cached.index);
            }
        }
    }

    /// Whether `location` (a member of an archive) cannot be read without a password
    /// that is not remembered yet: the archive whose password is needed. Looks only
    /// at indexes already cached, so it never reads an archive (cheap enough for the
    /// main thread); `None` when it cannot tell.
    pub fn needs_password(&self, location: &Location) -> Option<Location> {
        let Location::Archive { container, inner } = location else {
            return None;
        };
        let fingerprint = self.fingerprint(container).ok()?;
        let index = self.cached(container, &fingerprint).ok()??;
        let path = index.followed(&lookup_path(&inner.0, location).ok()?, true);
        let found = self
            .resolve(
                container,
                location,
                &index,
                &path,
                Reach::Cached,
                &CancelToken::default(),
            )
            .ok()??;
        let node = found.node(&path)?;
        (node.member.encrypted == Some(true)
            && !node.member.is_dir
            && !self.has_password(container))
        .then(|| (**container).clone())
    }

    /// Whether `location` is an encrypted member of an archive whose index is
    /// already cached (never reads an archive). Readers of such a member should
    /// read it to its end before trusting its content: only then is its checksum
    /// (CRC or authentication code) verified.
    pub fn is_encrypted_member(&self, location: &Location) -> bool {
        let Location::Archive { container, inner } = location else {
            return false;
        };
        let Ok(fingerprint) = self.fingerprint(container) else {
            return false;
        };
        let Ok(Some(index)) = self.cached(container, &fingerprint) else {
            return false;
        };
        let Ok(path) = lookup_path(&inner.0, location) else {
            return false;
        };
        let path = index.followed(&path, true);
        let cancel = CancelToken::default();
        let Ok(Some(found)) =
            self.resolve(container, location, &index, &path, Reach::Cached, &cancel)
        else {
            return false;
        };
        found.node(&path).is_some_and(|node| {
            // A member of an unlocked encrypted volume (a deferred folder
            // whose index needed a password) is encrypted too.
            node.member.encrypted == Some(true)
                || index.needs_password
                || found.holder.needs_password
        })
    }

    /// The extended attributes and named streams of the regular file
    /// `location` inside an archive (files of disk image volumes have them;
    /// other members have none). Reads the archive: call it off the main
    /// thread.
    pub fn extended(
        &self,
        location: &Location,
        cancel: &CancelToken,
    ) -> Result<vdisk::Extended, VfsError> {
        let Location::Archive { container, inner } = location else {
            return Err(VfsError::Unsupported);
        };
        let path = lookup_path(&inner.0, location)?;
        let index = self.index(container, cancel)?;
        let path = self.follow_links(container, location, &index, &path, false, cancel)?;
        let found = self
            .resolve(container, location, &index, &path, Reach::Inside, cancel)?
            .ok_or_else(|| VfsError::NotFound(location.to_string()))?;
        let node = found
            .node(&path)
            .ok_or_else(|| VfsError::NotFound(location.to_string()))?;
        let member = &node.member;
        if member.is_dir || member.link_target.is_some() || member.special.is_some() {
            return Ok(vdisk::Extended::default());
        }
        let format = index.format.clone();
        if format.access() != ArchiveAccess::Reader {
            return Ok(vdisk::Extended::default());
        }
        let password = self.password_for(container);
        let subtree_state = found
            .subtree
            .as_ref()
            .and_then(|subtree| subtree.state.clone());
        let context = OpenContext {
            cancel,
            state: index.state.as_deref(),
            subtree_state: subtree_state.as_deref(),
            archive: container,
            inner: &path,
            password: password.as_ref(),
        };
        let input = self.archive_read(container, &index, cancel)?;
        format
            .member_extended(ArchiveInput::Reader(input), member, &context)
            .map_err(|error| cancellation_error(location, cancel, error))
    }

    /// Checks `password` against the archive `archive` and remembers it when it is
    /// right: lists the archive with it if its names are encrypted, then reads its
    /// smallest encrypted member (up to [`PASSWORD_CHECK_BYTES`]). A wrong password
    /// fails with [`VfsError::Password`] (`wrong: true`); other errors are returned
    /// as they are (and the password is not remembered).
    pub fn check_password(
        &self,
        archive: &Location,
        password: &Password,
        cancel: &CancelToken,
    ) -> Result<(), VfsError> {
        if self.check_folder_password(archive, password, cancel)? {
            return Ok(());
        }
        let index = self.index_using(archive, cancel, Some(password))?;
        let smallest = index
            .nodes
            .iter()
            .filter(|(_, node)| {
                let member = &node.member;
                member.encrypted == Some(true) && !member.is_dir && member.link_target.is_none()
            })
            // Empty members prove little (ZipCrypto checks one byte): the smallest
            // member with data first.
            .min_by_key(|(path, node)| (node.member.size == 0, node.member.size, (*path).clone()))
            .map(|(path, _)| path.clone());
        if let Some(path) = smallest {
            let member = member_location(archive, &path);
            let mut reader = open_member_reader(self, &member, cancel, Some(password.clone()))?;
            let mut buffer = vec![0; 65536];
            let mut left = PASSWORD_CHECK_BYTES;
            while left > 0 {
                let len = usize::try_from(left)
                    .unwrap_or(buffer.len())
                    .min(buffer.len());
                let read = reader
                    .read(&mut buffer[..len])
                    .map_err(|error| cancellation_error(&member, cancel, error))?;
                if read == 0 {
                    break;
                }
                left -= read as u64;
            }
            crate::secret::wipe(&mut buffer);
        }
        self.remember_password(archive, password.clone());
        Ok(())
    }

    /// [`ArchiveVfs::check_password`] for a deferred folder with a password of
    /// its own (an encrypted partition of a disk image): indexes the folder with
    /// `password` (unlocking it) and remembers the password. `false` when
    /// `archive` is no such folder.
    fn check_folder_password(
        &self,
        archive: &Location,
        password: &Password,
        cancel: &CancelToken,
    ) -> Result<bool, VfsError> {
        let Location::Archive { container, inner } = archive else {
            return Ok(false);
        };
        let Ok(path) = lookup_path(&inner.0, archive) else {
            return Ok(false);
        };
        if path.as_os_str().is_empty() {
            return Ok(false);
        }
        let index = self.index(container, cancel)?;
        // The deferred folder that is `path`, entering the deferred folders
        // around it (with their own remembered passwords).
        let mut holder = index;
        let deferred = loop {
            let Some((folder, deferred)) = holder.deferred_for(&path) else {
                return Ok(false);
            };
            if folder == path {
                break deferred.clone();
            }
            let folder = folder.to_path_buf();
            let deferred = deferred.clone();
            holder = self.load_deferred(container, archive, &holder, &folder, &deferred, cancel)?;
        };
        let unlocked = self.load_deferred_with(
            container,
            archive,
            &holder,
            &path,
            &deferred,
            cancel,
            Some(password),
        )?;
        // A folder unlocked earlier proves nothing about this password.
        if unlocked.needs_password {
            self.remember_password(archive, password.clone());
        }
        Ok(true)
    }

    fn fingerprint(&self, location: &Location) -> Result<Fingerprint, VfsError> {
        let mut current = location;
        let mut depth = 1;
        while let Location::Archive { container, .. } = current {
            depth += 1;
            current = container;
        }
        if depth > self.config.max_nested_depth {
            return Err(invalid(
                location,
                crate::n_!("archive nesting limit exceeded"),
            ));
        }
        let path = match current {
            Location::Local(path) if self.routed(current).is_none() => path,
            Location::Local(_) | Location::Remote { .. } => {
                // No change time through a remote file system: size and
                // modification time tell a changed file.
                let entry = self
                    .routed(current)
                    .ok_or(VfsError::Unsupported)?
                    .stat(current)?;
                return Ok(Fingerprint {
                    size: entry.size.unwrap_or_default(),
                    modified: entry.modified,
                    #[cfg(unix)]
                    change: (0, 0, 0, 0),
                    generation: 0,
                    volumes: Vec::new(),
                });
            }
            _ => return Err(VfsError::Unsupported),
        };
        let metadata = fs::metadata(path).map_err(|e| VfsError::from_io(location, e))?;
        Ok(Fingerprint {
            size: metadata.len(),
            modified: metadata.modified().ok(),
            #[cfg(unix)]
            change: (
                metadata.ctime(),
                metadata.ctime_nsec(),
                metadata.dev(),
                metadata.ino(),
            ),
            generation: writable::generation(path, &metadata),
            volumes: volumes::stamps(path),
        })
    }

    /// The multipart set whose main volume is the local archive `container`
    /// ([`volumes::open`]); `None` for archives in one file and archives read
    /// through another file system. A later volume or a missing one is an
    /// invalid archive whose reason names the volume to open or the one
    /// missing.
    fn volume_set(&self, container: &Location) -> Result<Option<volumes::VolumeSet>, VfsError> {
        let Some(path) = self.native_container(container) else {
            return Ok(None);
        };
        volumes::open(path).map_err(|error| match error {
            volumes::VolumeError::Io(error) => VfsError::from_io(container, error),
            other => invalid(container, &other.to_string()),
        })
    }

    /// The archive file `container` read as `index` was built: the parts of
    /// a split file one after the other ([`volumes::JoinedReader`]), else the
    /// file itself.
    fn archive_read(
        &self,
        container: &Location,
        index: &Index,
        cancel: &CancelToken,
    ) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        match &index.joined {
            Some(set) => Ok(Box::new(set.joined_reader())),
            None => self.container_read(container, cancel),
        }
    }

    fn container_read(
        &self,
        location: &Location,
        cancel: &CancelToken,
    ) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        if let Some(vfs) = self.routed(location) {
            return vfs.open_read_with_cancel(location, cancel);
        }
        match location {
            Location::Local(path) => Ok(Box::new(
                fs::File::open(path).map_err(|e| VfsError::from_io(location, e))?,
            )),
            Location::Archive { .. } => open_read_with_cancel(self, location, cancel),
            Location::Remote { .. } | Location::Virtual { .. } => Err(VfsError::Unsupported),
        }
    }

    /// The file system the archive file `location` is read through instead of
    /// `std::fs`: the provider of a `Remote` location, and for a `Local` one the
    /// elevation helper while the session is elevated. `None` for local files this
    /// process reads itself (and without a registry).
    pub(crate) fn routed(&self, location: &Location) -> Option<Arc<dyn Vfs>> {
        match location {
            Location::Local(_) | Location::Remote { .. } => {
                self.remote.as_ref().and_then(|remote| remote(location))
            }
            _ => None,
        }
    }

    /// The native path of the archive file `container` when this process reads it
    /// itself (a local file of a session that is not elevated).
    fn native_container<'a>(&self, container: &'a Location) -> Option<&'a Path> {
        match container {
            Location::Local(path) if self.routed(container).is_none() => Some(path),
            _ => None,
        }
    }

    /// Why an archive of `format` (one that external tools read by path) cannot be
    /// opened at `container`, which has no native path for this process.
    fn path_refusal(container: &Location, format: &dyn ArchiveFormat) -> Cow<'static, str> {
        match container {
            Location::Local(_) => Cow::Borrowed(crate::n_!(
                "Archives of this kind cannot be opened with administrator rights; copy the archive to one of your folders first"
            )),
            Location::Remote { .. } | Location::Virtual { .. } => Cow::Borrowed(crate::n_!(
                "Archives of this kind can only be opened from local folders; copy the archive to one of your folders first"
            )),
            Location::Archive { .. } => format.nested_message(),
        }
    }

    fn cached(
        &self,
        container: &Location,
        fingerprint: &Fingerprint,
    ) -> Result<Option<Arc<Index>>, VfsError> {
        let mut cache = self
            .cache
            .lock()
            .map_err(|_| VfsError::LockPoisoned("archive index cache"))?;
        let Some(pos) = cache
            .iter()
            .position(|c| c.location == *container && c.fingerprint == *fingerprint)
        else {
            return Ok(None);
        };
        let hit = cache
            .remove(pos)
            .ok_or(VfsError::ArchiveIndexInvariant(crate::n_!(
                "cache entry disappeared while locked"
            )))?;
        let index = hit.index.clone();
        cache.push_front(hit);
        Ok(Some(index))
    }

    /// The id of the plugin that reads the archive `container`, as far as that
    /// is known without looking at the file: by a kept index, else by its name.
    pub fn plugin_reading(&self, container: &Location) -> Option<String> {
        let kept = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|cached| cached.location == *container)
            .map(|cached| cached.index.format.clone());
        kept.or_else(|| self.format_for_name(&container_name(container)).cloned())?
            .plugin_id()
            .map(str::to_owned)
    }

    /// Whether the archive layer recognises the file `container` as something it
    /// can browse (an archive, a disc or disk image, a bare file system, a
    /// self-extracting archive), by its name or its content. Reads only what
    /// detection looks at, not the index. `false` is "nothing recognises it".
    ///
    /// # Errors
    ///
    /// The file cannot be read, or the cancellation was requested.
    pub fn recognises(&self, container: &Location, cancel: &CancelToken) -> Result<bool, VfsError> {
        if self.format_for_name(&container_name(container)).is_some() {
            return Ok(true);
        }
        Ok(self.detected(container, cancel)?.is_some())
    }

    /// Whether the file `container` is an e-mail message by its name and its content,
    /// wherever it is. Reads only as much as that takes.
    ///
    /// # Errors
    ///
    /// The file cannot be read, or the cancellation was requested.
    pub fn is_message(&self, container: &Location, cancel: &CancelToken) -> Result<bool, VfsError> {
        let Some(named) = MessageName::of(&container_name(container)) else {
            return Ok(false);
        };
        let mut reader = self.container_read(container, cancel)?;
        mail::names::holds_message(named, reader.as_mut(), cancel).map_err(|error| {
            if cancel.is_cancelled() {
                VfsError::Cancelled
            } else {
                VfsError::from_io(container, error)
            }
        })
    }

    /// Whether the file `container` is a mailbox in one file by its content, whatever its
    /// name ([`may_be_mailbox`] tells which names to ask for).
    ///
    /// # Errors
    ///
    /// The file cannot be read, or the cancellation was requested.
    pub fn is_mailbox(&self, container: &Location, cancel: &CancelToken) -> Result<bool, VfsError> {
        let mut reader = self.container_read(container, cancel)?;
        mailbox::holds_messages(reader.as_mut())
            .map_err(|error| cancellation_error(container, cancel, error))
    }

    /// The first format whose detection accepts the file `container`.
    fn detected(
        &self,
        container: &Location,
        cancel: &CancelToken,
    ) -> Result<Option<Arc<dyn ArchiveFormat>>, VfsError> {
        let set = self.volume_set(container)?;
        let mut reader = match &set {
            Some(set) if set.kind() == volumes::VolumeKind::Joined => {
                Box::new(set.joined_reader()) as Box<dyn ReadSeek + Send>
            }
            _ => self.container_read(container, cancel)?,
        };
        match self.detect(
            container,
            reader.as_mut(),
            set.as_ref().map(volumes::VolumeSet::kind),
            cancel,
        ) {
            Ok((mut formats, _)) => Ok(Some(formats.remove(0))),
            Err(VfsError::InvalidArchive { .. }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// The formats whose detection accepts `reader`, at least one, and the archive
    /// size. The first is the format of the archive unless it declines
    /// ([`IndexBuilder::decline`]).
    /// `volumes`: the kind of multipart set the archive is the main volume of
    /// (a split file is detected by its name without the part number).
    fn detect(
        &self,
        container: &Location,
        reader: &mut (dyn ReadSeek + Send),
        volumes: Option<volumes::VolumeKind>,
        cancel: &CancelToken,
    ) -> Result<(Vec<Arc<dyn ArchiveFormat>>, u64), VfsError> {
        let size = reader
            .seek(SeekFrom::End(0))
            .map_err(|e| VfsError::from_io(container, e))?;
        reader
            .seek(SeekFrom::Start(0))
            .map_err(|e| VfsError::from_io(container, e))?;
        let mut head = [0; HEAD_BYTES];
        let mut filled = 0;
        while filled < head.len() {
            let n = reader
                .read(&mut head[filled..])
                .map_err(|e| VfsError::from_io(container, e))?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        let mut name = container_name(container).to_ascii_lowercase();
        if volumes == Some(volumes::VolumeKind::Joined)
            && let Some((joined, _)) = name.rsplit_once('.')
        {
            name = joined.to_owned();
        }
        // The footer of fixed VHDs. Seeking to the end of a member of another
        // archive decompresses all of it: there only for names of containers
        // that need it.
        let mut tail = [0; vdisk::TAIL_BYTES];
        let mut tail_filled = 0;
        if size >= tail.len() as u64
            && (!matches!(container, Location::Archive { .. }) || vdisk::wants_tail(&name))
        {
            reader
                .seek(SeekFrom::Start(size - tail.len() as u64))
                .map_err(|e| VfsError::from_io(container, e))?;
            reader
                .read_exact(&mut tail)
                .map_err(|e| VfsError::from_io(container, e))?;
            tail_filled = tail.len();
        }
        // The Btrfs superblock signature, read as the tail is.
        let mut deep = [0; vdisk::DEEP_BYTES];
        let mut deep_filled = 0;
        if size >= vdisk::DEEP_AT + deep.len() as u64
            && (!matches!(container, Location::Archive { .. }) || vdisk::has_disk_suffix(&name))
        {
            reader
                .seek(SeekFrom::Start(vdisk::DEEP_AT))
                .map_err(|e| VfsError::from_io(container, e))?;
            reader
                .read_exact(&mut deep)
                .map_err(|e| VfsError::from_io(container, e))?;
            deep_filled = deep.len();
        }
        reader
            .seek(SeekFrom::Start(0))
            .map_err(|e| VfsError::from_io(container, e))?;
        let descriptors =
            iso::descriptor_ids(reader, size).map_err(|e| VfsError::from_io(container, e))?;
        let disc = iso::disc_kind(reader, size, &descriptors)
            .map_err(|e| VfsError::from_io(container, e))?;
        reader
            .seek(SeekFrom::Start(0))
            .map_err(|e| VfsError::from_io(container, e))?;
        let disk_size = match self.native_container(container) {
            Some(path) if volumes.is_none() => vdisk::split::probe_len(path, size),
            _ => size,
        };
        // A program with an archive after it: only local files, which are
        // read here anyway (a member of another archive would have to be
        // decompressed for it), also the first volume of a RAR set.
        let sfx = if matches!(
            volumes,
            None | Some(volumes::VolumeKind::RarParts | volumes::VolumeKind::RarOld)
        ) && self.native_container(container).is_some()
            && sfx::is_program(&head[..filled])
        {
            let found = sfx::scan(reader, size).map_err(|e| VfsError::from_io(container, e))?;
            reader
                .seek(SeekFrom::Start(0))
                .map_err(|e| VfsError::from_io(container, e))?;
            found
        } else {
            None
        };
        let message = match MessageName::of(&name) {
            Some(MessageName::InMaildir) if self.is_plugin_name(&name) => false,
            Some(named) => {
                let found = mail::names::holds_message(named, reader, cancel)
                    .map_err(|e| VfsError::from_io(container, e))?;
                reader
                    .seek(SeekFrom::Start(0))
                    .map_err(|e| VfsError::from_io(container, e))?;
                found
            }
            None => false,
        };
        let mailbox = !message
            && (mailbox::is_marked(&name) || !self.is_plugin_name(&name))
            && mailbox::is_mailbox(&head[..filled]);
        let probe = Probe {
            name: &name,
            magic: &head[..filled.min(PROBE_BYTES)],
            size,
            disk_size,
            descriptors: &descriptors,
            disc,
            head: &head[..filled],
            tail: &tail[..tail_filled],
            deep: &deep[..deep_filled],
            sfx,
            volumes,
            message,
            mailbox,
        };
        // A built-in format never declines: the ones after it are not asked.
        let mut formats = Vec::new();
        for format in self.formats.iter().filter(|format| format.detect(&probe)) {
            formats.push(format.clone());
            if !format.is_plugin() {
                break;
            }
        }
        if formats.is_empty() {
            return Err(invalid(container, crate::n_!("invalid archive format")));
        }
        Ok((formats, size))
    }

    fn index(&self, container: &Location, cancel: &CancelToken) -> Result<Arc<Index>, VfsError> {
        self.index_using(container, cancel, None)
    }

    /// The index of `container`, listing it with `password` (or the remembered one)
    /// when its names are encrypted.
    fn index_using(
        &self,
        container: &Location,
        cancel: &CancelToken,
        password: Option<&Password>,
    ) -> Result<Arc<Index>, VfsError> {
        if !self.config.enabled {
            return Err(VfsError::Unsupported);
        }
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        // An archive that changes while it is indexed (lcmd writing into a
        // disk image on another thread, or another program) is indexed again:
        // an operation takes milliseconds, so a few short waits see it done.
        let mut attempt = 1;
        let (index, fingerprint) = loop {
            let fingerprint = self.fingerprint(container)?;
            if let Some(index) = self.cached(container, &fingerprint)? {
                if cancel.is_cancelled() {
                    return Err(VfsError::Cancelled);
                }
                return Ok(index);
            }
            // A half-written archive may also fail to parse: that error
            // counts only when the archive did not change meanwhile.
            let built = self.build_index(container, cancel, password);
            if matches!(built, Err(VfsError::Cancelled)) {
                return Err(VfsError::Cancelled);
            }
            if self.fingerprint(container)? == fingerprint {
                break (built?, fingerprint);
            }
            if attempt == INDEX_ATTEMPTS {
                return Err(invalid(
                    container,
                    crate::n_!("archive changed while indexing"),
                ));
            }
            std::thread::sleep(INDEX_RETRY_WAIT * attempt);
            attempt += 1;
        };
        let index = Arc::new(index);
        let mut cache = self
            .cache
            .lock()
            .map_err(|_| VfsError::LockPoisoned("archive index cache"))?;
        cache.retain(|c| c.location != *container);
        cache.push_front(Cached {
            location: container.clone(),
            fingerprint,
            index: index.clone(),
        });
        cache.truncate(CACHE_SIZE);
        Ok(index)
    }

    /// Reads the index of `container` from the archive (no cache).
    fn build_index(
        &self,
        container: &Location,
        cancel: &CancelToken,
        password: Option<&Password>,
    ) -> Result<Index, VfsError> {
        let set = self.volume_set(container)?;
        let joined = set
            .as_ref()
            .filter(|set| set.kind() == volumes::VolumeKind::Joined)
            .map(|set| Arc::new(set.clone()));
        let mut reader: Box<dyn ReadSeek + Send> = match &joined {
            Some(set) => Box::new(set.joined_reader()),
            None => self.container_read(container, cancel)?,
        };
        let (formats, size) = self.detect(
            container,
            reader.as_mut(),
            set.as_ref().map(volumes::VolumeSet::kind),
            cancel,
        )?;
        // The compressed size of the members is that of every volume.
        let size = set.as_ref().map_or(size, volumes::VolumeSet::total_len);
        let remembered = match password {
            Some(_) => None,
            None => self.password_for(container),
        };
        let password = password.or(remembered.as_ref());
        let mut reader = Some(reader);
        let mut declined = None;
        let mut indexed = None;
        for format in formats {
            let mut builder = IndexBuilder::new(container, &self.config, size, cancel, password);
            builder.set_keys(&self.keys, &self.folder_keys, &self.certificates);
            let reader = match (reader.take(), &joined) {
                (Some(reader), _) => reader,
                (None, Some(set)) => Box::new(set.joined_reader()),
                (None, None) => self.container_read(container, cancel)?,
            };
            let path = self.native_container(container);
            let input = match format.access() {
                ArchiveAccess::Reader => ArchiveInput::Reader(reader),
                ArchiveAccess::ReaderAndPath => {
                    // The path of a split file is that of its first part.
                    ArchiveInput::ReaderAndPath(reader, path.filter(|_| joined.is_none()))
                }
                ArchiveAccess::LocalPath => {
                    drop(reader);
                    let Some(path) = path else {
                        return Err(invalid(
                            container,
                            &Self::path_refusal(container, format.as_ref()),
                        ));
                    };
                    ArchiveInput::LocalPath(path)
                }
            };
            match format.index(input, &mut builder) {
                Ok(()) => {
                    indexed = Some(builder.finish(format));
                    break;
                }
                Err(error) if builder.has_declined() => declined = Some(error),
                Err(error) => return Err(error),
            }
        }
        let mut index = match (indexed, declined) {
            (Some(index), _) => index,
            (None, Some(error)) => return Err(error),
            (None, None) => {
                return Err(invalid(container, crate::n_!("invalid archive format")));
            }
        };
        index.joined = joined;
        index.volume_check = self.check_volume(container, &index, Path::new(""), None, cancel);
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        Ok(index)
    }

    /// Where the node of `path` (inside the archive `container` with the index
    /// `index`; `location` is the location asked for, for errors) lives, going
    /// into deferred folders as far as `reach` allows. `None` only with
    /// [`Reach::Cached`], for a path inside a folder not indexed yet.
    fn resolve(
        &self,
        container: &Location,
        location: &Location,
        index: &Arc<Index>,
        path: &Path,
        reach: Reach,
        cancel: &CancelToken,
    ) -> Result<Option<Found>, VfsError> {
        // Deferred folders may hold deferred folders (an encrypted folder in
        // a partition): each is entered from the index that holds it.
        let mut holder = index.clone();
        let mut subtree: Option<Arc<Index>> = None;
        let names = |subtree: Option<&Arc<Index>>| {
            index.format.name_match(
                index.state.as_deref(),
                subtree.and_then(|subtree| subtree.state.as_deref()),
                path,
            )
        };
        for _ in 0..MAX_DEFERRED_DEPTH {
            let Some((folder, deferred)) = holder.deferred_for(path) else {
                return Ok(Some(Found {
                    holder: holder.clone(),
                    contents: holder,
                    names: names(subtree.as_ref()),
                    subtree,
                }));
            };
            let deferred = deferred.clone();
            let loaded = match reach {
                Reach::Cached => deferred.peek(),
                Reach::Inside if folder == path => None,
                Reach::Inside | Reach::Contents => Some(
                    self.load_deferred(container, location, &holder, folder, &deferred, cancel)?,
                ),
            };
            match loaded {
                // The folder itself is in the index holding it, its contents
                // in its own.
                Some(inner) if folder == path => {
                    return Ok(Some(Found {
                        holder,
                        contents: inner.clone(),
                        names: names(Some(&inner)),
                        subtree: Some(inner),
                    }));
                }
                Some(inner) => {
                    holder = inner.clone();
                    subtree = Some(inner);
                }
                None if folder == path => {
                    return Ok(Some(Found {
                        holder: holder.clone(),
                        contents: holder,
                        names: names(subtree.as_ref()),
                        subtree,
                    }));
                }
                None => return Ok(None),
            }
        }
        Err(invalid(
            location,
            crate::n_!("archive folders are nested too deeply"),
        ))
    }

    /// `path` with the links of the archive in it followed
    /// ([`Index::followed`]), indexing the deferred folders on the way (the
    /// volume the path is in, an encrypted folder a link leads into).
    fn follow_links(
        &self,
        container: &Location,
        location: &Location,
        index: &Arc<Index>,
        path: &Path,
        follow_last: bool,
        cancel: &CancelToken,
    ) -> Result<PathBuf, VfsError> {
        for _ in 0..MAX_LINK_HOPS {
            match index.follow(path, follow_last) {
                Ok(followed) => return Ok(followed.unwrap_or_else(|| path.to_path_buf())),
                Err(NotIndexed(folder)) => {
                    self.resolve(container, location, index, &folder, Reach::Contents, cancel)?;
                }
            }
        }
        Ok(path.to_path_buf())
    }

    /// The index of the deferred folder `folder` of `index`, built on first use
    /// (once: other callers wait for it), with the folder's remembered password
    /// (an encrypted partition) if any.
    fn load_deferred(
        &self,
        container: &Location,
        location: &Location,
        index: &Index,
        folder: &Path,
        deferred: &Deferred,
        cancel: &CancelToken,
    ) -> Result<Arc<Index>, VfsError> {
        let password = self.password_for(&member_location(container, folder));
        self.load_deferred_with(
            container,
            location,
            index,
            folder,
            deferred,
            cancel,
            password.as_ref(),
        )
    }

    /// [`ArchiveVfs::load_deferred`] with `password`.
    #[allow(clippy::too_many_arguments)]
    fn load_deferred_with(
        &self,
        container: &Location,
        location: &Location,
        index: &Index,
        folder: &Path,
        deferred: &Deferred,
        cancel: &CancelToken,
        password: Option<&Password>,
    ) -> Result<Arc<Index>, VfsError> {
        let mut loaded = deferred
            .loaded
            .lock()
            .map_err(|_| VfsError::LockPoisoned("archive folder index"))?;
        if let Some(result) = &*loaded {
            return result
                .clone()
                .map_err(|(reason, diagnosis)| invalid_with(location, &reason, diagnosis));
        }
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        let fingerprint = self.fingerprint(container)?;
        let format = index.format.clone();
        let mut builder = IndexBuilder::subtree(
            container,
            &self.config,
            index.archive_size,
            cancel,
            folder,
            password,
        )?;
        builder.set_keys(&self.keys, &self.folder_keys, &self.certificates);
        builder.set_root_state(index.root_state.clone().or_else(|| index.state.clone()));
        let state = index.state.as_deref();
        let path = self.native_container(container);
        let input = match format.access() {
            ArchiveAccess::Reader => {
                ArchiveInput::Reader(self.archive_read(container, index, cancel)?)
            }
            ArchiveAccess::ReaderAndPath => ArchiveInput::ReaderAndPath(
                self.archive_read(container, index, cancel)?,
                path.filter(|_| index.joined.is_none()),
            ),
            ArchiveAccess::LocalPath => {
                let Some(path) = path else {
                    return Err(invalid(
                        container,
                        &Self::path_refusal(container, format.as_ref()),
                    ));
                };
                ArchiveInput::LocalPath(path)
            }
        };
        let result = format.index_deferred(input, deferred.key, state, &mut builder);
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        if self.fingerprint(container)? != fingerprint {
            return Err(invalid(
                container,
                crate::n_!("archive changed while indexing"),
            ));
        }
        match result {
            Ok(()) => {
                let mut subtree = builder.finish(format);
                // A folder that can be changed in place (a partition of a disk
                // image) is checked like an archive's root.
                subtree.volume_check =
                    self.check_volume(container, index, folder, subtree.state.as_ref(), cancel);
                let subtree = Arc::new(subtree);
                deferred.keep(&mut loaded, Some(Ok(subtree.clone())));
                Ok(subtree)
            }
            Err(VfsError::InvalidArchive {
                reason, diagnosis, ..
            }) => {
                let reason: Arc<str> = Arc::from(reason);
                deferred.keep(&mut loaded, Some(Err((reason.clone(), diagnosis.clone()))));
                Err(invalid_with(location, &reason, diagnosis))
            }
            Err(error) => Err(error),
        }
    }

    /// The format of the archive `container`, without indexing it: the cached index's
    /// format, else detection from the first bytes of a local archive, else (an archive
    /// inside another one, which would have to be decompressed) from the name alone.
    fn format_of(&self, container: &Location) -> Option<Arc<dyn ArchiveFormat>> {
        if let Ok(fingerprint) = self.fingerprint(container)
            && let Ok(Some(index)) = self.cached(container, &fingerprint)
        {
            return Some(index.format.clone());
        }
        if let Some(path) = self.native_container(container)
            && let Ok(mut file) = fs::File::open(path)
        {
            // The first part of a split file is enough to tell its format.
            let volumes = volumes::is_set_member(path)
                .then(|| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .and_then(volumes::volume_kind)
                })
                .flatten();
            if let Ok((mut formats, _)) =
                self.detect(container, &mut file, volumes, &CancelToken::default())
            {
                return Some(formats.remove(0));
            }
        }
        self.format_for_name(&container_name(container)).cloned()
    }
}

/// The info of an archive of `format`: read-only by format, `READ` only (members
/// cannot seek cheaply: seeking back re-reads the member, so no `SEEK`).
pub fn format_info(format: &dyn ArchiveFormat) -> FsInfo {
    FsInfo {
        kind: format.kind(),
        label: format.label(),
        caps: VfsCaps::READ,
        traits: format.traits(),
        properties: format.properties(),
        read_only: Some(ReadOnlyReason::Format),
    }
}

fn unknown_archive_info() -> FsInfo {
    FsInfo {
        kind: FsKind::from_static("archive"),
        label: Cow::Borrowed(n_!("Archive")),
        caps: VfsCaps::READ,
        traits: archive_traits(PermissionModel::None, Duration::from_secs(1)),
        properties: property::standard_subset(&[]),
        read_only: Some(ReadOnlyReason::Format),
    }
}

pub(crate) fn container_name(location: &Location) -> String {
    match location {
        Location::Local(p) => p.file_name(),
        Location::Archive { inner, .. } => inner.0.file_name(),
        // The last segment of the URI path, unescaped.
        Location::Remote { uri } => {
            let path = uri.split(['?', '#']).next().unwrap_or_default();
            return path
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .map(crate::location::percent_decode)
                .unwrap_or_default();
        }
        Location::Virtual { .. } => None,
    }
    .unwrap_or_default()
    .to_string_lossy()
    .into_owned()
}

fn cancellation_error(location: &Location, cancel: &CancelToken, error: io::Error) -> VfsError {
    if cancel.is_cancelled() {
        VfsError::Cancelled
    } else if let Some(password) = PasswordError::of_io(&error) {
        VfsError::Password(password.clone())
    } else if error.kind() == io::ErrorKind::InvalidData {
        invalid(location, &error.to_string())
    } else {
        VfsError::from_io(location, error)
    }
}

pub(crate) fn invalid(location: &Location, message: &str) -> VfsError {
    VfsError::InvalidArchive {
        location: location.to_string(),
        reason: crate::i18n::gettext(message),
        diagnosis: None,
    }
}

/// [`invalid`] with the detailed diagnosis of a volume or image.
pub(crate) fn invalid_with(
    location: &Location,
    message: &str,
    diagnosis: Option<Arc<vdisk::VolumeDiagnosis>>,
) -> VfsError {
    VfsError::InvalidArchive {
        location: location.to_string(),
        reason: crate::i18n::gettext(message),
        diagnosis,
    }
}

fn member_location(container: &Location, path: &Path) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(path.to_path_buf()),
    }
}

/// The entry of the member `node` at `path`. Members of archives that cannot
/// be changed are read-only; those of archives changed in place (`writable`)
/// only when their read-only attribute is set.
/// The entry of `node`, shown at `shown` (its path as stored, or one through a
/// link of the archive); `link`: for a link, whether it is broken and whether
/// it leads to a folder ([`Index::link_state`]).
fn entry(
    container: &Location,
    shown: &Path,
    node: &Node,
    link: Option<(bool, bool)>,
    writable: bool,
) -> Entry {
    let name = shown.file_name().unwrap_or_default().to_os_string();
    let member = &node.member;
    Entry {
        name: name.clone(),
        location: member_location(container, shown),
        kind: if member.is_dir {
            EntryKind::Dir
        } else if let Some(target) = &member.link_target {
            // Followed only inside the archive ([`Index::follow`]): a link
            // that would leave the archive, loops or whose target is unknown
            // or missing is reported as broken.
            let (broken, to_dir) = link.unwrap_or((true, false));
            EntryKind::Symlink {
                target: target.as_ref().into(),
                broken,
                to_dir,
            }
        } else if member.special.is_some() {
            EntryKind::Special
        } else {
            EntryKind::File
        },
        size: Some(member.size),
        modified: member.modified,
        created: member.created,
        // `unix_mode`/`uid`/`gid` stay unset: copying out of an archive must not apply
        // permission bits from untrusted data. They are reported as properties.
        attrs: Attrs {
            readonly: !writable
                || member
                    .attributes
                    .is_some_and(|attributes| attributes & win_attr::READONLY != 0),
            hidden: name.to_string_lossy().starts_with('.')
                || member
                    .attributes
                    .is_some_and(|attributes| attributes & win_attr::HIDDEN != 0),
            windows_flags: member.attributes.unwrap_or(0),
            ..Attrs::default()
        },
        content_type: None,
        extra: member.properties(),
    }
}

impl Vfs for ArchiveVfs {
    /// Reading, and the changes of archives that can be changed in place
    /// ([`writable::WRITE_CAPS`]).
    fn capabilities(&self) -> VfsCaps {
        VfsCaps::READ | writable::WRITE_CAPS
    }
    /// The info of the archive's format ([`format_info`]); a generic `archive` info
    /// for locations whose format is unknown. Archives of a format that can be
    /// changed in place get the write capabilities, or the reason why this one
    /// cannot be changed ([`writable`]).
    fn info(&self, location: &Location) -> FsInfo {
        let Location::Archive { container, inner } = location else {
            return unknown_archive_info();
        };
        if let Ok(fingerprint) = self.fingerprint(container)
            && let Ok(Some(index)) = self.cached(container, &fingerprint)
        {
            let mut info = format_info(index.format.as_ref());
            if let Some(traits) = index.format.traits_at(index.state.as_deref(), &inner.0) {
                info.traits = traits;
            }
            self.apply_write_status(&mut info, container, &index, &inner.0);
            return info;
        }
        self.format_of(container)
            .map_or_else(unknown_archive_info, |format| {
                let mut info = format_info(format.as_ref());
                if format.writable_at(None, &inner.0) {
                    // Whether it may be changed depends on its volume, checked
                    // when it is indexed: index it now (only formats that can
                    // be changed in place pay for this).
                    if let Ok(index) = self.index(container, &CancelToken::default()) {
                        if let Some(traits) =
                            index.format.traits_at(index.state.as_deref(), &inner.0)
                        {
                            info.traits = traits;
                        }
                        self.apply_write_status(&mut info, container, &index, &inner.0);
                    }
                } else if format
                    .rewriter()
                    .is_some_and(|rewriter| rewriter.writing().changes())
                    && self.native_container(container).is_some()
                {
                    // Listing it may take long. A change looks again.
                    info.caps |= format.write_caps();
                    info.read_only = None;
                }
                info
            })
    }
    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        let Location::Archive { container, inner } = location else {
            return Err(VfsError::Unsupported);
        };
        let shown = lookup_path(&inner.0, location)?;
        let index = self.index(container, cancel)?;
        // A link to a folder of the archive lists that folder.
        let path = self.follow_links(container, location, &index, &shown, true, cancel)?;
        let through_link = path != shown;
        let found = self
            .resolve(container, location, &index, &path, Reach::Contents, cancel)?
            .ok_or_else(|| VfsError::NotFound(location.to_string()))?;
        let (path, node) = found
            .find(&path)
            .ok_or_else(|| VfsError::NotFound(location.to_string()))?;
        if !node.member.is_dir {
            return Err(invalid(location, crate::n_!("not a folder")));
        }
        if let Some(partition) = &node.member.partition
            && let Some(reason) = &partition.unreadable
        {
            return Err(invalid_with(location, reason, partition.diagnosis.clone()));
        }
        let contents = &found.contents;
        let writable = self.members_writable(container, &index, &path);
        let children = &contents
            .nodes
            .get(&path)
            .ok_or_else(|| VfsError::NotFound(location.to_string()))?
            .children;
        let mut states = HashMap::new();
        for chunk in children.chunks(500) {
            if cancel.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            let mut entries = Vec::with_capacity(chunk.len());
            for stored in chunk {
                // A link may take thousands of lookups.
                if cancel.is_cancelled() {
                    return Err(VfsError::Cancelled);
                }
                let (Some(node), Some(name)) = (contents.nodes.get(stored), stored.file_name())
                else {
                    continue;
                };
                // Links of one folder with the same target lead to the same place.
                let link = node.member.link_target.as_ref().map(|target| {
                    *states
                        .entry(target.clone())
                        .or_insert_with(|| index.link_state(stored))
                });
                let child = if through_link {
                    shown.join(name)
                } else {
                    stored.clone()
                };
                entries.push(entry(container, &child, node, link, writable));
            }
            sink(entries);
        }
        Ok(())
    }
    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        self.stat_with_cancel(location, &CancelToken::default())
    }
    fn stat_with_cancel(
        &self,
        location: &Location,
        cancel: &CancelToken,
    ) -> Result<Entry, VfsError> {
        let Location::Archive { container, inner } = location else {
            return Err(VfsError::Unsupported);
        };
        let shown = lookup_path(&inner.0, location)?;
        let index = self.index(container, cancel)?;
        // Links of the archive on the way are followed, not the last one.
        let path = self.follow_links(container, location, &index, &shown, false, cancel)?;
        let through_link = path != shown;
        let found = self
            .resolve(container, location, &index, &path, Reach::Inside, cancel)?
            .ok_or_else(|| VfsError::NotFound(location.to_string()))?;
        // As stored: "big.bin" is `BIG.BIN` on a file system that ignores case.
        let (path, node) = found
            .find(&path)
            .ok_or_else(|| VfsError::NotFound(location.to_string()))?;
        let writable = self.members_writable(container, &index, &path);
        let shown = if through_link { &shown } else { &path };
        let link = node
            .member
            .link_target
            .is_some()
            .then(|| index.link_state(&path));
        Ok(entry(container, shown, node, link, writable))
    }
    fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        open_read_with_cancel(self, location, &CancelToken::default())
    }
    fn open_read_with_cancel(
        &self,
        location: &Location,
        cancel: &CancelToken,
    ) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        open_read_with_cancel(self, location, cancel)
    }
    /// Archives that can be changed in place ([`writable`]): the data is kept in
    /// a temporary spool and stored by `flush` (errors reported there); a writer
    /// dropped without a successful flush changes nothing. Others are refused.
    fn open_write(
        &self,
        location: &Location,
        _: WriteOpts,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        self.open_member_writer(location)
    }
    /// Archives that can be changed in place ([`writable`]); others are
    /// unsupported.
    fn set_modified(&self, location: &Location, modified: SystemTime) -> Result<(), VfsError> {
        self.set_member_modified(location, modified)
    }
    fn create_file(&self, location: &Location) -> Result<(), VfsError> {
        self.create_member_file(location)
    }
    fn create_dir(&self, location: &Location) -> Result<(), VfsError> {
        self.create_member_dir(location)
    }
    fn remove(&self, location: &Location, recursive: bool) -> Result<(), VfsError> {
        self.remove_member(location, recursive)
    }
    /// Renames or moves within one archive that can be changed in place;
    /// [`VfsError::Unsupported`] across archives or out of one (jobs copy and
    /// delete then).
    fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        self.rename_member(from, to)
    }
}

/// RAR archives get an explicit read-only message; other archives keep the generic refusal.
fn write_refusal(location: &Location) -> VfsError {
    if let Location::Archive { container, .. } = location
        && let Location::Local(path) = container.as_ref()
        && rar::is_rar_file(path)
    {
        return invalid(location, rar::READ_ONLY_MESSAGE);
    }
    VfsError::Unsupported
}

/// A file system error as an I/O error, keeping a [`PasswordError`] recognisable.
fn vfs_to_io(error: VfsError) -> io::Error {
    match error {
        VfsError::Password(password) => password.into_io(),
        error => io::Error::other(error),
    }
}

fn read_cancelled() -> io::Error {
    io::Error::other(crate::i18n::gettext("archive read cancelled"))
}

fn changed_during_read() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        crate::i18n::gettext("archive changed during read"),
    )
}

fn open_read_with_cancel(
    vfs: &ArchiveVfs,
    location: &Location,
    cancel: &CancelToken,
) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
    open_member_reader(vfs, location, cancel, None)
}

/// Opens the member `location`, decrypting it with `password` (else the remembered
/// password of its archive) when it is encrypted.
fn open_member_reader(
    vfs: &ArchiveVfs,
    location: &Location,
    cancel: &CancelToken,
    password: Option<Password>,
) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
    let Location::Archive { container, inner } = location else {
        return Err(VfsError::Unsupported);
    };
    let path = lookup_path(&inner.0, location)?;
    let index = vfs.index(container, cancel)?;
    // A link to a file of the archive opens that file.
    let path = vfs.follow_links(container, location, &index, &path, true, cancel)?;
    let found = vfs
        .resolve(container, location, &index, &path, Reach::Inside, cancel)?
        .ok_or_else(|| VfsError::NotFound(location.to_string()))?;
    let node = found
        .node(&path)
        .ok_or_else(|| VfsError::NotFound(location.to_string()))?;
    if node.member.is_dir {
        return Err(invalid(location, crate::n_!("not a regular file")));
    }
    if node.member.link_target.is_some() {
        return Err(invalid(
            location,
            crate::n_!("links inside archives are not followed"),
        ));
    }
    if node.member.special.is_some() {
        return Err(invalid(
            location,
            crate::n_!("special files inside archives are not read"),
        ));
    }
    let format = index.format.clone();
    let encrypted = node.member.encrypted == Some(true);
    if encrypted && let Some(message) = format.encrypted_message(index.state.as_deref()) {
        return Err(invalid(location, &message));
    }
    let password = if encrypted || index.needs_password {
        match password.or_else(|| vfs.password_for(container)) {
            Some(password) => Some(password),
            None if encrypted => {
                return Err(VfsError::Password(PasswordError::required(container)));
            }
            None => None,
        }
    } else {
        None
    };
    let member = node.member.clone();
    let size = member.size;
    let expected_crc = member.crc32;
    let state = index.state.clone();
    let subtree_state = found
        .subtree
        .as_ref()
        .and_then(|subtree| subtree.state.clone());
    let fingerprint = vfs.fingerprint(container)?;
    let factory_vfs = vfs.clone();
    let container = (**container).clone();
    let validate_vfs = vfs.clone();
    let validate_container = container.clone();
    let validate_fingerprint = fingerprint.clone();
    let validate_cancel = cancel.clone();
    let validate = move || -> io::Result<()> {
        if validate_cancel.is_cancelled() {
            return Err(read_cancelled());
        }
        if validate_vfs
            .fingerprint(&validate_container)
            .map_err(io::Error::other)?
            != validate_fingerprint
        {
            return Err(changed_during_read());
        }
        Ok(())
    };
    let factory_cancel = cancel.clone();
    let archive = container.clone();
    let decrypting = password.is_some();
    let factory_archive = archive.clone();
    let factory_path = path.clone();
    let joined = index.joined.clone();
    let crc_message = format.blamed(crate::i18n::gettext("archive member CRC mismatch"));
    let factory = move || -> io::Result<Box<dyn Read + Send>> {
        if factory_cancel.is_cancelled() {
            return Err(read_cancelled());
        }
        if factory_vfs
            .fingerprint(&container)
            .map_err(io::Error::other)?
            != fingerprint
        {
            return Err(changed_during_read());
        }
        let context = OpenContext {
            cancel: &factory_cancel,
            state: state.as_deref(),
            subtree_state: subtree_state.as_deref(),
            archive: &factory_archive,
            inner: &factory_path,
            password: password.as_ref(),
        };
        match format.access() {
            ArchiveAccess::LocalPath => {
                let Some(path) = factory_vfs.native_container(&container) else {
                    return Err(io::Error::other(crate::i18n::gettext(
                        &ArchiveVfs::path_refusal(&container, format.as_ref()),
                    )));
                };
                format.open_member(ArchiveInput::LocalPath(path), &member, &context)
            }
            access @ (ArchiveAccess::Reader | ArchiveAccess::ReaderAndPath) => {
                let reader: Box<dyn ReadSeek + Send> = match &joined {
                    Some(set) => Box::new(set.joined_reader()),
                    None => factory_vfs
                        .container_read(&container, &factory_cancel)
                        .map_err(vfs_to_io)?,
                };
                let input = if access == ArchiveAccess::Reader {
                    ArchiveInput::Reader(reader)
                } else {
                    let path = factory_vfs
                        .native_container(&container)
                        .filter(|_| joined.is_none());
                    ArchiveInput::ReaderAndPath(reader, path)
                };
                format.open_member(input, &member, &context)
            }
        }
    };
    let stream = factory()
        .map_err(|e| password_stream_error(&archive, decrypting, e))
        .map_err(|e| cancellation_error(location, cancel, e))?;
    Ok(Box::new(MemberReader {
        factory: Box::new(factory),
        stream,
        position: 0,
        size,
        expected_crc,
        crc: crc32fast::Hasher::new(),
        crc_message,
        validate: Box::new(validate),
        cancel: cancel.clone(),
        archive,
        decrypting,
    }))
}

/// What an error of a member stream means for the password: a tool that refused
/// the password (or asked for one), and while decrypting any data error (a
/// failed decoder, a short stream, a failed authentication code), is a wrong
/// password (a missing one when none was given).
fn password_stream_error(archive: &Location, decrypting: bool, error: io::Error) -> io::Error {
    if PasswordError::of_io(&error).is_some() {
        return error;
    }
    let refused = error.get_ref().is_some_and(
        <dyn std::error::Error + std::marker::Send + std::marker::Sync + 'static>::is::<
            tool::PasswordRefused,
        >,
    );
    if refused
        || (decrypting
            && matches!(
                error.kind(),
                io::ErrorKind::InvalidData
                    | io::ErrorKind::InvalidInput
                    | io::ErrorKind::UnexpectedEof
            ))
    {
        PasswordError {
            archive: archive.clone(),
            wrong: decrypting,
        }
        .into_io()
    } else {
        error
    }
}

/// Exactly `size` bytes of one member: short streams are errors, the CRC is checked
/// at the end, the archive must not change while reading, and seeking back re-opens
/// the member. While decrypting, a failed CRC or data error is a wrong password
/// ([`password_stream_error`]), reported instead of the last bytes.
struct MemberReader {
    factory: Box<dyn Fn() -> io::Result<Box<dyn Read + Send>> + Send>,
    stream: Box<dyn Read + Send>,
    position: u64,
    size: u64,
    expected_crc: Option<u32>,
    crc: crc32fast::Hasher,
    /// What a wrong CRC is reported as.
    crc_message: String,
    validate: Box<dyn Fn() -> io::Result<()> + Send>,
    cancel: CancelToken,
    /// The archive holding the member (for password errors).
    archive: Location,
    /// The member is read with a password.
    decrypting: bool,
}
impl MemberReader {
    fn check_crc(&self) -> io::Result<()> {
        if self.position == self.size
            && self
                .expected_crc
                .is_some_and(|expected| self.crc.clone().finalize() != expected)
        {
            return Err(password_stream_error(
                &self.archive,
                self.decrypting,
                io::Error::new(io::ErrorKind::InvalidData, self.crc_message.clone()),
            ));
        }
        Ok(())
    }

    fn stream_error(&self, error: io::Error) -> io::Error {
        password_stream_error(&self.archive, self.decrypting, error)
    }
}
impl Read for MemberReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.is_cancelled() {
            return Err(read_cancelled());
        }
        (self.validate)()?;
        self.check_crc()?;
        if buf.is_empty() || self.position >= self.size {
            return Ok(0);
        }
        let len = buf
            .len()
            .min(usize::try_from(self.size - self.position).unwrap_or(usize::MAX));
        let n = self
            .stream
            .read(&mut buf[..len])
            .map_err(|error| self.stream_error(error))?;
        if n == 0 {
            return Err(self.stream_error(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated archive member",
            )));
        }
        self.position += n as u64;
        self.crc.update(&buf[..n]);
        self.check_crc()?;
        Ok(n)
    }
}
impl Seek for MemberReader {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        if self.cancel.is_cancelled() {
            return Err(read_cancelled());
        }
        let target = match from {
            SeekFrom::Start(n) => i128::from(n),
            SeekFrom::Current(n) => i128::from(self.position) + i128::from(n),
            SeekFrom::End(n) => i128::from(self.size) + i128::from(n),
        };
        let target = u64::try_from(target)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid seek"))?;
        if target < self.position {
            self.stream = (self.factory)().map_err(|error| self.stream_error(error))?;
            self.position = 0;
            self.crc = crc32fast::Hasher::new();
        }

        let mut skip = target.min(self.size) - self.position.min(self.size);
        let mut buffer = vec![0; 65536];
        while skip > 0 {
            let len = usize::try_from(skip)
                .unwrap_or(buffer.len())
                .min(buffer.len());
            let n = self.read(&mut buffer[..len])?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated archive member",
                ));
            }
            skip -= n as u64;
        }
        self.position = target;
        Ok(target)
    }
}

#[cfg(test)]
mod browse_limits_tests;
#[cfg(test)]
mod link_tests;
/// Makes the `SquashFS` images of the unit tests.
#[cfg(test)]
#[path = "../../tests/support/squashfs_builder.rs"]
pub(crate) mod squashfs_builder;

#[cfg(test)]
mod tests;

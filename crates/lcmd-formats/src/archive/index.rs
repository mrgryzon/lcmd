//! The in-memory index of one archive and the builder formats fill it with.
//!
//! Every check that protects against hostile archives while indexing lives here, so a
//! format cannot forget one: member names go through [`safe_path`], sizes through the
//! compression ratio limit and the optional size caps of [`ArchivesConfig`], and the
//! tree is bounded by `max_entries`. Formats only add the checks specific to their
//! container (method support, header consistency); links and special files are
//! listed, never read.
use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use crate::config::ArchivesConfig;
use crate::i18n::{Fill, gettext};
use crate::location::{ArchivePath, Location};
use crate::property::{Properties, PropertyKey, PropertyValue, keys as standard_keys};
use crate::vfs::CancelToken;
use crate::{Password, PasswordError, VfsError};

use super::member_names::{MemberNames, NameReport, Placed, PlacedTree, display_raw};
use super::vdisk::crypt::KeyCache;
use super::vdisk::crypt::efs::Certificates;
use super::vdisk::crypt::fscrypt::FolderKeys;
use super::{ArchiveFormat, container_name, invalid, keys};

/// Owner metadata of a member. Interned per archive by [`IndexBuilder::owner`]: most
/// archives have a handful of distinct owners, so members share one allocation.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Owner {
    pub uid: Option<u64>,
    pub gid: Option<u64>,
    pub user: Option<Arc<str>>,
    pub group: Option<Arc<str>>,
}

/// What the index keeps about one member: how to read it (format-defined fields) and
/// the metadata its entry reports. Build one with [`Member::file`] or
/// [`Member::directory`] and struct update syntax.
///
/// Members are stored for every entry of an archive (up to `max_entries`, a million by
/// default), so keep additions small; shared text goes through
/// [`IndexBuilder::intern`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Member {
    pub is_dir: bool,
    /// Uncompressed size. Bounds every read of the member.
    pub size: u64,
    pub modified: Option<SystemTime>,
    /// Creation (birth) time (`created`). Reported only, never applied when
    /// copying out (Unpack of disk images applies it on Windows).
    pub created: Option<SystemTime>,
    /// Last access time (`accessed`).
    pub accessed: Option<SystemTime>,
    /// Last change of the inode or MFT record (`unix.ctime`). Reported only.
    pub changed: Option<SystemTime>,
    /// A device, FIFO or socket the file system lists (`archive.special`): the
    /// entry is a special file, never read, copied or created.
    pub special: Option<SpecialFile>,
    /// The name a TAR hard link member stands for, as stored: display only
    /// (the "Hard link to ..." text of `archive.special`), never resolved,
    /// looked up or read. `None` when unknown or unusable.
    pub hard_link_target: Option<Arc<str>>,
    /// Format-defined position of the data (ZIP: offset of the data in the container;
    /// TAR: offset in the decompressed stream; disk images: the file system's
    /// reference to the file, such as its first cluster or inode number; archives
    /// an external tool reads: the place in its listing).
    pub offset: u64,
    /// A second format-defined value, for references that need more than
    /// [`Member::offset`] (disk images: the second half of a file system's
    /// 128-bit file reference).
    pub aux: u64,
    /// Bytes the member occupies in the container (`archive.compressed_size`).
    pub stored_size: Option<u64>,
    /// Compression method name (`archive.method`), e.g. `deflate`, `stored`.
    pub method: Option<Arc<str>>,
    /// CRC-32 of the uncompressed data (`archive.crc32`). When set, reads that reach
    /// the end of the member verify it.
    pub crc32: Option<u32>,
    /// `Some` when the format knows whether the member is encrypted
    /// (`archive.encrypted`). Encrypted members are read with the archive's password
    /// ([`super::OpenContext::password`]).
    pub encrypted: Option<bool>,
    /// The member name exactly as the format or tool reported it, for formats that
    /// address members by name (external tools). Not always UTF-8: 7-Zip for Linux
    /// lists the stored bytes of a RAR member name in a DOS code page, and the member
    /// is selected by them while it is shown under the decoded name.
    pub raw_name: Option<Arc<[u8]>>,
    /// Unix file type and permission bits (`unix.mode`). Reported only; never applied
    /// to extracted or copied files by the archive browser.
    pub mode: Option<u32>,
    /// `unix.uid`, `unix.gid`, `archive.user`, `archive.group`.
    pub owner: Option<Arc<Owner>>,
    /// Per-member comment (`archive.comment`).
    pub comment: Option<Arc<str>>,
    /// The target of a symbolic link member, as stored. The index follows links
    /// among its members only ([`Index::follow`]), formats never do; those that
    /// set it check nothing about the target (the entry reports a target that
    /// cannot be followed as broken). Empty when
    /// the target is unknown or unusable ([`IndexBuilder::link_target`]); such a
    /// link is reported as broken too.
    pub link_target: Option<Arc<str>>,
    /// FAT attribute bits (read-only, hidden, system, directory, archive), reported
    /// as the `win.*` properties and the hidden flag; never applied when copying out.
    pub attributes: Option<u32>,
    /// The partition a folder of a disk image stands for (`archive.partition_*`,
    /// `archive.file_system`).
    pub partition: Option<Arc<PartitionMember>>,
    /// What a reparse point other than a link makes of a file of an NTFS
    /// volume (`archive.reparse_point`), translated. Reported only.
    pub reparse: Option<Arc<str>>,
    /// The name stored in the archive (`archive.stored_name`, bytes that are
    /// not UTF-8 as `\xNN`), set by the index when the member is shown under
    /// another name ([`super::member_names`]) or its name is not UTF-8, or by
    /// the format when it decoded the name from a code page (ZIP).
    pub stored_name: Option<Arc<str>>,
}

/// The longest link target an index keeps ([`IndexBuilder::link_target`]),
/// the `PATH_MAX` of Linux; ZIP indexing reads no more of a link's data.
pub const MAX_LINK_TARGET_BYTES: usize = 4096;

/// The number of a device file: its major and minor numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DeviceNumber {
    pub major: u32,
    pub minor: u32,
}

/// The kind of a special file of a file system: it holds no data and is
/// listed, never read or created.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SpecialFile {
    /// A character device, with its number when the file system gives it.
    CharDevice(Option<DeviceNumber>),
    /// A block device, with its number when the file system gives it.
    BlockDevice(Option<DeviceNumber>),
    Fifo,
    Socket,
    /// A hard link of an archive (TAR): listed, never resolved to the member
    /// it names, so a read can never reach another member's data.
    HardLink,
    /// An entry of a type the reader does not know (a TAR entry type other
    /// than a file, folder, link, device or FIFO): listed, never read.
    Other,
}

impl SpecialFile {
    /// The special file a Unix file type (`mode & 0o170000`) stands for, with
    /// the device number `device` for devices; `None` for files, folders and
    /// links.
    pub fn from_mode(mode: u32, device: Option<DeviceNumber>) -> Option<Self> {
        match mode & 0o170_000 {
            0o020_000 => Some(Self::CharDevice(device)),
            0o060_000 => Some(Self::BlockDevice(device)),
            0o010_000 => Some(Self::Fifo),
            0o140_000 => Some(Self::Socket),
            _ => None,
        }
    }

    /// How the properties show it (translated), e.g. "Character device 1:3".
    pub fn text(self) -> String {
        let device = |text: String, number: Option<DeviceNumber>| match number {
            Some(number) => text.fill(&[
                ("major", &number.major.to_string()),
                ("minor", &number.minor.to_string()),
            ]),
            None => text,
        };
        match self {
            Self::CharDevice(Some(number)) => device(
                // Translators: a special file; {major} and {minor} are its device numbers.
                gettext("Character device {major}:{minor}"),
                Some(number),
            ),
            // Translators: a special file whose device numbers are not known.
            Self::CharDevice(None) => gettext("Character device"),
            Self::BlockDevice(Some(number)) => device(
                // Translators: a special file; {major} and {minor} are its device numbers.
                gettext("Block device {major}:{minor}"),
                Some(number),
            ),
            // Translators: a special file whose device numbers are not known.
            Self::BlockDevice(None) => gettext("Block device"),
            // Translators: a special file (a named pipe).
            Self::Fifo => gettext("FIFO (named pipe)"),
            // Translators: a special file (a Unix domain socket).
            Self::Socket => gettext("Socket"),
            // Translators: an archive entry that is a hard link to another
            // member; it is listed but cannot be opened or copied.
            Self::HardLink => gettext("Hard link"),
            // Translators: an archive entry of a type lcmd does not know; it is
            // listed but cannot be opened or copied.
            Self::Other => gettext("Unknown entry type"),
        }
    }
}

/// What the folder of a partition of a disk image reports.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PartitionMember {
    /// The partition type (`archive.partition_type`), e.g. "FAT32 (0x0C)".
    pub type_text: Option<Arc<str>>,
    /// The file system found in it (`archive.file_system`).
    pub file_system: Arc<str>,
    /// Byte offset and length on the disk (`archive.partition_start`,
    /// `archive.partition_size`).
    pub start: u64,
    pub size: u64,
    /// Why the folder cannot be listed (a file system that cannot be read);
    /// listing it fails with this reason.
    pub unreadable: Option<Arc<str>>,
    /// The details of `unreadable`: what is known of the file system and what
    /// blocks it.
    pub diagnosis: Option<Arc<super::vdisk::VolumeDiagnosis>>,
}

impl Member {
    /// A regular file of `size` bytes.
    pub fn file(size: u64) -> Self {
        Self {
            size,
            ..Self::default()
        }
    }

    /// A directory.
    pub fn directory() -> Self {
        Self {
            is_dir: true,
            ..Self::default()
        }
    }

    /// The extra properties of this member's entry, built when the entry is created
    /// (listing a directory), not stored in the index.
    pub(super) fn properties(&self) -> Properties {
        let text = |key: &'static str, value: &Option<Arc<str>>| {
            value.as_ref().map(|value| {
                (
                    PropertyKey::from_static(key),
                    PropertyValue::Text(value.clone()),
                )
            })
        };
        let owner = self.owner.as_deref();
        let partition = self.partition.as_deref();
        let pairs = [
            self.accessed
                .map(|time| (standard_keys::ACCESSED.into(), PropertyValue::Time(time))),
            self.special.map(|special| {
                let text = match (special, self.hard_link_target.as_deref()) {
                    (SpecialFile::HardLink, Some(target)) if !target.is_empty() => {
                        // Translators: an archive entry that is a hard link to the
                        // member {target}; it is listed but cannot be opened or copied.
                        gettext("Hard link to {target}").fill(&[("target", &target)])
                    }
                    _ => special.text(),
                };
                (keys::SPECIAL.into(), PropertyValue::Text(Arc::from(text)))
            }),
            partition.map(|partition| {
                (
                    keys::FILE_SYSTEM.into(),
                    PropertyValue::Text(partition.file_system.clone()),
                )
            }),
            partition.map(|partition| {
                (
                    keys::PARTITION_SIZE.into(),
                    PropertyValue::Size(partition.size),
                )
            }),
            partition.map(|partition| {
                (
                    keys::PARTITION_START.into(),
                    PropertyValue::Size(partition.start),
                )
            }),
            partition.and_then(|partition| text(keys::PARTITION_TYPE, &partition.type_text)),
            text(keys::COMMENT, &self.comment),
            text(keys::REPARSE_POINT, &self.reparse),
            text(keys::STORED_NAME, &self.stored_name),
            self.stored_size
                .map(|size| (keys::COMPRESSED_SIZE.into(), PropertyValue::Size(size))),
            self.crc32
                .map(|crc| (keys::CRC32.into(), PropertyValue::UInt(u64::from(crc)))),
            self.encrypted
                .map(|encrypted| (keys::ENCRYPTED.into(), PropertyValue::Bool(encrypted))),
            owner.and_then(|owner| text(keys::GROUP, &owner.group)),
            text(keys::METHOD, &self.method),
            owner.and_then(|owner| text(keys::USER, &owner.user)),
            owner
                .and_then(|owner| owner.gid)
                .map(|gid| (standard_keys::UNIX_GID.into(), PropertyValue::UInt(gid))),
            self.mode
                .map(|mode| (standard_keys::UNIX_MODE.into(), PropertyValue::Mode(mode))),
            owner
                .and_then(|owner| owner.uid)
                .map(|uid| (standard_keys::UNIX_UID.into(), PropertyValue::UInt(uid))),
            self.changed
                .map(|time| (standard_keys::UNIX_CTIME.into(), PropertyValue::Time(time))),
        ];
        pairs.into_iter().flatten().collect()
    }
}

#[derive(Clone)]
pub(super) struct Node {
    pub(super) member: Member,
    pub(super) children: Vec<PathBuf>,
    /// The archive has an entry for this path (not only a parent of one).
    pub(super) explicit: bool,
}

#[derive(Clone)]
pub(super) struct Index {
    pub(super) nodes: HashMap<PathBuf, Node>,
    /// Folders whose contents are indexed the first time they are needed
    /// ([`IndexBuilder::add_deferred`]), by path.
    pub(super) deferred: HashMap<PathBuf, Arc<Deferred>>,
    /// The archive size the index was built for.
    pub(super) archive_size: u64,
    pub(super) format: Arc<dyn ArchiveFormat>,
    /// Per-archive data of the format (e.g. the external tool that listed it).
    pub(super) state: Option<Arc<dyn Any + Send + Sync>>,
    /// For the index of a deferred folder: the state of the whole archive's
    /// index ([`IndexBuilder::root_state`]).
    pub(super) root_state: Option<Arc<dyn Any + Send + Sync>>,
    /// The archive's volume label (disc images).
    pub(super) label: Option<Arc<str>>,
    /// Listing the archive needed its password (encrypted names): the index is
    /// dropped with the password, and every member is read with it.
    pub(super) needs_password: bool,
    /// Why the volume at the root of an archive that can be changed in place
    /// ([`super::ArchiveFormat::writable_at`]) is not safe to change, found when
    /// it was indexed ([`super::WriteFailure::NeedsCheck`],
    /// [`super::WriteFailure::Refused`]); `None` when it is safe or was not
    /// checked (not writable by the user anyway).
    pub(super) volume_check: Option<super::writable::VolumeCheck>,
    /// For a split file joined by lcmd ([`super::volumes::VolumeKind::Joined`]):
    /// its parts, read as one file whenever the archive is read.
    pub(super) joined: Option<Arc<super::volumes::VolumeSet>>,
    /// The names that were changed to be safe and the members skipped for
    /// their names ([`super::member_names`]).
    pub(super) names: Arc<NameReport>,
    /// Some member is a symbolic link ([`Index::followed`] has work to do).
    pub(super) has_links: bool,
    /// The folders links never lead out of ([`IndexBuilder::link_root`]);
    /// elsewhere that is the whole archive.
    pub(super) link_roots: HashMap<PathBuf, LinkRoot>,
}

/// The most links [`Index::follow`] follows for one path.
pub const MAX_LINK_HOPS: usize = 40;

/// The most path components [`Index::follow`] looks up for one path, those of
/// the link targets included: bounds the work for targets like `a/../a/../…`.
pub const MAX_LINK_STEPS: usize = 4096;

/// Why a deferred folder cannot be indexed: the reason and the details.
pub(super) type DeferredFailure = (Arc<str>, Option<Arc<super::vdisk::VolumeDiagnosis>>);

/// What is kept of indexing a deferred folder.
pub(super) type DeferredContents = Result<Arc<Index>, DeferredFailure>;

/// A folder of an index whose contents are indexed on first use, into an index
/// of their own ([`super::ArchiveFormat::index_deferred`]). Lives as long as the
/// index holding it, so it is invalidated with it.
pub(super) struct Deferred {
    /// The format's key for the folder.
    pub(super) key: u64,
    /// The folder's index once built, or why it cannot be built (a damaged
    /// file system; cancellation and I/O errors are not kept). Locked while
    /// building, so a folder is indexed once.
    pub(super) loaded: Mutex<Option<DeferredContents>>,
    /// The index of `loaded`, for [`Deferred::peek`]: never locked for longer
    /// than it takes to copy the reference.
    ready: Mutex<Option<Arc<Index>>>,
}

impl Deferred {
    pub(super) fn new(key: u64, loaded: Option<DeferredContents>) -> Self {
        let ready = match &loaded {
            Some(Ok(index)) => Some(index.clone()),
            _ => None,
        };
        Self {
            key,
            loaded: Mutex::new(loaded),
            ready: Mutex::new(ready),
        }
    }

    /// Replaces what is kept in `loaded` (the locked [`Deferred::loaded`]).
    pub(super) fn keep(
        &self,
        loaded: &mut Option<DeferredContents>,
        contents: Option<DeferredContents>,
    ) {
        let index = match &contents {
            Some(Ok(index)) => Some(index.clone()),
            _ => None,
        };
        *self
            .ready
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = index;
        *loaded = contents;
    }

    /// The folder's index if it was built already. Never waits for a build in
    /// progress (callers on the main thread use it).
    pub(super) fn peek(&self) -> Option<Arc<Index>> {
        self.ready
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

/// How the links below a folder of an index are resolved: never out of the
/// folder ([`IndexBuilder::link_root`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkRoot {
    /// An archive: an absolute target, or one that climbs out, is broken.
    Archive,
    /// A file system of a disk image, resolved as if it were mounted at `/`:
    /// an absolute target starts at the folder, and `..` stays there.
    Volume,
}

/// What [`Index::locate`] finds at a path.
struct Located {
    is_dir: bool,
    link_target: Option<Arc<str>>,
    /// The number of components of the innermost link root holding the path,
    /// and its kind.
    root: (usize, LinkRoot),
}

/// A path cannot be followed yet: this deferred folder on the way is not
/// indexed ([`Index::follow`]).
#[derive(Debug, PartialEq, Eq)]
pub(super) struct NotIndexed(pub(super) PathBuf);

impl Index {
    /// The member at `path`, as stored, going into the deferred folders that
    /// are indexed.
    fn locate(&self, path: &Path) -> Result<Option<Located>, NotIndexed> {
        let mut inner: Option<Arc<Index>> = None;
        let mut root = (0, LinkRoot::Archive);
        for _ in 0..super::MAX_DEFERRED_DEPTH {
            let index = inner.as_deref().unwrap_or(self);
            if !index.link_roots.is_empty()
                && let Some((folder, kind)) = path
                    .ancestors()
                    .find_map(|folder| Some((folder, index.link_roots.get(folder)?)))
            {
                root = (folder.components().count(), *kind);
            }
            let next = match index.deferred_for(path) {
                Some((folder, deferred)) if folder != path => deferred
                    .peek()
                    .ok_or_else(|| NotIndexed(folder.to_path_buf()))?,
                _ => {
                    return Ok(index.nodes.get(path).map(|node| Located {
                        is_dir: node.member.is_dir,
                        link_target: node.member.link_target.clone(),
                        root,
                    }));
                }
            };
            inner = Some(next);
        }
        Ok(None)
    }

    /// `path` with the symbolic links of the archive in it followed (the
    /// last component too with `follow_last`), within the index and its
    /// deferred folders only: a target is resolved from the link's folder,
    /// lexically, against the members of the archive, never against a real
    /// file system, and never out of the link's [`LinkRoot`] (the archive, or
    /// the volume of a disk image, whose links cannot reach another volume or
    /// the snapshots). `None` when a link on the way cannot be followed (its
    /// target is unknown, rooted as on Windows, absolute or leading out of an
    /// archive, or more than [`MAX_LINK_HOPS`] links or [`MAX_LINK_STEPS`]
    /// components are met: a loop) or a component is missing or not a folder.
    /// Called on the index of the whole archive, not on that of a deferred
    /// folder; [`NotIndexed`] names a deferred folder to index first.
    pub(super) fn follow(
        &self,
        path: &Path,
        follow_last: bool,
    ) -> Result<Option<PathBuf>, NotIndexed> {
        use std::collections::VecDeque;
        use std::ffi::OsString;
        use std::path::Component;
        if !self.has_links && self.deferred.is_empty() {
            return Ok(Some(path.to_path_buf()));
        }
        // A stored path has no link before its last component. A folder not
        // indexed yet may be behind a link, but then the walk meets the link.
        if let Ok(Some(found)) = self.locate(path)
            && (!follow_last || found.link_target.is_none())
        {
            return Ok(Some(path.to_path_buf()));
        }
        let parent = OsString::from("..");
        let mut pending: VecDeque<OsString> = path
            .components()
            .map(|component| component.as_os_str().to_os_string())
            .collect();
        let mut current = PathBuf::new();
        // The components of `current`.
        let mut depth = 0;
        // The root of the first link followed: nothing after it leaves it.
        let mut root: Option<(usize, LinkRoot)> = None;
        let mut hops = 0;
        let mut steps = 0;
        while let Some(name) = pending.pop_front() {
            steps += 1;
            if steps > MAX_LINK_STEPS {
                return Ok(None);
            }
            if name == parent {
                match root {
                    Some((top, LinkRoot::Volume)) if depth <= top => {}
                    Some((top, _)) if depth > top => {
                        current.pop();
                        depth -= 1;
                    }
                    _ => return Ok(None),
                }
                continue;
            }
            let candidate = current.join(&name);
            let Some(found) = self.locate(&candidate)? else {
                return Ok(None);
            };
            if root.is_some_and(|root| root != found.root) {
                return Ok(None);
            }
            let last = pending.is_empty();
            match found.link_target.as_deref() {
                Some(target) if !last || follow_last => {
                    hops += 1;
                    if hops > MAX_LINK_HOPS
                        || target.is_empty()
                        || crate::links::windows_rooted(Path::new(target))
                    {
                        return Ok(None);
                    }
                    let (top, kind) = found.root;
                    root = Some(found.root);
                    let mut parts = Vec::new();
                    for component in Path::new(target).components() {
                        match component {
                            Component::Normal(name) => parts.push(name.to_os_string()),
                            Component::CurDir => {}
                            Component::ParentDir => parts.push(parent.clone()),
                            Component::RootDir if kind == LinkRoot::Volume => {
                                current = current.components().take(top).collect();
                                depth = top;
                            }
                            Component::RootDir | Component::Prefix(_) => return Ok(None),
                        }
                    }
                    for part in parts.into_iter().rev() {
                        pending.push_front(part);
                    }
                }
                _ if !last && !found.is_dir => return Ok(None),
                _ => {
                    current = candidate;
                    depth += 1;
                }
            }
        }
        Ok(Some(current))
    }

    /// [`Index::follow`], or `path` itself when a link on the way cannot be
    /// followed (looking it up then finds the link, or nothing).
    pub(super) fn followed(&self, path: &Path, follow_last: bool) -> PathBuf {
        self.follow(path, follow_last)
            .ok()
            .flatten()
            .unwrap_or_else(|| path.to_path_buf())
    }

    /// For the link at `path` (as stored): whether it is broken and whether
    /// it leads to a folder. A link is followed as reading and copying follow
    /// it ([`Index::follow`], on the index of the whole archive). One into a
    /// folder that is still locked (encrypted) is not known to be broken:
    /// opening it asks for the password.
    pub(super) fn link_state(&self, path: &Path) -> (bool, bool) {
        match self.follow(path, true) {
            Ok(Some(resolved)) => (
                false,
                // The root of a volume or of the archive is a folder, too.
                self.locate(&resolved)
                    .ok()
                    .flatten()
                    .is_some_and(|found| found.is_dir),
            ),
            Ok(None) => (true, false),
            Err(NotIndexed(_)) => (false, false),
        }
    }

    /// The deferred folder that `path` is in or is (the innermost), if any.
    pub(super) fn deferred_for<'a>(&self, path: &'a Path) -> Option<(&'a Path, &Arc<Deferred>)> {
        if self.deferred.is_empty() {
            return None;
        }
        path.ancestors()
            .find_map(|folder| Some((folder, self.deferred.get(folder)?)))
    }
}

fn root_nodes() -> HashMap<PathBuf, Node> {
    let mut nodes = HashMap::new();
    nodes.insert(
        PathBuf::new(),
        Node {
            member: Member::directory(),
            children: Vec::new(),
            explicit: false,
        },
    );
    nodes
}

/// Milliseconds every indexed entry waits (0 normally): lets GUI tests keep a
/// read running long enough to see the loading page.
static ENTRY_DELAY_MS: AtomicU64 = AtomicU64::new(0);

/// Makes the indexer wait `delay_ms` per entry (0 turns it off). For tests of the
/// UI that waits for a read; nothing else calls it.
#[doc(hidden)]
pub fn set_entry_delay_for_tests(delay_ms: u64) {
    ENTRY_DELAY_MS.store(delay_ms, Ordering::Relaxed);
}

/// Counts an entry as found (see [`CancelToken::progress`]).
fn entry_found(cancel: &CancelToken) {
    cancel.add_progress(1);
    wait_for_tests();
}

/// The delay of [`set_entry_delay_for_tests`], per entry.
fn wait_for_tests() {
    let delay = ENTRY_DELAY_MS.load(Ordering::Relaxed);
    if delay > 0 {
        std::thread::sleep(std::time::Duration::from_millis(delay));
    }
}

/// What one stored member may hold whatever the size of the archive: as much
/// as the fixed caps of earlier versions allowed by default, so that small
/// archives and images whose data lies in other files (VMDK descriptors,
/// differencing images, multi-volume archives) list as before. Above it the
/// ratio to the archive size decides.
const MIN_MEMBER_ALLOWANCE: u64 = 1 << 30;

/// What all members together may hold whatever the size of the archive (see
/// [`MIN_MEMBER_ALLOWANCE`]).
const MIN_TOTAL_ALLOWANCE: u64 = 4 << 30;

/// Collects the members of one archive under the configured limits. Formats get one in
/// [`ArchiveFormat::index`] and call [`IndexBuilder::add`] for every member.
pub struct IndexBuilder<'a> {
    location: &'a Location,
    config: &'a ArchivesConfig,
    archive_size: u64,
    cancel: &'a CancelToken,
    nodes: HashMap<PathBuf, Node>,
    total: u64,
    strings: HashSet<Arc<str>>,
    owners: HashSet<Arc<Owner>>,
    state: Option<Arc<dyn Any + Send + Sync>>,
    root_state: Option<Arc<dyn Any + Send + Sync>>,
    label: Option<Arc<str>>,
    password: Option<&'a Password>,
    used_password: bool,
    /// Unlocked encrypted volumes of the running program.
    keys: Option<&'a KeyCache>,
    /// Unlocked encrypted folders of the running program.
    folder_keys: Option<&'a FolderKeys>,
    /// Certificates for files encrypted with EFS, of the running program.
    certificates: Option<&'a Arc<Certificates>>,
    deferred: HashMap<PathBuf, u64>,
    link_roots: HashMap<PathBuf, LinkRoot>,
    /// The folder a subtree builder fills (empty for a whole archive): every
    /// member must lie inside it.
    prefix: PathBuf,
    /// Nodes present before any member was added (the root and the prefix).
    base_nodes: usize,
    /// Entries counted as found by [`Self::count_scanned`] that were not
    /// added yet: adding them does not count them again.
    scanned: AtomicU64,
    /// Places members at safe paths that do not collide.
    names: MemberNames,
    /// What [`Self::names`] changed or skipped.
    report: NameReport,
    /// The raw names added so far, when a second member under the same raw
    /// name is refused ([`Self::refuse_same_raw_names`]).
    raw_names: Option<HashSet<Box<[u8]>>>,
    /// See [`Self::decline`].
    declined: bool,
}

/// How [`IndexBuilder::insert`] treats an entry already at the path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Insert {
    /// A path of an entry of a disk image's file system: a second entry for
    /// it is refused.
    Strict,
    /// A path [`MemberNames`] gave.
    Placed { replaces: bool },
}

/// The nodes of an index being built, as the tree [`MemberNames`] places in.
struct NodesView<'a>(&'a HashMap<PathBuf, Node>);

impl PlacedTree for NodesView<'_> {
    fn placed(&self, path: &Path) -> Placed {
        match self.0.get(path) {
            None => Placed::Absent,
            Some(node) if node.member.is_dir => Placed::Dir,
            Some(_) => Placed::File,
        }
    }
}

impl<'a> IndexBuilder<'a> {
    pub(super) fn new(
        location: &'a Location,
        config: &'a ArchivesConfig,
        archive_size: u64,
        cancel: &'a CancelToken,
        password: Option<&'a Password>,
    ) -> Self {
        Self {
            location,
            config,
            archive_size,
            cancel,
            nodes: root_nodes(),
            total: 0,
            strings: HashSet::new(),
            owners: HashSet::new(),
            state: None,
            root_state: None,
            label: None,
            password,
            used_password: false,
            keys: None,
            folder_keys: None,
            certificates: None,
            deferred: HashMap::new(),
            link_roots: HashMap::new(),
            prefix: PathBuf::new(),
            base_nodes: 1,
            scanned: AtomicU64::new(0),
            names: MemberNames::native(),
            report: NameReport::default(),
            raw_names: None,
            declined: false,
        }
    }

    /// For a format that finds in [`ArchiveFormat::index`] that the archive is not
    /// one of its own after all: return the result, and the next format is asked.
    /// Only formats of plugins may.
    pub fn decline(&mut self) -> VfsError {
        self.declined = true;
        self.invalid(crate::n_!("invalid archive format"))
    }

    pub(super) fn has_declined(&self) -> bool {
        self.declined
    }

    /// A second member under the raw name of an earlier one makes the archive
    /// invalid instead of being listed with a suffix: for formats read through
    /// an external tool, which extracts a member by its raw name and could not
    /// tell the two apart.
    pub fn refuse_same_raw_names(&mut self) {
        self.raw_names.get_or_insert_with(HashSet::new);
    }

    /// A member stored again under the name of an earlier file replaces it
    /// (TAR: [`MemberNames::replacing`]); otherwise both are listed.
    pub fn replace_same_names(&mut self) {
        let names = std::mem::replace(&mut self.names, MemberNames::native());
        self.names = names.replacing();
    }

    /// The regular file a TAR hard link stored as `target` stands for: a
    /// copy of the member placed before under that name, if it is a regular
    /// file (not a folder, link or special file), else `None`.
    pub fn hard_link_member(&self, target: &[u8]) -> Option<Member> {
        let path = self.names.lookup(target)?;
        let member = &self.nodes.get(&path)?.member;
        (!member.is_dir && member.link_target.is_none() && member.special.is_none())
            .then(|| member.clone())
    }

    /// A builder for the contents of the deferred folder `prefix`: members must
    /// lie inside it; the limits count its members only. `password` is the
    /// folder's own (an encrypted partition of a disk image).
    pub(super) fn subtree(
        location: &'a Location,
        config: &'a ArchivesConfig,
        archive_size: u64,
        cancel: &'a CancelToken,
        prefix: &Path,
        password: Option<&'a Password>,
    ) -> Result<Self, VfsError> {
        let mut builder = Self::new(location, config, archive_size, cancel, password);
        builder.insert(prefix, Member::directory(), Insert::Strict)?;
        builder.prefix = prefix.to_path_buf();
        builder.base_nodes = builder.nodes.len();
        Ok(builder)
    }

    pub(super) fn finish(self, format: Arc<dyn ArchiveFormat>) -> Index {
        let has_links = self
            .nodes
            .values()
            .any(|node| node.member.link_target.is_some());
        Index {
            deferred: self
                .deferred
                .into_iter()
                .map(|(path, key)| (path, Arc::new(Deferred::new(key, None))))
                .collect(),
            archive_size: self.archive_size,
            format,
            state: self.state,
            root_state: self.root_state,
            label: self.label,
            needs_password: self.used_password,
            volume_check: None,
            joined: None,
            names: Arc::new(self.report),
            has_links,
            link_roots: self.link_roots,
            nodes: self.nodes,
        }
    }

    /// The archive's password (the one being checked, or the remembered one), for
    /// formats that cannot list an archive with encrypted names without it.
    pub fn password(&self) -> Option<&'a Password> {
        self.password
    }

    /// Records that listing the archive needed [`IndexBuilder::password`].
    pub fn mark_password_used(&mut self) {
        self.used_password = true;
    }

    /// The error for an archive whose names are encrypted: a password is needed
    /// (none was given) or the one given is wrong. For a deferred folder
    /// ([`IndexBuilder::subtree`]: an encrypted partition) the password is the
    /// folder's, so the error names the folder.
    pub fn password_error(&self) -> VfsError {
        let archive = if self.prefix.as_os_str().is_empty() {
            self.location.clone()
        } else {
            Location::Archive {
                container: Box::new(self.location.clone()),
                inner: ArchivePath(self.prefix.clone()),
            }
        };
        VfsError::Password(PasswordError {
            archive,
            wrong: self.password.is_some(),
        })
    }

    /// The unlocked encrypted volumes of the running program (in memory only),
    /// for formats that unlock volumes with [`IndexBuilder::password`].
    pub fn keys(&self) -> Option<&'a KeyCache> {
        self.keys
    }

    pub(super) fn set_keys(
        &mut self,
        keys: &'a KeyCache,
        folder_keys: &'a FolderKeys,
        certificates: &'a Arc<Certificates>,
    ) {
        self.keys = Some(keys);
        self.folder_keys = Some(folder_keys);
        self.certificates = Some(certificates);
    }

    /// The certificates the user gave for files encrypted with EFS (in
    /// memory only), which file systems of disk images read them with.
    pub fn certificates(&self) -> Option<&'a Arc<Certificates>> {
        self.certificates
    }

    /// For a deferred folder (a subtree builder): the state the format kept
    /// for the whole archive ([`IndexBuilder::set_state`] in
    /// [`super::ArchiveFormat::index`]), also inside other deferred folders,
    /// where `index_deferred` gets the state of the folder holding it.
    pub fn root_state(&self) -> Option<&(dyn Any + Send + Sync)> {
        self.root_state.as_deref()
    }

    pub(super) fn set_root_state(&mut self, state: Option<Arc<dyn Any + Send + Sync>>) {
        self.root_state = state;
    }

    /// The folder a subtree builder fills (empty for a whole archive).
    pub fn prefix(&self) -> &Path {
        &self.prefix
    }

    /// The unlocked encrypted folders of the running program (in memory
    /// only), for formats that unlock folders with [`IndexBuilder::password`].
    pub fn folder_keys(&self) -> Option<&'a FolderKeys> {
        self.folder_keys
    }

    /// The archive being indexed (a local file or a member of another archive).
    pub fn location(&self) -> &Location {
        self.location
    }

    /// The archive's file name as stored (not lowercased).
    pub fn container_name(&self) -> String {
        container_name(self.location)
    }

    pub fn config(&self) -> &ArchivesConfig {
        self.config
    }

    /// Size of the archive file in bytes (the compressed size of everything in it).
    pub fn archive_size(&self) -> u64 {
        self.archive_size
    }

    pub fn cancel(&self) -> &CancelToken {
        self.cancel
    }

    /// Counts one entry of a file system scan as found, before it is added
    /// (a partition is scanned whole, then its entries are added: the count
    /// of the loading page grows while the slow part runs). Adding the
    /// entry later does not count it again.
    pub fn count_scanned(&self) {
        self.cancel.add_progress(1);
        self.scanned.fetch_add(1, Ordering::Relaxed);
        wait_for_tests();
    }

    /// Counts an added entry as found, unless [`Self::count_scanned`] did.
    fn entry_added(&self) {
        // One thread builds an index: no race between the load and the store.
        let left = self.scanned.load(Ordering::Relaxed);
        if left > 0 {
            self.scanned.store(left - 1, Ordering::Relaxed);
        } else {
            entry_found(self.cancel);
        }
    }

    /// The sum of the sizes of the members added so far.
    pub fn total(&self) -> u64 {
        self.total
    }

    /// `Err(Cancelled)` once the token is cancelled.
    pub fn check_cancelled(&self) -> Result<(), VfsError> {
        if self.cancel.is_cancelled() {
            Err(VfsError::Cancelled)
        } else {
            Ok(())
        }
    }

    /// An invalid-archive error for this archive. The reason is translated
    /// (literal reasons are marked with [`crate::n_!`] where they are written;
    /// text that is not in the catalog stays as it is).
    pub fn invalid(&self, reason: &str) -> VfsError {
        invalid(self.location, reason)
    }

    /// An invalid-archive error with the detailed diagnosis of a volume or of
    /// the whole image.
    pub fn diagnosed(&self, reason: &str, diagnosis: super::vdisk::VolumeDiagnosis) -> VfsError {
        super::invalid_with(self.location, reason, Some(Arc::new(diagnosis)))
    }

    /// Maps an I/O error while parsing: cancellation wins, `InvalidData` means a
    /// malformed archive, anything else is an I/O error.
    pub fn parse_error(&self, error: io::Error) -> VfsError {
        if self.cancel.is_cancelled() {
            VfsError::Cancelled
        } else if let Some(password) = PasswordError::of_io(&error) {
            // An archive inside an encrypted member of another one.
            VfsError::Password(password.clone())
        } else if error.kind() == io::ErrorKind::InvalidData {
            self.invalid(&error.to_string())
        } else {
            VfsError::from_io(self.location, error)
        }
    }

    /// Maps an I/O error while reading: cancellation wins, anything else is an I/O
    /// error.
    pub fn read_error(&self, error: io::Error) -> VfsError {
        if self.cancel.is_cancelled() {
            VfsError::Cancelled
        } else {
            VfsError::from_io(self.location, error)
        }
    }

    /// How many bytes a decompressing format may produce from the whole archive
    /// (headers and padding included): at most `max_compression_ratio` times the
    /// archive size, and with a total cap set (`max_total_bytes`) at most that
    /// cap plus header room.
    pub fn output_limit(&self) -> u64 {
        let by_ratio = self.ratio_budget(self.archive_size).saturating_add(10240);
        match self.config.total_cap() {
            Some(cap) => cap
                .saturating_add((self.config.max_entries as u64).saturating_mul(2048))
                .min(by_ratio),
            None => by_ratio,
        }
    }

    /// What `compressed` bytes may unpack to under `max_compression_ratio`.
    fn ratio_budget(&self, compressed: u64) -> u64 {
        compressed.saturating_mul(self.config.max_compression_ratio)
    }

    /// What all members together may hold: the ratio budget of the archive,
    /// and never less than [`MIN_TOTAL_ALLOWANCE`].
    fn total_budget(&self) -> u64 {
        self.ratio_budget(self.archive_size)
            .max(MIN_TOTAL_ALLOWANCE)
    }

    /// Fails when one member of `entry` bytes, a running `total` or the ratio of
    /// `entry` to `compressed` exceeds the configured limits: the ratio of the
    /// member to its compressed size, the ratio of the total to the archive
    /// size, and the optional caps of the user (`max_entry_bytes`,
    /// `max_total_bytes`). Browsing has no size cap by default: a member of
    /// any size lists as long as its ratio is plausible.
    pub fn check_sizes(&self, entry: u64, total: u64, compressed: u64) -> Result<(), VfsError> {
        self.check_caps(entry, total, 0)?;
        if entry > 0 && (compressed == 0 || entry > self.ratio_budget(compressed)) {
            return Err(self.invalid(crate::n_!(
                "archive size or compression ratio limit exceeded"
            )));
        }
        // All members together, against the archive: members whose data
        // overlap (a ZIP bomb of shared data) each pass their own ratio. Never
        // less than the old default total cap, so nothing that listed before
        // is refused now.
        if total > self.total_budget() {
            return Err(self.invalid(crate::n_!("archive compression ratio limit exceeded")));
        }
        Ok(())
    }

    /// Fails when the user set a cap on one member or on the total and `entry`
    /// or `total` exceeds it, with a reason that names the setting. A cap below
    /// `floor` counts as `floor` (stored members may be as large as the image).
    fn check_caps(&self, entry: u64, total: u64, floor: u64) -> Result<(), VfsError> {
        if let Some(cap) = self.config.entry_cap()
            && entry > cap.max(floor)
        {
            // Translators: {limit} is a number of bytes; max_entry_bytes,
            // [archives] and machine.toml are names in the configuration file:
            // keep them as they are.
            let reason = gettext(
                "archive member larger than the max_entry_bytes limit ({limit} bytes) set in the [archives] section of machine.toml",
            )
            .fill(&[("limit", &cap)]);
            return Err(self.invalid(&reason));
        }
        if let Some(cap) = self.config.total_cap()
            && total > cap.max(floor)
        {
            // Translators: {limit} is a number of bytes; max_total_bytes,
            // [archives] and machine.toml are names in the configuration file:
            // keep them as they are.
            let reason = gettext(
                "archive contents larger than the max_total_bytes limit ({limit} bytes) set in the [archives] section of machine.toml",
            )
            .fill(&[("limit", &cap)]);
            return Err(self.invalid(&reason));
        }
        Ok(())
    }

    /// The [`Member::link_target`] of a link whose stored target is `bytes`:
    /// the target as text, or empty (unknown, reported as broken) when it is
    /// longer than [`MAX_LINK_TARGET_BYTES`], not UTF-8 or contains NUL, none
    /// of which a link can be unpacked with.
    pub fn link_target(&mut self, bytes: &[u8]) -> Arc<str> {
        match std::str::from_utf8(bytes) {
            Ok(text) if bytes.len() <= MAX_LINK_TARGET_BYTES && !text.contains('\0') => {
                self.intern(text)
            }
            _ => self.intern(""),
        }
    }

    /// One shared copy of `text` for this archive (method and owner names repeat).
    pub fn intern(&mut self, text: &str) -> Arc<str> {
        if let Some(shared) = self.strings.get(text) {
            return shared.clone();
        }
        let shared: Arc<str> = Arc::from(text);
        self.strings.insert(shared.clone());
        shared
    }

    /// One shared owner record; `None` when nothing is known.
    pub fn owner(&mut self, owner: Owner) -> Option<Arc<Owner>> {
        if owner == Owner::default() {
            return None;
        }
        if let Some(shared) = self.owners.get(&owner) {
            return Some(shared.clone());
        }
        let shared = Arc::new(owner);
        self.owners.insert(shared.clone());
        Some(shared)
    }

    /// Keeps per-archive data for [`ArchiveFormat::open_member`] (see
    /// [`super::OpenContext::state`]).
    pub fn set_state(&mut self, state: Arc<dyn Any + Send + Sync>) {
        self.state = Some(state);
    }

    /// Keeps the archive's volume label (see [`super::ArchiveVfs::volume_label`]).
    pub fn set_label(&mut self, label: &str) {
        self.label = Some(Arc::from(label));
    }

    /// Raises the size that the limits of [`Self::add_stored`] (and of subtree
    /// builders of this archive) allow to `bytes` where that is larger: for
    /// formats whose members are stored in files other than the archive, such as
    /// the track files of a CUE sheet, `bytes` being their checked total size.
    pub fn allow_stored(&mut self, bytes: u64) {
        self.archive_size = self.archive_size.max(bytes);
    }

    /// Adds a member whose data is stored uncompressed in extents the format has
    /// checked to lie inside the archive (disc images, file systems of disk
    /// images), at the safe path [`super::member_names`] makes of its raw name. There is no size cap by default: a 4 GB
    /// member of a Windows installation DVD lists like any other. Members may
    /// still not be larger than `max_compression_ratio` times the archive (a
    /// sparse file of a disk image), nor all of them together: extents shared by
    /// many members cannot multiply what copying out writes. Small archives
    /// keep at least [`MIN_MEMBER_ALLOWANCE`] and [`MIN_TOTAL_ALLOWANCE`]
    /// (descriptors and differencing images whose data lie in other files). The optional caps
    /// of the user (`max_entry_bytes`, `max_total_bytes`) are raised to the
    /// archive size where it is larger. Names, duplicates and the tree limit are
    /// checked as in [`Self::add`].
    pub fn add_stored(&mut self, name: &[u8], mut member: Member) -> Result<(), VfsError> {
        let Some((path, replaces)) = self.place(name, &mut member)? else {
            self.entry_added();
            return Ok(());
        };
        self.add_stored_at(&path, member, Insert::Placed { replaces })
    }

    /// [`Self::add_stored`] for an entry of a file system in a disk image, whose
    /// name is checked by [`safe_volume_path`]: `\` and `:` are ordinary name
    /// characters there (only `/` separates), so every name a Unix file system
    /// can hold is listed.
    pub fn add_volume_entry(&mut self, name: &[u8], member: Member) -> Result<(), VfsError> {
        let path = safe_volume_path(name).map_err(|error| self.invalid(&error.to_string()))?;
        let path = self.member_path_checked(path)?;
        self.add_stored_at(&path, member, Insert::Strict)
    }

    fn add_stored_at(&mut self, path: &Path, member: Member, how: Insert) -> Result<(), VfsError> {
        self.check_cancelled()?;
        let total = self
            .total
            .checked_add(member.size)
            .ok_or_else(|| self.invalid(crate::n_!("archive size overflow")))?;
        self.check_caps(member.size, total, self.archive_size)?;
        let member_budget = self
            .ratio_budget(self.archive_size)
            .max(self.archive_size)
            .max(MIN_MEMBER_ALLOWANCE);
        if member.size > member_budget || total > self.total_budget().max(self.archive_size) {
            return Err(self.invalid(crate::n_!("archive size limit exceeded")));
        }
        self.total = total;
        self.insert(path, member, how)?;
        self.entry_added();
        self.check_tree()
    }

    /// Adds a member under its raw archive name, at the safe path
    /// [`super::member_names`] makes of it (a member whose name cannot be
    /// represented is skipped and reported, see [`Index::names`]); the size is
    /// checked by [`Self::check_sizes`]: against `compressed` times the ratio
    /// limit (the member's own compressed size where the format has one,
    /// otherwise the archive size), the running total against the archive size
    /// times the ratio, and against the caps of the user if any; the tree may
    /// not exceed `max_entries` nodes.
    /// Missing parent directories are created implicitly.
    pub fn add(
        &mut self,
        name: &[u8],
        mut member: Member,
        compressed: u64,
    ) -> Result<(), VfsError> {
        self.check_cancelled()?;
        let Some((path, replaces)) = self.place(name, &mut member)? else {
            // Skipped for its name: still found.
            self.entry_added();
            return Ok(());
        };
        let total = self
            .total
            .checked_add(member.size)
            .ok_or_else(|| self.invalid(crate::n_!("archive size overflow")))?;
        self.check_sizes(member.size, total, compressed)?;
        self.total = total;
        self.insert(&path, member, Insert::Placed { replaces })?;
        self.entry_added();
        self.check_tree()
    }

    /// Links below `folder` (empty: the root) are resolved inside it only, as
    /// `kind` says. The innermost such folder counts, also for the contents of
    /// deferred folders in it. Without any, links stay inside the archive.
    pub fn link_root(&mut self, folder: &Path, kind: LinkRoot) {
        self.link_roots.insert(folder.to_path_buf(), kind);
    }

    /// Whether a member (or a folder made for one) is at `path` already.
    pub(super) fn contains(&self, path: &Path) -> bool {
        self.nodes.contains_key(path)
    }

    /// Adds the folder `name` (a [`Member::directory`]) like [`Self::add_stored`],
    /// deferring its contents: they are indexed by
    /// [`super::ArchiveFormat::index_deferred`] with `key` the first time the
    /// folder is listed or something inside it is looked up. Not the root; a
    /// folder inside a deferred folder (a subtree builder) may be deferred
    /// too: its contents are indexed with the state of the subtree that holds
    /// it (an encrypted folder inside a partition of a disk image).
    pub fn add_deferred(
        &mut self,
        name: &[u8],
        mut member: Member,
        key: u64,
    ) -> Result<(), VfsError> {
        if !member.is_dir {
            return Err(VfsError::ArchiveIndexInvariant(crate::n_!(
                "only folders can be deferred"
            )));
        }
        let Some((path, _)) = self.place(name, &mut member)? else {
            self.entry_added();
            return Ok(());
        };
        if path.as_os_str().is_empty() {
            return Err(VfsError::ArchiveIndexInvariant(crate::n_!(
                "the root cannot be deferred"
            )));
        }
        self.add_stored_at(&path, member, Insert::Placed { replaces: false })?;
        self.deferred.insert(path, key);
        Ok(())
    }

    /// The safe path of the member stored as `name` (see
    /// [`super::member_names`]), inside the prefix of a subtree builder, and
    /// whether it replaces the file there; records a changed name in
    /// `member` and in the report. `None` when the name cannot be
    /// represented: the member is skipped, and reported.
    fn place(
        &mut self,
        name: &[u8],
        member: &mut Member,
    ) -> Result<Option<(PathBuf, bool)>, VfsError> {
        if let Some(seen) = &mut self.raw_names
            && !seen.insert(Box::from(name))
        {
            return Err(invalid(
                self.location,
                crate::n_!("duplicate or conflicting archive path"),
            ));
        }
        let placement = match self
            .names
            .place(name, member.is_dir, &NodesView(&self.nodes))
        {
            Ok(placement) => placement,
            Err(refusal) => {
                self.report.skipped(name, refusal);
                return Ok(None);
            }
        };
        let path = self.member_path_checked(placement.path)?;
        if placement.changed {
            self.report.renamed(name, &path);
        }
        // A format that decoded the name (ZIP code pages) set the stored
        // bytes already.
        if member.stored_name.is_none() && (placement.changed || std::str::from_utf8(name).is_err())
        {
            member.stored_name = Some(Arc::from(display_raw(name)));
        }
        Ok(Some((path, placement.replaces)))
    }

    /// `path` (checked as a name already) if it lies inside the prefix of a
    /// subtree builder and not inside a deferred folder.
    fn member_path_checked(&self, path: PathBuf) -> Result<PathBuf, VfsError> {
        if !self.prefix.as_os_str().is_empty()
            && (path == self.prefix || !path.starts_with(&self.prefix))
        {
            return Err(self.invalid(crate::n_!("archive member outside its folder")));
        }
        if self
            .deferred
            .keys()
            .any(|folder| path != *folder && path.starts_with(folder))
        {
            return Err(self.invalid(crate::n_!("archive member inside a deferred folder")));
        }
        Ok(path)
    }

    fn check_tree(&self) -> Result<(), VfsError> {
        if self.nodes.len() > self.config.max_entries.saturating_add(self.base_nodes) {
            return Err(self.invalid(crate::n_!("archive tree limit exceeded")));
        }
        Ok(())
    }

    /// Adds `member` at `path` with its parent folders. A path [`MemberNames`]
    /// gave ([`Insert::Placed`]) merges a folder into the folder there, and
    /// with `replaces` a file gives way to it (a TAR member stored again);
    /// otherwise ([`Insert::Strict`]) a second entry for a path is refused.
    fn insert(&mut self, path: &Path, member: Member, how: Insert) -> Result<(), VfsError> {
        if path.as_os_str().is_empty() {
            if member.is_dir {
                return Ok(());
            }
            return Err(self.invalid(crate::n_!("empty archive file name")));
        }
        let mut current = PathBuf::new();
        let components: Vec<_> = path.components().collect();
        let mut member = Some(member);
        for (i, component) in components.iter().enumerate() {
            let parent = current.clone();
            current.push(component.as_os_str());
            let last = i + 1 == components.len();
            if let Some(node) = self.nodes.get_mut(&current) {
                if last {
                    let is_dir = member.as_ref().is_some_and(|member| member.is_dir);
                    let placed = matches!(how, Insert::Placed { .. });
                    if how == (Insert::Placed { replaces: true }) && !is_dir && !node.member.is_dir
                    {
                        if let Some(member) = member.take() {
                            node.member = member;
                        }
                        continue;
                    }
                    if !node.member.is_dir || !is_dir || (node.explicit && !placed) {
                        return Err(invalid(
                            self.location,
                            crate::n_!("duplicate or conflicting archive path"),
                        ));
                    }
                    node.explicit = true;
                    if let Some(member) = member.take() {
                        node.member = member;
                    }
                } else if !node.member.is_dir {
                    return Err(invalid(
                        self.location,
                        crate::n_!("file used as a folder inside the archive"),
                    ));
                }
            } else {
                self.nodes
                    .get_mut(&parent)
                    .ok_or(VfsError::ArchiveIndexInvariant(crate::n_!(
                        "parent node missing during insertion"
                    )))?
                    .children
                    .push(current.clone());
                let node_member = if last {
                    member.take().unwrap_or_else(Member::directory)
                } else {
                    Member::directory()
                };
                self.nodes.insert(
                    current.clone(),
                    Node {
                        member: node_member,
                        children: Vec::new(),
                        explicit: last,
                    },
                );
            }
        }
        Ok(())
    }
}

/// Validates a raw member name and turns it into a relative path: at most 4096
/// bytes, UTF-8, not absolute, no `\`, NUL, `..` or `:` (drive letters, alternate
/// streams); empty and `.` components are dropped.
pub fn safe_path(raw: &[u8]) -> io::Result<PathBuf> {
    checked_path(raw, true)
}

/// [`safe_path`] for the entries of a file system in a disk image (ext4, NTFS,
/// …): `\` and `:` are ordinary name characters, since only `/` separates
/// and such a name never becomes a drive or a second component on Unix. On
/// Windows, where a path component cannot hold them, they are refused as by
/// [`safe_path`] (the disk image format leaves such entries out).
pub fn safe_volume_path(raw: &[u8]) -> io::Result<PathBuf> {
    checked_path(raw, cfg!(windows))
}

/// Whether a name of a file system entry can be a path component here (not on
/// Windows when it holds `\` or `:`).
pub fn volume_name_representable(name: &str) -> bool {
    !cfg!(windows) || !name.contains(['\\', ':'])
}

fn checked_path(raw: &[u8], strict: bool) -> io::Result<PathBuf> {
    if raw.len() > 4096 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            crate::i18n::gettext("archive path too long"),
        ));
    }
    let text = std::str::from_utf8(raw).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            crate::i18n::gettext("non-UTF-8 archive path"),
        )
    })?;
    if text.starts_with('/')
        || text.contains('\0')
        || (strict && text.contains('\\'))
        || text
            .split('/')
            .any(|p| p == ".." || (strict && p.contains(':')))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            crate::i18n::gettext("unsafe archive path"),
        ));
    }

    let mut path = PathBuf::new();
    for component in text.split('/') {
        if !component.is_empty() && component != "." {
            path.push(component);
        }
    }
    Ok(path)
}

/// Validates the member path of a location the same way as member names.
pub(super) fn location_path(path: &Path, location: &Location) -> Result<PathBuf, VfsError> {
    location_path_with(path, location, safe_path)
}

/// [`location_path`] for reading: components may hold the characters
/// [`safe_volume_path`] allows, as names of file systems in disk images and
/// the paths [`super::member_names`] gives do, and on Unix bytes that are not
/// UTF-8 (such names keep their bytes there). Looking up a name no index holds
/// finds nothing.
pub(super) fn lookup_path(path: &Path, location: &Location) -> Result<PathBuf, VfsError> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        if path.as_os_str().to_str().is_none() {
            let mut result = PathBuf::new();
            for component in path.components() {
                match component {
                    std::path::Component::CurDir => {}
                    std::path::Component::Normal(name) if !name.as_bytes().contains(&0) => {
                        result.push(name);
                    }
                    _ => return Err(invalid(location, crate::n_!("unsafe archive path"))),
                }
            }
            if result.as_os_str().len() > 4096 {
                return Err(invalid(location, crate::n_!("archive path too long")));
            }
            return Ok(result);
        }
    }
    location_path_with(path, location, safe_volume_path)
}

fn location_path_with(
    path: &Path,
    location: &Location,
    check: fn(&[u8]) -> io::Result<PathBuf>,
) -> Result<PathBuf, VfsError> {
    use std::path::Component;
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(name) => {
                let name = name
                    .to_str()
                    .ok_or_else(|| invalid(location, crate::n_!("non-UTF-8 archive path")))?;
                let part = check(name.as_bytes()).map_err(|e| invalid(location, &e.to_string()))?;
                result.push(part);
            }
            _ => return Err(invalid(location, crate::n_!("unsafe archive path"))),
        }
    }
    if result.as_os_str().len() > 4096 {
        return Err(invalid(location, crate::n_!("archive path too long")));
    }
    Ok(result)
}

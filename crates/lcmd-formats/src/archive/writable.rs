//! Archives changed in place: disk images whose file system lcmd can write (FAT
//! floppy images and superfloppies, bare exFAT volume images, and FAT and exFAT
//! partitions, and linear or striped LVM2 logical volumes, of writable disk
//! images).
//!
//! A format opts in with [`ArchiveFormat::writable_at`] and
//! [`ArchiveFormat::open_writer`], which returns an [`ArchiveWriter`] for one
//! operation. [`ArchiveVfs`] does the rest, the same for every such format:
//!
//! - **Who may write.** Only archives that are local files (not inside another
//!   archive: [`ReadOnlyReason::Nested`]), on a writable mount
//!   ([`ReadOnlyReason::Mount`]), that the user may write
//!   ([`ReadOnlyReason::Permission`]), and whose volume the format found safe to
//!   change when the archive was indexed ([`ReadOnlyReason::NeedsCheck`]; for a
//!   deferred folder, such as a partition of a disk image, when the folder was
//!   indexed). The [`FsInfo`] of such an archive has [`WRITE_CAPS`] and no
//!   read-only reason; otherwise the reason says why
//!   ([`ReadOnlyReason::Image`] when the format gives one with
//!   [`ArchiveFormat::write_refusal_at`]), and the policy greys the commands out.
//! - **One writer at a time.** Changes to one archive file are serialised by a
//!   process-wide lock keyed by the file (device and inode on Unix, the path
//!   elsewhere). Each operation ends with the data synced to the disk
//!   (`sync_data`). The writer (and what it learnt about the volume when it was
//!   opened, such as the free clusters) is kept with the lock for the next
//!   operation as long as the archive file is as lcmd left it (its fingerprint:
//!   size, times and the generation below); anything else, and every failed
//!   operation, opens a new one, which checks the volume again.
//! - **Caches.** Every change bumps the archive's generation, which is part of
//!   the archive's fingerprint. The cached index is then brought up to date
//!   with the members the change touched, as the writer reports them
//!   ([`ArchiveWriter::member`]), so listing and looking up members stays as
//!   cheap as before; edits inside a deferred folder (a partition) patch that
//!   folder's index, other deferred folders keep theirs when they were built,
//!   and the format may replace its per-archive state
//!   ([`ArchiveWriter::refreshed_state`]: the block map of a disk image that
//!   grew). When that is not possible (a failed operation, a stored name that
//!   differs from the one asked for, a folder index not built yet) the index is
//!   dropped and the next listing reads the archive again. Indexes of archives
//!   inside it are always dropped.
//! - **Writing files.** [`Vfs::open_write`] spools the data (in memory, then in
//!   a temporary file) and stores it when the writer is flushed, replacing an
//!   existing file only then ([`VfsCaps::ATOMIC_REPLACE`]: copies write in
//!   place, and a cancelled or failed copy leaves the old file). A writer dropped
//!   without a successful flush changes nothing. Data that would not fit in the
//!   volume's free space fails while it is written.
//! - **Deleting** a folder recursively removes its contents first, children
//!   before their folders, inside one operation. Deleting is permanent: archives
//!   have no trash.
//! - **Renaming** works within one archive (also into another folder) and
//!   within one deferred folder (a partition); across archives, partitions or
//!   out of one it is [`VfsError::Unsupported`], and jobs copy and delete
//!   instead.
//!
//! Archives of plugins are written anew as a whole instead: [`super::rewritable`].
//!
//! - **Times.** New files and folders get the current time;
//!   [`Vfs::set_modified`] sets a modification time (copy jobs keep the source's
//!   time with it). Attributes are not changed.
use std::any::Any;
use std::collections::HashMap;
use std::fs;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::SystemTime;

use crate::VfsError;
use crate::config::ArchivesConfig;
use crate::i18n::{Fill, gettext};
use crate::location::Location;
use crate::vfs::FreeSpace;
use crate::vfs::info::{FsInfo, ReadOnlyReason};
use crate::vfs::{CancelToken, Vfs, VfsCaps};
use lcmd_vfs::denial::{self as policy, Denial, DenialCode};

use super::index::{Deferred, Index, Node, location_path};
use super::names::NameMatch;
use super::rewritable::{Changes, NewData};
use super::{ArchiveFormat, ArchiveVfs, Cached, Fingerprint, Member, Reach, write_refusal};

/// What an archive that can be changed in place supports.
pub const WRITE_CAPS: VfsCaps = VfsCaps::WRITE
    .union(VfsCaps::CREATE_DIR)
    .union(VfsCaps::REMOVE)
    .union(VfsCaps::RENAME)
    .union(VfsCaps::MOVE)
    .union(VfsCaps::ATOMIC_REPLACE);

/// Data written with [`Vfs::open_write`] stays in memory up to this size, then
/// goes to a temporary file.
const SPOOL_MEMORY: usize = 4 << 20;

/// What [`ArchiveFormat::open_writer`] gets besides the archive file.
pub struct WriterContext<'a> {
    /// What the format kept with [`super::IndexBuilder::set_state`] while
    /// indexing the archive.
    pub state: Option<&'a (dyn Any + Send + Sync)>,
    /// What the format kept while indexing the deferred folder (a partition
    /// of a disk image) that the path the writer is opened for is in, if
    /// any ([`ArchiveWriter::enter_folder`]).
    pub folder: Option<&'a Arc<dyn Any + Send + Sync>>,
    pub config: &'a ArchivesConfig,
    pub cancel: &'a CancelToken,
}

/// How [`ArchiveWriter::write_file`] stores a file.
#[derive(Clone, Copy, Debug)]
pub struct FileWrite {
    /// The time of the change (creation and modification time of the file).
    pub now: SystemTime,
    /// Replace an existing file (never a folder); otherwise an existing name is
    /// an error of kind [`io::ErrorKind::AlreadyExists`].
    pub overwrite: bool,
}

/// Why a change failed.
#[derive(Debug, thiserror::Error)]
pub enum WriteFailure {
    /// The change failed; the kind says how ([`io::ErrorKind::NotFound`],
    /// `AlreadyExists`, `NotADirectory`, `IsADirectory`, `DirectoryNotEmpty`,
    /// `StorageFull`, `FileTooLarge`, `InvalidFilename`, …), the message in what
    /// way.
    #[error("{0}")]
    Io(#[from] io::Error),
    /// The volume is not safe to change (it needs checking with a repair tool);
    /// the text says why.
    #[error("{0}")]
    NeedsCheck(String),
    /// The volume cannot be changed, for the reason given (a message id,
    /// sentence case, that names the repair tool when one helps): it is of a
    /// kind the writer does not change, or it is not safe to change. It
    /// becomes [`ReadOnlyReason::Image`].
    #[error("{}", crate::i18n::gettext(.0))]
    Refused(&'static str),
    #[error("{}", crate::i18n::gettext("operation cancelled"))]
    Cancelled,
}

/// Changes to one archive ([`ArchiveFormat::open_writer`]), kept open across
/// operations while nothing else changes the archive file. Paths are inside the
/// archive, as in [`Location::Archive`] (relative, the root is empty). Each
/// change either completes or fails leaving the archive consistent; after a
/// failure the writer is dropped.
pub trait ArchiveWriter: Send {
    /// Creates the folder `path`; its parent must exist.
    fn create_dir(&mut self, path: &Path, now: SystemTime) -> Result<(), WriteFailure>;
    /// Stores the file `path` (its parent must exist) with the data `data`
    /// yields; `size`, when known, is checked against the free space first.
    fn write_file(
        &mut self,
        path: &Path,
        data: &mut dyn Read,
        size: Option<u64>,
        options: FileWrite,
        cancel: &CancelToken,
    ) -> Result<(), WriteFailure>;
    /// Deletes the file `path`.
    fn remove_file(&mut self, path: &Path) -> Result<(), WriteFailure>;
    /// Deletes the empty folder `path`.
    fn remove_dir(&mut self, path: &Path) -> Result<(), WriteFailure>;
    /// Renames or moves `from` to `to` (whose parent must exist).
    fn rename(&mut self, from: &Path, to: &Path) -> Result<(), WriteFailure>;
    /// Sets the modification time of the file or folder `path`.
    fn set_modified(&mut self, path: &Path, modified: SystemTime) -> Result<(), WriteFailure>;
    /// The member at `path` as indexing the archive would add it: its path as
    /// stored (names as the archive lists them) and its [`Member`].
    fn member(&mut self, path: &Path) -> Result<(PathBuf, Member), WriteFailure>;
    /// The free and total space of the volume.
    fn space(&self) -> Option<FreeSpace>;
    /// The free and total space of the volume holding `path` (archives with
    /// several volumes, such as the partitions of a disk image); the default
    /// is [`ArchiveWriter::space`].
    fn space_at(&mut self, path: &Path) -> Option<FreeSpace> {
        let _ = path;
        self.space()
    }
    /// Writes everything back and syncs the file to the disk; the writer stays
    /// usable.
    fn sync(&mut self) -> Result<(), WriteFailure>;
    /// After a synced change: the per-archive state
    /// ([`super::IndexBuilder::set_state`]) for the archive as it is now, when
    /// the change made the one kept with the index stale (the block map of a
    /// disk image that allocated blocks); `None` (the default) keeps it.
    fn refreshed_state(&mut self) -> Option<Arc<dyn Any + Send + Sync>> {
        None
    }
    /// Checks that the archive may still be changed, before a kept writer is
    /// used again (another program may have changed things since the writer
    /// was opened, such as creating an image whose parent this one is).
    fn recheck(&mut self, cancel: &CancelToken) -> Result<(), WriteFailure> {
        let _ = cancel;
        Ok(())
    }
    /// Before each change: what the format kept while indexing the deferred
    /// folder (a partition of a disk image) the change is in, `None` outside
    /// one ([`WriterContext::folder`] for the change the writer is opened
    /// for). The disk image writer takes the key of an unlocked encrypted
    /// partition from it; the default ignores it.
    fn enter_folder(&mut self, state: Option<Arc<dyn Any + Send + Sync>>) {
        let _ = state;
    }
    /// Whether the writer holds the key of an encrypted image or volume: it
    /// is then dropped when the passwords are forgotten
    /// ([`super::ArchiveVfs::forget_passwords`]). `false` by default.
    fn holds_keys(&self) -> bool {
        false
    }
}

/// What a change did to the members, for bringing the cached index up to date.
enum Edit {
    /// The file or folder was created or changed.
    Changed(PathBuf),
    /// The file or folder (with everything in it) was removed.
    Removed(PathBuf),
    /// The file or folder was renamed or moved.
    Renamed(PathBuf, PathBuf),
}

/// A writer kept for the next change to its archive, and the archive's
/// fingerprint when it was left.
pub(super) struct OpenWriter {
    fingerprint: Fingerprint,
    writer: Box<dyn ArchiveWriter>,
}

/// The identity of an archive file: device and inode on Unix (any name of the
/// file), the path elsewhere.
#[cfg(unix)]
pub(super) type FileKey = (u64, u64);
#[cfg(not(unix))]
pub(super) type FileKey = PathBuf;

#[cfg(unix)]
pub(super) fn file_key(_path: &Path, metadata: &fs::Metadata) -> FileKey {
    use std::os::unix::fs::MetadataExt;
    (metadata.dev(), metadata.ino())
}

#[cfg(not(unix))]
pub(super) fn file_key(path: &Path, _metadata: &fs::Metadata) -> FileKey {
    path.to_path_buf()
}

/// The write lock (holding the writer kept open) and change counter of one
/// archive file.
#[derive(Default)]
pub(super) struct FileState {
    pub(super) lock: Mutex<Option<OpenWriter>>,
    pub(super) generation: AtomicU64,
}

static FILES: LazyLock<Mutex<HashMap<FileKey, Arc<FileState>>>> = LazyLock::new(Mutex::default);

pub(super) fn file_state(key: FileKey) -> Result<Arc<FileState>, VfsError> {
    let mut files = FILES
        .lock()
        .map_err(|_| VfsError::LockPoisoned("archive write locks"))?;
    Ok(files.entry(key).or_default().clone())
}

/// How often lcmd changed the archive file at `path` (with `metadata`) in this
/// process: part of the archive's fingerprint, so an index is never reused
/// after a change, even one within the resolution of the file's times.
pub(super) fn generation(path: &Path, metadata: &fs::Metadata) -> u64 {
    FILES.lock().ok().map_or(0, |files| {
        files
            .get(&file_key(path, metadata))
            .map_or(0, |state| state.generation.load(Ordering::Acquire))
    })
}

/// Whether the user may write the file at `path`.
fn may_write(path: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        rustix::fs::access(path, rustix::fs::Access::WRITE_OK).is_ok()
    }
    #[cfg(not(target_os = "linux"))]
    {
        fs::metadata(path).is_ok_and(|metadata| !metadata.permissions().readonly())
    }
}

/// The `/`-separated form of a path inside an archive ([`ArchiveWriter`]s get
/// [`Path`]s; for formats whose writers take strings).
pub fn slash_path(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn failure(location: &Location, error: WriteFailure) -> VfsError {
    match error {
        WriteFailure::Io(error) => VfsError::from_io(location, error),
        WriteFailure::Cancelled => VfsError::Cancelled,
        WriteFailure::NeedsCheck(reason) => VfsError::Denied(Denial::new(
            DenialCode::ReadOnly(ReadOnlyReason::NeedsCheck),
            format!("{} ({reason})", ReadOnlyReason::NeedsCheck.translated()),
        )),
        WriteFailure::Refused(reason) => VfsError::Denied(Denial::new(
            DenialCode::ReadOnly(ReadOnlyReason::Image(reason)),
            gettext(reason),
        )),
    }
}

/// What checking a volume when it was indexed found (it is not safe to change).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum VolumeCheck {
    /// [`WriteFailure::NeedsCheck`], with its reason.
    NeedsCheck(Arc<str>),
    /// [`WriteFailure::Refused`].
    Refused(&'static str),
}

impl VolumeCheck {
    fn read_only(&self) -> ReadOnlyReason {
        match self {
            Self::NeedsCheck(_) => ReadOnlyReason::NeedsCheck,
            Self::Refused(reason) => ReadOnlyReason::Image(reason),
        }
    }
}

/// A change to make with the archive's writer, at the path (inside the archive)
/// of the location, with the archive's index; it records what it did to the
/// members.
/// One change ([`ArchiveVfs::change`]): it gets the writer, the path as
/// stored ([`Index::stored_path`]), the index holding it, how its file system
/// matches names, and the edits to record.
type Change<'a, T> = dyn FnOnce(
        &mut dyn ArchiveWriter,
        &Path,
        &Index,
        Option<&NameMatch>,
        &mut Vec<Edit>,
    ) -> Result<T, WriteFailure>
    + 'a;

impl ArchiveVfs {
    /// Why the archive `container` (a local file, or an archive inside another
    /// one) cannot be changed at `inner` with `format`; `Ok` when it can. `index`
    /// (the cached index, when there is one) has the result of checking the
    /// volume.
    pub(super) fn write_status(
        &self,
        container: &Location,
        format: &dyn ArchiveFormat,
        index: Option<&Index>,
        inner: &Path,
    ) -> Result<(), ReadOnlyReason> {
        let state = index.and_then(|index| index.state.as_deref());
        if !format.writable_at(state, inner) {
            return Err(format
                .write_refusal_at(state, inner)
                .map_or(ReadOnlyReason::Format, ReadOnlyReason::Image));
        }
        let anew = format.rewriter().is_some();
        if anew && index.is_some_and(|index| index.joined.is_some()) {
            return Err(ReadOnlyReason::Image(super::VOLUMES_READ_ONLY_MESSAGE));
        }
        let path = match container {
            Location::Local(path) if self.routed(container).is_none() => path,
            // Read through another file system (`admin:///…`, the elevation
            // helper): changing the image in place would need its own locking
            // and writes there.
            Location::Local(_) => {
                return Err(ReadOnlyReason::Image(crate::n_!(
                    "Archives and disk images opened with administrator rights cannot be modified"
                )));
            }
            Location::Remote { .. } if anew => {
                return Err(ReadOnlyReason::Image(crate::n_!(
                    "Archives opened through a remote location cannot be modified"
                )));
            }
            Location::Archive { .. } if anew => {
                return Err(ReadOnlyReason::Image(crate::n_!(
                    "Archives inside other archives cannot be modified"
                )));
            }
            Location::Remote { .. } => {
                return Err(ReadOnlyReason::Image(crate::n_!(
                    "Disk images opened through a remote location cannot be modified"
                )));
            }
            _ => return Err(ReadOnlyReason::Nested),
        };
        if let Some(reason) = lcmd_vfs::local::local_info(container).read_only {
            return Err(if reason == ReadOnlyReason::Format {
                ReadOnlyReason::Mount
            } else {
                reason
            });
        }
        if !may_write(path) {
            return Err(ReadOnlyReason::Permission);
        }
        // Written anew next to it. Windows has no such thing for folders.
        #[cfg(target_os = "linux")]
        if anew
            && !fs::canonicalize(path)
                .ok()
                .and_then(|path| path.parent().map(may_write))
                .unwrap_or(true)
        {
            return Err(ReadOnlyReason::Permission);
        }
        if let Some(reason) = index.and_then(|index| volume_refusal(index, inner)) {
            return Err(reason);
        }
        Ok(())
    }

    /// Whether the members at `inner` in `container` (with its `index`) can be
    /// changed: their entries then report their own read-only attribute.
    pub(super) fn members_writable(
        &self,
        container: &Location,
        index: &Index,
        inner: &Path,
    ) -> bool {
        self.write_status(container, index.format.as_ref(), Some(index), inner)
            .is_ok()
    }

    /// Adds the write capabilities to `info` (of `inner` in `container`, with
    /// its cached `index`) when the archive can be changed there, else the
    /// reason; formats that cannot be written keep their info.
    pub(super) fn apply_write_status(
        &self,
        info: &mut FsInfo,
        container: &Location,
        index: &Index,
        inner: &Path,
    ) {
        let format = index.format.as_ref();
        let state = index.state.as_deref();
        if !format.writable_at(state, inner) {
            if let Some(reason) = format.write_refusal_at(state, inner) {
                info.read_only = Some(ReadOnlyReason::Image(reason));
            }
            return;
        }
        match self.write_status(container, format, Some(index), inner) {
            Ok(()) => {
                info.caps |= format.write_caps();
                info.read_only = None;
            }
            Err(reason) => info.read_only = Some(reason),
        }
    }

    /// Checks whether the volume at `inner` (the root, or a deferred folder
    /// just indexed) of the archive `container` with the `index` is safe to
    /// change (only for archives the user could change otherwise): the reason
    /// when it is not.
    pub(super) fn check_volume(
        &self,
        container: &Location,
        index: &Index,
        inner: &Path,
        folder: Option<&Arc<dyn Any + Send + Sync>>,
        cancel: &CancelToken,
    ) -> Option<VolumeCheck> {
        if index.format.rewriter().is_some() {
            return None;
        }
        let root = inner;
        if self
            .write_status(container, index.format.as_ref(), None, root)
            .is_err()
            || !index.format.writable_at(index.state.as_deref(), root)
        {
            return None;
        }
        let Location::Local(path) = container else {
            return None;
        };
        let file = fs::File::open(path).ok()?;
        let context = WriterContext {
            state: index.state.as_deref(),
            folder,
            config: &self.config,
            cancel,
        };
        match index.format.open_writer(file, root, &context) {
            Err(WriteFailure::NeedsCheck(reason)) => {
                Some(VolumeCheck::NeedsCheck(Arc::from(reason)))
            }
            Err(WriteFailure::Refused(reason)) => Some(VolumeCheck::Refused(reason)),
            // Opened only to check: nothing was changed.
            Ok(_) | Err(_) => None,
        }
    }

    /// The archive `location` is in, its path inside, and its index, when it
    /// can be changed there; the error to report otherwise.
    fn writable_member<'a>(
        &self,
        location: &'a Location,
        cancel: &CancelToken,
    ) -> Result<(&'a Location, PathBuf, Arc<Index>), VfsError> {
        let Location::Archive { container, inner } = location else {
            return Err(VfsError::Unsupported);
        };
        let path = location_path(&inner.0, location)?;
        let index = self.index(container, cancel)?;
        let state = index.state.as_deref();
        if !index.format.writable_at(state, &path) {
            return Err(match index.format.write_refusal_at(state, &path) {
                Some(reason) => VfsError::Denied(policy::read_only(
                    ReadOnlyReason::Image(reason),
                    &self.info(location),
                )),
                None => write_refusal(location),
            });
        }
        if let Err(reason) =
            self.write_status(container, index.format.as_ref(), Some(&index), &path)
        {
            let info = self.info(location);
            return Err(VfsError::Denied(policy::read_only(reason, &info)));
        }
        Ok((container, path, index))
    }

    /// The writer kept in `slot` for the archive `container` (with `index`) when
    /// the file is as lcmd left it, else a new one.
    #[allow(clippy::too_many_arguments)]
    fn writer_for(
        &self,
        slot: &mut Option<OpenWriter>,
        container: &Location,
        index: &Index,
        path: &Path,
        folder: Option<&Arc<dyn Any + Send + Sync>>,
        fingerprint: &Fingerprint,
        cancel: &CancelToken,
    ) -> Result<Box<dyn ArchiveWriter>, VfsError> {
        if let Some(open) = slot.take()
            && open.fingerprint == *fingerprint
        {
            let mut writer = open.writer;
            writer
                .recheck(cancel)
                .map_err(|error| failure(container, error))?;
            writer.enter_folder(folder.cloned());
            return Ok(writer);
        }
        let Location::Local(file) = container else {
            return Err(VfsError::Unsupported);
        };
        let device = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(file)
            .map_err(|error| VfsError::from_io(container, error))?;
        let context = WriterContext {
            state: index.state.as_deref(),
            folder,
            config: &self.config,
            cancel,
        };
        index
            .format
            .open_writer(device, path, &context)
            .map_err(|error| failure(container, error))
    }

    /// Makes one change to the archive `location` is in: under the archive's
    /// write lock, with its writer (kept from the last change or opened anew),
    /// synced afterwards. The cached index is brought up to date (or dropped),
    /// those of archives inside it are dropped.
    fn change<T>(&self, location: &Location, change: Box<Change<'_, T>>) -> Result<T, VfsError> {
        let cancel = CancelToken::default();
        let (container, path, _) = self.writable_member(location, &cancel)?;
        let Location::Local(file) = container else {
            return Err(VfsError::Unsupported);
        };
        let metadata = fs::metadata(file).map_err(|error| VfsError::from_io(container, error))?;
        let state = file_state(file_key(file, &metadata))?;
        let mut slot = state
            .lock
            .lock()
            .map_err(|_| VfsError::LockPoisoned("archive write lock"))?;
        // Another writer may have changed the archive while this one waited.
        let index = self.index(container, &cancel)?;
        let fingerprint = self.fingerprint(container)?;
        // The index holding the path's node (a deferred folder's), and the
        // path as stored there: on a file system that ignores case, "big.bin"
        // changes the existing `BIG.BIN` (and keeps its name).
        let (holder, names) = self.holding(container, location, &index, &path, &cancel)?;
        let path = holder.stored_path(&path, names.as_ref());
        let folder = folder_state(&index, &holder);
        let mut writer = self
            .writer_for(
                &mut slot,
                container,
                &index,
                &path,
                folder,
                &fingerprint,
                &cancel,
            )
            .map_err(|error| match error {
                VfsError::Io { source, .. } => VfsError::from_io(location, source),
                other => other,
            })?;
        let mut edits = Vec::new();
        let result = change(writer.as_mut(), &path, &holder, names.as_ref(), &mut edits);
        drop(index);
        drop(holder);
        let synced = writer.sync();
        state.generation.fetch_add(1, Ordering::AcqRel);
        self.invalidate_inside(container);
        let value = result.map_err(|error| failure(location, error));
        let synced = synced.map_err(|error| failure(location, error));
        let after = self.fingerprint(container);
        match (&value, &synced, after) {
            (Ok(_), Ok(()), Ok(after)) => {
                if !self.patch(container, &fingerprint, &after, writer.as_mut(), &edits) {
                    self.invalidate(container);
                }
                *slot = Some(OpenWriter {
                    fingerprint: after,
                    writer,
                });
            }
            // Dropped with the writer: the next change opens a new one and the
            // next listing reads the archive again.
            _ => self.invalidate(container),
        }
        synced?;
        value
    }

    /// Brings the cached index of `container` (built for the archive as it was
    /// with `before`) up to date with `edits`, for the archive as it is now
    /// (`after`); an index still in use elsewhere is copied first. Edits inside
    /// a deferred folder patch that folder's index; other deferred folders keep
    /// theirs when it was built and are built again otherwise (from the archive
    /// as it is now). `false` when it cannot (the index is not cached, an edit
    /// is in a deferred folder not built yet or is the folder itself, or a
    /// member is not where it was asked for).
    fn patch(
        &self,
        container: &Location,
        before: &Fingerprint,
        after: &Fingerprint,
        writer: &mut dyn ArchiveWriter,
        edits: &[Edit],
    ) -> bool {
        let taken = {
            let Ok(mut cache) = self.cache.lock() else {
                return false;
            };
            let Some(position) = cache
                .iter()
                .position(|cached| cached.location == *container && cached.fingerprint == *before)
            else {
                return false;
            };
            cache.remove(position)
        };
        let Some(taken) = taken else {
            return false;
        };
        // Readers that still hold the index keep the old one.
        let mut index = Arc::try_unwrap(taken.index).unwrap_or_else(|shared| (*shared).clone());
        let mut folders: HashMap<PathBuf, Index> = HashMap::new();
        for edit in edits {
            let Some(folder) = edit_folder(&index, edit) else {
                return false;
            };
            let target = match folder {
                EditHolder::Archive => &mut index,
                EditHolder::Folder(folder) => {
                    if !folders.contains_key(&folder) {
                        let Some(subtree) = index
                            .deferred
                            .get(&folder)
                            .and_then(|deferred| deferred.peek())
                        else {
                            return false;
                        };
                        let subtree =
                            Arc::try_unwrap(subtree).unwrap_or_else(|shared| (*shared).clone());
                        folders.insert(folder.clone(), subtree);
                    }
                    let Some(subtree) = folders.get_mut(&folder) else {
                        return false;
                    };
                    subtree
                }
            };
            if apply(target, writer, edit).is_none() {
                return false;
            }
        }
        index.deferred = index
            .deferred
            .iter()
            .map(|(path, deferred)| {
                let loaded = match folders.remove(path) {
                    Some(mut subtree) => {
                        subtree.archive_size = after.size;
                        Some(Ok(Arc::new(subtree)))
                    }
                    None => deferred
                        .loaded
                        .try_lock()
                        .ok()
                        .and_then(|loaded| loaded.clone()),
                };
                let deferred = Deferred::new(deferred.key, loaded);
                (path.clone(), Arc::new(deferred))
            })
            .collect();
        index.archive_size = after.size;
        if let Some(state) = writer.refreshed_state() {
            index.state = Some(state);
        }
        let Ok(mut cache) = self.cache.lock() else {
            return false;
        };
        // Another thread may have read the archive meanwhile.
        cache.retain(|cached| cached.location != *container);
        cache.push_front(Cached {
            location: container.clone(),
            fingerprint: after.clone(),
            index: Arc::new(index),
        });
        true
    }

    /// The index holding the node of `path` in the archive `container` with
    /// `index`: the index of the deferred folder it is inside (built if
    /// needed), else `index`.
    fn holder(
        &self,
        container: &Location,
        location: &Location,
        index: &Arc<Index>,
        path: &Path,
        cancel: &CancelToken,
    ) -> Result<Arc<Index>, VfsError> {
        Ok(self.holding(container, location, index, path, cancel)?.0)
    }

    /// [`ArchiveVfs::holder`] and how the file system holding `path` matches
    /// names ([`super::ArchiveFormat::name_match`]).
    fn holding(
        &self,
        container: &Location,
        location: &Location,
        index: &Arc<Index>,
        path: &Path,
        cancel: &CancelToken,
    ) -> Result<(Arc<Index>, Option<NameMatch>), VfsError> {
        Ok(
            match self.resolve(container, location, index, path, Reach::Inside, cancel)? {
                Some(found) => (found.holder, found.names),
                None => (index.clone(), None),
            },
        )
    }

    /// Drops the cached indexes of `container` and of archives inside it.
    pub(super) fn invalidate(&self, container: &Location) {
        if let Ok(mut cache) = self.cache.lock() {
            cache.retain(|cached| !inside(&cached.location, container, true));
        }
    }

    /// Drops the cached indexes of archives inside `container`.
    fn invalidate_inside(&self, container: &Location) {
        if let Ok(mut cache) = self.cache.lock() {
            cache.retain(|cached| !inside(&cached.location, container, false));
        }
    }

    /// The free and total space of the volume of the archive `container`, when
    /// it can be changed (`None` otherwise, or when it cannot be read). The
    /// first call after the archive changed outside lcmd reads the volume's
    /// allocation table: not for the main thread.
    pub fn free_space(&self, container: &Location, cancel: &CancelToken) -> Option<FreeSpace> {
        let root = Location::Archive {
            container: Box::new(container.clone()),
            inner: crate::location::ArchivePath(PathBuf::new()),
        };
        self.free_space_at(&root, cancel)
    }

    /// [`ArchiveVfs::free_space`] of the volume holding `location` (a location
    /// inside an archive: archives with several volumes, such as the
    /// partitions of a disk image, have the space of each).
    pub fn free_space_at(&self, location: &Location, cancel: &CancelToken) -> Option<FreeSpace> {
        let (container, path, index) = self.writable_member(location, cancel).ok()?;
        if index.format.rewriter().is_some() {
            return None;
        }
        let Location::Local(file) = container else {
            return None;
        };
        let metadata = fs::metadata(file).ok()?;
        let state = file_state(file_key(file, &metadata)).ok()?;
        let mut slot = state.lock.lock().ok()?;
        let index = self.index(container, cancel).ok()?;
        let fingerprint = self.fingerprint(container).ok()?;
        let holder = self
            .holder(container, location, &index, &path, cancel)
            .ok()?;
        let folder = folder_state(&index, &holder);
        let mut writer = self
            .writer_for(
                &mut slot,
                container,
                &index,
                &path,
                folder,
                &fingerprint,
                cancel,
            )
            .ok()?;
        let space = writer.space_at(&path);
        *slot = Some(OpenWriter {
            fingerprint,
            writer,
        });
        space
    }

    pub(super) fn open_member_writer(
        &self,
        location: &Location,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        let cancel = CancelToken::default();
        let (container, path, index) = self.writable_member(location, &cancel)?;
        let parent = path.parent().unwrap_or(Path::new(""));
        let (holder, names) = self.holding(container, location, &index, parent, &cancel)?;
        match holder.find(parent, names.as_ref()).map(|(_, node)| node) {
            Some(node) if node.member.is_dir => {}
            Some(_) => {
                return Err(VfsError::from_io(
                    location,
                    io::ErrorKind::NotADirectory.into(),
                ));
            }
            None => return Err(VfsError::NotFound(location.to_string())),
        }
        let (holder, names) = self.holding(container, location, &index, &path, &cancel)?;
        if holder
            .find(&path, names.as_ref())
            .is_some_and(|(_, node)| node.member.is_dir)
        {
            return Err(VfsError::from_io(
                location,
                io::ErrorKind::IsADirectory.into(),
            ));
        }
        let limit = self
            .free_space_at(location, &cancel)
            .map_or(u64::MAX, |space| space.available);
        Ok(Box::new(MemberWriter {
            vfs: self.clone(),
            location: location.clone(),
            spool: lcmd_vfs::temp::spooled(SPOOL_MEMORY),
            len: 0,
            limit,
            pending: true,
        }))
    }

    pub(super) fn create_member_file(&self, location: &Location) -> Result<(), VfsError> {
        if self.is_rewritten(location) {
            return self.rewrite_file(location, &mut io::empty(), false);
        }
        self.change(
            location,
            Box::new(|writer, path, _, _, edits| {
                let options = FileWrite {
                    now: SystemTime::now(),
                    overwrite: false,
                };
                writer.write_file(
                    path,
                    &mut io::empty(),
                    Some(0),
                    options,
                    &CancelToken::default(),
                )?;
                edits.push(Edit::Changed(path.to_path_buf()));
                Ok(())
            }),
        )
    }

    pub(super) fn create_member_dir(&self, location: &Location) -> Result<(), VfsError> {
        if let Some(done) = self.add_one(location, NewData::Folder, false) {
            return done;
        }
        self.change(
            location,
            Box::new(|writer, path, _, _, edits| {
                writer.create_dir(path, SystemTime::now())?;
                edits.push(Edit::Changed(path.to_path_buf()));
                Ok(())
            }),
        )
    }

    pub(super) fn remove_member(
        &self,
        location: &Location,
        recursive: bool,
    ) -> Result<(), VfsError> {
        let rewritten = self.rewrite_one(location, |path, index| match index.nodes.get(&path) {
            Some(node) if !recursive && !node.children.is_empty() => Err(VfsError::from_io(
                location,
                io::ErrorKind::DirectoryNotEmpty.into(),
            )),
            _ => Ok(Changes {
                delete: vec![path],
                ..Changes::default()
            }),
        });
        if let Some(done) = rewritten {
            return done;
        }
        self.change(
            location,
            Box::new(move |writer, path, index, _, edits| {
                let node = index
                    .nodes
                    .get(path)
                    .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
                edits.push(Edit::Removed(path.to_path_buf()));
                if !node.member.is_dir {
                    return writer.remove_file(path);
                }
                if !recursive {
                    return writer.remove_dir(path);
                }
                // Children before their folders.
                let mut order = Vec::new();
                let mut pending = vec![path.to_path_buf()];
                while let Some(folder) = pending.pop() {
                    if let Some(node) = index.nodes.get(&folder) {
                        for child in &node.children {
                            if index
                                .nodes
                                .get(child)
                                .is_some_and(|node| node.member.is_dir)
                            {
                                pending.push(child.clone());
                            } else {
                                order.push((child.clone(), false));
                            }
                        }
                    }
                    order.push((folder, true));
                }
                // Folders were pushed parents first: delete them in reverse.
                let (files, mut folders): (Vec<_>, Vec<_>) =
                    order.into_iter().partition(|(_, is_dir)| !is_dir);
                folders.reverse();
                for (file, _) in files {
                    writer.remove_file(&file)?;
                }
                for (folder, _) in folders {
                    writer.remove_dir(&folder)?;
                }
                Ok(())
            }),
        )
    }

    pub(super) fn rename_member(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        let (
            Location::Archive {
                container: from_container,
                ..
            },
            Location::Archive {
                container: to_container,
                inner,
            },
        ) = (from, to)
        else {
            return Err(VfsError::Unsupported);
        };
        if from_container != to_container {
            return Err(VfsError::Unsupported);
        }
        let target = location_path(&inner.0, to)?;
        let rewritten = self.rewrite_one(from, |path, _| {
            Ok(Changes {
                rename: vec![(path, target.clone())],
                ..Changes::default()
            })
        });
        if let Some(done) = rewritten {
            return done;
        }
        let (_, source, index) = self.writable_member(from, &CancelToken::default())?;
        self.writable_member(to, &CancelToken::default())?;
        // Deferred folders (partitions) are volumes of their own.
        let folder = |path: &Path| {
            index
                .deferred_for(path)
                .map(|(folder, _)| folder.to_path_buf())
        };
        if folder(&source) != folder(&target) {
            return Err(VfsError::Unsupported);
        }
        drop(index);
        self.change(
            from,
            Box::new(move |writer, path, index, names, edits| {
                // The new name as given (a case-only rename changes the case),
                // in its folder as stored.
                let target = index.stored_parent(&target, names);
                writer.rename(path, &target)?;
                edits.push(Edit::Renamed(path.to_path_buf(), target));
                Ok(())
            }),
        )
    }
}

impl ArchiveVfs {
    /// Whether the archive of `location` is one that is written anew
    /// ([`super::rewritable`]).
    fn is_rewritten(&self, location: &Location) -> bool {
        let Location::Archive { container, .. } = location else {
            return false;
        };
        self.index(container, &CancelToken::default())
            .is_ok_and(|index| index.format.rewriter().is_some())
    }

    /// Stores `data` as the file `location` of such an archive.
    fn rewrite_file(
        &self,
        location: &Location,
        data: &mut dyn Read,
        replace: bool,
    ) -> Result<(), VfsError> {
        let failed = |error| VfsError::from_io(location, error);
        let folder = lcmd_vfs::temp::shared_dir("lcmd-member-").map_err(failed)?;
        let source = folder.path().join("file");
        let size = fs::File::create_new(&source)
            .and_then(|mut file| io::copy(data, &mut file))
            .map_err(failed)?;
        self.add_one(location, NewData::File { source, size }, replace)
            .unwrap_or(Err(VfsError::Unsupported))
    }

    pub(super) fn set_member_modified(
        &self,
        location: &Location,
        modified: SystemTime,
    ) -> Result<(), VfsError> {
        if self.is_rewritten(location) {
            return Err(VfsError::Unsupported);
        }
        self.change(
            location,
            Box::new(move |writer, path, _, _, edits| {
                writer.set_modified(path, modified)?;
                edits.push(Edit::Changed(path.to_path_buf()));
                Ok(())
            }),
        )
    }
}

/// Whether `location` is `container` (when `itself`) or an archive inside it.
fn inside(mut location: &Location, container: &Location, itself: bool) -> bool {
    if location == container {
        return itself;
    }
    loop {
        match location {
            Location::Archive {
                container: outer, ..
            } => {
                if **outer == *container {
                    return true;
                }
                location = outer;
            }
            _ => return false,
        }
    }
}

/// Brings `index` up to date with `edit`, asking `writer` for the members it
/// touched; `None` when a member is not stored where it was asked for.
fn apply(index: &mut Index, writer: &mut dyn ArchiveWriter, edit: &Edit) -> Option<()> {
    match edit {
        Edit::Changed(path) => {
            let (stored, member) = writer.member(path).ok()?;
            if stored != *path {
                return None;
            }
            put(index, path, member)
        }
        Edit::Removed(path) => {
            let parent = path.parent()?;
            index
                .nodes
                .get_mut(parent)?
                .children
                .retain(|child| child != path);
            for removed in subtree(index, path) {
                index.nodes.remove(&removed);
            }
            Some(())
        }
        Edit::Renamed(from, to) => {
            let (stored, member) = writer.member(to).ok()?;
            if stored != *to || from.as_os_str().is_empty() {
                return None;
            }
            let moved: Vec<(PathBuf, Node)> = subtree(index, from)
                .into_iter()
                .filter_map(|old| {
                    let node = index.nodes.remove(&old)?;
                    Some((old, node))
                })
                .collect();
            index
                .nodes
                .get_mut(from.parent()?)?
                .children
                .retain(|child| child != from);
            let renamed =
                |old: &Path| -> Option<PathBuf> { Some(to.join(old.strip_prefix(from).ok()?)) };
            for (old, mut node) in moved {
                let new = renamed(&old)?;
                node.children = node
                    .children
                    .iter()
                    .map(|child| renamed(child))
                    .collect::<Option<_>>()?;
                index.nodes.insert(new, node);
            }
            let parent = index.nodes.get_mut(to.parent()?)?;
            if !parent.children.contains(to) {
                parent.children.push(to.clone());
            }
            index.nodes.get_mut(to)?.member = member;
            Some(())
        }
    }
}

/// The state of the deferred folder `holder` (the index holding a path of
/// the archive whose own index is `index`), `None` when the path is in no
/// deferred folder.
fn folder_state<'a>(
    index: &Arc<Index>,
    holder: &'a Arc<Index>,
) -> Option<&'a Arc<dyn Any + Send + Sync>> {
    if Arc::ptr_eq(index, holder) {
        None
    } else {
        holder.state.as_ref()
    }
}

/// Drops the writers kept for the next change that hold keys of encrypted
/// images or volumes ([`ArchiveWriter::holds_keys`]), except those in use:
/// called when the passwords are forgotten. The next change opens a new
/// writer, which needs the key again.
pub(super) fn forget_writers() {
    let Ok(files) = FILES.lock() else {
        return;
    };
    for state in files.values() {
        if let Ok(mut slot) = state.lock.try_lock()
            && slot.as_ref().is_some_and(|open| open.writer.holds_keys())
        {
            *slot = None;
        }
    }
}

/// Why the volume of the archive of `index`, or the deferred folder (a
/// partition) holding `inner`, was found not safe to change when it was
/// indexed.
fn volume_refusal(index: &Index, inner: &Path) -> Option<ReadOnlyReason> {
    if let Some(check) = &index.volume_check {
        return Some(check.read_only());
    }
    index
        .deferred_for(inner)
        .and_then(|(_, deferred)| deferred.peek())
        .and_then(|subtree| subtree.volume_check.as_ref().map(VolumeCheck::read_only))
}

/// The index holding what an edit touched.
#[derive(PartialEq, Eq)]
enum EditHolder {
    /// The archive's own index.
    Archive,
    /// The index of this deferred folder (a partition).
    Folder(PathBuf),
}

/// The index that holds what `edit` touched; `None` when the edit is a
/// deferred folder itself or spans two of them.
fn edit_folder(index: &Index, edit: &Edit) -> Option<EditHolder> {
    let folder = |path: &Path| -> Option<EditHolder> {
        match index.deferred_for(path) {
            None => Some(EditHolder::Archive),
            Some((folder, _)) if folder == path => None,
            Some((folder, _)) => Some(EditHolder::Folder(folder.to_path_buf())),
        }
    };
    match edit {
        Edit::Changed(path) | Edit::Removed(path) => folder(path),
        Edit::Renamed(from, to) => {
            let from = folder(from)?;
            (folder(to)? == from).then_some(from)
        }
    }
}

/// Puts the member `member` at `path` into `index` (its parent folder must be
/// there), keeping the contents of a folder that was there.
fn put(index: &mut Index, path: &Path, member: Member) -> Option<()> {
    if let Some(node) = index.nodes.get_mut(path) {
        node.member = member;
        node.explicit = true;
        return Some(());
    }
    let parent = index.nodes.get_mut(path.parent()?)?;
    if !parent.member.is_dir {
        return None;
    }
    parent.children.push(path.to_path_buf());
    index.nodes.insert(
        path.to_path_buf(),
        Node {
            member,
            children: Vec::new(),
            explicit: true,
        },
    );
    Some(())
}

/// `path` and everything below it in `index`.
fn subtree(index: &Index, path: &Path) -> Vec<PathBuf> {
    let mut all = Vec::new();
    let mut pending = vec![path.to_path_buf()];
    while let Some(next) = pending.pop() {
        if let Some(node) = index.nodes.get(&next) {
            pending.extend(node.children.iter().cloned());
            all.push(next);
        }
    }
    all
}

/// The writer of [`Vfs::open_write`]: spools the data, stores it on `flush`.
struct MemberWriter {
    vfs: ArchiveVfs,
    location: Location,
    spool: tempfile::SpooledTempFile,
    len: u64,
    /// The volume's free space when the writer was opened.
    limit: u64,
    /// Data (or the empty file) not stored yet.
    pending: bool,
}

impl MemberWriter {
    fn no_space(&self) -> io::Error {
        io::Error::new(
            io::ErrorKind::StorageFull,
            // Translators: {location} is a file inside a disk image.
            gettext("Not enough free space in the disk image for {location}")
                .fill(&[("location", &self.location)]),
        )
    }
}

impl Write for MemberWriter {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if self.len.saturating_add(buffer.len() as u64) > self.limit {
            return Err(self.no_space());
        }
        let written = self.spool.write(buffer)?;
        self.len += written as u64;
        self.pending = true;
        Ok(written)
    }

    /// Stores everything written so far as the file (replacing a file of
    /// exactly that name).
    fn flush(&mut self) -> io::Result<()> {
        if !self.pending {
            return Ok(());
        }
        self.spool.flush()?;
        self.spool.seek(SeekFrom::Start(0))?;
        let len = self.len;
        let spool = &mut self.spool;
        let result = if self.vfs.is_rewritten(&self.location) {
            self.vfs
                .rewrite_file(&self.location, &mut spool.take(len), true)
        } else {
            self.vfs.change(
                &self.location,
                Box::new(move |writer, path, index, _, edits| {
                    // `path` is as stored: on a file system that ignores case,
                    // "big.bin" replaces the existing `BIG.BIN`, keeping its name
                    // (as Windows does), and the copy job asked about it (its
                    // lookup found `BIG.BIN` the same way).
                    let options = FileWrite {
                        now: SystemTime::now(),
                        overwrite: index.nodes.contains_key(path),
                    };
                    let mut data = spool.take(len);
                    writer.write_file(
                        path,
                        &mut data,
                        Some(len),
                        options,
                        &CancelToken::default(),
                    )?;
                    edits.push(Edit::Changed(path.to_path_buf()));
                    Ok(())
                }),
            )
        };
        self.spool.seek(SeekFrom::End(0))?;
        match result {
            Ok(()) => {
                self.pending = false;
                Ok(())
            }
            Err(VfsError::Io { source, .. }) => Err(source),
            Err(VfsError::NotFound(_)) => Err(io::ErrorKind::NotFound.into()),
            Err(error) => Err(io::Error::other(error)),
        }
    }
}

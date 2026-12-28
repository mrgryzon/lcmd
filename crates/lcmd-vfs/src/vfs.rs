use std::io::{Read, Seek, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::{Entry, EntryKey, Location, VfsError};

pub use crate::info;
pub use crate::info::{
    CaseSensitivity, DirectoryModel, FsInfo, FsKind, FsTraits, HiddenModel, NameLength,
    NameProblem, NameRules, PathStyle, PermissionModel, ReadOnlyReason, WINDOWS_FORBIDDEN_CHARS,
    WINDOWS_RESERVED_NAMES,
};

pub trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}

bitflags::bitflags! {
    /// What a file system can do. A flag says the backend supports the operation in
    /// general; [`FsInfo::caps`] can narrow it per location (e.g. a read-only mount).
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub struct VfsCaps: u32 {
        /// List directories, stat entries and open files for reading.
        const READ = 1 << 0;
        /// Create and overwrite files (`open_write`).
        const WRITE = 1 << 1;
        /// Rename an entry within its directory.
        const RENAME = 1 << 2;
        /// Create symbolic links, and report them as such.
        const SYMLINK = 1 << 3;
        /// Move entries to a trash instead of deleting them.
        const TRASH = 1 << 4;
        /// Watch directories for changes.
        const WATCH = 1 << 5;
        /// Change Unix permission bits (or the read-only attribute).
        const PERMISSIONS = 1 << 6;
        /// Create directories (`create_dir`).
        const CREATE_DIR = 1 << 7;
        /// Delete files and directories (`remove`).
        const REMOVE = 1 << 8;
        /// Rename an entry into another directory of the same file system without
        /// copying (`rename` across directories).
        const MOVE = 1 << 9;
        /// Create hard links.
        const HARDLINK = 1 << 10;
        /// Change owner and group.
        const OWNERSHIP = 1 << 11;
        /// Set modification and access times.
        const SET_TIMES = 1 << 12;
        /// Set Windows-style attributes (hidden, system, archive, read-only).
        const SET_ATTRIBUTES = 1 << 13;
        /// Reads support cheap random access (seeking does not re-read or extract).
        const SEEK = 1 << 14;
        /// Locations map to native paths usable by external tools, the terminal and
        /// default applications.
        const LOCAL_PATH = 1 << 15;
        /// Copies within the file system can be done by the server or kernel without
        /// streaming the data through lcmd.
        const SERVER_SIDE_COPY = 1 << 16;
        /// The location is a trash bin: its entries can be restored to where they
        /// were deleted from and the bin can be emptied (see [`crate::trash`]).
        const TRASH_BIN = 1 << 17;
        /// `open_write` replaces the destination atomically when the writer is
        /// flushed: readers see the old or the new content, never a partial file,
        /// and a writer dropped without a successful flush leaves the old content
        /// (object stores). Copies then write in place instead of through a
        /// temporary name and a rename.
        const ATOMIC_REPLACE = 1 << 18;
        /// Operations run with administrator rights in the elevation helper
        /// ([`crate::elevate::helper`]), not in lcmd's process. Programs lcmd starts
        /// on these paths (the external editor, archive tools, applications, the
        /// terminal) still run as the user, so the operation policy refuses those
        /// that would only work with the helper's rights.
        const ELEVATED = 1 << 19;
        /// Without native paths, the attribute job (`lcmd_core::perms`) can still
        /// change permissions and modification times here, through
        /// [`Vfs::set_entry_attributes`] (the built-in SFTP client).
        const CHANGE_ATTRIBUTES = 1 << 20;
        /// Files can be deleted here ([`VfsCaps::REMOVE`]) but folders cannot
        /// (file systems of plugins), so nothing that would delete one is
        /// started. A restriction, not an ability.
        const KEEPS_FOLDERS = 1 << 21;
    }
}

#[derive(Clone, Default)]
pub struct CancelToken {
    cancelled: Arc<AtomicBool>,
    parent: Option<Arc<CancelToken>>,
    /// Entries found so far by a long read (see [`CancelToken::progress`]);
    /// shared with the clones and children of the token.
    progress: Arc<AtomicU64>,
    /// Signs of life of a long read besides the entries it counts (see
    /// [`CancelToken::tick`]); shared like `progress`.
    ticks: Arc<AtomicU64>,
}

impl CancelToken {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
            || self
                .parent
                .as_ref()
                .is_some_and(|parent| parent.is_cancelled())
    }

    /// Returns a token that is cancelled with this one but can also be cancelled on its own.
    /// It shares the progress counter, so the owner of the root token sees it.
    #[must_use]
    pub fn child(&self) -> Self {
        Self {
            cancelled: Arc::default(),
            parent: Some(Arc::new(self.clone())),
            progress: Arc::clone(&self.progress),
            ticks: Arc::clone(&self.ticks),
        }
    }

    /// Whether `other` is a clone of this token (not a child).
    pub fn is_same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.cancelled, &other.cancelled)
    }

    /// Counts `entries` more entries found by the operation that holds this
    /// token (an archive indexer); a relaxed atomic add, cheap enough to call
    /// for every entry.
    pub fn add_progress(&self, entries: u64) {
        self.progress.fetch_add(entries, Ordering::Relaxed);
    }

    /// How many entries the operation has found so far: the UI polls it to show
    /// that a long read (a disk image with a million files) is not stuck.
    pub fn progress(&self) -> u64 {
        self.progress.load(Ordering::Relaxed)
    }

    /// Says that the read is still being answered (some data arrived, or it
    /// waits for something of its own), without counting an entry.
    pub fn tick(&self) {
        self.ticks.fetch_add(1, Ordering::Relaxed);
    }

    /// Changes whenever the read made progress: entries counted or
    /// [`CancelToken::tick`]. A read whose value stays the same for long is
    /// taken as stalled.
    pub fn activity(&self) -> u64 {
        self.progress()
            .wrapping_add(self.ticks.load(Ordering::Relaxed))
    }
}

pub struct WriteOpts;

/// What a move to the trash made, as `(original path, location in the trash)`:
/// see [`Vfs::watch_trash`].
pub type TrashArrivals = Box<dyn FnOnce() -> Vec<(std::path::PathBuf, Location)> + Send + 'static>;

pub trait Vfs: Send + Sync {
    /// What the backend supports in general.
    fn capabilities(&self) -> VfsCaps;
    /// What the file system at `location` is and can do. The default describes an
    /// unknown backend from [`Vfs::capabilities`] ([`FsInfo::basic`]). Implementations
    /// must keep `info(location).caps` a subset of `capabilities()`.
    fn info(&self, location: &Location) -> FsInfo {
        let _ = location;
        FsInfo::basic(self.capabilities())
    }
    /// Whether [`Vfs::info`] of `location` is certainly that of the folder it is
    /// in: a plain entry, not a link or a mount point. It must be much cheaper
    /// than `info`; [`VfsRegistry::check`](crate::VfsRegistry::check) then asks once
    /// for the folder instead of once for each of its entries. `false`, the
    /// default, whenever that is not known.
    fn described_by_folder(&self, _location: &Location) -> bool {
        false
    }
    /// Whether `location` can be opened again after the application restarted, from
    /// the location alone. The session saves only such locations (see
    /// [`VfsRegistry::is_restorable`](crate::VfsRegistry::is_restorable)).
    ///
    /// The default is `true` for every location except a [`Location::Virtual`] one:
    /// virtual folders usually stand for in-memory state (search results, a disk
    /// usage scan) that a new process does not have. A provider whose virtual
    /// locations can be rebuilt from their id alone overrides this to return `true`.
    fn restorable(&self, location: &Location) -> bool {
        !matches!(location, Location::Virtual { .. })
    }
    /// Where the data of `location` really is, and the file system that serves
    /// it, when this one only shows what another holds (an item of the trash).
    fn backing(&self, _location: &Location) -> Option<(Location, std::sync::Arc<dyn Vfs>)> {
        None
    }
    /// The file or link of this computer that holds `location`, when this file
    /// system only shows what another holds and this process can see it (an item of
    /// the trash): where a link in it leads is found from there.
    fn local_data(&self, _location: &Location) -> Option<std::path::PathBuf> {
        None
    }
    /// A view of this file system for one job, which may remember what it
    /// looked up (the trash lists itself once). `None`: use this one.
    fn for_job(&self) -> Option<std::sync::Arc<dyn Vfs>> {
        None
    }
    /// A value that differs once the listing of `location` may have changed, told
    /// without listing it (the trash), and when the newest of the changes it sees
    /// was made. `None`: it cannot be told.
    fn change_stamp(&self, _location: &Location) -> Option<(u64, std::time::SystemTime)> {
        None
    }
    /// For the trash, before the files `sources` are moved there: what tells
    /// afterwards which items they became, without listing the whole trash.
    /// `None`: list it before and after.
    fn watch_trash(&self, _sources: &[std::path::PathBuf]) -> Option<TrashArrivals> {
        None
    }

    /// Where an item of the trash was, byte for byte: its entry shows it as
    /// text. `None` for anything but an item of the trash.
    fn trash_original(&self, _location: &Location) -> Option<std::path::PathBuf> {
        None
    }

    /// Whether what is listed here can be opened here. False for a trash that
    /// only names its items: they have to be restored first.
    fn opens_items(&self) -> bool {
        true
    }
    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError>;
    fn stat(&self, location: &Location) -> Result<Entry, VfsError>;
    fn stat_with_cancel(
        &self,
        location: &Location,
        cancel: &CancelToken,
    ) -> Result<Entry, VfsError> {
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        self.stat(location)
    }
    /// [`Self::stat_with_cancel`] as the file is now, for a file system that
    /// answers from a listing it remembers: what a move asks before it removes
    /// a source. Only kind, size and time of a file need to be told.
    fn stat_fresh(&self, location: &Location, cancel: &CancelToken) -> Result<Entry, VfsError> {
        self.stat_with_cancel(location, cancel)
    }
    fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError>;
    fn open_read_with_cancel(
        &self,
        location: &Location,
        cancel: &CancelToken,
    ) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        self.open_read(location)
    }
    fn open_write(
        &self,
        location: &Location,
        _opts: WriteOpts,
    ) -> Result<Box<dyn Write + Send>, VfsError>;
    /// [`Vfs::open_write`] for a writer that stops when `cancel` is cancelled,
    /// also while the file is being stored ([`Write::flush`]). A writer that
    /// failed for that may or may not have stored the file. The default only
    /// looks at `cancel` before it opens.
    fn open_write_with_cancel(
        &self,
        location: &Location,
        opts: WriteOpts,
        cancel: &CancelToken,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        self.open_write(location, opts)
    }
    /// Connects again to the server of `location`, whose connection was lost,
    /// without asking anything: a saved password or a key may do. Whether it
    /// is connected now. `false` is the default: a backend that connects by
    /// itself needs no call. Blocks for a few seconds at most.
    fn reconnect(&self, _location: &Location) -> bool {
        false
    }
    /// Whether [`Self::open_append`] works for the file at `location`: the
    /// backend can keep the bytes a file holds and write after them (resuming
    /// a copy that stopped part-way). `false` is the default; archives, disk
    /// images and cloud storage never append.
    fn supports_append(&self, _location: &Location) -> bool {
        false
    }
    /// Opens the existing file at `location` for writing after its first
    /// `offset` bytes, which stay as they are (the file is cut to `offset`
    /// bytes first when it is longer). Backends that cannot say
    /// [`VfsError::Unsupported`], the default.
    ///
    /// # Errors
    /// [`VfsError::Unsupported`], or the error of the backend.
    fn open_append(
        &self,
        _location: &Location,
        _offset: u64,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        Err(VfsError::Unsupported)
    }
    /// [`Vfs::open_append`], cancelled like [`Vfs::open_write_with_cancel`].
    fn open_append_with_cancel(
        &self,
        location: &Location,
        offset: u64,
        cancel: &CancelToken,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        self.open_append(location, offset)
    }
    /// What deleting at `location` means, when it is not that the items are gone
    /// for good: a sentence in the user's language, to be shown as plain text in
    /// place of lcmd's words about permanent deletion.
    fn remove_note(&self, location: &Location) -> Option<String> {
        let _ = location;
        None
    }
    fn create_dir(&self, location: &Location) -> Result<(), VfsError>;
    /// Creates the folder `location` itself, failing with
    /// [`VfsError::already_exists`] when the name is taken (also by a link),
    /// and from the first moment with no permission bits but `mode` (when
    /// given; the umask may take some away). A copy makes the folders whose
    /// permissions it keeps with it. The default is unsupported: such a
    /// caller uses [`Vfs::create_dir`] and [`Vfs::set_permissions`].
    fn create_new_dir(&self, location: &Location, mode: Option<u32>) -> Result<(), VfsError> {
        let _ = (location, mode);
        Err(VfsError::Unsupported)
    }
    /// [`Vfs::open_write_with_cancel`] for a new file under a name the caller has
    /// just made up, which gets the Unix permission bits `mode` (when given)
    /// once it is complete ([`Vfs::set_permissions`]). A backend that can makes
    /// it so that nobody whom they close it to can open it until then
    /// ([`closes_to_others`]); one whose server refuses that writes it all the
    /// same. The default ignores `mode`.
    fn open_new_with_mode(
        &self,
        location: &Location,
        mode: Option<u32>,
        cancel: &CancelToken,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        let _ = mode;
        self.open_write_with_cancel(location, WriteOpts, cancel)
    }
    /// Creates an empty file; fails with [`VfsError::already_exists`] when the name is
    /// taken. Backends create atomically where they can; the default checks first
    /// and writes second, which is only as safe as the check.
    fn create_file(&self, location: &Location) -> Result<(), VfsError> {
        match self.stat(location) {
            Ok(_) => return Err(VfsError::already_exists(location)),
            Err(missing) if missing.is_not_found() => {}
            Err(error) => return Err(error),
        }
        let mut writer = self.open_write(location, WriteOpts)?;
        writer
            .flush()
            .map_err(|error| VfsError::from_io(location, error))
    }
    /// Sets the modification time of the file or folder at `location` (copy jobs
    /// keep the source's time with it on backends other than local files).
    /// Backends that cannot set times say [`VfsError::Unsupported`], the
    /// default; jobs then leave the time the backend gave.
    fn set_modified(
        &self,
        location: &Location,
        modified: std::time::SystemTime,
    ) -> Result<(), VfsError> {
        let _ = (location, modified);
        Err(VfsError::Unsupported)
    }
    fn remove(&self, location: &Location, recursive: bool) -> Result<(), VfsError>;
    /// Removes `location` and, for a folder, everything in it, as a delete job does:
    /// `read_only` says what to do about the user's own read-only folders inside,
    /// which only a backend with Unix permissions has. The default is
    /// [`Vfs::remove`] (recursive).
    ///
    /// `cancel` is checked for every entry the walk meets: a cancelled removal
    /// stops there (what is removed stays removed). A backend that counts
    /// the entries it removes reports them with [`CancelToken::add_progress`],
    /// which the delete job shows.
    ///
    /// # Errors
    ///
    /// [`VfsError::ReadOnlyFolders`] (with [`ReadOnlyFolders::Ask`], before anything
    /// is removed) when there are such folders; [`VfsError::Mounted`] when something
    /// is mounted at a local folder or inside it; [`VfsError::Cancelled`] when
    /// `cancel` stopped it; else as [`Vfs::remove`].
    fn remove_tree(
        &self,
        location: &Location,
        read_only: ReadOnlyFolders,
        cancel: &CancelToken,
    ) -> Result<(), VfsError> {
        let _ = read_only;
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        self.remove(location, true)
    }
    fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError>;
    /// [`Vfs::rename`] that never replaces: "already exists"
    /// ([`VfsError::is_already_exists`]) when anything is at `to`. In one step where
    /// the backend can; the default looks at `to` right before.
    fn rename_new(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        match self.stat(to) {
            Ok(_) => Err(VfsError::already_exists(to)),
            Err(missing) if missing.is_not_found() => self.rename(from, to),
            Err(error) => Err(error),
        }
    }
    /// Copies the file `from` to `to` without streaming the data through lcmd (the
    /// server copies it), replacing `to`. Both locations are this backend's. Only
    /// called when [`FsInfo::caps`] has [`VfsCaps::SERVER_SIDE_COPY`]; a backend that
    /// cannot copy this pair (other accounts, other servers) returns
    /// [`VfsError::Unsupported`] and the caller streams the data instead. The default
    /// is unsupported.
    fn copy_file(
        &self,
        from: &Location,
        to: &Location,
        cancel: &CancelToken,
    ) -> Result<(), VfsError> {
        let _ = (from, to, cancel);
        Err(VfsError::Unsupported)
    }
    /// [`Vfs::copy_file`] that reports progress: `progress` receives the bytes of
    /// the file copied so far (growing; not every backend reports any). The default
    /// is [`Vfs::copy_file`] without reports.
    fn copy_file_with_progress(
        &self,
        from: &Location,
        to: &Location,
        cancel: &CancelToken,
        progress: &mut dyn FnMut(u64),
    ) -> Result<(), VfsError> {
        let _ = progress;
        self.copy_file(from, to, cancel)
    }
    /// [`Vfs::copy_file_with_progress`] for a file that gets the Unix permission
    /// bits `mode` afterwards ([`Vfs::set_permissions`]): a backend that can makes
    /// the copy so that nobody whom they close it to can open it until then. The
    /// default ignores `mode`.
    fn copy_file_with_mode(
        &self,
        from: &Location,
        to: &Location,
        mode: Option<u32>,
        cancel: &CancelToken,
        progress: &mut dyn FnMut(u64),
    ) -> Result<(), VfsError> {
        let _ = mode;
        self.copy_file_with_progress(from, to, cancel, progress)
    }
    /// [`Vfs::copy_file_with_mode`] that never replaces: "already exists"
    /// ([`VfsError::is_already_exists`]) when anything is at `to` once the data is
    /// copied. The default looks at `to` before the copy.
    fn copy_file_new(
        &self,
        from: &Location,
        to: &Location,
        mode: Option<u32>,
        cancel: &CancelToken,
        progress: &mut dyn FnMut(u64),
    ) -> Result<(), VfsError> {
        match self.stat_with_cancel(to, cancel) {
            Ok(_) => Err(VfsError::already_exists(to)),
            Err(missing) if missing.is_not_found() => {
                self.copy_file_with_mode(from, to, mode, cancel, progress)
            }
            Err(error) => Err(error),
        }
    }
    /// Whether this backend is lcmd's own access to local files ([`LocalVfs`]): its
    /// `Location::Local` paths may then be used directly with `std::fs` (the copy
    /// engine's fast paths, external tools). `false` for every other backend, also
    /// for local files reached through the elevation helper.
    fn native_paths(&self) -> bool {
        false
    }
    /// Creates a symbolic link at `location` that stores `target` (as given, not
    /// resolved). Fails when the name is taken. The default is unsupported.
    fn create_symlink(
        &self,
        location: &Location,
        target: &std::path::Path,
    ) -> Result<(), VfsError> {
        let _ = (location, target);
        Err(VfsError::Unsupported)
    }
    /// Creates a hard link at `link` to the existing file `existing` (both this
    /// backend's). The default is unsupported.
    fn hard_link(&self, existing: &Location, link: &Location) -> Result<(), VfsError> {
        let _ = (existing, link);
        Err(VfsError::Unsupported)
    }
    /// Sets the Unix permission bits (`mode & 0o7777`) of `location`. The default is
    /// unsupported; callers that only keep a source's mode ignore that.
    fn set_permissions(&self, location: &Location, mode: u32) -> Result<(), VfsError> {
        let _ = (location, mode);
        Err(VfsError::Unsupported)
    }
    /// Sets the Unix permission bits and the modification time (each when given) of
    /// the entry at `location` itself: unlike [`Vfs::set_permissions`] and
    /// [`Vfs::set_modified`] it never follows a symbolic link. Backends with
    /// [`VfsCaps::CHANGE_ATTRIBUTES`] implement it; the default is unsupported,
    /// which is also the answer for a link whose own attributes cannot be changed.
    fn set_entry_attributes(
        &self,
        location: &Location,
        mode: Option<u32>,
        modified: Option<std::time::SystemTime>,
    ) -> Result<(), VfsError> {
        let _ = (location, mode, modified);
        Err(VfsError::Unsupported)
    }
}

/// Whether the permission bits `mode` keep the group or others from reading a
/// file, as a new file on a server usually does not: writing one then has to
/// start private ([`Vfs::open_new_with_mode`]).
#[must_use]
pub fn closes_to_others(mode: u32) -> bool {
    mode & 0o044 != 0o044
}

/// The permission bits of a file that gets `mode` when it is complete, while it
/// is written: its owner can write it, and nothing is run from it.
#[must_use]
pub fn mode_while_written(mode: u32) -> u32 {
    mode & 0o666 | 0o600
}

/// What [`Vfs::remove_tree`] does about read-only folders of the current user
/// inside the removed folder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReadOnlyFolders {
    /// Fail with [`VfsError::ReadOnlyFolders`] before removing anything, so the user
    /// can be asked.
    #[default]
    Ask,
    /// Make them writable and remove them (the user agreed).
    MakeWritable,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DirectorySize {
    pub files: u64,
    pub directories: u64,
    pub bytes: u64,
}

pub fn calculate_directory_size(
    vfs: &dyn Vfs,
    root: &Location,
    cancel: &CancelToken,
) -> Result<DirectorySize, VfsError> {
    let first = vfs.stat(root)?;
    let mut result = DirectorySize::default();
    let mut pending = vec![root.clone()];
    if first.is_dir() {
        result.directories = 1;
    } else {
        result.files = 1;
        result.bytes = first.size.unwrap_or_default();
        return Ok(result);
    }

    while let Some(directory) = pending.pop() {
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        vfs.read_dir(&directory, cancel, &mut |entries| {
            for entry in entries {
                if entry.is_dir() {
                    result.directories = result.directories.saturating_add(1);
                    pending.push(entry.location);
                } else {
                    result.files = result.files.saturating_add(1);
                    result.bytes = result.bytes.saturating_add(entry.size.unwrap_or_default());
                }
            }
        })?;
    }
    Ok(result)
}

#[derive(Clone, Debug)]
pub enum ListingDelta {
    Added(Arc<Entry>),
    Removed(EntryKey),
    Changed(Arc<Entry>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FreeSpace {
    /// Bytes available to the current user, which may exclude reserved space.
    pub available: u64,
    pub total: u64,
}

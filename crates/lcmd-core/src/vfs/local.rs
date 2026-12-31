use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter};
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(crate) use lcmd_vfs::local::local_properties;
use lcmd_vfs::local::{local_capabilities, local_info, local_traits};

use crate::VfsError;
use crate::entry::{Attrs, Entry, EntryKind};
use crate::i18n::{Fill as _, gettext};
use crate::location::Location;
use crate::property::{Properties, PropertyKey, PropertyValue, keys};
use crate::vfs::{CancelToken, FsInfo, ReadOnlyFolders, ReadSeek, Vfs, VfsCaps, WriteOpts};

#[derive(Clone, Copy, Debug, Default)]
pub struct LocalVfs;

/// Mode, owner and group from Unix metadata (`None` elsewhere).
fn unix_ids(metadata: &fs::Metadata) -> (Option<u32>, Option<u32>, Option<u32>) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (
            Some(metadata.mode()),
            Some(metadata.uid()),
            Some(metadata.gid()),
        )
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        (None, None, None)
    }
}

fn pair(key: &'static str, value: PropertyValue) -> (PropertyKey, PropertyValue) {
    (PropertyKey::from_static(key), value)
}

/// `seconds` and `nanos` since the epoch as a `SystemTime`, `None` if out of range.
#[cfg(unix)]
fn unix_time(seconds: i64, nanos: i64) -> Option<SystemTime> {
    let base = match u64::try_from(seconds) {
        Ok(seconds) => UNIX_EPOCH.checked_add(Duration::from_secs(seconds)),
        Err(_) => UNIX_EPOCH.checked_sub(Duration::from_secs(seconds.unsigned_abs())),
    }?;
    base.checked_add(Duration::from_nanos(u64::try_from(nanos).ok()?))
}

/// The extra properties of an entry, taken from metadata that was read anyway (no
/// extra system call). On Unix: `accessed` and `unix.allocated/ctime/dev/inode/nlink`, listed in
/// key order so the common case is a single allocation.
fn extra_properties(metadata: &fs::Metadata) -> Properties {
    let accessed = metadata
        .accessed()
        .ok()
        .map(|time| pair(keys::ACCESSED, PropertyValue::Time(time)));
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let pairs = [
            accessed,
            Some(pair(
                keys::UNIX_ALLOCATED,
                PropertyValue::Size(metadata.blocks().saturating_mul(512)),
            )),
            unix_time(metadata.ctime(), metadata.ctime_nsec())
                .map(|time| pair(keys::UNIX_CTIME, PropertyValue::Time(time))),
            Some(pair(keys::UNIX_DEV, PropertyValue::UInt(metadata.dev()))),
            Some(pair(keys::UNIX_INODE, PropertyValue::UInt(metadata.ino()))),
            Some(pair(
                keys::UNIX_NLINK,
                PropertyValue::UInt(metadata.nlink()),
            )),
        ];
        if let [Some(a), Some(b), Some(c), Some(d), Some(e), Some(f)] = pairs {
            Properties::new([a, b, c, d, e, f])
        } else {
            pairs.into_iter().flatten().collect()
        }
    }
    #[cfg(not(unix))]
    {
        // Windows attributes are a field (`Attrs::windows_flags`), exposed as `win.*`.
        accessed.map_or_else(Properties::empty, |accessed| Properties::new([accessed]))
    }
}

#[cfg(target_os = "linux")]
pub(crate) mod read_only;
#[cfg(all(test, target_os = "linux"))]
mod rename_failure_tests;
#[cfg(any(not(target_os = "linux"), test))]
mod windows_remove;
// Windows also removes read-only entries on FAT32 and exFAT.
#[cfg(all(not(windows), not(target_os = "linux")))]
use std::fs::remove_dir_all;
#[cfg(not(windows))]
use std::fs::{remove_dir, remove_file};
#[cfg(windows)]
use windows_remove::{remove_dir, remove_dir_all, remove_file};

/// The mount a local path is on, for display (file-system properties).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MountDetails {
    pub mount_point: std::path::PathBuf,
    /// The type as the kernel names it (`ext4`, `vfat`, `fuse.sshfs`).
    pub fs_type: String,
    /// The mount source (`/dev/sda1`, `//server/share`, `tmpfs`).
    pub source: String,
    /// The device number as `major:minor`.
    pub device: String,
    pub read_only: bool,
}

impl LocalVfs {
    /// The mount containing `path` (symbolic links resolved). Linux only (from
    /// `/proc/self/mountinfo`, cached briefly); `None` elsewhere or when unknown.
    pub fn mount_of(path: &Path) -> Option<MountDetails> {
        #[cfg(target_os = "linux")]
        {
            lcmd_vfs::local::mounts::lookup(path).map(|description| MountDetails {
                mount_point: description.mount.point,
                fs_type: description.mount.fs_type,
                source: description.mount.source,
                device: description.mount.device,
                read_only: description.mount.read_only,
            })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = path;
            None
        }
    }

    /// Whether the mode bits of files at `path` mean something: `false` on Linux
    /// for file systems without Unix permissions (FAT, exFAT, SMB shares without
    /// the Unix extensions, SMB and other non-POSIX `GVfs` locations), where the
    /// kernel makes every file look alike (often `0755`, executable). `true`
    /// on other Unix systems and when unknown; `false` on Windows.
    #[must_use]
    pub fn keeps_unix_modes(path: &Path) -> bool {
        #[cfg(target_os = "linux")]
        {
            lcmd_vfs::local::mounts::lookup(path)
                .is_none_or(|mount| mount.traits.permissions == crate::vfs::PermissionModel::Posix)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = path;
            cfg!(unix)
        }
    }

    /// Clears the made-up mode, owner and group of an entry on a file system
    /// without Unix permissions ([`Self::keeps_unix_modes`]).
    fn forget_modes(entry: &mut Entry) {
        entry.attrs.unix_mode = None;
        entry.attrs.uid = None;
        entry.attrs.gid = None;
    }

    /// Whether the entry is hidden under the platform's rules: a leading dot
    /// on Unix, the hidden attribute on Windows (where dotfiles are ordinary).
    pub(crate) fn is_hidden(name: &std::ffi::OsStr, windows_flags: u32) -> bool {
        let dot = name.to_string_lossy().starts_with('.');
        let attribute = windows_flags & crate::property::win_attr::HIDDEN != 0;
        match local_traits().hidden {
            crate::vfs::HiddenModel::DotPrefix => dot,
            crate::vfs::HiddenModel::Attribute => attribute,
            crate::vfs::HiddenModel::Both => dot || attribute,
            crate::vfs::HiddenModel::None => false,
        }
    }

    pub(crate) fn windows_flags(metadata: &fs::Metadata) -> u32 {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            metadata.file_attributes()
        }
        #[cfg(not(windows))]
        {
            let _ = metadata;
            0
        }
    }

    fn path(location: &Location) -> Result<&Path, VfsError> {
        match location {
            Location::Local(path) => Ok(path),
            _ => Err(VfsError::Unsupported),
        }
    }

    fn entry_from_metadata(
        location: Location,
        name: std::ffi::OsString,
        metadata: &fs::Metadata,
    ) -> Entry {
        let kind = if metadata.is_dir() {
            EntryKind::Dir
        } else if metadata.is_file() {
            EntryKind::File
        } else {
            EntryKind::Special
        };
        let (mode, uid, gid) = unix_ids(metadata);
        Entry {
            name,
            location,
            kind,
            size: Some(metadata.len()),
            modified: metadata.modified().ok(),
            created: metadata.created().ok(),
            attrs: Attrs {
                unix_mode: mode,
                uid,
                gid,
                readonly: metadata.permissions().readonly(),
                hidden: false,
                windows_flags: Self::windows_flags(metadata),
            },
            content_type: None,
            extra: extra_properties(metadata),
        }
    }
}

/// [`VfsError::Mounted`] when something is mounted at `path` or inside: then
/// [`Vfs::remove`] would refuse to remove it (Linux; elsewhere nothing is looked for).
///
/// # Errors
/// Also when `path` cannot be looked at, and [`VfsError::Cancelled`].
#[cfg_attr(not(target_os = "linux"), allow(clippy::unnecessary_wraps))]
pub(crate) fn refuse_mounted(path: &Path, cancel: &CancelToken) -> Result<(), VfsError> {
    #[cfg(target_os = "linux")]
    return read_only::find_read_only_folder(path, read_only::current_user(), cancel).map(drop);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (path, cancel);
        Ok(())
    }
}

/// Refuses what cannot be read to an end: opening a named pipe waits for a
/// writer that may never come (and nothing can cancel that), and a device such
/// as `/dev/zero` never ends. `metadata` is that of what is opened, not of a
/// link to it.
#[cfg_attr(not(unix), allow(clippy::unnecessary_wraps))]
pub(crate) fn refuse_endless(metadata: &fs::Metadata) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt as _;

        let kind = metadata.file_type();
        if kind.is_fifo() || kind.is_socket() || kind.is_char_device() {
            return Err(std::io::Error::other(crate::i18n::gettext(
                "pipes, sockets and devices cannot be read",
            )));
        }
    }
    #[cfg(not(unix))]
    let _ = metadata;
    Ok(())
}

impl Vfs for LocalVfs {
    fn capabilities(&self) -> VfsCaps {
        local_capabilities()
    }

    /// The platform description; on Linux refined by the mount containing the path
    /// ([`lcmd_vfs::local::local_info`]).
    fn info(&self, location: &Location) -> FsInfo {
        local_info(location)
    }

    fn described_by_folder(&self, location: &Location) -> bool {
        lcmd_vfs::local::described_by_folder(location)
    }

    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        let path = Self::path(location)?;
        let entries =
            fs::read_dir(path).map_err(|error| VfsError::from_io(&location.to_string(), error))?;
        let modes = Self::keeps_unix_modes(path);
        let mut batch = Vec::with_capacity(500);

        for result in entries {
            if cancel.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            let item = result.map_err(|error| VfsError::from_io(&location.to_string(), error))?;
            let name = item.file_name();
            // Windows: a name ending in a dot or space needs its own spelling,
            // or it names another file (`winpath::exact`).
            let item_path = crate::platform::winpath::exact(item.path());
            // Not `symlink_metadata` on the path: `DirEntry::metadata` does not
            // follow links either, but on Windows it reuses what the directory
            // enumeration returned instead of opening every file (a handle per
            // entry made large folders slow); on Unix it is the same `lstat`.
            let symlink_metadata = item.metadata();
            let item_location = Location::Local(item_path.clone());

            let entry = match symlink_metadata {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    let target = fs::read_link(&item_path).unwrap_or_default();
                    // The single extra stat, only for symlinks: follows the link.
                    let resolved = fs::metadata(&item_path);
                    let broken = resolved.is_err();
                    let to_dir = resolved.as_ref().is_ok_and(fs::Metadata::is_dir);
                    let target_name = target.as_os_str().to_os_string();
                    let (unix_mode, uid, gid) = unix_ids(&metadata);
                    // (Unix links are never listed as hidden.)
                    let hidden =
                        cfg!(windows) && Self::is_hidden(&name, Self::windows_flags(&metadata));
                    Entry {
                        name,
                        location: item_location,
                        kind: EntryKind::Symlink {
                            target: target_name,
                            broken,
                            to_dir,
                        },
                        size: Some(metadata.len()),
                        modified: metadata.modified().ok(),
                        created: metadata.created().ok(),
                        attrs: Attrs {
                            unix_mode,
                            uid,
                            gid,
                            readonly: false,
                            hidden,
                            windows_flags: Self::windows_flags(&metadata),
                        },
                        content_type: None,
                        extra: extra_properties(&metadata),
                    }
                }
                Ok(metadata) => {
                    let mut entry = Self::entry_from_metadata(item_location, name, &metadata);
                    entry.attrs.hidden = Self::is_hidden(&entry.name, entry.attrs.windows_flags);
                    entry
                }
                Err(error) => {
                    if matches!(error.kind(), std::io::ErrorKind::PermissionDenied) {
                        return Err(VfsError::PermissionDenied(item_path.display().to_string()));
                    }
                    let mut entry = Entry {
                        name,
                        location: item_location,
                        kind: EntryKind::Special,
                        size: None,
                        modified: None,
                        created: None,
                        attrs: Attrs::default(),
                        content_type: None,
                        extra: crate::Properties::default(),
                    };
                    entry.attrs.hidden = Self::is_hidden(&entry.name, 0);
                    entry
                }
            };
            let mut entry = entry;
            if !modes {
                Self::forget_modes(&mut entry);
            }

            batch.push(entry);
            if batch.len() == 500 {
                sink(std::mem::take(&mut batch));
                batch = Vec::with_capacity(500);
            }
        }

        if !batch.is_empty() {
            sink(batch);
        }
        Ok(())
    }

    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        let path = Self::path(location)?;
        let metadata = fs::symlink_metadata(path)
            .map_err(|error| VfsError::from_io(&location.to_string(), error))?;
        let name = path.file_name().unwrap_or_default().to_os_string();
        if metadata.file_type().is_symlink() {
            let target = fs::read_link(path).unwrap_or_default();
            let resolved = fs::metadata(path);
            let (unix_mode, uid, gid) = unix_ids(&metadata);
            let hidden = cfg!(windows) && Self::is_hidden(&name, Self::windows_flags(&metadata));
            let mut entry = Entry {
                name,
                location: location.clone(),
                kind: EntryKind::Symlink {
                    target: target.as_os_str().to_os_string(),
                    broken: resolved.is_err(),
                    to_dir: resolved.as_ref().is_ok_and(fs::Metadata::is_dir),
                },
                size: Some(metadata.len()),
                modified: metadata.modified().ok(),
                created: metadata.created().ok(),
                attrs: Attrs {
                    unix_mode,
                    uid,
                    gid,
                    readonly: false,
                    hidden,
                    windows_flags: Self::windows_flags(&metadata),
                },
                content_type: None,
                extra: extra_properties(&metadata),
            };
            if !Self::keeps_unix_modes(path) {
                Self::forget_modes(&mut entry);
            }
            return Ok(entry);
        }
        let mut entry = Self::entry_from_metadata(location.clone(), name, &metadata);
        entry.attrs.hidden = Self::is_hidden(&entry.name, entry.attrs.windows_flags);
        if !Self::keeps_unix_modes(path) {
            Self::forget_modes(&mut entry);
        }
        Ok(entry)
    }

    fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        let path = Self::path(location)?;
        let io_error = |error| VfsError::from_io(&location.to_string(), error);
        fs::metadata(path)
            .and_then(|metadata| refuse_endless(&metadata))
            .map_err(io_error)?;
        let file = File::open(path).map_err(io_error)?;
        Ok(Box::new(BufReader::new(file)))
    }

    fn open_write(
        &self,
        location: &Location,
        _opts: WriteOpts,
    ) -> Result<Box<dyn std::io::Write + Send>, VfsError> {
        let path = Self::path(location)?;
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(path)
            .map_err(|error| VfsError::from_io(&location.to_string(), error))?;
        Ok(Box::new(BufWriter::new(file)))
    }

    /// Closed from the first moment to whom `mode` is closed (the umask applies
    /// too); the caller sets the exact bits.
    #[cfg(unix)]
    fn open_new_with_mode(
        &self,
        location: &Location,
        mode: Option<u32>,
        cancel: &CancelToken,
    ) -> Result<Box<dyn std::io::Write + Send>, VfsError> {
        use std::os::unix::fs::OpenOptionsExt;

        let Some(mode) = mode else {
            return self.open_write_with_cancel(location, WriteOpts, cancel);
        };
        let path = Self::path(location)?;
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(crate::vfs::mode_while_written(mode))
            .open(path)
            .map_err(|error| VfsError::from_io(&location.to_string(), error))?;
        Ok(Box::new(BufWriter::new(file)))
    }

    fn supports_append(&self, location: &Location) -> bool {
        matches!(location, Location::Local(_))
    }

    fn open_append(
        &self,
        location: &Location,
        offset: u64,
    ) -> Result<Box<dyn std::io::Write + Send>, VfsError> {
        use std::io::Seek;

        let path = Self::path(location)?;
        let io_error = |error| VfsError::from_io(&location.to_string(), error);
        let mut file = fs::OpenOptions::new()
            .write(true)
            .open(path)
            .map_err(io_error)?;
        file.set_len(offset).map_err(io_error)?;
        file.seek(std::io::SeekFrom::Start(offset))
            .map_err(io_error)?;
        Ok(Box::new(BufWriter::new(file)))
    }

    fn create_file(&self, location: &Location) -> Result<(), VfsError> {
        let path = Self::path(location)?;
        // `create_new` is atomic: an existing name (also a dangling link) is never opened.
        crate::fileops::fault::hit(crate::fileops::fault::Point::Create, path)
            .and_then(|()| {
                fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(path)
            })
            .map(drop)
            .map_err(|error| VfsError::from_io(&location.to_string(), error))
    }

    fn create_dir(&self, location: &Location) -> Result<(), VfsError> {
        let path = Self::path(location)?;
        crate::fileops::fault::hit(crate::fileops::fault::Point::Create, path)
            .and_then(|()| fs::create_dir_all(path))
            .map_err(|error| VfsError::from_io(&location.to_string(), error))
    }

    /// Missing parents are made as [`Vfs::create_dir`] makes them.
    fn create_new_dir(&self, location: &Location, mode: Option<u32>) -> Result<(), VfsError> {
        let path = Self::path(location)?;
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        if let Some(mode) = mode {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(mode & 0o7777);
        }
        #[cfg(not(unix))]
        let _ = mode;
        crate::fileops::fault::hit(crate::fileops::fault::Point::Create, path)
            .and_then(|()| builder.create(path))
            .or_else(|error| match path.parent() {
                Some(parent)
                    if error.kind() == std::io::ErrorKind::NotFound
                        && !parent.as_os_str().is_empty() =>
                {
                    fs::create_dir_all(parent)?;
                    builder.create(path)
                }
                _ => Err(error),
            })
            .map_err(|error| VfsError::from_io(&location.to_string(), error))
    }

    fn remove(&self, location: &Location, recursive: bool) -> Result<(), VfsError> {
        let path = Self::path(location)?;
        let metadata = fs::symlink_metadata(path)
            .map_err(|error| VfsError::from_io(&location.to_string(), error))?;
        if metadata.is_dir() && recursive {
            // The descriptor-based walk: reports which entry was left and why.
            #[cfg(target_os = "linux")]
            return read_only::remove_tree(
                path,
                read_only::current_user(),
                false,
                &CancelToken::default(),
            );
            #[cfg(not(target_os = "linux"))]
            return remove_dir_all(path)
                .map_err(|error| VfsError::from_io(&location.to_string(), error));
        }
        if metadata.is_dir() {
            remove_dir(path)
        } else {
            remove_file(path)
        }
        .map_err(|error| VfsError::from_io(&location.to_string(), error))
    }

    /// Linux: the user's own read-only folders inside are found first
    /// ([`ReadOnlyFolders::Ask`]: nothing is removed then) or made writable
    /// ([`ReadOnlyFolders::MakeWritable`]); something mounted inside refuses it
    /// ([`VfsError::Mounted`]). See [`read_only`]. Elsewhere [`Vfs::remove`].
    fn remove_tree(
        &self,
        location: &Location,
        read_only: ReadOnlyFolders,
        cancel: &CancelToken,
    ) -> Result<(), VfsError> {
        #[cfg(target_os = "linux")]
        {
            let path = Self::path(location)?;
            let owner = read_only::current_user();
            let folder = read_only::find_read_only_folder(path, owner, cancel)?;
            if read_only == ReadOnlyFolders::Ask
                && let Some(folder) = folder
            {
                return Err(VfsError::ReadOnlyFolders(crate::ReadOnlyFoldersError {
                    location: location.clone(),
                    folder,
                }));
            }
            fs::symlink_metadata(path)
                .map_err(|error| VfsError::from_io(&location.to_string(), error))?;
            read_only::remove_searched_tree(
                path,
                owner,
                read_only == ReadOnlyFolders::MakeWritable,
                cancel,
            )
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = read_only;
            let path = Self::path(location)?;
            let metadata = fs::symlink_metadata(path)
                .map_err(|error| VfsError::from_io(&location.to_string(), error))?;
            // A folder is walked entry by entry (cancellable, counted); a file or
            // a link to a folder goes the usual way.
            let is_link = metadata.file_type().is_symlink();
            #[cfg(windows)]
            let is_link = is_link || {
                use std::os::windows::fs::MetadataExt;
                metadata.file_attributes() & 0x400 != 0
            };
            if !metadata.is_dir() || is_link {
                if cancel.is_cancelled() {
                    return Err(VfsError::Cancelled);
                }
                return self.remove(location, true);
            }
            match windows_remove::remove_tree(path, cancel) {
                Ok(()) => Ok(()),
                Err(windows_remove::Stopped::Cancelled) => Err(VfsError::Cancelled),
                Err(windows_remove::Stopped::Io(error)) => {
                    Err(VfsError::from_io(&location.to_string(), error))
                }
            }
        }
    }

    fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        let from = Self::path(from)?;
        let to = Self::path(to)?;
        crate::fileops::ops::replacing::flush_before_replacing(from, to)
            .and_then(|held| {
                crate::fileops::fault::hit(crate::fileops::fault::Point::Rename, from)?;
                rename_to(from, to, |from, to| fs::rename(from, to))?;
                held.done();
                Ok(())
            })
            .map_err(|error| rename_error(from, to, error))
    }

    fn rename_new(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        let from = Self::path(from)?;
        let to = Self::path(to)?;
        crate::fileops::fault::hit(crate::fileops::fault::Point::Rename, from)
            .and_then(|()| crate::fileops::ops::in_place::rename_new(from, to))
            .map_err(|error| rename_error(from, to, error))
    }

    fn native_paths(&self) -> bool {
        true
    }

    fn set_modified(
        &self,
        location: &Location,
        modified: std::time::SystemTime,
    ) -> Result<(), VfsError> {
        let path = Self::path(location)?;
        // Windows needs write access to set times, Unix does not.
        let file = if cfg!(windows) {
            fs::OpenOptions::new().write(true).open(path)
        } else {
            fs::File::open(path)
        };
        file.and_then(|file| crate::perms::set_file_modified(&file, modified))
            .map_err(|error| VfsError::from_io(&location.to_string(), error))
    }

    fn create_symlink(&self, location: &Location, target: &Path) -> Result<(), VfsError> {
        let path = Self::path(location)?;
        #[cfg(unix)]
        let result = std::os::unix::fs::symlink(target, path);
        #[cfg(windows)]
        let result = {
            let resolved = path
                .parent()
                .map_or_else(|| target.to_path_buf(), |parent| parent.join(target));
            if resolved.is_dir() {
                std::os::windows::fs::symlink_dir(target, path)
            } else {
                std::os::windows::fs::symlink_file(target, path)
            }
        };
        #[cfg(not(any(unix, windows)))]
        let result: std::io::Result<()> = {
            let _ = target;
            Err(std::io::ErrorKind::Unsupported.into())
        };
        result.map_err(|error| VfsError::from_io(&location.to_string(), error))
    }

    fn hard_link(&self, existing: &Location, link: &Location) -> Result<(), VfsError> {
        let from = Self::path(existing)?;
        let to = Self::path(link)?;
        fs::hard_link(from, to).map_err(|error| VfsError::from_io(&link.to_string(), error))
    }

    fn set_permissions(&self, location: &Location, mode: u32) -> Result<(), VfsError> {
        let path = Self::path(location)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o7777))
                .map_err(|error| VfsError::from_io(&location.to_string(), error))
        }
        #[cfg(not(unix))]
        {
            let _ = (path, mode);
            Err(VfsError::Unsupported)
        }
    }

    fn set_entry_attributes(
        &self,
        location: &Location,
        mode: Option<u32>,
        modified: Option<std::time::SystemTime>,
    ) -> Result<(), VfsError> {
        let path = Self::path(location)?;
        if cfg!(not(unix)) && mode.is_some() {
            return Err(VfsError::Unsupported);
        }
        let io_error = |error| VfsError::from_io(&location.to_string(), error);
        if fs::symlink_metadata(path)
            .map_err(io_error)?
            .file_type()
            .is_symlink()
        {
            return Err(VfsError::Unsupported);
        }
        #[cfg(unix)]
        if let Some(mode) = mode {
            crate::perms::chmod_no_follow(path, mode & 0o7777).map_err(io_error)?;
        }
        if let Some(modified) = modified {
            crate::perms::set_modified_no_follow(path, modified).map_err(io_error)?;
        }
        Ok(())
    }
}

/// Whether a refused rename is about what is renamed, not about the name `to`:
/// Windows refuses to rename what is open, and a folder with something open in
/// it, and nothing else is there to be in use while `to` does not exist.
fn is_about_source(error: &std::io::Error, to: &Path, windows: bool) -> bool {
    let refused = error.kind() == std::io::ErrorKind::PermissionDenied
        || crate::error::is_in_use_for(error, windows);
    windows
        && refused
        && fs::symlink_metadata(to).is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
}

fn rename_error(from: &Path, to: &Path, error: std::io::Error) -> VfsError {
    let refused = if is_about_source(&error, to, cfg!(windows)) {
        from
    } else {
        to
    };
    VfsError::from_io(&refused.display().to_string(), error)
}

/// Renames with `rename`, also where only the case changes on a drive that
/// ignores it: the Linux FAT driver reports success there and keeps the old
/// name, so the file goes through a temporary one.
fn rename_to(
    from: &Path,
    to: &Path,
    rename: impl Fn(&Path, &Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    rename(from, to)?;
    let (Some(parent), Some(old), Some(new)) = (from.parent(), from.file_name(), to.file_name())
    else {
        return Ok(());
    };
    let folded = |name: &OsStr| crate::ops::archive::fold_path(Path::new(name));
    if to.parent() != Some(parent) || old == new || folded(old) != folded(new) {
        return Ok(());
    }
    let mut kept = false;
    for entry in fs::read_dir(parent)? {
        let name = entry?.file_name();
        if name == new {
            return Ok(());
        }
        kept |= name == old;
    }
    if !kept {
        return Ok(());
    }
    let mut number = 0_u32;
    let temporary = loop {
        let path = parent.join(format!(".lcmd-rename-{}-{number}", std::process::id()));
        if fs::symlink_metadata(&path).is_err() {
            break path;
        }
        number += 1;
    };
    let _unfinished =
        crate::unfinished::aside([(&Location::local(from), &Location::local(&temporary))]);
    rename(from, &temporary)?;
    if let Err(error) = rename(&temporary, to) {
        if let Err(back) = rename(&temporary, from) {
            // The note stays, so that the next start gives the name back.
            crate::unfinished::left(&Location::local(&temporary));
            return Err(std::io::Error::other(
                // Translators: {error} is an error message, {name} is a file name.
                gettext("{error}. The item is now named {name}").fill(&[
                    ("error", &back),
                    (
                        "name",
                        &temporary.file_name().unwrap_or_default().to_string_lossy(),
                    ),
                ]),
            ));
        }
        return Err(error);
    }
    Ok(())
}

/// What a folder that ignores the case of names holds of `paths`, which a
/// watcher reported: a name can be opened there although the folder stores it
/// in another spelling (after a rename that only changed the case, say).
/// Returns the paths to look at, in the stored spelling, and those the folder
/// does not hold. Reads the names of the whole folder.
///
/// # Errors
/// When `directory` cannot be listed.
pub fn stored_spellings(
    directory: &Path,
    paths: Vec<PathBuf>,
) -> std::io::Result<(Vec<PathBuf>, Vec<PathBuf>)> {
    let names = fs::read_dir(directory)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<std::io::Result<HashSet<_>>>()?;
    let folded = |name: &OsStr| crate::ops::archive::fold_path(Path::new(name));
    let (stored, gone): (Vec<_>, Vec<_>) = paths
        .into_iter()
        .partition(|path| path.file_name().is_some_and(|name| names.contains(name)));
    let looked_for = gone
        .iter()
        .filter_map(|path| path.file_name().map(folded))
        .collect::<HashSet<_>>();
    let mut stored: HashSet<_> = stored.into_iter().collect();
    stored.extend(
        names
            .iter()
            .filter(|name| looked_for.contains(&folded(name)))
            .map(|name| directory.join(name)),
    );
    Ok((stored.into_iter().collect(), gone))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_rename_to_a_free_name_is_about_what_is_renamed() {
        let folder = tempfile::tempdir().unwrap();
        let taken = folder.path().join("taken");
        fs::write(&taken, b"x").unwrap();
        let free = folder.path().join("free");
        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let in_use = std::io::Error::from_raw_os_error(32);
        for error in [&denied, &in_use] {
            assert!(is_about_source(error, &free, true));
            assert!(!is_about_source(error, &taken, true));
            assert!(!is_about_source(error, &free, false));
        }
        let full = std::io::Error::from(std::io::ErrorKind::StorageFull);
        assert!(!is_about_source(&full, &free, true));
    }
    use crate::vfs::{FsKind, FsTraits};
    use tempfile::tempdir;

    fn list(location: &Location) -> Vec<Entry> {
        let mut entries = Vec::new();
        LocalVfs
            .read_dir(location, &CancelToken::default(), &mut |batch| {
                entries.extend(batch);
            })
            .unwrap();
        entries
    }

    /// `read_dir` takes the metadata from the directory enumeration
    /// (`DirEntry::metadata`); `stat` still opens each path. Both must describe
    /// every kind of entry alike.
    #[test]
    fn listed_entries_equal_stat_for_every_kind() {
        let root = tempdir().unwrap();
        let dir = root.path();
        // Written through to the disk: with delayed allocation a fresh file
        // has no blocks until writeback, which can happen between the listing
        // and the `stat` below (seen under the load of the full test run) and
        // change the allocated size of one but not the other.
        let write = |path: &std::path::Path, bytes: &[u8]| {
            use std::io::Write;
            let mut file = fs::File::create(path).unwrap();
            file.write_all(bytes).unwrap();
            file.sync_all().unwrap();
        };
        write(&dir.join("plain.txt"), b"hello");
        write(&dir.join("empty"), b"");
        fs::create_dir(dir.join("folder")).unwrap();
        write(&dir.join(".dotted"), b"x");
        let readonly = dir.join("readonly");
        write(&readonly, b"r");
        let mut permissions = fs::metadata(&readonly).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&readonly, permissions).unwrap();
        let hidden = dir.join("hidden.dat");
        write(&hidden, b"h");
        #[cfg(windows)]
        {
            let status = std::process::Command::new("attrib")
                .arg("+h")
                .arg(&hidden)
                .status()
                .unwrap();
            assert!(status.success());
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("plain.txt", dir.join("link")).unwrap();
            std::os::unix::fs::symlink("folder", dir.join("dirlink")).unwrap();
            std::os::unix::fs::symlink("missing", dir.join("broken")).unwrap();
        }
        #[cfg(windows)]
        {
            // Needs Developer Mode or the privilege; skipped when refused.
            let _ = std::os::windows::fs::symlink_file(dir.join("plain.txt"), dir.join("link"));
            let _ = std::os::windows::fs::symlink_dir(dir.join("folder"), dir.join("dirlink"));
            let _ = std::os::windows::fs::symlink_file(dir.join("missing"), dir.join("broken"));
            // A junction, made with the system tool.
            let _ = std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .arg(dir.join("junction"))
                .arg(dir.join("folder"))
                .output();
        }

        // Listed once before the comparison: listing reads each link's target,
        // which (relatime) sets the link's access time on that first read, after
        // its metadata was taken; under load the clock has moved on by then, so
        // the `stat` below would see a newer access time than the listing.
        //
        // The kernel stamps times with a coarse clock (a few milliseconds), so
        // a read right after the link was made gets the very time of its
        // creation: the access time is then still not newer than the change
        // time, and relatime updates it again on the next read, between the
        // listing and the `stat`. Wait out the clock tick first, so the first
        // read leaves the access time strictly newer and later reads leave it.
        std::thread::sleep(std::time::Duration::from_millis(50));
        list(&Location::local(dir));
        let entries = list(&Location::local(dir));
        assert!(entries.len() >= 6);
        for entry in &entries {
            let stat = LocalVfs.stat(&entry.location).unwrap();
            assert_eq!(entry, &stat, "{:?}", entry.name);
        }
        let find = |name: &str| entries.iter().find(|entry| entry.name == name).unwrap();
        assert_eq!(find("folder").kind, EntryKind::Dir);
        assert_eq!(find("plain.txt").size, Some(5));
        assert!(find("readonly").attrs.readonly);
        assert_eq!(find("hidden.dat").attrs.hidden, cfg!(windows));
        assert_eq!(find(".dotted").attrs.hidden, cfg!(unix));
        if let Some(link) = entries.iter().find(|entry| entry.name == "dirlink") {
            assert!(matches!(
                link.kind,
                EntryKind::Symlink {
                    to_dir: true,
                    broken: false,
                    ..
                }
            ));
        }
        if let Some(junction) = entries.iter().find(|entry| entry.name == "junction") {
            assert!(matches!(junction.kind, EntryKind::Symlink { .. }));
        }
    }

    /// Timing report: `LCMD_LISTING_DIR=<folder> cargo test -p lcmd-core
    /// listing_speed_report -- --ignored --nocapture`.
    #[test]
    #[ignore = "measurement, needs LCMD_LISTING_DIR"]
    fn listing_speed_report() {
        let Some(dir) = std::env::var_os("LCMD_LISTING_DIR") else {
            return;
        };
        let location = Location::local(&dir);
        for round in 0..3 {
            {
                use crate::PlatformServices;
                let started = std::time::Instant::now();
                let count = crate::BasicPlatform
                    .volumes()
                    .map_or(0, |volumes| volumes.len());
                println!(
                    "volumes   round {round}: {count} volumes in {:?}",
                    started.elapsed()
                );
            }
            let started = std::time::Instant::now();
            let count = list(&location).len();
            println!(
                "read_dir  round {round}: {count} entries in {:?}",
                started.elapsed()
            );
            let started = std::time::Instant::now();
            let count = fs::read_dir(&dir)
                .unwrap()
                .filter_map(Result::ok)
                .filter(|item| item.path().symlink_metadata().is_ok())
                .count();
            println!(
                "path stat round {round}: {count} entries in {:?}",
                started.elapsed()
            );
            let started = std::time::Instant::now();
            let count = fs::read_dir(&dir)
                .unwrap()
                .filter_map(Result::ok)
                .filter(|item| item.metadata().is_ok())
                .count();
            println!(
                "DirEntry  round {round}: {count} entries in {:?}",
                started.elapsed()
            );
        }
    }

    #[test]
    fn directory_size_walks_nested_files_and_honors_cancellation() {
        let root = tempdir().unwrap();
        fs::create_dir(root.path().join("nested")).unwrap();
        fs::write(root.path().join("one"), b"12").unwrap();
        fs::write(root.path().join("nested/two"), b"345").unwrap();
        let location = Location::local(root.path());
        let size =
            super::super::calculate_directory_size(&LocalVfs, &location, &CancelToken::default())
                .unwrap();
        assert_eq!(size.files, 2);
        assert_eq!(size.directories, 2);
        assert_eq!(size.bytes, 5);

        let cancelled = CancelToken::default();
        cancelled.cancel();
        assert!(matches!(
            super::super::calculate_directory_size(&LocalVfs, &location, &cancelled),
            Err(VfsError::Cancelled)
        ));
    }

    #[test]
    fn directory_size_counts_ten_thousand_files() {
        let root = tempdir().unwrap();
        let directory = root.path().join("many");
        fs::create_dir(&directory).unwrap();
        for index in 0..10_000 {
            fs::write(directory.join(format!("item-{index:05}")), b"x").unwrap();
        }
        let size = super::super::calculate_directory_size(
            &LocalVfs,
            &Location::local(&directory),
            &CancelToken::default(),
        )
        .unwrap();
        assert_eq!(size.files, 10_000);
        assert_eq!(size.directories, 1);
        assert_eq!(size.bytes, 10_000);
    }

    /// Hidden follows the platform's convention (`FsTraits::hidden`): a leading
    /// dot on Unix, the hidden attribute on Windows, where dotfiles are ordinary.
    #[test]
    fn hidden_follows_the_platform_convention() {
        let root = tempdir().unwrap();
        fs::write(root.path().join(".dotfile"), b"x").unwrap();
        fs::write(root.path().join("flagged.txt"), b"x").unwrap();
        #[cfg(windows)]
        crate::platform::set_windows_attributes(
            &root.path().join("flagged.txt"),
            crate::property::win_attr::HIDDEN,
        )
        .unwrap();
        let location = Location::Local(root.path().to_path_buf());
        let mut entries = Vec::new();
        LocalVfs
            .read_dir(&location, &CancelToken::default(), &mut |batch| {
                entries.extend(batch);
            })
            .unwrap();
        let hidden = |name: &str| {
            entries
                .iter()
                .find(|entry| entry.name == name)
                .unwrap()
                .attrs
                .hidden
        };
        assert_eq!(hidden(".dotfile"), cfg!(unix));
        assert_eq!(hidden("flagged.txt"), cfg!(windows));
        let statted = LocalVfs
            .stat(&Location::local(root.path().join("flagged.txt")))
            .unwrap();
        assert_eq!(statted.attrs.hidden, cfg!(windows));
    }

    /// A junction (which needs no privilege, unlike a symbolic link) is listed
    /// as a link to a folder and can be entered.
    #[cfg(windows)]
    #[test]
    fn junctions_are_listed_as_links_and_can_be_entered() {
        let root = tempdir().unwrap();
        let target = root.path().join("target");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("inside.txt"), b"x").unwrap();
        let junction = root.path().join("junction");
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(&target)
            .output()
            .unwrap();
        assert!(status.status.success(), "{status:?}");

        let mut entries = Vec::new();
        LocalVfs
            .read_dir(
                &Location::Local(root.path().to_path_buf()),
                &CancelToken::default(),
                &mut |batch| entries.extend(batch),
            )
            .unwrap();
        let link = entries
            .iter()
            .find(|entry| entry.name == "junction")
            .unwrap();
        assert!(
            matches!(
                link.kind,
                EntryKind::Symlink {
                    broken: false,
                    to_dir: true,
                    ..
                }
            ),
            "{:?}",
            link.kind
        );
        assert!(link.is_dir_like());
        let mut inside = Vec::new();
        LocalVfs
            .read_dir(&link.location, &CancelToken::default(), &mut |batch| {
                inside.extend(batch);
            })
            .unwrap();
        assert_eq!(inside.len(), 1);
        assert_eq!(inside[0].name, "inside.txt");
        // Removing the junction leaves its target alone.
        fs::remove_dir(&junction).unwrap();
        assert!(target.join("inside.txt").exists());
    }

    #[cfg(windows)]
    #[test]
    fn names_ending_in_a_dot_or_space_are_not_taken_for_their_plain_namesakes() {
        use std::io::Read;
        use std::path::PathBuf;

        let root = tempfile::tempdir().unwrap();
        let folder = root.path();
        let spelled = |name: &str| PathBuf::from(format!(r"\\?\{}\{name}", folder.display()));
        for name in ["trail", "trail.", "space", "space "] {
            fs::write(spelled(name), format!("[{name}]")).unwrap();
        }
        fs::create_dir(spelled("folder.")).unwrap();
        fs::write(spelled(r"folder.\inside"), "x").unwrap();
        let vfs = LocalVfs;
        let entries = list(&Location::local(folder));
        let entry = |name: &str| entries.iter().find(|entry| entry.name == name).unwrap();
        for name in ["trail", "trail.", "space", "space "] {
            let mut text = String::new();
            vfs.open_read(&entry(name).location)
                .unwrap()
                .read_to_string(&mut text)
                .unwrap();
            assert_eq!(text, format!("[{name}]"));
        }
        assert_eq!(list(&entry("folder.").location).len(), 1);
        for name in ["trail.", "space ", "folder."] {
            vfs.remove(&entry(name).location, true).unwrap();
        }
        let mut left: Vec<_> = list(&Location::local(folder))
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        left.sort();
        assert_eq!(left, ["space", "trail"]);
    }

    #[test]
    fn lists_files_directories_hidden_names_and_broken_symlinks() {
        let root = tempdir().unwrap();
        fs::write(root.path().join("report.txt"), b"hello").unwrap();
        fs::create_dir(root.path().join("sub")).unwrap();
        fs::write(root.path().join(".hidden"), b"x").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("missing-target", root.path().join("broken-link")).unwrap();

        let location = Location::Local(root.path().to_path_buf());
        let vfs = LocalVfs;
        let cancel = CancelToken::default();
        let mut entries = Vec::new();
        vfs.read_dir(&location, &cancel, &mut |batch| entries.extend(batch))
            .unwrap();

        assert_eq!(entries.len(), if cfg!(unix) { 4 } else { 3 });
        let report = entries
            .iter()
            .find(|entry| entry.name == "report.txt")
            .unwrap();
        assert_eq!(report.size, Some(5));
        assert!(!report.attrs.hidden);
        let hidden = entries
            .iter()
            .find(|entry| entry.name == ".hidden")
            .unwrap();
        assert_eq!(hidden.attrs.hidden, cfg!(unix));
        let sub = entries.iter().find(|entry| entry.name == "sub").unwrap();
        assert!(sub.is_dir());
        #[cfg(unix)]
        {
            let broken = entries
                .iter()
                .find(|entry| entry.name == "broken-link")
                .unwrap();
            assert!(matches!(
                broken.kind,
                EntryKind::Symlink { broken: true, .. }
            ));
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_report_their_target_kind() {
        use std::os::unix::fs::symlink;
        let root = tempdir().unwrap();
        let path = root.path();
        fs::create_dir(path.join("real")).unwrap();
        fs::write(path.join("file.txt"), b"hello").unwrap();
        symlink("real", path.join("dirlink")).unwrap();
        symlink("dirlink", path.join("dirlink2")).unwrap();
        symlink("file.txt", path.join("filelink")).unwrap();
        symlink("missing", path.join("broken")).unwrap();
        symlink("loop_b", path.join("loop_a")).unwrap();
        symlink("loop_a", path.join("loop_b")).unwrap();

        let location = Location::Local(path.to_path_buf());
        let mut entries = Vec::new();
        LocalVfs
            .read_dir(&location, &CancelToken::default(), &mut |batch| {
                entries.extend(batch);
            })
            .unwrap();
        let find = |name: &str| entries.iter().find(|entry| entry.name == name).unwrap();

        for name in ["dirlink", "dirlink2"] {
            let entry = find(name);
            assert!(entry.is_link() && !entry.is_broken_link(), "{name}");
            assert!(entry.is_dir_like(), "{name}");
            assert!(
                !entry.is_dir(),
                "{name} must stay a link for file operations"
            );
        }
        let file_link = find("filelink");
        assert!(file_link.is_link() && !file_link.is_dir_like() && !file_link.is_broken_link());
        for name in ["broken", "loop_a", "loop_b"] {
            let entry = find(name);
            assert!(entry.is_broken_link() && !entry.is_dir_like(), "{name}");
        }
        assert!(!find("real").is_link() && find("real").is_dir_like());
        // `stat` agrees with the listing.
        let stat = LocalVfs
            .stat(&Location::Local(path.join("dirlink2")))
            .unwrap();
        assert!(stat.is_dir_like());
    }

    #[test]
    fn info_describes_the_platform_file_system() {
        let info = LocalVfs.info(&Location::Local(std::env::temp_dir()));
        assert_eq!(info.kind, FsKind::LOCAL);
        assert!(info.label.starts_with("Local file system"));
        assert!(info.allows(
            VfsCaps::READ
                | VfsCaps::WRITE
                | VfsCaps::CREATE_DIR
                | VfsCaps::REMOVE
                | VfsCaps::RENAME
                | VfsCaps::MOVE
                | VfsCaps::SEEK
                | VfsCaps::LOCAL_PATH
        ));
        assert_eq!(info.read_only, None);
        assert!(info.property(keys::ACCESSED).is_some());
        #[cfg(unix)]
        {
            use crate::vfs::{CaseSensitivity, HiddenModel, PathStyle, PermissionModel};
            assert_eq!(info.traits, FsTraits::posix());
            assert_eq!(info.traits.case, CaseSensitivity::Sensitive);
            assert_eq!(info.traits.path_style, PathStyle::Posix);
            assert_eq!(info.traits.hidden, HiddenModel::DotPrefix);
            assert_eq!(info.traits.permissions, PermissionModel::Posix);
            assert_eq!(
                info.traits.mtime_resolution,
                std::time::Duration::from_nanos(1)
            );
            assert!(info.allows(VfsCaps::OWNERSHIP));
            assert!(info.property(keys::UNIX_INODE).is_some());
        }
        #[cfg(windows)]
        {
            assert_eq!(info.traits, FsTraits::windows());
            assert!(info.allows(VfsCaps::SET_ATTRIBUTES));
        }
    }

    #[cfg(unix)]
    #[test]
    fn entries_carry_unix_extras_from_their_metadata() {
        use std::os::unix::fs::MetadataExt;
        let root = tempdir().unwrap();
        let file = root.path().join("file");
        fs::write(&file, b"x").unwrap();
        fs::hard_link(&file, root.path().join("second")).unwrap();
        std::os::unix::fs::symlink("file", root.path().join("link")).unwrap();
        let metadata = fs::metadata(&file).unwrap();
        let mut entries = Vec::new();
        LocalVfs
            .read_dir(
                &Location::local(root.path()),
                &CancelToken::default(),
                &mut |batch| entries.extend(batch),
            )
            .unwrap();
        let listed = entries.iter().find(|entry| entry.name == "file").unwrap();
        let stat = LocalVfs.stat(&Location::local(&file)).unwrap();
        for entry in [listed, &stat] {
            assert_eq!(
                entry.property(keys::UNIX_INODE),
                Some(PropertyValue::UInt(metadata.ino()))
            );
            assert_eq!(
                entry.property(keys::UNIX_DEV),
                Some(PropertyValue::UInt(metadata.dev()))
            );
            assert_eq!(
                entry.property(keys::UNIX_NLINK),
                Some(PropertyValue::UInt(2))
            );
            assert_eq!(
                entry.property(keys::UNIX_ALLOCATED),
                Some(PropertyValue::Size(metadata.blocks() * 512))
            );
            assert!(matches!(
                entry.property(keys::UNIX_CTIME),
                Some(PropertyValue::Time(_))
            ));
            assert!(matches!(
                entry.property(keys::ACCESSED),
                Some(PropertyValue::Time(_))
            ));
            assert_eq!(
                entry.property(keys::UNIX_UID),
                Some(PropertyValue::UInt(metadata.uid().into()))
            );
            let info = LocalVfs.info(&entry.location);
            for key in entry.extra.keys() {
                assert!(info.property(key).is_some(), "{key} is not declared");
            }
        }
        // Symlinks describe the link itself.
        let link = entries.iter().find(|entry| entry.name == "link").unwrap();
        let link_metadata = fs::symlink_metadata(root.path().join("link")).unwrap();
        assert_eq!(
            link.property(keys::UNIX_INODE),
            Some(PropertyValue::UInt(link_metadata.ino()))
        );
        assert_eq!(
            link.property(keys::LINK_TARGET),
            Some(PropertyValue::text("file"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn unix_times_before_the_epoch_and_invalid_nanos() {
        use std::time::{Duration, UNIX_EPOCH};
        assert_eq!(
            unix_time(-1, 500_000_000),
            Some(UNIX_EPOCH - Duration::from_millis(500))
        );
        assert_eq!(unix_time(2, 0), Some(UNIX_EPOCH + Duration::from_secs(2)));
        assert_eq!(unix_time(0, -1), None);
    }

    #[test]
    fn cancellation_stops_listing() {
        let root = tempdir().unwrap();
        for index in 0..1000 {
            fs::write(root.path().join(format!("{index:04}.txt")), b"x").unwrap();
        }
        let location = Location::Local(root.path().to_path_buf());
        let cancel = CancelToken::default();
        let vfs = LocalVfs;
        let mut batch_count = 0;
        cancel.cancel();
        let result = vfs.read_dir(&location, &cancel, &mut |_| batch_count += 1);
        assert!(matches!(result, Err(VfsError::Cancelled)));
        assert_eq!(batch_count, 0);
    }

    #[test]
    fn a_name_stored_in_another_case_is_reported_as_stored() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["report.txt", "other"] {
            std::fs::write(dir.path().join(name), "x").unwrap();
        }
        let at = |name: &str| dir.path().join(name);
        let (mut stored, gone) =
            super::stored_spellings(dir.path(), vec![at("REPORT.txt"), at("other"), at("no")])
                .unwrap();
        stored.sort();
        assert_eq!(stored, [at("other"), at("report.txt")]);
        assert_eq!(gone, [at("REPORT.txt"), at("no")]);
    }

    #[test]
    fn a_change_of_case_that_the_drive_ignores_goes_through_another_name() {
        let dir = tempfile::tempdir().unwrap();
        let (old, new) = (dir.path().join("a.txt"), dir.path().join("A.txt"));
        std::fs::write(&old, "x").unwrap();
        // As vfat does it: success, and nothing changes.
        let vfat = |from: &std::path::Path, to: &std::path::Path| {
            let same = from.as_os_str().eq_ignore_ascii_case(to.as_os_str());
            if same {
                Ok(())
            } else {
                std::fs::rename(from, to)
            }
        };
        super::rename_to(&old, &new, vfat).unwrap();
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["A.txt"]);
    }

    /// Reading a named pipe waits for a writer that never comes, and a device
    /// such as `/dev/zero` never ends: neither may be opened.
    #[test]
    #[cfg(target_os = "linux")]
    fn pipes_and_devices_are_refused_instead_of_read() {
        use rustix::fs::{CWD, FileType, Mode, mknodat};

        let root = tempfile::tempdir().unwrap();
        let fifo = root.path().join("pipe");
        mknodat(CWD, &fifo, FileType::Fifo, Mode::RUSR | Mode::WUSR, 0).unwrap();
        let device = root.path().join("to-zero");
        std::os::unix::fs::symlink("/dev/zero", &device).unwrap();

        for path in [fifo, device] {
            let (done, opened) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let result = LocalVfs.open_read(&crate::Location::local(&path));
                let _ = done.send(result.map(|_| ()));
            });
            let error = opened
                .recv_timeout(std::time::Duration::from_secs(60))
                .expect("the open waits")
                .unwrap_err();
            assert!(error.to_string().contains("cannot be read"), "{error}");
        }
    }
}

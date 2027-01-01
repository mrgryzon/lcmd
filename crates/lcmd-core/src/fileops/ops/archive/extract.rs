use std::fs::{self, File};
use std::io::{self, Read, Seek, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use crate::file_id::FileId;
use crate::jobs::{ErrorAction, FailureText, ItemErrors, JobCtx, JobError, VfsErrorCompat};
use crate::{Location, VfsError};

use super::super::replacing;
use super::conflicts::{Conflicts, Destination, Member};
use super::limits::COPY_BUFFER;
use super::names::{invalid, io_error};
use super::pack::PartialFile;
use super::tar_copies::Earlier;
use crate::fileops::fault::{self, Point};

/// "Overwrite if newer". A member without a time is not known to be newer: the
/// file that is there stays, and the member is reported as skipped.
pub(super) fn source_is_newer_than_target(
    target: &Path,
    source_modified: Option<SystemTime>,
) -> bool {
    let destination_modified = fs::symlink_metadata(target)
        .and_then(|metadata| metadata.modified())
        .ok();
    match (source_modified, destination_modified) {
        (Some(source), Some(destination)) => source > destination,
        _ => false,
    }
}

pub(super) fn ensure_safe_parent(root: &Path, destination: &Path) -> Result<(), VfsError> {
    let relative = destination
        .strip_prefix(root)
        .map_err(|_| invalid(destination, "destination escapes the unpack folder"))?;
    let mut current = root.to_path_buf();
    if let Some(parent) = relative.parent() {
        for component in parent.components() {
            let Component::Normal(name) = component else {
                return Err(invalid(destination, "unsafe destination path"));
            };
            current.push(name);
            match fs::symlink_metadata(&current) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    return Err(invalid(destination, "archive path traverses a symlink"));
                }
                Ok(metadata) if !metadata.is_dir() => {
                    return Err(invalid(destination, "archive parent is not a folder"));
                }
                _ => {}
            }
        }
    }
    Ok(())
}

pub(crate) use lcmd_formats::links::symlink_target_safe;

/// The times an extracted file or folder gets: modification and access times
/// everywhere, the creation time on Windows (other systems cannot set it).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Times {
    pub(super) modified: Option<SystemTime>,
    pub(super) accessed: Option<SystemTime>,
    pub(super) created: Option<SystemTime>,
}

impl From<Option<SystemTime>> for Times {
    fn from(modified: Option<SystemTime>) -> Self {
        Self {
            modified,
            ..Self::default()
        }
    }
}

/// What an extracted file gets besides its data and mode: its [`Times`] and
/// the extended attributes of its file system (of which only `user.*` ones
/// are set, on Linux: see [`set_user_xattrs`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Restored {
    pub(super) times: Times,
    pub(super) xattrs: Vec<crate::vfs::archive::vdisk::Xattr>,
}

impl From<Option<SystemTime>> for Restored {
    fn from(modified: Option<SystemTime>) -> Self {
        Self {
            times: modified.into(),
            xattrs: Vec::new(),
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn extract_regular<R: Read>(
    input: R,
    size: u64,
    target: &Path,
    root: &Path,
    source: &Path,
    member: &Path,
    mode: u32,
    modified: Option<SystemTime>,
    conflicts: &mut Conflicts,
    ctx: &JobCtx,
    progress: &mut (u64, u64),
    skipped: &mut Vec<Location>,
) -> Result<(), VfsError> {
    extract_regular_at(
        input,
        size,
        target,
        root,
        source,
        member,
        mode,
        modified.into(),
        conflicts,
        ctx,
        progress,
        skipped,
    )
    .map(|_| ())
}

/// [`extract_regular`] with the [`Restored`] metadata of the member; returns
/// where the file was written (`None` when it was skipped or failed over what is there).
#[allow(clippy::too_many_arguments)]
pub(super) fn extract_regular_at<R: Read>(
    input: R,
    size: u64,
    target: &Path,
    root: &Path,
    source: &Path,
    member: &Path,
    mode: u32,
    restored: Restored,
    conflicts: &mut Conflicts,
    ctx: &JobCtx,
    progress: &mut (u64, u64),
    skipped: &mut Vec<Location>,
) -> Result<Option<PathBuf>, VfsError> {
    ensure_safe_parent(root, target)?;
    let member = Member {
        archive: source,
        path: member,
        size: Some(size),
        modified: restored.times.modified,
    };
    let Some(destination) = conflicts.destination(target, &member, ctx, skipped)? else {
        ctx.item_done();
        return Ok(None);
    };
    let written = write_extracted(
        input,
        size,
        &destination,
        source,
        mode,
        restored,
        conflicts.asks_below(),
        ctx,
        progress,
    );
    Ok(conflicts
        .placed(&destination, written, ctx)?
        .then(|| destination.into_path()))
}

/// Writes one extracted file to `destination` (where the conflict question already
/// decided it goes): into a temporary file next to it, which replaces `destination`
/// only once all of `input` was read without an error (so a CRC or authentication
/// failure at its end leaves nothing). Where nothing is to be, it replaces nothing
/// and fails with "already exists".
///
/// With `asks_below`, the folder unpacked into, a failure to write is asked
/// about; the error of a member the user skips is returned, and nothing of it is
/// left. Only the destination's errors are: those of the archive, and refusals,
/// end the job.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(super) fn write_extracted<R: Read>(
    mut input: R,
    size: u64,
    destination: &Destination,
    source: &Path,
    mode: u32,
    restored: impl Into<Restored>,
    asks_below: Option<&Path>,
    ctx: &JobCtx,
    progress: &mut (u64, u64),
) -> Result<Option<JobError>, VfsError> {
    let restored = restored.into();
    let free = destination.free;
    let destination: &Path = destination;
    let parent = destination
        .parent()
        .ok_or_else(|| invalid(destination, "destination has no parent"))?;
    let mut errors = ItemErrors::default();
    let failed =
        |error, errors: &mut ItemErrors| write_failed(ctx, destination, error, asks_below, errors);
    let mut temporary = loop {
        let created = fs::create_dir_all(parent)
            .map_err(|error| io_error(parent, error))
            .and_then(|()| {
                fault::hit(Point::Create, destination)
                    .map_err(|error| io_error(destination, error))?;
                super::pack::partial_file(parent).map_err(|error| io_error(parent, error))
            });
        match created {
            Ok(temporary) => break temporary,
            Err(error) => {
                if let Some(skipped) = failed(error, &mut errors)? {
                    return Ok(Some(skipped));
                }
            }
        }
    };
    let mut buffer = vec![0_u8; COPY_BUFFER];
    let mut written = 0_u64;
    loop {
        if ctx.cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        ctx.wait_if_paused();
        let count = input
            .read(&mut buffer)
            .map_err(|error| io_error(source, error))?;
        if count == 0 {
            break;
        }
        // The limits were checked against the declared size; a member that
        // decompresses to more than that is refused, not written out (the
        // temporary file is removed when it is dropped).
        let before = written;
        written = written.saturating_add(count as u64);
        if written > size {
            return Err(larger_than_declared(source));
        }
        let mut chunk = fault::hit(Point::Write, destination)
            .and_then(|()| temporary.write_all(&buffer[..count]));
        // What was read is still here: it can be written again, whether or not
        // the archive can be read again.
        while let Err(error) = chunk {
            if let Some(skipped) = failed(io_error(destination, error), &mut errors)? {
                return Ok(Some(skipped));
            }
            chunk = fault::hit(Point::Write, destination).and_then(|()| {
                temporary.as_file().set_len(before)?;
                temporary.seek(io::SeekFrom::Start(before))?;
                temporary.write_all(&buffer[..count])
            });
        }
        progress.0 = progress.0.saturating_add(count as u64);
        // The count and the totals of the plan stay.
        let mut published = ctx.progress();
        published.bytes_done = progress.0;
        published.current = Some(Location::local(destination));
        published.current_bytes_done = 0;
        published.current_bytes_total = 0;
        ctx.set_progress(published);
    }
    // A hard link may be copied from the very file it replaces (its name
    // differs only in case): Windows replaces no file that is open.
    drop(input);
    // On the open file, before the mode may take away the write access
    // that setting them needs.
    set_user_xattrs(temporary.as_file(), &restored.xattrs);
    // After a failed flush or rename what was written cannot be relied on, and
    // the member is not at hand any more: no Retry.
    if let Err(error) =
        fault::hit(Point::Close, destination).and_then(|()| temporary.as_file().sync_all())
    {
        let error = io_error(destination, error);
        return failed(error, &mut ItemErrors::no_retry());
    }
    if !free && fs::symlink_metadata(destination).is_ok_and(|metadata| metadata.is_dir()) {
        return Err(invalid(
            destination,
            "cannot overwrite a folder with a file",
        ));
    }
    // What is there stays until the new file has its name.
    let PartialFile { file, unfinished } = temporary;
    let named = fault::hit(Point::Rename, destination)
        .map_err(|error| io_error(destination, error))
        .and_then(|()| {
            // Flushed above; a file system without a journal is synced at the
            // end.
            let held = replacing::note_replacing(ctx, destination);
            if free {
                persist_new(file, destination).map_err(|error| io_error(destination, error))?;
            } else {
                persist_extracted(file, destination)?;
            }
            Ok(held)
        });
    drop(unfinished);
    let held = match named {
        Ok(held) => held,
        // For `Conflicts::placed`: the name was taken meanwhile.
        Err(error) if free && error.is_already_exists() => return Err(error),
        Err(error) => return failed(error, &mut ItemErrors::no_retry()),
    };
    held.done();
    fault::hit(Point::Chmod, destination).map_err(|error| io_error(destination, error))?;
    set_metadata_times(destination, mode, restored.times)?;
    progress.1 = progress.1.saturating_add(1);
    ctx.item_done();
    Ok(None)
}

/// What to do about `error`, met while `destination` was written: `None` to try
/// again, the member's error when it is skipped. Without `asks_below`, and for
/// Cancel, the job ends.
fn write_failed(
    ctx: &JobCtx,
    destination: &Path,
    error: VfsError,
    asks_below: Option<&Path>,
    errors: &mut ItemErrors,
) -> Result<Option<JobError>, VfsError> {
    let Some(root) = asks_below else {
        return Err(error);
    };
    let location = Location::local(destination);
    let error = VfsErrorCompat::of(&error, &location);
    match ctx.resolve_error(location.clone(), &error, errors) {
        ErrorAction::Retry => {
            // The folders may have changed while the question was open.
            ensure_safe_parent(root, destination)?;
            Ok(None)
        }
        ErrorAction::Skip => Ok(Some(JobError {
            location,
            message: ctx.error_text(&error),
        })),
        ErrorAction::Abort => Err(VfsError::Cancelled),
    }
}

/// The refusal of a member that unpacks to more bytes than the archive declares
/// for it ([`is_decryption_failure`] knows the reason).
pub(super) fn larger_than_declared(archive: &Path) -> VfsError {
    invalid(archive, "archive member is larger than its declared size")
}

/// Moves the finished temporary file to `destination`, which fails with "already
/// exists" when anything is there.
fn persist_new(temporary: tempfile::NamedTempFile, destination: &Path) -> io::Result<()> {
    // Takes the "temporary" attribute off, see `persist_extracted`.
    #[cfg(windows)]
    if destination.as_os_str().len() < SHORT_PATH {
        return temporary
            .persist_noclobber(destination)
            .map(drop)
            .map_err(|error| error.error);
    }
    let mut path = temporary.into_temp_path();
    super::super::in_place::rename_new(&path, destination)?;
    // It has another name now.
    path.disable_cleanup(true);
    Ok(())
}

/// From this length on a path is not handed to `tempfile` on Windows.
#[cfg(windows)]
const SHORT_PATH: usize = 240;

/// Moves the finished temporary file to `destination`, replacing a file or link
/// there in one step.
///
/// Windows does not replace a read-only file, whose attribute is taken off for
/// the rename, nor a link to a folder, which is removed first.
///
/// On Windows `NamedTempFile::persist` and `TempPath::keep` hand the Win32
/// calls the plain paths, which fail ("path not found") beyond `MAX_PATH`;
/// the standard library's `rename` adds the `\\?\` prefix itself. So names
/// near the 255 character limit in deep folders go through `rename` (the
/// temporary file then keeps the "temporary" attribute `tempfile` gives it,
/// a cache hint only), shorter ones through `persist` as usual.
#[cfg(windows)]
pub(super) fn persist_extracted(
    temporary: tempfile::NamedTempFile,
    destination: &Path,
) -> Result<(), VfsError> {
    use std::os::windows::fs::FileTypeExt;
    let old = fs::symlink_metadata(destination).ok();
    if old
        .as_ref()
        .is_some_and(|old| old.file_type().is_symlink_dir())
    {
        remove_file_or_link(destination).map_err(|error| io_error(destination, error))?;
    }
    let read_only = old.filter(|old| old.is_file() && old.permissions().readonly());
    if destination.as_os_str().len() < SHORT_PATH && read_only.is_none() {
        return temporary
            .persist(destination)
            .map(drop)
            .map_err(|error| io_error(destination, error.error));
    }
    let (file, mut path) = temporary.into_parts();
    drop(file);
    let path = if destination.as_os_str().len() < SHORT_PATH {
        // Takes the "temporary" attribute off, which `persist` would have done.
        path.keep()
            .map_err(|error| io_error(destination, error.error))?
    } else {
        path.disable_cleanup(true);
        path.to_path_buf()
    };
    super::super::in_place::rename_over(&path, destination).map_err(|error| {
        let _ = fs::remove_file(&path);
        io_error(destination, error)
    })
}

#[cfg(not(windows))]
pub(super) fn persist_extracted(
    temporary: tempfile::NamedTempFile,
    destination: &Path,
) -> Result<(), VfsError> {
    temporary
        .persist(destination)
        .map(drop)
        .map_err(|error| io_error(destination, error.error))
}

/// The permission bits an extracted entry gets: only the `rwx` bits of the
/// archive's mode, never setuid, setgid or sticky, and with the process umask
/// applied, as `tar` and `unzip` do for an unprivileged user. An archive from
/// someone else must not create set-ID programs or world-writable files.
#[cfg(unix)]
pub(super) fn extracted_mode(mode: u32) -> u32 {
    mode & 0o777 & !process_umask()
}

/// The permission bits an extracted folder gets: those of [`extracted_mode`],
/// but its owner may always list, enter and change it, whatever the archive
/// (`0555`, `0`, or the mode of a file on an oddly made folder entry) and the
/// umask say. Otherwise the user could neither open nor delete it.
#[cfg(unix)]
pub(super) fn extracted_folder_mode(mode: u32) -> u32 {
    extracted_mode(mode) | 0o700
}

/// Folders have no permission bits here.
#[cfg(not(unix))]
pub(super) fn extracted_folder_mode(mode: u32) -> u32 {
    mode
}

/// The process umask, read without changing it (`umask(2)` can only be read
/// by setting it, which races with other threads creating files).
#[cfg(unix)]
pub(super) fn process_umask() -> u32 {
    static UMASK: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *UMASK.get_or_init(|| {
        fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|status| {
                status.lines().find_map(|line| {
                    let value = line.strip_prefix("Umask:")?.trim();
                    u32::from_str_radix(value, 8).ok()
                })
            })
            .map_or(0o022, |umask| umask & 0o777)
    })
}

/// Sets the `user.*` extended attributes of `xattrs` on `file` (Linux; other
/// systems have no such namespace). Attributes of other namespaces
/// (`security.*`, `system.*` such as POSIX ACLs, `trusted.*`) are never set:
/// they are not the user's to give, and an image is hostile input. Best
/// effort: a target file system without extended attributes (FAT, some
/// network file systems) or with smaller limits leaves them out, as
/// `cp --preserve=xattr` would on such a target.
#[cfg(target_os = "linux")]
pub(super) fn set_user_xattrs(file: &File, xattrs: &[crate::vfs::archive::vdisk::Xattr]) {
    for xattr in xattrs {
        if user_xattr(&xattr.name) {
            let _ = rustix::fs::fsetxattr(
                file,
                xattr.name.as_str(),
                &xattr.value,
                rustix::fs::XattrFlags::empty(),
            );
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub(super) fn set_user_xattrs(file: &File, xattrs: &[crate::vfs::archive::vdisk::Xattr]) {
    let _ = (file, xattrs);
}

/// Whether Unpack sets the extended attribute `name`: only a `user.*` one with
/// a name after the prefix and without NUL.
pub(super) fn user_xattr(name: &str) -> bool {
    name.strip_prefix("user.")
        .is_some_and(|rest| !rest.is_empty() && !rest.contains('\0'))
}

pub(super) fn set_metadata(
    path: &Path,
    mode: u32,
    modified: Option<SystemTime>,
) -> Result<(), VfsError> {
    set_metadata_times(path, mode, modified.into())
}

/// [`set_metadata`] with access and creation times too (the creation time on
/// Windows only).
pub(super) fn set_metadata_times(path: &Path, mode: u32, times: Times) -> Result<(), VfsError> {
    // Times first: the mode may take away the read access needed to open it.
    set_times(path, times)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(extracted_mode(mode)))
            .map_err(|error| io_error(path, error))?;
    }
    #[cfg(not(unix))]
    let _ = mode;
    Ok(())
}

/// Gives the folder `path`, unpacked from an entry with the permission bits
/// `mode`, its mode ([`extracted_folder_mode`]) and times, once its contents
/// are there ([`super::made_folders`]). A link in the folder's place is
/// refused, never followed.
pub(super) fn set_folder_metadata(
    path: &Path,
    mode: u32,
    times: impl Into<Times>,
) -> Result<(), VfsError> {
    let metadata = fs::symlink_metadata(path).map_err(|error| io_error(path, error))?;
    if !metadata.is_dir() {
        return Err(invalid(path, "archive folder was replaced"));
    }
    // The mode first: it gives the read access that setting the times needs.
    #[cfg(unix)]
    crate::perms::chmod_no_follow(path, extracted_folder_mode(mode))
        .map_err(|error| io_error(path, error))?;
    #[cfg(not(unix))]
    let _ = mode;
    set_times(path, times.into())
}

/// Gives the owner full access to every folder below `root`, a staging folder
/// an external tool unpacked into: the tool sets the modes of the archive, and
/// a folder without access could be neither read nor removed. The other bits
/// stay, as the unpacked folder gets them. Links are not followed.
#[cfg(unix)]
pub(super) fn open_staged_folders(root: &Path) -> Result<(), VfsError> {
    use std::os::unix::fs::PermissionsExt;
    let mut pending = vec![root.to_path_buf()];
    while let Some(folder) = pending.pop() {
        for entry in fs::read_dir(&folder).map_err(|error| io_error(&folder, error))? {
            let entry = entry.map_err(|error| io_error(&folder, error))?;
            let path = entry.path();
            // Neither follows links.
            if !entry
                .file_type()
                .map_err(|error| io_error(&path, error))?
                .is_dir()
            {
                continue;
            }
            let mode = entry
                .metadata()
                .map_err(|error| io_error(&path, error))?
                .permissions()
                .mode();
            if mode & 0o700 != 0o700 {
                crate::perms::chmod_no_follow(&path, mode & 0o777 | 0o700)
                    .map_err(|error| io_error(&path, error))?;
            }
            pending.push(path);
        }
    }
    Ok(())
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)]
pub(super) fn open_staged_folders(_root: &Path) -> Result<(), VfsError> {
    Ok(())
}

fn set_times(path: &Path, times: Times) -> Result<(), VfsError> {
    let created = if cfg!(windows) { times.created } else { None };
    if times.modified.is_some() || times.accessed.is_some() || created.is_some() {
        let mut file_times = fs::FileTimes::new();
        if let Some(modified) = times.modified {
            file_times = file_times.set_modified(modified);
        }
        if let Some(accessed) = times.accessed {
            file_times = file_times.set_accessed(accessed);
        }
        #[cfg(windows)]
        if let Some(created) = created {
            use std::os::windows::fs::FileTimesExt;
            file_times = file_times.set_created(created);
        }
        let mut options = fs::OpenOptions::new();
        // Windows needs write access to set times, and opens a directory
        // only with backup semantics.
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
            options.write(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
        }
        #[cfg(not(windows))]
        options.read(true);
        options
            .open(path)
            .and_then(|file| {
                file.set_times(file_times).or_else(|error| {
                    // FAT takes no time before 1980: the file gets its lowest.
                    let modified = times.modified.ok_or(error)?;
                    crate::perms::set_file_modified(&file, modified)
                })
            })
            .map_err(|error| io_error(path, error))?;
    }
    Ok(())
}

#[allow(deprecated)]
pub(super) fn set_symlink_mtime(path: &Path, modified: SystemTime) -> Result<(), VfsError> {
    filetime::set_symlink_file_times(
        path,
        filetime::FileTime::from_system_time(modified),
        filetime::FileTime::from_system_time(modified),
    )
    .map_err(|error| io_error(path, error))
}

pub(super) use super::super::link::{make_symlink, remove_file_or_link};

/// The symbolic links an unpack makes, after its files.
///
/// Windows has links to files and links to folders, and one of the wrong kind
/// does not open. The kind follows from what the target is, which may be a
/// link made only later: [`PlacedLinks::settle`] corrects those at the end.
#[derive(Default)]
pub(super) struct PlacedLinks {
    /// Links made as links to a file (or to nothing).
    #[cfg(windows)]
    files: Vec<PlacedLink>,
}

#[cfg(windows)]
struct PlacedLink {
    destination: PathBuf,
    target: PathBuf,
    modified: Option<SystemTime>,
}

impl PlacedLinks {
    /// Creates the symbolic link `destination` below `root` pointing at
    /// `target`, with its time. The target is written as the system needs it
    /// ([`written_target`]) and checked again exactly as it is written.
    ///
    /// Where the system refuses because the user may not create links (Windows
    /// without administrator rights or developer mode: "a required privilege is
    /// not held"), the reason is added to `failed` and `false` is returned, so
    /// the rest of the members still unpack. So it is when nothing was to be
    /// at `destination` and something is there by now.
    #[cfg_attr(not(windows), allow(clippy::unused_self))]
    pub(super) fn place(
        &mut self,
        root: &Path,
        target: &Path,
        destination: &Destination,
        modified: Option<SystemTime>,
        failed: &mut Vec<JobError>,
    ) -> Result<bool, VfsError> {
        let target = written_target(target);
        let free = destination.free;
        let destination: &Path = destination;
        let member = destination
            .strip_prefix(root)
            .map_err(|_| invalid(destination, "destination escapes the unpack folder"))?;
        if !symlink_target_safe(member, &target) {
            return Err(invalid(destination, "symlink escapes the unpack folder"));
        }
        let made = fault::hit(Point::Create, destination)
            .and_then(|()| make_link(&target, destination, free, modified));
        match made {
            Ok(()) => {}
            Err(error) if link_privilege_missing(&error) => {
                failed.push(JobError {
                    location: Location::local(destination),
                    message: crate::ops::link_privilege_message().into(),
                });
                return Ok(false);
            }
            Err(error) if free && error.kind() == io::ErrorKind::AlreadyExists => {
                failed.push(JobError {
                    location: Location::local(destination),
                    message: FailureText::of(&io_error(destination, error)),
                });
                return Ok(false);
            }
            Err(error) => return Err(io_error(destination, error)),
        }
        #[cfg(windows)]
        if !is_folder_link(destination) {
            self.files.push(PlacedLink {
                destination: destination.to_path_buf(),
                target,
                modified,
            });
        }
        Ok(true)
    }

    /// Makes the links to a folder that was reached only through a later link
    /// into links to a folder. Call it once all links are made, before the
    /// times of the folders are set.
    #[cfg(windows)]
    pub(super) fn settle(mut self, root: &Path, ctx: &JobCtx) -> Result<(), VfsError> {
        // Each round corrects the links whose targets the round before
        // corrected. Windows follows at most 63 links, so the rounds end.
        loop {
            let before = self.files.len();
            let mut waiting = Vec::new();
            for link in self.files {
                if ctx.cancel.is_cancelled() {
                    return Err(VfsError::Cancelled);
                }
                let path = &link.destination;
                let folder = path
                    .parent()
                    .is_some_and(|parent| parent.join(&link.target).is_dir());
                if !folder {
                    waiting.push(link);
                    continue;
                }
                // Another member may have replaced the link since.
                if ensure_safe_parent(root, path).is_err()
                    || is_folder_link(path)
                    || !fs::read_link(path).is_ok_and(|target| target == link.target)
                {
                    continue;
                }
                fs::remove_file(path).map_err(|error| io_error(path, error))?;
                std::os::windows::fs::symlink_dir(&link.target, path)
                    .map_err(|error| io_error(path, error))?;
                if let Some(modified) = link.modified {
                    set_symlink_mtime(path, modified)?;
                }
            }
            if waiting.is_empty() || waiting.len() == before {
                return Ok(());
            }
            self.files = waiting;
        }
    }

    #[cfg(not(windows))]
    #[allow(clippy::unnecessary_wraps, clippy::unused_self)]
    pub(super) fn settle(self, _root: &Path, _ctx: &JobCtx) -> Result<(), VfsError> {
        Ok(())
    }
}

/// Numbers the partial names of links.
static NEXT: AtomicU64 = AtomicU64::new(0);

/// Creates the link `destination` with its time. A file or link that is there
/// is replaced only by the finished link, which is made beside it first; where
/// nothing is to be (`free`), it is not replaced.
fn make_link(
    target: &Path,
    destination: &Path,
    free: bool,
    modified: Option<SystemTime>,
) -> io::Result<()> {
    let set_time = |path: &Path| match modified {
        Some(modified) => set_symlink_mtime(path, modified).map_err(|error| match error {
            VfsError::Io { source, .. } => source,
            other => io::Error::other(other),
        }),
        None => Ok(()),
    };
    if free || fs::symlink_metadata(destination).is_err() {
        make_symlink(target, destination)?;
        return set_time(destination);
    }
    // Not through `tempfile`, whose errors lose the system's error number.
    let parent = destination.parent().unwrap_or_else(|| Path::new("."));
    let partial = loop {
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let partial = parent.join(format!("{}{number}", lcmd_vfs::temp::part_prefix()));
        match make_symlink(target, &partial) {
            Ok(()) => break partial,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    };
    let placed = set_time(&partial)
        .and_then(|()| fault::hit(Point::Rename, destination))
        .and_then(|()| {
            #[cfg(windows)]
            if is_folder_link(destination) {
                remove_file_or_link(destination)?;
            }
            super::super::in_place::rename_over(&partial, destination)
        });
    if placed.is_err() {
        let _ = remove_file_or_link(&partial);
    }
    placed
}

/// Whether `path` is a link of the kind that leads to a folder.
#[cfg(windows)]
fn is_folder_link(path: &Path) -> bool {
    use std::os::windows::fs::FileTypeExt;
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink_dir())
}

/// The target of a link as it is written on this system: on Windows as
/// [`lcmd_formats::links::windows_target`] gives it, unchanged elsewhere.
pub(super) fn written_target(target: &Path) -> PathBuf {
    if cfg!(windows) {
        lcmd_formats::links::windows_target(&target.to_string_lossy()).into()
    } else {
        target.to_path_buf()
    }
}

/// Whether `error` is Windows' `ERROR_PRIVILEGE_NOT_HELD` (1314) from creating a link.
pub(super) fn link_privilege_missing(error: &io::Error) -> bool {
    cfg!(windows) && error.raw_os_error() == Some(1314)
}

#[derive(Clone)]
pub(super) struct PendingLink {
    pub(super) member: PathBuf,
    pub(super) target: PathBuf,
    pub(super) modified: Option<SystemTime>,
    /// The copies of the member stored before the link (TAR only).
    pub(super) earlier: Earlier,
}

/// A regular file this unpack wrote from a TAR member, which a later hard
/// link member may copy.
#[derive(Clone, Debug)]
pub(super) struct ExtractedFile {
    /// Where it was written (after the conflict policy), inside the root.
    destination: PathBuf,
    /// The identity of the file written there.
    id: FileId,
    /// Its size, counted again against the limits for every copy.
    pub(super) size: u64,
    /// The member's mode and time, which the copies get.
    pub(super) mode: u32,
    pub(super) modified: Option<SystemTime>,
}

impl ExtractedFile {
    /// The file written to `destination` for a member of this size, mode
    /// and time.
    pub(super) fn new(
        destination: PathBuf,
        size: u64,
        mode: u32,
        modified: Option<SystemTime>,
    ) -> Result<Self, VfsError> {
        let metadata =
            fs::symlink_metadata(&destination).map_err(|error| io_error(&destination, error))?;
        let id =
            FileId::of(&destination, &metadata).map_err(|error| io_error(&destination, error))?;
        Ok(Self {
            destination,
            id,
            size,
            mode,
            modified,
        })
    }

    /// Whether the regular file at the destination is still the one written
    /// there, in folders inside `root` that are no links.
    pub(super) fn is_there(&self, root: &Path) -> bool {
        ensure_safe_parent(root, &self.destination).is_ok()
            && fs::symlink_metadata(&self.destination).is_ok_and(|metadata| {
                metadata.is_file()
                    && FileId::of(&self.destination, &metadata).is_ok_and(|id| id == self.id)
            })
    }

    pub(super) fn into_destination(self) -> PathBuf {
        self.destination
    }

    /// Opens the file for a hard link to copy, if it is still the regular
    /// file this unpack wrote inside `root`: its folders are no links, the
    /// path is no link, and the file opened is the one recorded. `None` (the
    /// link is skipped) otherwise.
    pub(super) fn open(&self, root: &Path) -> Option<File> {
        if !self.is_there(root) {
            return None;
        }
        let file = open_regular_nofollow(&self.destination).ok()?;
        let opened = file.metadata().ok()?;
        (opened.is_file() && FileId::of_file(&file).ok()? == self.id).then_some(file)
    }
}

/// Opens a file that was checked to be a regular file for reading, without
/// following a link put there since and without blocking on a FIFO.
pub(super) fn open_regular_nofollow(path: &Path) -> io::Result<File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(
            (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK)
                .bits()
                .cast_signed(),
        );
    }
    options.open(path)
}

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use std::time::{Duration, SystemTime};

use super::archive::symlink_target_safe;
use super::blocked;
use super::conflict;
use super::durable::Taken;
use super::filtered::{auto_rename, child_location, is_single_component, source_name};
use super::follow::{self, LinkPlan};
use super::in_place;
use super::late::{self, Names};
#[cfg(windows)]
use super::link::explained_link_error;
#[cfg(windows)]
use super::link::is_privilege_error;
#[cfg(windows)]
use super::link::remove_file_or_link;
#[cfg(windows)]
use super::locations::link_path;
use super::locations::{local_path, remote_sibling_location};
use super::merge::Merge;
use super::owner::{self, Made};
use super::replacing;
use super::same::Sources;
use super::{CopyOptions, FolderAttributes, native_copy, not_kept};
use crate::fileops::fault::{self, Point};
use crate::fileops::left_out_links::leads_out_of_archive;
use crate::i18n::{Fill, gettext};
use crate::jobs::FailureText;
use crate::jobs::{
    Answer, ErrorAction, ItemErrors, JobCtx, JobError, JobPhase, LeftOutLinks, is_gone,
};
use crate::names::{Placed, Placing};
use crate::policy::{self, FsOperation};
use crate::unfinished;
use crate::{EntryKind, FsInfo, Location, VfsCaps, VfsError};

/// Whether `location` is a file (not a folder) on `vfs`.
pub(super) fn is_file(vfs: &dyn crate::Vfs, location: &Location) -> bool {
    vfs.stat(location).is_ok_and(|entry| !entry.is_dir())
}

pub(super) fn metadata_summary(location: &Location, ctx: &JobCtx) -> Option<String> {
    let entry = ctx.registry.resolve(location).stat(location).ok()?;
    let modified = entry.modified.filter(|_| !ctx.is_undated(location));
    Some(metadata_text(entry.size, modified, entry.is_dir_like()))
}

pub(crate) fn metadata_summary_with_vfs(
    location: &Location,
    vfs: &dyn crate::Vfs,
) -> Option<String> {
    let entry = vfs.stat(location).ok()?;
    Some(metadata_text(
        entry.size,
        entry.modified,
        entry.is_dir_like(),
    ))
}

/// The size and date of one side of a conflict question. A fixed English wire
/// format, not a translated sentence: the UI parses it and renders size and
/// date itself (see `format_metadata` in the app). A folder has no size part:
/// what a file system reports for one is not the size of its content.
pub(crate) fn metadata_text(
    size: Option<u64>,
    modified: Option<SystemTime>,
    folder: bool,
) -> String {
    let modified = modified
        .and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or_else(
            || "unknown".to_owned(),
            |time| format!("{} (Unix time)", time.as_secs()),
        );
    if folder {
        return format!("Modified {modified}");
    }
    let size = size.map_or_else(|| "—".to_owned(), |bytes| format!("{bytes} bytes"));
    format!("{size} · Modified {modified}")
}

pub(super) fn location_exists(vfs: &dyn crate::Vfs, location: &Location) -> Result<bool, VfsError> {
    Ok(existing_entry(vfs, location)?.is_some())
}

/// The entry that is at `location`, as the file system names it (`None` when
/// there is none): on a file system that ignores case, the destination
/// "big.bin" is the existing `BIG.BIN`, which a conflict question names.
pub(super) fn existing_entry(
    vfs: &dyn crate::Vfs,
    location: &Location,
) -> Result<Option<(Location, crate::Entry)>, VfsError> {
    let entry = match vfs.stat(location) {
        Ok(entry) => entry,
        Err(missing) if missing.is_not_found() => return Ok(None),
        Err(error) => return Err(error),
    };
    // Archives changed in place report the member's path as stored.
    if let (Location::Archive { container, .. }, Location::Archive { container: own, .. }) =
        (location, &entry.location)
        && container == own
    {
        return Ok(Some((entry.location.clone(), entry)));
    }
    let asked = source_name(location);
    if entry.name != asked
        && let Some(name) = entry.name.to_str()
        && policy::same_name(&entry.name, &asked, &vfs.info(location))
        && let Ok(stored) = rename_sibling(location, name)
    {
        return Ok(Some((stored, entry)));
    }
    Ok(Some((location.clone(), entry)))
}

/// The location named `name` in the same directory as `location`, for local and
/// remote locations and members of archives. Rejects names that are not a single
/// path component.
///
/// # Errors
/// Returns `VfsError::Unsupported` for virtual locations, the root of an archive
/// and invalid names.
pub fn rename_sibling(location: &Location, name: &str) -> Result<Location, VfsError> {
    match location {
        Location::Local(path) => {
            let name_path = Path::new(name);
            if name.is_empty() || name_path.file_name() != Some(name_path.as_os_str()) {
                return Err(VfsError::Unsupported);
            }
            Ok(Location::Local(path.with_file_name(name)))
        }
        Location::Remote { .. } => remote_sibling_location(location, name),
        Location::Archive { container, inner } => {
            if !is_single_component(OsStr::new(name)) || inner.0.file_name().is_none() {
                return Err(VfsError::Unsupported);
            }
            Ok(Location::Archive {
                container: container.clone(),
                inner: crate::location::ArchivePath(inner.0.with_file_name(name)),
            })
        }
        Location::Virtual { .. } => Err(VfsError::Unsupported),
    }
}

/// The destination side of a recursive copy: its backend, the [`FsInfo`] of the
/// target folder (each entry's name, size and kind are checked against it before
/// anything is written) and the entries the user chose to skip after such a check
/// refused them.
/// Unlocks the encrypted archives and disk images that hold `locations`
/// (members a job changes, or the folder it writes into) before the job
/// checks what it may do there: whether an encrypted disk image or volume
/// can be changed is known only once it is unlocked. Asks for each one's
/// password as [`JobCtx::with_archive_password`] does (once, and again after
/// a wrong one); other errors are left to the checks that follow. A folder
/// that is an encrypted volume (a LUKS partition) is listed, which unlocks
/// it.
pub(super) fn unlock_archives(locations: &[Location], ctx: &JobCtx) -> Result<(), VfsError> {
    for location in locations {
        if !matches!(location, Location::Archive { .. }) {
            continue;
        }
        let vfs = ctx.registry.resolve(location);
        // Other errors show up later, where the job reads the archive.
        let entry = match ctx.with_archive_password(|| vfs.stat(location)) {
            Err(VfsError::Cancelled) => return Err(VfsError::Cancelled),
            Err(_) => continue,
            Ok(entry) => entry,
        };
        let encrypted_folder = entry.is_dir()
            && entry.property(crate::vfs::archive::keys::ENCRYPTED)
                == Some(crate::property::PropertyValue::Bool(true));
        if encrypted_folder
            && let Err(VfsError::Cancelled) =
                ctx.with_archive_password(|| vfs.read_dir(location, &ctx.cancel, &mut |_| {}))
        {
            return Err(VfsError::Cancelled);
        }
    }
    Ok(())
}

pub(super) struct CopyDest<'a> {
    vfs: &'a dyn crate::Vfs,
    info: &'a FsInfo,
    skipped: std::cell::RefCell<Vec<JobError>>,
    /// The links of an archive that lead out of it, which are never copied.
    links: std::cell::RefCell<LeftOutLinks>,
    /// The folders being copied, from the outermost in: what a link to a
    /// folder must not lead into (see `follow`).
    open: std::cell::RefCell<Vec<Location>>,
    /// Set when reading the source failed, not writing the target (see
    /// [`concerns_entry_only`]).
    source_failed: std::cell::Cell<bool>,
    /// Set while a folder is merged under a conditional answer (see `merge`).
    pub(super) merge: std::cell::RefCell<Option<Merge>>,
    /// What the job copies, which is never written to (see `same`).
    pub(super) sources: Option<&'a Sources>,
    /// The entries left alone for that, as job errors.
    pub(super) same: std::cell::RefCell<Vec<JobError>>,
    /// The identity of the destination folder of the source itself.
    pub(super) top: std::cell::Cell<Option<crate::file_id::FileId>>,
    /// Ask for another name when the target refuses one (not for a
    /// synchronization, whose two sides must keep the same names).
    pub(super) rename_refused: bool,
    /// An entry [`Self::ruled`] wrote under another name, and that name.
    written_as: std::cell::RefCell<Option<(Location, Location)>>,
    /// The folders the job made and did not finish, which keep getting the
    /// attributes of their sources when they are copied again after an error.
    unfinished: std::cell::RefCell<HashSet<Location>>,
    /// The entries copied, noted for a move (see [`Taken`]).
    taken: Option<std::cell::RefCell<Taken>>,
    /// Which names nothing is to have (see `late`).
    pub(super) names: Names,
}

impl<'a> CopyDest<'a> {
    /// The backend of the destination.
    pub(super) fn vfs(&self) -> &'a dyn crate::Vfs {
        self.vfs
    }

    pub(super) fn new(vfs: &'a dyn crate::Vfs, info: &'a FsInfo) -> Self {
        Self {
            vfs,
            info,
            skipped: std::cell::RefCell::default(),
            links: std::cell::RefCell::default(),
            open: std::cell::RefCell::default(),
            source_failed: std::cell::Cell::default(),
            merge: std::cell::RefCell::default(),
            sources: None,
            same: std::cell::RefCell::default(),
            top: std::cell::Cell::default(),
            rename_refused: false,
            written_as: std::cell::RefCell::default(),
            unfinished: std::cell::RefCell::default(),
            taken: None,
            names: Names::default(),
        }
    }

    /// Notes what is copied, so that a move can tell whether its source still
    /// is what was copied.
    pub(super) fn track(&mut self, ctx: &JobCtx) {
        let taken = Taken::new(ctx.registry.is_elevated());
        self.taken = Some(std::cell::RefCell::new(taken));
    }

    /// Runs `copy` of `src` and notes, when it succeeds, what `src` looked
    /// like before it.
    pub(super) fn noting<T>(
        &self,
        src: &Location,
        dst: &Location,
        copy: impl FnOnce() -> Result<T, VfsError>,
    ) -> Result<T, VfsError> {
        let noted = match (&self.taken, src) {
            (Some(taken), Location::Local(path)) if !taken.borrow().asks(src) => {
                Some((taken, path, Taken::look(path)))
            }
            _ => None,
        };
        let copied = copy()?;
        let elsewhere = self
            .written_as
            .borrow_mut()
            .take_if(|(of, _)| of == src)
            .map(|(_, written)| written);
        let written = elsewhere.as_ref().unwrap_or(dst);
        if let Some(taken) = &self.taken {
            taken.borrow_mut().note_copy(written);
        }
        if let Some((taken, path, before)) = noted {
            let copy = match written {
                Location::Local(dst) => Some(dst.as_path()),
                _ => None,
            };
            taken.borrow_mut().note(path, before, copy);
        }
        Ok(copied)
    }

    /// Notes an entry that is asked about ([`Taken::asks`]) as it was found,
    /// before it is copied: one that then fails keeps the whole source anyway.
    pub(super) fn note_remote(&self, src: &Location, entry: &crate::Entry, dst: &Location) {
        if let Some(taken) = &self.taken
            && taken.borrow().asks(src)
        {
            let copy = taken.borrow().seen(dst);
            taken.borrow_mut().note_remote(src, entry, copy);
        }
    }

    /// What was noted since [`Self::track`].
    pub(super) fn take_taken(&mut self) -> Option<Taken> {
        self.taken.take().map(std::cell::RefCell::into_inner)
    }

    /// Where `src`, about to be written as `dst`, goes ([`JobCtx::place_name`]);
    /// `refused`: the system would not create it.
    pub(super) fn place(
        &self,
        ctx: &JobCtx,
        src: &Location,
        dst: &Location,
        src_vfs: &dyn crate::Vfs,
        refused: bool,
    ) -> Result<Placed, VfsError> {
        if !self.rename_refused {
            return Ok(Placed::Keep);
        }
        place(ctx, src, dst, src_vfs, self.vfs, self.info, refused)
    }

    /// Never writes to what the job copies, however it is reached.
    pub(super) fn guard(&mut self, sources: &'a Sources) {
        self.sources = Some(sources);
    }

    /// Passes on the result of reading the source, noting a failure.
    fn reading<T>(&self, result: Result<T, VfsError>) -> Result<T, VfsError> {
        if result.is_err() {
            self.source_failed.set(true);
        }
        result
    }

    /// The error of a failed read of the source file `src`.
    fn read_failed(&self, src: &Location, error: std::io::Error) -> VfsError {
        self.source_failed.set(true);
        VfsError::from_io(src, error)
    }

    /// The [`FsInfo`] of the destination folder.
    pub(super) fn info(&self) -> &'a FsInfo {
        self.info
    }

    /// The folders being copied right now, outermost first.
    pub(super) fn open_folders(&self) -> std::cell::Ref<'_, Vec<Location>> {
        self.open.borrow()
    }

    /// Records the entry `location` as left out, with the reason, as a job
    /// error (the job then ends as partly done, and a move keeps the source).
    pub(super) fn record_skipped(&self, location: &Location, message: impl Into<FailureText>) {
        self.skipped.borrow_mut().push(JobError {
            location: location.clone(),
            message: message.into(),
        });
    }

    /// Whether entries were skipped since the last [`Self::take_skipped`], or
    /// links left out since the last [`Self::take_links`].
    pub(super) fn has_skipped(&self) -> bool {
        !self.skipped.borrow().is_empty() || !self.links.borrow().is_empty()
    }

    /// The links left out since the last call.
    pub(super) fn take_links(&self) -> LeftOutLinks {
        self.links.take()
    }

    /// Whether the source `src` itself is a link that was left out.
    pub(super) fn left_out_itself(&self, src: &Location) -> bool {
        self.links
            .borrow()
            .listed()
            .first()
            .is_some_and(|link| link.location == *src)
    }

    /// Records `entry` when it is a link of an archive that leads to nothing
    /// in it and that Unpack would not make either ([`symlink_target_safe`]):
    /// it is left out without a question, as there can be many.
    fn leaves_out_link(&self, src: &Location, entry: &crate::Entry) -> bool {
        let (
            Location::Archive { .. },
            Location::Archive { inner, .. },
            EntryKind::Symlink {
                target,
                broken: true,
                ..
            },
        ) = (src, &entry.location, &entry.kind)
        else {
            return false;
        };
        if symlink_target_safe(&inner.0, Path::new(target)) {
            return false;
        }
        self.links.borrow_mut().push(&entry.location, || {
            leads_out_of_archive(&target.to_string_lossy())
        });
        true
    }

    /// The entries skipped since the last call, as job errors.
    pub(super) fn take_skipped(&self) -> Vec<JobError> {
        self.skipped.take()
    }

    /// Asks what to do about an entry inside a folder being copied that the target
    /// cannot store. `Ok(true)`: retry; `Ok(false)`: skipped (recorded); abort
    /// cancels the job.
    fn ask_denied(
        &self,
        ctx: &JobCtx,
        location: &Location,
        denial: &policy::Denial,
        item_errors: &mut ItemErrors,
    ) -> Result<bool, VfsError> {
        let error = crate::jobs::VfsErrorCompat::denied(denial);
        self.ask_entry(ctx, location, &error, item_errors)
    }

    /// Asks what to do about an entry that cannot be copied for `message`
    /// (skip, retry, abort; the job's "Apply to all errors" applies). Same
    /// answers as [`Self::ask_denied`].
    pub(super) fn ask_unreadable(
        &self,
        ctx: &JobCtx,
        location: &Location,
        message: &str,
        item_errors: &mut ItemErrors,
    ) -> Result<bool, VfsError> {
        let error = crate::jobs::VfsErrorCompat::message(message);
        self.ask_entry(ctx, location, &error, item_errors)
    }

    fn ask_entry(
        &self,
        ctx: &JobCtx,
        location: &Location,
        error: &crate::jobs::VfsErrorCompat,
        item_errors: &mut ItemErrors,
    ) -> Result<bool, VfsError> {
        match ctx.resolve_error(location.clone(), error, item_errors) {
            ErrorAction::Retry => Ok(true),
            ErrorAction::Skip => {
                self.record_skipped(location, ctx.error_text(error));
                Ok(false)
            }
            ErrorAction::Abort => {
                ctx.cancel.cancel();
                Err(VfsError::Cancelled)
            }
        }
    }
}

/// What was in a folder before it was merged into, by name (without case
/// where the file system ignores it).
type Present = std::collections::HashMap<OsString, crate::Entry>;

fn present_key(name: &OsStr, info: &FsInfo) -> OsString {
    match name.to_str() {
        Some(text) if info.traits.case != crate::CaseSensitivity::Sensitive => {
            text.to_lowercase().into()
        }
        _ => name.to_owned(),
    }
}

/// What [`CopyDest::unblock`] or [`CopyDest::ruled`] made of an entry of a
/// folder being merged.
pub(super) enum Unblocked {
    /// Written where it was to go.
    Write,
    /// Written under another name.
    Elsewhere(Location),
    /// What was there has another name now; put back unless the entry is
    /// written.
    Aside(conflict::RenamedAside),
    /// Left out, and reported with what the merge kept.
    Leave,
}

impl CopyDest<'_> {
    /// The entries of the folder `dst`, which was there before, when what
    /// is merged into it under a plain "Overwrite" may have to be asked
    /// about. One listing per folder, never a request per file.
    fn present(
        &self,
        ctx: &JobCtx,
        dst: &Location,
        made: bool,
        options: &CopyOptions,
    ) -> Option<Present> {
        if made
            || self.unfinished.borrow().contains(dst)
            || !options.ask_blocked
            || !self.merge.borrow().as_ref().is_some_and(Merge::overwrites)
        {
            return None;
        }
        let mut present = Present::new();
        // A folder that cannot be listed: what clashes fails as it is.
        self.vfs
            .read_dir(dst, &ctx.cancel, &mut |entries| {
                present.extend(
                    entries
                        .into_iter()
                        .map(|entry| (present_key(&entry.name, self.info), entry)),
                );
            })
            .ok()?;
        Some(present)
    }

    /// Asks about `entry` of a folder merged under a plain "Overwrite", which
    /// cannot take the place of what is at `dst`.
    fn unblock(
        &self,
        ctx: &JobCtx,
        src_vfs: &dyn crate::Vfs,
        entry: &crate::Entry,
        dst: &Location,
        present: Option<&Present>,
        options: &CopyOptions,
    ) -> Result<Unblocked, VfsError> {
        let folder = blocked::is_folder(&entry.location, entry, options.follow_symlinks);
        let Some(why) = present
            .and_then(|present| present.get(&present_key(&source_name(dst), self.info)))
            .and_then(|target| blocked::kinds_clash(folder, target))
        else {
            return Ok(Unblocked::Write);
        };
        let answer = ctx.ask_blocked(
            why,
            entry.location.clone(),
            dst.clone(),
            metadata_summary_with_vfs(&entry.location, src_vfs),
            metadata_summary_with_vfs(dst, self.vfs),
        );
        let renamed = match answer {
            Answer::Skip => {
                self.merge_keep(&entry.location);
                return Ok(Unblocked::Leave);
            }
            Answer::Rename(name) if name.is_empty() => {
                auto_rename(dst, self.vfs).map(Unblocked::Elsewhere)
            }
            // Security: the name is one plain component, checked there.
            Answer::Rename(name) => {
                conflict::free_sibling(self.vfs, dst, &name).map(Unblocked::Elsewhere)
            }
            Answer::RenameExisting(name) => {
                conflict::rename_existing(self.vfs, dst, &name).map(|moved| {
                    Unblocked::Aside(conflict::RenamedAside::new(
                        ctx.registry.resolve(dst),
                        dst.clone(),
                        moved,
                    ))
                })
            }
            _ => {
                ctx.cancel.cancel();
                return Err(VfsError::Cancelled);
            }
        };
        match renamed {
            Ok(renamed) => Ok(renamed),
            Err(error) => {
                self.record_skipped(&entry.location, FailureText::of(&error));
                Ok(Unblocked::Leave)
            }
        }
    }
}

/// [`JobCtx::place_name`] for `src`, a file or folder of `src_vfs`: a proposed
/// name is not one the folder of the source holds.
pub(super) fn place(
    ctx: &JobCtx,
    src: &Location,
    dst: &Location,
    src_vfs: &dyn crate::Vfs,
    dst_vfs: &dyn crate::Vfs,
    info: &FsInfo,
    refused: bool,
) -> Result<Placed, VfsError> {
    let folder = crate::parent_location(src);
    ctx.place_name(&Placing {
        src,
        dst,
        vfs: dst_vfs,
        info,
        sibling: &|name| {
            folder
                .as_ref()
                .is_some_and(|folder| ctx.is_beside(folder, name, src_vfs, info.traits.case))
        },
        refused,
    })
}

/// Whether `error` says that the system would not create `dst` for its name.
pub(super) fn name_refused(error: &VfsError, dst: &Location) -> bool {
    let VfsError::Io { location, source } = error else {
        return false;
    };
    let refused_name = || {
        crate::location::location_name(dst).is_some_and(|name| {
            crate::vfs::NameRules::windows()
                .validate(&name.to_string_lossy())
                .is_err()
        })
    };
    let here = *location == dst.to_string()
        || matches!(dst, Location::Local(path) if *location == path.display().to_string());
    here && match source.kind() {
        std::io::ErrorKind::InvalidFilename => true,
        // EINVAL means many things: a name only when it is one a FAT or
        // Windows file system would refuse.
        std::io::ErrorKind::InvalidInput => refused_name(),
        _ => false,
    }
}

/// A folder being copied, listed in [`CopyDest::open_folders`] until dropped.
struct OpenFolder<'a, 'b>(&'a CopyDest<'b>);

impl<'a, 'b> OpenFolder<'a, 'b> {
    fn enter(to_fs: &'a CopyDest<'b>, folder: &Location) -> Self {
        to_fs.open.borrow_mut().push(folder.clone());
        Self(to_fs)
    }
}

impl Drop for OpenFolder<'_, '_> {
    fn drop(&mut self) {
        self.0.open.borrow_mut().pop();
    }
}

/// Makes `dst` a link to `target`. What is there is replaced only when it may be
/// (`replace`) and by the finished link: it is made beside it and renamed over it.
#[cfg(unix)]
fn make_link(
    target: &std::ffi::OsStr,
    dst: &Path,
    ctx: &JobCtx,
    replace: bool,
) -> std::io::Result<()> {
    use std::os::unix::fs::symlink;

    fault::hit(Point::Create, dst)?;
    if !replace || fs::symlink_metadata(dst).is_err() {
        return symlink(target, dst);
    }
    let temp = temporary_local_sibling(dst, ctx);
    symlink(target, &temp)?;
    let held = replacing::note_replacing(ctx, dst);
    fault::hit(Point::Rename, &temp)
        .and_then(|()| fs::rename(&temp, dst))
        .map(|()| held.done())
        .inspect_err(|_| {
            let _ = fs::remove_file(&temp);
        })
}

/// Copies `src` to `dst`, recursing into folders. Before writing an entry its
/// destination name (and a file's size, a link's kind) is checked against the
/// target's [`FsInfo`] ([`policy::check_name`], [`policy::check_file`]), so a name
/// or size the target cannot store fails with [`VfsError::Denied`] before a partial
/// file exists. Inside a folder such a denial is asked about per entry (skip, retry,
/// abort); for `src` itself it is returned to the job's own error question.
pub(super) fn copy_location_recursive_with_vfs(
    src: &Location,
    dst: &Location,
    ctx: &JobCtx,
    options: &CopyOptions,
    src_vfs: &dyn crate::Vfs,
    to_fs: &CopyDest<'_>,
) -> Result<(), VfsError> {
    to_fs.noting(src, dst, || {
        copy_entry(src, dst, ctx, options, src_vfs, to_fs)
    })
}

fn copy_entry(
    src: &Location,
    dst: &Location,
    ctx: &JobCtx,
    options: &CopyOptions,
    src_vfs: &dyn crate::Vfs,
    to_fs: &CopyDest<'_>,
) -> Result<(), VfsError> {
    if ctx.cancel.is_cancelled() {
        return Err(VfsError::Cancelled);
    }
    ctx.wait_if_paused();
    // Listing an archive with encrypted names needs its password.
    let mut metadata =
        to_fs.reading(ctx.with_archive_password(|| src_vfs.stat_with_cancel(src, &ctx.cancel)))?;
    to_fs.note_remote(src, &metadata, dst);
    if ctx.is_undated(src) {
        metadata.modified = None;
    }
    let dst_name = source_name(dst);
    if !dst_name.is_empty() {
        policy::check_name(&dst_name, to_fs.info).map_err(VfsError::Denied)?;
    }
    let dst_vfs = to_fs.vfs;
    // A link of an archive that leads to a member of the archive (the
    // archive follows it, within itself only) is copied as what it leads to;
    // one that does not is refused by `entry_not_copied`.
    let kind = match &metadata.kind {
        EntryKind::Symlink {
            broken: false,
            to_dir,
            ..
        } if matches!(src, Location::Archive { .. }) => {
            if *to_dir {
                EntryKind::Dir
            } else {
                EntryKind::File
            }
        }
        kind => kind.clone(),
    };
    // A link of the file system: copied as a link, or as what it points to.
    let mut kind = kind;
    if matches!(kind, EntryKind::Symlink { .. }) && !matches!(src, Location::Archive { .. }) {
        match follow::plan_link(src, dst, &metadata, ctx, options, to_fs)? {
            LinkPlan::AsLink => {}
            LinkPlan::Skipped => return Ok(()),
            LinkPlan::Follow {
                resolved: Some(resolved),
                ..
            } => {
                let link = to_fs.enter_link();
                // What a link in the trash leads to is not in the trash.
                let outside = crate::trash::is_trash(src).then(|| ctx.registry.resolve(&resolved));
                let from = outside.as_deref().unwrap_or(src_vfs);
                let result =
                    copy_location_recursive_with_vfs(&resolved, dst, ctx, options, from, to_fs);
                to_fs.leave_link(link, src, Some(&resolved), dst, result.is_ok());
                to_fs.names.left_link(&resolved, src);
                return result;
            }
            LinkPlan::Follow {
                resolved: None,
                kind: followed,
            } => kind = followed,
        }
    }
    if to_fs.leaves_alone(ctx, src, dst, &kind) {
        return Ok(());
    }
    // Put back under its name unless the entry is written.
    let mut aside = None;
    let asked = dst;
    let elsewhere;
    let elsewhere_late;
    let dst = match to_fs.ruled(ctx, src_vfs, src, dst, &kind, &metadata)? {
        Unblocked::Write => dst,
        Unblocked::Elsewhere(renamed) => {
            elsewhere = renamed;
            &elsewhere
        }
        Unblocked::Aside(old) => {
            aside = Some(old);
            dst
        }
        Unblocked::Leave => return Ok(()),
    };
    // A link to a folder of a server, followed through the link itself:
    // nothing behind it is taken away by a move.
    let link = (metadata.is_link() && kind == EntryKind::Dir).then(|| to_fs.enter_link());
    // Under another name than `dst` when that was taken meanwhile; `None`: left
    // out for it.
    let done = match &kind {
        EntryKind::Dir => {
            let attributes = FolderAttributes::of(src, &metadata, options);
            let mut made = false;
            let free = to_fs.names.is_free(dst);
            let given =
                to_fs.give_name(ctx, src_vfs, src, dst, &kind, options, |dst, replace| {
                    made = make_folder(src, dst, ctx, dst_vfs, &attributes)?;
                    // Inside the new folder one of someone else is used too (not a
                    // link, which leads elsewhere), and each item in it is asked
                    // about.
                    if !made
                        && !replace
                        && (to_fs.names.at_top()
                            || !dst_vfs.stat(dst).is_ok_and(|entry| entry.is_dir()))
                    {
                        return Err(late::taken(dst));
                    }
                    Ok(())
                })?;
            let Some(given) = given else {
                if let Some(link) = link {
                    to_fs.leave_link(link, src, None, dst, false);
                }
                return Ok(());
            };
            let shared = free && !made && !to_fs.names.at_top();
            if shared {
                to_fs.names.share(&given);
            }
            let dst = &given;
            let _open = OpenFolder::enter(to_fs, src);
            let present = to_fs.present(ctx, dst, made, options);
            if made {
                to_fs.unfinished.borrow_mut().insert(dst.clone());
            }
            let ruled = to_fs
                .merge
                .borrow()
                .as_ref()
                .is_some_and(|merge| !merge.overwrites());
            let _inside = to_fs
                .names
                .enter(shared || ruled || to_fs.unfinished.borrow().contains(dst));
            to_fs.entered(ctx, dst);
            let cancel = &ctx.cancel;
            let mut child_error = None;
            let listed = src_vfs.read_dir(src, cancel, &mut |entries| {
                if child_error.is_some() {
                    return;
                }
                for entry in entries {
                    if ctx.cancel.is_cancelled() {
                        child_error = Some(VfsError::Cancelled);
                        return;
                    }
                    // Security: an archive member name must be one plain component.
                    if matches!(src, Location::Archive { .. })
                        && !matches!(
                            Path::new(&entry.name)
                                .components()
                                .collect::<Vec<_>>()
                                .as_slice(),
                            [std::path::Component::Normal(_)]
                        )
                    {
                        to_fs.source_failed.set(false);
                        child_error = Some(VfsError::InvalidArchive {
                            location: entry.location.to_string(),
                            reason: "invalid archive entry name".to_owned(),
                            diagnosis: None,
                        });
                        return;
                    }
                    // Links and special files of an archive are skipped (and
                    // reported) like Unpack skips what it cannot recreate in
                    // disk images: the rest of the folder is copied.
                    if to_fs.leaves_out_link(src, &entry) {
                        ctx.entry_done();
                        continue;
                    }
                    if let Some(error) = entry_not_copied(src, &entry) {
                        to_fs.skipped.borrow_mut().push(JobError {
                            location: entry.location.clone(),
                            message: FailureText::of(&error),
                        });
                        ctx.entry_done();
                        continue;
                    }
                    let mut child_dst = match child_location(dst, &entry.name) {
                        Ok(location) => location,
                        Err(error) => {
                            to_fs.source_failed.set(false);
                            child_error = Some(error);
                            return;
                        }
                    };
                    match to_fs.place(ctx, &entry.location, &child_dst, src_vfs, false) {
                        Ok(Placed::Keep) => {}
                        Ok(Placed::Renamed(renamed)) => child_dst = renamed,
                        Ok(Placed::Skip(reason)) => {
                            to_fs.record_skipped(&entry.location, reason);
                            ctx.entry_done();
                            continue;
                        }
                        Err(error) => {
                            to_fs.source_failed.set(false);
                            child_error = Some(error);
                            return;
                        }
                    }
                    // Merged into a folder that is there, where an item
                    // cannot take the place of one of another kind.
                    let mut aside = None;
                    match to_fs.unblock(ctx, src_vfs, &entry, &child_dst, present.as_ref(), options)
                    {
                        Ok(Unblocked::Write) => {}
                        Ok(Unblocked::Elsewhere(renamed)) => child_dst = renamed,
                        Ok(Unblocked::Aside(old)) => aside = Some(old),
                        Ok(Unblocked::Leave) => {
                            ctx.entry_done();
                            continue;
                        }
                        Err(error) => {
                            to_fs.source_failed.set(false);
                            child_error = Some(error);
                            return;
                        }
                    }
                    let mut item_errors = ItemErrors::default();
                    let mut system_refused = false;
                    loop {
                        let before = ctx.progress();
                        let skipped_before = to_fs.skipped.borrow().len();
                        let links_before = to_fs.links.borrow().count();
                        let merged_before = to_fs.merge_mark();
                        let same_before = to_fs.same_mark();
                        to_fs.source_failed.set(false);
                        let Err(error) = copy_location_recursive_with_vfs(
                            &entry.location,
                            &child_dst,
                            ctx,
                            options,
                            src_vfs,
                            to_fs,
                        ) else {
                            if let Some(old) = &mut aside {
                                old.keep_unrecorded(ctx);
                            }
                            break;
                        };
                        // A name the system refuses although its rules
                        // were not known to: asked about like the rest.
                        if to_fs.rename_refused
                            && !system_refused
                            && name_refused(&error, &child_dst)
                        {
                            system_refused = true;
                            match to_fs.place(ctx, &entry.location, &child_dst, src_vfs, true) {
                                Ok(Placed::Keep) => {}
                                Ok(Placed::Renamed(renamed)) => {
                                    child_dst = renamed;
                                    continue;
                                }
                                Ok(Placed::Skip(reason)) => {
                                    to_fs.record_skipped(&entry.location, reason);
                                    break;
                                }
                                Err(error) => {
                                    child_error = Some(error);
                                    return;
                                }
                            }
                        }
                        let retry = match &error {
                            VfsError::Denied(denial) => {
                                to_fs.ask_denied(ctx, &entry.location, denial, &mut item_errors)
                            }
                            _ if concerns_entry_only(
                                &error,
                                &entry.location,
                                src,
                                to_fs.source_failed.get(),
                                src_vfs,
                            ) =>
                            {
                                let error =
                                    crate::jobs::VfsErrorCompat::of(&error, &entry.location);
                                to_fs.ask_entry(ctx, &entry.location, &error, &mut item_errors)
                            }
                            _ => Err(error),
                        };
                        match retry {
                            // Everything in it is copied again.
                            Ok(true) => {
                                to_fs.skipped.borrow_mut().truncate(skipped_before);
                                to_fs.links.borrow_mut().rewind(links_before);
                                to_fs.merge_rewind(merged_before);
                                to_fs.same_rewind(same_before);
                                let mut progress = ctx.progress();
                                progress.files_done = before.files_done;
                                progress.bytes_done = before.bytes_done;
                                ctx.set_progress(progress);
                            }
                            Ok(false) => break,
                            Err(error) => {
                                child_error = Some(error);
                                return;
                            }
                        }
                    }
                    // Counted when finished, a folder after what is in it.
                    ctx.entry_done();
                }
            });
            to_fs.reading(listed)?;
            if let Some(error) = child_error {
                if ctx.cancel.is_cancelled() && to_fs.unfinished.borrow().contains(dst) {
                    attributes.hand_over(ctx, dst);
                }
                return Err(error);
            }
            // Nothing more is written into it.
            if to_fs.unfinished.borrow_mut().remove(dst)
                && let Err(error) = attributes.finish_in(ctx, dst_vfs, dst)
            {
                to_fs.record_skipped(src, not_kept(&error));
            }
            ctx.left_target(dst);
            Ok(Some(given))
        }
        EntryKind::Symlink { target, .. } => {
            // Security: links from archives are never recreated by copying (only
            // unpacking recreates them, after checking their targets).
            if to_fs.leaves_out_link(src, &metadata) {
                return Ok(());
            }
            if let Some(error) = entry_not_copied(src, &metadata) {
                return Err(error);
            }
            let trashed = crate::trash::is_trash(src);
            if (trashed || local_path(ctx, src).is_some()) && local_path(ctx, dst).is_some() {
                policy::check(
                    FsOperation::CreateSymlink,
                    &policy::OpContext::new().target(to_fs.info),
                )
                .map_err(VfsError::Denied)?;
                to_fs.give_name(ctx, src_vfs, src, dst, &kind, options, |dst, replace| {
                    let Some(dst) = local_path(ctx, dst) else {
                        return Err(VfsError::Unsupported);
                    };
                    ctx.target_ready(dst)?;
                    #[cfg(unix)]
                    make_link(target, dst, ctx, replace)
                        .map_err(|error| VfsError::from_io(&dst.display(), error))?;
                    #[cfg(windows)]
                    {
                        if replace && fs::symlink_metadata(dst).is_ok() {
                            remove_file_or_link(dst)
                                .map_err(|error| VfsError::from_io(&dst.display(), error))?;
                        }
                        let source = link_path(ctx, src).unwrap_or_else(|| ".".into());
                        create_copied_symlink(&source, target, dst).map_err(|error| {
                            VfsError::from_io(&dst.display(), explained_link_error(error))
                        })?;
                    }
                    Ok(())
                })
            } else if (trashed || matches!(src, Location::Local(_)))
                && matches!(dst, Location::Local(_))
            {
                // Local links through the elevation helper.
                policy::check(
                    FsOperation::CreateSymlink,
                    &policy::OpContext::new().target(to_fs.info),
                )
                .map_err(VfsError::Denied)?;
                let given =
                    to_fs.give_name(ctx, src_vfs, src, dst, &kind, options, |dst, replace| {
                        match dst_vfs.stat_with_cancel(dst, &ctx.cancel) {
                            Ok(_) if replace => dst_vfs.remove(dst, false)?,
                            Ok(_) => return Err(late::taken(dst)),
                            Err(missing) if missing.is_not_found() => {}
                            Err(error) => return Err(error),
                        }
                        dst_vfs.create_symlink(dst, Path::new(target))
                    })?;
                if let Some(dst) = &given
                    && let Some(owners) = ctx.owners_at(dst)
                {
                    owners.settle(
                        ctx,
                        dst,
                        &Made {
                            src: Some(src),
                            recorded: owner::recorded(src, &metadata),
                            by_helper: false,
                            mode: None,
                        },
                    )?;
                }
                Ok(given)
            } else {
                Err(VfsError::Unsupported)
            }
        }
        EntryKind::File | EntryKind::Special => {
            if let Some(error) = entry_not_copied(src, &metadata) {
                return Err(error);
            }
            copy_regular_file(src, dst, ctx, options, src_vfs, to_fs)
        }
    };
    let done = match done {
        Ok(Some(given)) => {
            elsewhere_late = given;
            Ok(&elsewhere_late)
        }
        // What `ruled` renamed gets its name back.
        Ok(None) => return Ok(()),
        Err(error) => Err(error),
    };
    let dst = *done.as_ref().unwrap_or(&dst);
    let done = done.map(|_| ());
    if let Some(link) = link {
        to_fs.leave_link(link, src, None, dst, done.is_ok());
    } else if done.is_ok() {
        to_fs.record_copied(src, dst, kind == EntryKind::Dir);
    }
    if done.is_ok()
        && let Some(old) = &mut aside
    {
        old.keep_unrecorded(ctx);
    }
    // For the note of a move, which knows it by the name it was to have.
    if done.is_ok() && dst != asked {
        *to_fs.written_as.borrow_mut() = Some((src.clone(), dst.clone()));
    }
    done
}

/// Whether `error`, met while copying `entry` out of `folder`, is that
/// entry's own trouble (it cannot be opened, read or listed, or vanished), so
/// that the rest of the folder can go on. `from_source`: it arose while reading
/// the source. Errors of the target (full, read-only, gone) and of everything
/// (cancelled, connection lost, sign-in) end the folder.
pub(crate) fn concerns_entry_only(
    error: &VfsError,
    entry: &Location,
    folder: &Location,
    from_source: bool,
    src_vfs: &dyn crate::Vfs,
) -> bool {
    use std::io::ErrorKind;

    // Members of archives and disk images: the error names the member. Errors
    // of the whole archive name another location.
    if matches!(entry, Location::Archive { .. }) {
        return match error {
            VfsError::InvalidArchive { location, .. }
            | VfsError::Io { location, .. }
            | VfsError::NotFound(location)
            | VfsError::PermissionDenied(location) => *location == entry.to_string(),
            _ => false,
        };
    }
    let entry_error = match error {
        VfsError::NotFound(_) | VfsError::PermissionDenied(_) | VfsError::InvalidArchive { .. } => {
            true
        }
        VfsError::Io { source, .. } => {
            error.password().is_none()
                && !matches!(
                    source.kind(),
                    ErrorKind::ConnectionAborted
                        | ErrorKind::ConnectionRefused
                        | ErrorKind::ConnectionReset
                        | ErrorKind::NotConnected
                        | ErrorKind::TimedOut
                )
        }
        _ => false,
    };
    // A folder that cannot be looked up any more (drive or server gone,
    // signed out) is not the entry's trouble.
    from_source && entry_error && src_vfs.stat(folder).is_ok()
}

/// Whether `error`, met when a plan looks `src` up, only says that this source
/// is gone (deleted or renamed since it was marked) while its folder is still
/// there. The plan goes on; the run asks about it, and the others are done.
pub(super) fn vanished(error: &VfsError, src: &Location, src_vfs: &dyn crate::Vfs) -> bool {
    error.is_not_found()
        && !matches!(src, Location::Archive { .. })
        && crate::parent_location(src).is_some_and(|parent| src_vfs.stat(&parent).is_ok())
}

/// The result of a plan's look into the source `src`, counting nothing when
/// the source itself cannot be listed or read: the run asks about it, and the
/// other sources go on.
pub(super) fn unless_unreadable<T: Default>(
    result: Result<T, VfsError>,
    src: &Location,
    src_vfs: &dyn crate::Vfs,
) -> Result<T, VfsError> {
    match result {
        Err(error)
            if crate::parent_location(src)
                .is_some_and(|parent| concerns_entry_only(&error, src, &parent, true, src_vfs)) =>
        {
            Ok(T::default())
        }
        result => result,
    }
}

/// Why the entry `entry` of the folder or member `src` is not copied: special
/// files of disks and servers ([`special_file_not_copied`]) and of archives (devices, FIFOs, hard links to nothing the archive holds
/// before them) are never read or created by a copy, and links are never
/// recreated (Unpack recreates the links it can check). A link that leads to
/// a file of the archive is copied as that file; one that leads to a folder
/// only when it is copied on its own (inside a folder being copied it is
/// skipped, so a link to a folder above it cannot make the copy endless).
pub(super) fn entry_not_copied(src: &Location, entry: &crate::Entry) -> Option<VfsError> {
    if !matches!(src, Location::Archive { .. }) {
        return special_file_not_copied(src, entry);
    }
    let reason = match entry.kind {
        EntryKind::Symlink {
            broken: false,
            to_dir: false,
            ..
        }
        | EntryKind::File
        | EntryKind::Dir => return None,
        EntryKind::Symlink {
            broken: false,
            to_dir: true,
            ..
        } => crate::i18n::gettext(
            "links to folders inside archives are not followed when the folder holding them is copied; copy the link on its own",
        ),
        EntryKind::Symlink { .. } => crate::i18n::gettext(
            "links inside archives that do not lead to a member of the archive are not copied",
        ),
        EntryKind::Special => crate::i18n::gettext("special files inside archives are not copied"),
    };
    Some(VfsError::InvalidArchive {
        location: entry.location.to_string(),
        reason,
        diagnosis: None,
    })
}

/// Why a FIFO, socket or device of a disk or an SFTP or FTP server is not
/// copied: opening a FIFO waits for a writer, which Cancel cannot end, and a
/// device may never stop giving data. (GIO also calls special what it does
/// not know the type of, so other addresses are left to their own errors.)
fn special_file_not_copied(src: &Location, entry: &crate::Entry) -> Option<VfsError> {
    let checked = match src {
        Location::Local(_) => true,
        Location::Remote { uri } => ["sftp://", "ftp://", "ftps://"]
            .iter()
            .any(|scheme| uri.starts_with(scheme)),
        _ => false,
    };
    (checked && entry.kind == EntryKind::Special).then(|| {
        VfsError::from_io(
            src,
            std::io::Error::other(crate::i18n::gettext(
                "pipes, sockets and devices are not copied",
            )),
        )
    })
}

/// Makes the folder `dst` for the source folder `src`, which it is to get
/// `attributes` of. `false`: it was there.
pub(super) fn make_folder(
    src: &Location,
    dst: &Location,
    ctx: &JobCtx,
    dst_vfs: &dyn crate::Vfs,
    attributes: &FolderAttributes,
) -> Result<bool, VfsError> {
    if let Some(path) = local_path(ctx, dst) {
        ctx.target_ready(path)?;
        // One this job made or entered before an error is not made again.
        if ctx.was_target_folder(path) {
            ctx.target_folders.ready(path)?;
        }
    }
    let made = make_folder_there(src, dst, ctx, dst_vfs, attributes)?;
    ctx.entered_target(dst);
    Ok(made)
}

fn make_folder_there(
    src: &Location,
    dst: &Location,
    ctx: &JobCtx,
    dst_vfs: &dyn crate::Vfs,
    attributes: &FolderAttributes,
) -> Result<bool, VfsError> {
    // Security: archive members create local folders without following
    // destination symlinks.
    if matches!(src, Location::Archive { .. })
        && let Some(path) = local_path(ctx, dst)
    {
        let missing = fs::symlink_metadata(path).is_err();
        archive_create_dir(path)?;
        return Ok(missing);
    }
    match dst_vfs.stat_with_cancel(dst, &ctx.cancel) {
        Ok(entry) if entry.is_dir() => Ok(false),
        // A link to a folder is merged into; anything else is an error.
        Ok(_) => dst_vfs.create_dir(dst).map(|()| false),
        Err(missing) if missing.is_not_found() => attributes.create(dst_vfs, dst),
        Err(error) => Err(error),
    }
}

// Traverse from the filesystem root with directory handles, never following a
// destination symlink, including when another process changes a path component.
#[cfg(target_os = "linux")]
pub(super) fn archive_open_dir(path: &Path) -> Result<std::os::fd::OwnedFd, VfsError> {
    use rustix::fs::{Mode, OFlags, mkdirat, open, openat};
    use std::path::Component;

    let absolute = std::path::absolute(path).map_err(|e| VfsError::from_io(&path.display(), e))?;
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut dir = open("/", flags, Mode::empty())
        .map_err(|e| VfsError::from_io(&path.display(), e.into()))?;
    for component in absolute.components() {
        match component {
            Component::RootDir | Component::CurDir => {}
            Component::Normal(name) => {
                match mkdirat(&dir, name, Mode::from_bits_truncate(0o777)) {
                    Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                    Err(e) => return Err(VfsError::from_io(&path.display(), e.into())),
                }
                dir = openat(&dir, name, flags, Mode::empty())
                    .map_err(|e| VfsError::from_io(&path.display(), e.into()))?;
            }
            _ => {
                return Err(VfsError::from_io(
                    &path.display(),
                    std::io::Error::other(crate::i18n::gettext("invalid unpack destination")),
                ));
            }
        }
    }
    Ok(dir)
}

#[cfg(target_os = "linux")]
pub(super) fn archive_create_dir(path: &Path) -> Result<(), VfsError> {
    archive_open_dir(path).map(|_| ())
}

/// Creates the destination folder and its missing parents, refusing links.
///
/// Without `openat` (handle-relative paths need `unsafe` or a platform API the
/// workspace does not use) this is the best effort of the portable path: every
/// component from the root is created if missing and must then be a real
/// folder, not a symbolic link or junction. A concurrent process that swaps a
/// component between the check and the use can still win; on Linux the
/// descriptor walk above closes that gap.
#[cfg(not(target_os = "linux"))]
pub(super) fn archive_create_dir(path: &Path) -> Result<(), VfsError> {
    let absolute = std::path::absolute(path).map_err(|e| VfsError::from_io(&path.display(), e))?;
    let mut current = std::path::PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::Prefix(_)
            | std::path::Component::RootDir
            | std::path::Component::CurDir => {
                current.push(component.as_os_str());
                continue;
            }
            std::path::Component::ParentDir => {
                return Err(VfsError::from_io(
                    &path.display(),
                    std::io::Error::other(crate::i18n::gettext("invalid unpack destination")),
                ));
            }
            std::path::Component::Normal(name) => current.push(name),
        }
        match fs::symlink_metadata(&current) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                match fs::create_dir(&current) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(VfsError::from_io(&current.display(), error)),
                }
            }
            Err(error) => return Err(VfsError::from_io(&current.display(), error)),
        }
        let metadata = fs::symlink_metadata(&current)
            .map_err(|error| VfsError::from_io(&current.display(), error))?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(VfsError::from_io(
                &path.display(),
                std::io::Error::other(crate::i18n::gettext("unpack destination contains a link")),
            ));
        }
    }
    Ok(())
}

/// Reads the archive member from `input` into `output` (the temporary file next
/// to `dst`), counting progress; with `options.verify` it reads the written file
/// back and compares a hash. The caller moves the file into place afterwards.
pub(super) fn stream_archive_member(
    src: &Location,
    input: &mut dyn Read,
    output: &mut File,
    dst: &Path,
    ctx: &JobCtx,
    options: &CopyOptions,
) -> Result<(), VfsError> {
    use std::io::{Seek, SeekFrom};

    let mut buffer = vec![0u8; options.buffer_size];
    let mut hash = blake3::Hasher::new();
    loop {
        ctx.wait_if_paused();
        if ctx.cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        let count = input.read(&mut buffer).map_err(|e| {
            if ctx.cancel.is_cancelled() {
                VfsError::Cancelled
            } else {
                VfsError::from_io(src, e)
            }
        })?;
        if count == 0 {
            break;
        }
        fault::hit(Point::Write, dst)
            .and_then(|()| output.write_all(&buffer[..count]))
            .map_err(|e| VfsError::from_io(&dst.display(), e))?;
        if options.verify {
            hash.update(&buffer[..count]);
        }
        let mut progress = ctx.progress();
        progress.bytes_done = progress.bytes_done.saturating_add(count as u64);
        progress.current_bytes_done = progress.current_bytes_done.saturating_add(count as u64);
        ctx.set_progress(progress);
    }
    output
        .flush()
        .map_err(|e| VfsError::from_io(&dst.display(), e))?;
    if options.verify {
        output
            .seek(SeekFrom::Start(0))
            .map_err(|e| VfsError::from_io(&dst.display(), e))?;
        let mut actual = blake3::Hasher::new();
        loop {
            if ctx.cancel.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            let count = output
                .read(&mut buffer)
                .map_err(|e| VfsError::from_io(&dst.display(), e))?;
            if count == 0 {
                break;
            }
            actual.update(&buffer[..count]);
        }
        if actual.finalize() != hash.finalize() {
            return Err(VfsError::from_io(
                &dst.display(),
                std::io::Error::other(crate::i18n::gettext("post-copy verification failed")),
            ));
        }
    }
    if ctx.cancel.is_cancelled() {
        return Err(VfsError::Cancelled);
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn copy_archive_file(
    src: &Location,
    dst: &Path,
    ctx: &JobCtx,
    options: &CopyOptions,
    to_fs: &CopyDest<'_>,
) -> Result<Option<Location>, VfsError> {
    use rustix::fs::{AtFlags, FileType, Mode, OFlags, openat, renameat, statat, unlinkat};
    use std::os::fd::AsFd as _;

    ctx.target_ready(dst)?;
    let parent = dst
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = dst.file_name().ok_or_else(|| {
        VfsError::from_io(
            &dst.display(),
            std::io::Error::other(crate::i18n::gettext("invalid unpack destination")),
        )
    })?;
    let dir = archive_open_dir(parent)?;
    let check_leaf = |dst: &Path, name: &OsStr| -> Result<(), VfsError> {
        match statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) if FileType::from_raw_mode(stat.st_mode) == FileType::Symlink => {
                Err(VfsError::from_io(
                    &dst.display(),
                    std::io::Error::other(crate::i18n::gettext("destination is a symlink")),
                ))
            }
            Ok(_) | Err(rustix::io::Errno::NOENT) => Ok(()),
            Err(e) => Err(VfsError::from_io(&dst.display(), e.into())),
        }
    };
    let target = Location::local(dst);
    if !to_fs.names.is_free(&target) {
        check_leaf(dst, name)?;
    }
    let src_vfs = ctx.registry.resolve(src);
    let mut input = src_vfs.open_read_with_cancel(src, &ctx.cancel)?;
    let mut progress = ctx.progress();
    progress.current = Some(src.clone());
    progress.current_bytes_done = 0;
    let member = src_vfs.stat_with_cancel(src, &ctx.cancel)?;
    progress.current_bytes_total = member.size.unwrap_or(0);
    ctx.set_progress(progress);
    let temp = format!("{}{}", lcmd_vfs::temp::part_prefix(), ctx.id);
    let fd = openat(
        &dir,
        temp.as_str(),
        OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_bits_truncate(0o666),
    )
    .map_err(|e| VfsError::from_io(&dst.display(), e.into()))?;
    let _unfinished = unfinished::part(&Location::local(parent.join(&temp)));
    let mut output = File::from(fd);
    let result = (|| {
        stream_archive_member(src, &mut *input, &mut output, dst, ctx, options)?;
        drop(output);
        if let Some(modified) = member.modified.filter(|_| options.preserve_times) {
            crate::perms::set_modified_no_follow_at(dir.as_fd(), temp.as_ref(), modified)
                .map_err(|e| VfsError::from_io(&dst.display(), e))?;
        }
        to_fs.give_name(
            ctx,
            src_vfs.as_ref(),
            src,
            &target,
            &EntryKind::File,
            options,
            |dst, replace| {
                let (Some(dst), name) = (local_path(ctx, dst), source_name(dst)) else {
                    return Err(VfsError::Unsupported);
                };
                ctx.target_ready(dst)?;
                let failed = |error| VfsError::from_io(&dst.display(), error);
                if !replace {
                    return fault::hit(Point::Rename, dst)
                        .and_then(|()| {
                            crate::trash::rename_new_at(&dir, temp.as_ref(), &dir, &name)
                        })
                        .map_err(failed);
                }
                check_leaf(dst, &name)?;
                let held = replacing::prepare(ctx, &parent.join(&temp), dst)?;
                fault::hit(Point::Rename, dst).map_err(failed)?;
                renameat(&dir, temp.as_str(), &dir, name.as_os_str())
                    .map_err(|error| failed(error.into()))?;
                held.done();
                Ok(())
            },
        )
    })();
    if !matches!(result, Ok(Some(_))) {
        let removed = unlinkat(&dir, temp.as_str(), AtFlags::empty());
        let location = Location::local(parent.join(&temp));
        remove_temp_file(ctx, &location, removed.map_err(Into::into));
    }
    result
}

/// Portable extraction of one archive member (see [`archive_create_dir`] for
/// what it cannot guarantee): the parent folders are created without following
/// links, the member is written to a temporary file next to the destination and
/// moved into place once complete, and a destination that is a link is refused.
#[cfg(not(target_os = "linux"))]
fn copy_archive_file(
    src: &Location,
    dst: &Path,
    ctx: &JobCtx,
    options: &CopyOptions,
    to_fs: &CopyDest<'_>,
) -> Result<Option<Location>, VfsError> {
    ctx.target_ready(dst)?;
    let parent = dst
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if dst.file_name().is_none() {
        return Err(VfsError::from_io(
            &dst.display(),
            std::io::Error::other(crate::i18n::gettext("invalid unpack destination")),
        ));
    }
    archive_create_dir(parent)?;
    let check_leaf = |dst: &Path| -> Result<(), VfsError> {
        match fs::symlink_metadata(dst) {
            Ok(metadata) if metadata.file_type().is_symlink() => Err(VfsError::from_io(
                &dst.display(),
                std::io::Error::other(crate::i18n::gettext("destination is a symlink")),
            )),
            Ok(_) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(VfsError::from_io(&dst.display(), error)),
        }
    };
    let target = Location::local(dst);
    if !to_fs.names.is_free(&target) {
        check_leaf(dst)?;
    }
    let src_vfs = ctx.registry.resolve(src);
    let mut input = src_vfs.open_read_with_cancel(src, &ctx.cancel)?;
    let mut progress = ctx.progress();
    progress.current = Some(src.clone());
    progress.current_bytes_done = 0;
    let member = src_vfs.stat_with_cancel(src, &ctx.cancel)?;
    progress.current_bytes_total = member.size.unwrap_or(0);
    ctx.set_progress(progress);
    let temp = parent.join(format!("{}{}", lcmd_vfs::temp::part_prefix(), ctx.id));
    let mut output = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&temp)
        .map_err(|e| VfsError::from_io(&dst.display(), e))?;
    let _unfinished = unfinished::part(&Location::local(&temp));
    let result = (|| {
        stream_archive_member(src, &mut *input, &mut output, dst, ctx, options)?;
        drop(output);
        if let Some(modified) = member.modified.filter(|_| options.preserve_times) {
            crate::perms::set_modified_no_follow(&temp, modified)
                .map_err(|e| VfsError::from_io(&dst.display(), e))?;
        }
        to_fs.give_name(
            ctx,
            src_vfs.as_ref(),
            src,
            &target,
            &EntryKind::File,
            options,
            |dst, replace| {
                let Some(dst) = local_path(ctx, dst) else {
                    return Err(VfsError::Unsupported);
                };
                ctx.target_ready(dst)?;
                let failed = |error| VfsError::from_io(&dst.display(), error);
                if !replace {
                    return in_place::rename_new(&temp, dst).map_err(failed);
                }
                check_leaf(dst)?;
                let held = replacing::prepare(ctx, &temp, dst)?;
                fs::rename(&temp, dst).map_err(failed)?;
                held.done();
                Ok(())
            },
        )
    })();
    if !matches!(result, Ok(Some(_))) {
        let location = Location::local(&temp);
        remove_temp_file(ctx, &location, fs::remove_file(&temp));
    }
    result
}

/// Copies one file. A member of an encrypted archive asks for the archive's password
/// when it needs one (again after a wrong one, noticed while reading) and is copied
/// again: each attempt writes a temporary file that replaces the destination only once
/// the whole member was read and checked. Returns the name of the copy, another
/// one than `dst` when that was taken meanwhile; `None`: left out for it.
fn copy_regular_file(
    src: &Location,
    dst: &Location,
    ctx: &JobCtx,
    options: &CopyOptions,
    src_vfs: &dyn crate::Vfs,
    to_fs: &CopyDest<'_>,
) -> Result<Option<Location>, VfsError> {
    if !matches!(src, Location::Archive { .. }) {
        return copy_regular_file_once(src, dst, ctx, options, src_vfs, to_fs);
    }
    let bytes_done = ctx.progress().bytes_done;
    // A file encrypted with EFS (in a disk image) asks for a certificate;
    // when the user skips such files, it is reported as not copied.
    let result = ctx.with_efs_certificate(
        src,
        || {
            ctx.with_archive_password(|| {
                let mut progress = ctx.progress();
                progress.bytes_done = bytes_done;
                ctx.set_progress(progress);
                copy_regular_file_once(src, dst, ctx, options, src_vfs, to_fs)
            })
        },
        |error: &VfsError| error.certificate().cloned(),
    )?;
    match result {
        Err(error) if error.certificate().is_some() => {
            to_fs.skipped.borrow_mut().push(JobError {
                location: src.clone(),
                message: FailureText::of(&error),
            });
            Ok(Some(dst.clone()))
        }
        result => result,
    }
}

fn copy_regular_file_once(
    src: &Location,
    dst: &Location,
    ctx: &JobCtx,
    options: &CopyOptions,
    src_vfs: &dyn crate::Vfs,
    to_fs: &CopyDest<'_>,
) -> Result<Option<Location>, VfsError> {
    let given = copy_file_attempt(src, dst, ctx, options, src_vfs, to_fs)?;
    // The server answers: what an earlier attempt left there can go.
    ctx.remove_left_behind(dst);
    Ok(given)
}

fn copy_file_attempt(
    src: &Location,
    dst: &Location,
    ctx: &JobCtx,
    options: &CopyOptions,
    src_vfs: &dyn crate::Vfs,
    to_fs: &CopyDest<'_>,
) -> Result<Option<Location>, VfsError> {
    let dst_vfs = to_fs.vfs;
    let source_metadata = to_fs.reading(src_vfs.stat_with_cancel(src, &ctx.cancel))?;
    if let Err(denial) = policy::check_file(
        source_name(dst),
        source_metadata.size.unwrap_or(0),
        to_fs.info,
    ) {
        // The user chose to leave out the files the destination cannot store
        // when the job started: reported, not asked about again.
        if matches!(denial.code, policy::DenialCode::TooLarge { .. })
            && options
                .skip_too_large
                .load(std::sync::atomic::Ordering::Relaxed)
        {
            to_fs.skipped.borrow_mut().push(JobError {
                location: src.clone(),
                message: denial.reason.into(),
            });
            return Ok(Some(dst.clone()));
        }
        return Err(VfsError::Denied(denial));
    }
    // Security: archive members go through the extraction path that never follows
    // destination symlinks.
    if matches!(src, Location::Archive { .. })
        && let Some(path) = local_path(ctx, dst)
    {
        return copy_archive_file(src, path, ctx, options, to_fs);
    }
    let mut progress = ctx.progress();
    progress.current = Some(src.clone());
    progress.current_bytes_done = 0;
    progress.current_bytes_total = source_metadata.size.unwrap_or(0);
    ctx.set_progress(progress);
    if copies_on_server(src_vfs, to_fs) {
        let kind = &EntryKind::File;
        let copied = to_fs.give_name(ctx, src_vfs, src, dst, kind, options, |dst, replace| {
            copy_on_server(
                src,
                dst,
                !replace,
                ctx,
                options,
                src_vfs,
                to_fs,
                &source_metadata,
            )
        });
        match copied {
            Err(VfsError::Unsupported) => {}
            Ok(Some(given)) => {
                settle_file(ctx, src, &given, to_fs, &source_metadata, true, options)?;
                return Ok(Some(given));
            }
            left_or_failed => return left_or_failed,
        }
    }
    let mut input = to_fs.reading(src_vfs.open_read_with_cancel(src, &ctx.cancel))?;
    if to_fs.info.allows(VfsCaps::ATOMIC_REPLACE) {
        return copy_atomic_replace(
            src,
            dst,
            ctx,
            options,
            src_vfs,
            to_fs,
            &mut *input,
            &source_metadata,
        )
        .map(|()| Some(dst.clone()));
    }

    if let Some(dst_path) = local_path(ctx, dst) {
        ctx.make_target_ready(dst_path)?;
        let temp = temporary_local_sibling(dst_path, ctx);
        let mut create = fs::OpenOptions::new();
        create.write(true).create_new(true);
        // Not open to anyone the source is closed to while it is written.
        #[cfg(unix)]
        if options.preserve_permissions
            && let Some(mode) = source_metadata.attrs.unix_mode
        {
            use std::os::unix::fs::OpenOptionsExt;
            create.mode(mode & 0o666 | 0o600);
        }
        fault::hit(Point::Create, &temp)
            .map_err(|error| VfsError::from_io(&dst.to_string(), error))?;
        let mut output = create.open(&temp).map_err(|error| {
            // Name the file the user knows, not the temporary one, unless
            // the temporary one is what is in the way.
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                VfsError::from_io(&temp.display().to_string(), error)
            } else {
                VfsError::from_io(&dst.to_string(), error)
            }
        })?;
        let _unfinished = unfinished::part(&Location::local(&temp));
        let temp_result = (|| -> Result<Option<Location>, VfsError> {
            let mut buffer = vec![0u8; options.buffer_size];
            let mut hash = blake3::Hasher::new();
            let sync = options
                .sync_destination
                .unwrap_or_else(|| destination_needs_sync(&output));
            let unsynced = std::cell::Cell::new(0u64);
            let native_used = match local_path(ctx, src) {
                Some(src_path) if options.native_copy => try_native_copy(
                    src_path,
                    &output,
                    src,
                    dst,
                    ctx,
                    options,
                    sync.then_some(&unsynced),
                )?,
                _ => false,
            };
            if !native_used {
                loop {
                    ctx.wait_if_paused();
                    if ctx.cancel.is_cancelled() {
                        return Err(VfsError::Cancelled);
                    }
                    let count = fault::hit(Point::Read, &temp)
                        .and_then(|()| input.read(&mut buffer))
                        .map_err(|error| {
                            if ctx.cancel.is_cancelled() {
                                VfsError::Cancelled
                            } else {
                                to_fs.read_failed(src, error)
                            }
                        })?;
                    if count == 0 {
                        break;
                    }
                    fault::hit(Point::Write, &temp)
                        .and_then(|()| output.write_all(&buffer[..count]))
                        .map_err(|error| VfsError::from_io(&dst.to_string(), error))?;
                    if sync {
                        sync_periodically(&output, &unsynced, count as u64, dst)?;
                    }
                    if options.verify {
                        hash.update(&buffer[..count]);
                    }
                    let mut progress = ctx.progress();
                    progress.bytes_done = progress.bytes_done.saturating_add(count as u64);
                    progress.current = Some(src.clone());
                    progress.current_bytes_done =
                        progress.current_bytes_done.saturating_add(count as u64);
                    ctx.set_progress(progress);
                }
            }
            if !native_used {
                let received = ctx.progress().current_bytes_done;
                arrived_whole(src, src_vfs, ctx, to_fs, source_metadata.size, received)?;
            }
            if !native_used && local_path(ctx, src).is_some() {
                options.method_counts.record(native_copy::Method::Userspace);
                native_copy_debug(native_copy::Method::Userspace, src, dst);
            }
            {
                // Closing a file on a slow destination can block for a long
                // time without any byte progress; say so.
                let _phase = ctx.enter_phase(JobPhase::Finishing, dst);
                output
                    .flush()
                    .map_err(|error| VfsError::from_io(&temp.display().to_string(), error))?;
                let written = ctx.progress().current_bytes_done;
                close_copy(ctx, output, sync, written, &temp, dst)?;
            }
            if let Some(src_path) = local_path(ctx, src) {
                preserve_local_metadata(src_path, &temp, options).inspect_err(|_| {
                    // Gone while it was copied.
                    to_fs
                        .source_failed
                        .set(fs::symlink_metadata(src_path).is_err());
                })?;
            } else {
                #[cfg_attr(not(unix), allow(clippy::collapsible_else_if))]
                if options.preserve_times
                    && let Some(modified) = source_metadata.modified
                {
                    open_for_times(&temp)
                        .and_then(|file| crate::perms::set_file_modified(&file, modified))
                        .map_err(|error| VfsError::from_io(&temp.display().to_string(), error))?;
                }
                #[cfg(unix)]
                if options.preserve_permissions
                    && let Some(mode) = source_metadata.attrs.unix_mode
                {
                    use std::os::unix::fs::PermissionsExt;

                    set_mode(&temp, fs::Permissions::from_mode(settable(&temp, mode)))?;
                }
            }
            if options.verify {
                // The kernel copy never passes the bytes through us, so the
                // source has to be read again; verification reads both files.
                let _phase = ctx.enter_phase(JobPhase::Verifying, dst);
                let src_hash = match local_path(ctx, src) {
                    Some(src_path) if native_used => {
                        to_fs.reading(hash_file(src_path, options.buffer_size))?
                    }
                    _ => *hash.finalize().as_bytes(),
                };
                let dst_hash = hash_file(&temp, options.buffer_size)?;
                if src_hash != dst_hash {
                    return Err(VfsError::Io {
                        location: dst.to_string(),
                        source: std::io::Error::other(crate::i18n::gettext(
                            "post-copy verification failed",
                        )),
                    });
                }
            }
            let given = to_fs.give_name(
                ctx,
                src_vfs,
                src,
                dst,
                &EntryKind::File,
                options,
                |dst, replace| name_copy(ctx, &temp, dst, replace),
            )?;
            if let (Some(src_path), Some(Location::Local(copy))) = (local_path(ctx, src), &given) {
                preserve_local_metadata(src_path, copy, options)?;
            }
            Ok(given)
        })();
        if !matches!(temp_result, Ok(Some(_))) {
            let location = Location::local(&temp);
            remove_temp_file(ctx, &location, fs::remove_file(&temp));
        }
        return temp_result;
    }

    // Structural: the temporary sibling below is a sibling path (remote URIs,
    // local files through the elevation helper); other writable backends are
    // written in place.
    if !matches!(dst, Location::Remote { .. } | Location::Local(_)) {
        let mut output = dst_vfs.open_write_with_cancel(dst, crate::WriteOpts, &ctx.cancel)?;
        let mut buffer = vec![0u8; options.buffer_size];
        loop {
            ctx.wait_if_paused();
            if ctx.cancel.is_cancelled() {
                drop(output);
                let _ = dst_vfs.remove(dst, false);
                return Err(VfsError::Cancelled);
            }
            let count = input.read(&mut buffer).map_err(|error| {
                let _ = dst_vfs.remove(dst, false);
                if ctx.cancel.is_cancelled() {
                    VfsError::Cancelled
                } else {
                    to_fs.read_failed(src, error)
                }
            })?;
            if count == 0 {
                break;
            }
            output.write_all(&buffer[..count]).map_err(|error| {
                let _ = dst_vfs.remove(dst, false);
                VfsError::from_io(&dst.to_string(), error)
            })?;
            let mut progress = ctx.progress();
            progress.bytes_done = progress.bytes_done.saturating_add(count as u64);
            progress.current_bytes_done = progress.current_bytes_done.saturating_add(count as u64);
            ctx.set_progress(progress);
        }
        let received = ctx.progress().current_bytes_done;
        arrived_whole(src, src_vfs, ctx, to_fs, source_metadata.size, received).inspect_err(
            |_| {
                let _ = dst_vfs.remove(dst, false);
            },
        )?;
        {
            let _phase = ctx.enter_phase(JobPhase::Finishing, dst);
            output.flush().map_err(|error| {
                let _ = dst_vfs.remove(dst, false);
                VfsError::from_io(&dst.to_string(), error)
            })?;
            drop(output);
        }
        keep_modified(dst_vfs, dst, source_metadata.modified, options)?;
        if options.verify {
            let _phase = ctx.enter_phase(JobPhase::Verifying, dst);
            let mut source = to_fs.reading(src_vfs.open_read_with_cancel(src, &ctx.cancel))?;
            let mut destination = dst_vfs.open_read_with_cancel(dst, &ctx.cancel)?;
            let mut source_hash = blake3::Hasher::new();
            let mut destination_hash = blake3::Hasher::new();
            let mut buffer = vec![0u8; options.buffer_size];
            loop {
                let count = source
                    .read(&mut buffer)
                    .map_err(|error| to_fs.read_failed(src, error))?;
                if count == 0 {
                    break;
                }
                source_hash.update(&buffer[..count]);
            }
            loop {
                let count = destination
                    .read(&mut buffer)
                    .map_err(|error| VfsError::from_io(&dst.to_string(), error))?;
                if count == 0 {
                    break;
                }
                destination_hash.update(&buffer[..count]);
            }
            if source_hash.finalize() != destination_hash.finalize() {
                return Err(VfsError::Io {
                    location: dst.to_string(),
                    source: std::io::Error::other(crate::i18n::gettext(
                        "post-copy verification failed",
                    )),
                });
            }
        }
        return Ok(Some(dst.clone()));
    }
    // Other backends get the file under a temporary name first and renamed into
    // place, so an interrupted copy never leaves a truncated destination.
    policy::check(
        FsOperation::Rename,
        &policy::OpContext::new().source(to_fs.info),
    )
    .map_err(VfsError::Denied)?;
    match dst_vfs.stat_with_cancel(dst, &ctx.cancel) {
        Ok(entry) if entry.is_dir() => {
            return Err(VfsError::Io {
                location: dst.to_string(),
                source: std::io::Error::other(crate::i18n::gettext(
                    "cannot copy a file over a folder",
                )),
            });
        }
        Ok(_) => {}
        Err(missing) if missing.is_not_found() => {}
        Err(error) => return Err(error),
    }
    let temp = temporary_remote_sibling(dst, dst_vfs, ctx)?;
    let mode = source_metadata
        .attrs
        .unix_mode
        .filter(|_| options.preserve_permissions);
    let mut output = match dst_vfs.open_new_with_mode(&temp, mode, &ctx.cancel) {
        Ok(output) => output,
        // Someone else's file is never removed.
        Err(error) if is_taken(&error) => return Err(error),
        // Without a connection nothing was made.
        Err(error) if error.is_not_connected() => return Err(error),
        Err(error) => return Err(cleanup_remote_temp(ctx, dst_vfs, &temp, error)),
    };
    let _unfinished = unfinished::part(&temp);
    let mut buffer = vec![0u8; options.buffer_size];
    let mut hash = blake3::Hasher::new();
    let copy_result = (|| -> Result<Option<Location>, VfsError> {
        loop {
            ctx.wait_if_paused();
            if ctx.cancel.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            let count = input.read(&mut buffer).map_err(|error| {
                if ctx.cancel.is_cancelled() {
                    VfsError::Cancelled
                } else {
                    to_fs.read_failed(src, error)
                }
            })?;
            if count == 0 {
                break;
            }
            if options.verify {
                hash.update(&buffer[..count]);
            }
            output
                .write_all(&buffer[..count])
                .map_err(|error| upload_failed(ctx, dst, error))?;
            let mut progress = ctx.progress();
            progress.bytes_done = progress.bytes_done.saturating_add(count as u64);
            progress.current_bytes_done = progress.current_bytes_done.saturating_add(count as u64);
            ctx.set_progress(progress);
        }
        let received = ctx.progress().current_bytes_done;
        arrived_whole(src, src_vfs, ctx, to_fs, source_metadata.size, received)?;
        {
            // The remote commits the upload on close; it can take minutes.
            let _phase = ctx.enter_phase(JobPhase::Finishing, dst);
            output
                .flush()
                .map_err(|error| upload_failed(ctx, dst, error))?;
            drop(output);
        }
        if ctx.cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        if options.verify {
            let _phase = ctx.enter_phase(JobPhase::Verifying, dst);
            let mut actual = dst_vfs.open_read_with_cancel(&temp, &ctx.cancel)?;
            let mut verifier = blake3::Hasher::new();
            loop {
                let count = actual
                    .read(&mut buffer)
                    .map_err(|error| VfsError::from_io(&temp.to_string(), error))?;
                if count == 0 {
                    break;
                }
                verifier.update(&buffer[..count]);
            }
            if verifier.finalize() != hash.finalize() {
                return Err(VfsError::Io {
                    location: dst.to_string(),
                    source: std::io::Error::other(crate::i18n::gettext(
                        "post-copy verification failed",
                    )),
                });
            }
        }
        keep_modified(dst_vfs, &temp, source_metadata.modified, options)?;
        settle_file(ctx, src, &temp, to_fs, &source_metadata, false, options)?;
        to_fs.give_name(
            ctx,
            src_vfs,
            src,
            dst,
            &EntryKind::File,
            options,
            |dst, replace| {
                // Only a local name is ever one that must be free.
                if replace {
                    move_into_place(dst_vfs, &temp, dst, ctx)
                } else {
                    dst_vfs.rename_new(&temp, dst)
                }
            },
        )
    })();
    match copy_result {
        Ok(None) => {
            if dst_vfs.remove(&temp, false).is_err() {
                ctx.left_behind(&temp);
            }
            Ok(None)
        }
        Ok(given) => Ok(given),
        Err(error) => {
            let error = cleanup_remote_temp(ctx, dst_vfs, &temp, error);
            // A partial file left behind is the target's trouble.
            if ctx.is_left_behind(&temp) {
                to_fs.source_failed.set(false);
            }
            Err(error)
        }
    }
}

/// Gives the finished local copy `temp` the name `dst`. Over what is there
/// (`replace`), in one step: the old file stays until the new one has its name.
fn name_copy(ctx: &JobCtx, temp: &Path, dst: &Location, replace: bool) -> Result<(), VfsError> {
    let Some(path) = local_path(ctx, dst) else {
        return Err(VfsError::Unsupported);
    };
    ctx.target_ready(path)?;
    let failed = |error| VfsError::from_io(dst, error);
    if !replace {
        return fault::hit(Point::Rename, temp)
            .and_then(|()| in_place::rename_new(temp, path))
            .map_err(failed);
    }
    let held = replacing::prepare(ctx, temp, path)?;
    fault::hit(Point::Rename, temp)
        .and_then(|()| in_place::rename_over(temp, path))
        .map_err(failed)?;
    held.done();
    Ok(())
}

/// From this size on a file is closed on a thread of its own: a drive mounted to
/// write at once (as USB sticks often are) takes it all while it is closed.
const SLOW_CLOSE_BYTES: u64 = 8 * 1024 * 1024;

/// Syncs (when `sync`) and closes the complete partial file `temp` of `dst`,
/// which can take minutes. A Cancel ends the wait, and the file is then not
/// given its name.
fn close_copy(
    ctx: &JobCtx,
    output: File,
    sync: bool,
    written: u64,
    temp: &Path,
    dst: &Location,
) -> Result<(), VfsError> {
    let path = temp.to_path_buf();
    let close = move || {
        if sync {
            output.sync_all()?;
        }
        fault::hit(Point::Close, &path).and_then(|()| close_checked(output))
    };
    // Tests close every file so, to reach the Cancel with small files.
    let closed = if sync || cfg!(test) || written >= SLOW_CLOSE_BYTES {
        replacing::unless_cancelled(&ctx.cancel, Duration::ZERO, close)
    } else {
        Some(close())
    };
    if ctx.cancel.is_cancelled() {
        // Emptied, so that what is not written yet never will be: the thread
        // that closes it may hold it open for long.
        let _ = fs::OpenOptions::new().write(true).truncate(true).open(temp);
        return Err(VfsError::Cancelled);
    }
    match closed {
        Some(closed) => closed.map_err(|error| VfsError::from_io(&dst.to_string(), error)),
        None => Err(VfsError::Cancelled),
    }
}

/// Fails when fewer bytes came from a server than the file there has: a
/// connection that closes in the middle can look like the end of the file.
pub(super) fn arrived_whole(
    src: &Location,
    src_vfs: &dyn crate::Vfs,
    ctx: &JobCtx,
    to_fs: &CopyDest<'_>,
    announced: Option<u64>,
    received: u64,
) -> Result<(), VfsError> {
    if !matches!(src, Location::Remote { .. }) || announced.is_none_or(|size| received >= size) {
        return Ok(());
    }
    // It may have been made shorter meanwhile.
    let now = to_fs.reading(src_vfs.stat_with_cancel(src, &ctx.cancel))?;
    match now.size.filter(|size| *size > received) {
        Some(size) => Err(to_fs.read_failed(
            src,
            std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                // Translators: {received} and {size} are sizes such as "7.2 MiB".
                gettext("the file was cut off after {received} of {size}").fill(&[
                    ("received", &crate::units::format_size(received)),
                    ("size", &crate::units::format_size(size)),
                ]),
            ),
        )),
        None => Ok(()),
    }
}

/// Closes `file`, reporting what the system only says then (a network or FUSE
/// file system that could not store the data).
#[cfg_attr(not(unix), allow(clippy::unnecessary_wraps))] // Unix reports.
fn close_checked(file: File) -> std::io::Result<()> {
    #[cfg(unix)]
    match nix::unistd::close(file) {
        // Linux closes the descriptor all the same.
        Ok(()) | Err(nix::errno::Errno::EINTR) => Ok(()),
        Err(error) => Err(error.into()),
    }
    #[cfg(not(unix))]
    {
        drop(file);
        Ok(())
    }
}

/// Gives the finished file `temp` the name `dst`. A file that has that name is
/// replaced in one step where the server renames over it; elsewhere it is set
/// aside first and comes back when the rename fails. One that cannot be put
/// back is named ([`JobCtx::set_aside`]).
pub(crate) fn move_into_place(
    vfs: &dyn crate::Vfs,
    temp: &Location,
    dst: &Location,
    ctx: &JobCtx,
) -> Result<(), VfsError> {
    if vfs.native_paths()
        && let (Location::Local(from), Location::Local(to)) = (temp, dst)
    {
        // Also over a read-only file, which Windows does not replace by itself.
        let held = replacing::prepare(ctx, from, to)?;
        return in_place::rename_over(from, to)
            .map(|()| held.done())
            .map_err(|error| VfsError::from_io(&to.display().to_string(), error));
    }
    // Over what is there in one step, where the server does that: the name is
    // never without a file, whenever the connection is lost.
    let refused = match vfs.rename(temp, dst) {
        Ok(()) => return Ok(()),
        Err(error) => error,
    };
    // Only a name that is taken is made free. After a lost connection neither
    // of these answers.
    if vfs.stat_with_cancel(dst, &ctx.cancel).is_err()
        || vfs.stat_with_cancel(temp, &ctx.cancel).is_err()
    {
        return Err(refused);
    }
    let backup = temporary_remote_sibling(dst, vfs, ctx)?;
    let _unfinished = unfinished::aside([(dst, &backup)]);
    if let Err(error) = vfs.rename(dst, &backup) {
        // Renamed all the same, and only the answer lost?
        if vfs.stat_with_cancel(dst, &ctx.cancel).is_err() {
            ctx.set_aside(dst, &backup);
        }
        return Err(error);
    }
    if let Err(error) = vfs.rename(temp, dst) {
        if let Err(restore_error) = vfs.rename(&backup, dst) {
            ctx.set_aside(dst, &backup);
            if !matches!(restore_error, VfsError::Cancelled) {
                return Err(VfsError::Io {
                    location: dst.to_string(),
                    source: std::io::Error::other(
                        // Translators: {error} and {restore_error} are error messages, {name} is a file name.
                        gettext("copy failed ({error}); restoring the previous destination also failed ({restore_error}), which may now be named {name}")
                            .fill(&[
                                ("error", &error),
                                ("restore_error", &restore_error),
                                ("name", &source_name(&backup).to_string_lossy()),
                            ]),
                    ),
                });
            }
        }
        return Err(error);
    }
    if let Err(error) = vfs.remove(&backup, false)
        && !error.is_not_found()
    {
        // The new file is in place: the old one goes later.
        ctx.left_behind(&backup);
    }
    Ok(())
}

fn copies_on_server(src_vfs: &dyn crate::Vfs, to_fs: &CopyDest<'_>) -> bool {
    to_fs.info.allows(VfsCaps::SERVER_SIDE_COPY) && std::ptr::addr_eq(src_vfs, to_fs.vfs)
}

/// Copies `src` to `dst` on the server when both are on one backend that can
/// ([`VfsCaps::SERVER_SIDE_COPY`], [`crate::Vfs::copy_file`]). `free`: nothing is to
/// be at `dst`, else it fails with "already exists".
///
/// # Errors
/// [`VfsError::Unsupported`]: the data has to be streamed instead.
#[allow(clippy::too_many_arguments)]
fn copy_on_server(
    src: &Location,
    dst: &Location,
    free: bool,
    ctx: &JobCtx,
    options: &CopyOptions,
    src_vfs: &dyn crate::Vfs,
    to_fs: &CopyDest<'_>,
    source: &crate::Entry,
) -> Result<(), VfsError> {
    let size = source.size;
    let mode = source
        .attrs
        .unix_mode
        .filter(|_| options.preserve_permissions);
    match to_fs.vfs.stat_with_cancel(dst, &ctx.cancel) {
        // Before the data is copied for nothing.
        Ok(_) if free => return Err(late::taken(dst)),
        Ok(entry) if entry.is_dir() => {
            return Err(VfsError::Io {
                location: dst.to_string(),
                source: std::io::Error::other(crate::i18n::gettext(
                    "cannot copy a file over a folder",
                )),
            });
        }
        Ok(_) => {}
        Err(missing) if missing.is_not_found() => {}
        Err(error) => return Err(error),
    }
    // The backend reports the bytes copied so far (the elevation helper does,
    // about ten times a second): shown as the file's progress.
    let start = ctx.progress().bytes_done;
    let mut report = |copied: u64| {
        let mut progress = ctx.progress();
        progress.bytes_done = start.saturating_add(copied);
        progress.current_bytes_done = copied;
        ctx.set_progress(progress);
    };
    let copied = if free {
        to_fs
            .vfs
            .copy_file_new(src, dst, mode, &ctx.cancel, &mut report)
    } else {
        to_fs
            .vfs
            .copy_file_with_mode(src, dst, mode, &ctx.cancel, &mut report)
    };
    match copied {
        Ok(()) => {
            let size = size.unwrap_or(0);
            let mut progress = ctx.progress();
            progress.bytes_done = start.saturating_add(size);
            progress.current_bytes_done = size;
            ctx.set_progress(progress);
            Ok(())
        }
        // It is copied again, or by other means.
        Err(error)
            if matches!(error, VfsError::Unsupported) || (free && error.is_already_exists()) =>
        {
            let mut progress = ctx.progress();
            progress.bytes_done = start;
            progress.current_bytes_done = 0;
            ctx.set_progress(progress);
            Err(error)
        }
        Err(error) => {
            // The server reads and writes: see whether the source can be read.
            let _ = to_fs.reading(src_vfs.open_read_with_cancel(src, &ctx.cancel).and_then(
                |mut input| {
                    input
                        .read(&mut [0])
                        .map_err(|error| VfsError::from_io(src, error))
                },
            ));
            Err(error)
        }
    }
}

/// Streams `input` into `dst` on a file system that replaces files atomically
/// ([`VfsCaps::ATOMIC_REPLACE`]): written in place, committed by the flush. A failed
/// or cancelled copy drops the writer, which leaves the previous destination as it
/// was, so nothing is removed on failure.
#[allow(clippy::too_many_arguments)]
pub(super) fn copy_atomic_replace(
    src: &Location,
    dst: &Location,
    ctx: &JobCtx,
    options: &CopyOptions,
    src_vfs: &dyn crate::Vfs,
    to_fs: &CopyDest<'_>,
    input: &mut dyn Read,
    source: &crate::Entry,
) -> Result<(), VfsError> {
    let dst_vfs = to_fs.vfs;
    let over = match dst_vfs.stat_with_cancel(dst, &ctx.cancel) {
        Ok(entry) if entry.is_dir() => {
            return Err(VfsError::Io {
                location: dst.to_string(),
                source: std::io::Error::other(crate::i18n::gettext(
                    "cannot copy a file over a folder",
                )),
            });
        }
        Ok(_) => true,
        Err(missing) if missing.is_not_found() => false,
        Err(error) => return Err(error),
    };
    let mut output = dst_vfs.open_write_with_cancel(dst, crate::WriteOpts, &ctx.cancel)?;
    let mut buffer = vec![0u8; options.buffer_size];
    let mut hash = blake3::Hasher::new();
    loop {
        ctx.wait_if_paused();
        if ctx.cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        let count = fault::hit(Point::Read, super::move_op::path_of(src))
            .and_then(|()| input.read(&mut buffer))
            .map_err(|error| {
                if ctx.cancel.is_cancelled() {
                    VfsError::Cancelled
                } else {
                    to_fs.read_failed(src, error)
                }
            })?;
        if count == 0 {
            break;
        }
        if options.verify {
            hash.update(&buffer[..count]);
        }
        output
            .write_all(&buffer[..count])
            .map_err(|error| upload_failed(ctx, dst, error))?;
        let mut progress = ctx.progress();
        progress.bytes_done = progress.bytes_done.saturating_add(count as u64);
        progress.current_bytes_done = progress.current_bytes_done.saturating_add(count as u64);
        ctx.set_progress(progress);
    }
    let received = ctx.progress().current_bytes_done;
    arrived_whole(src, src_vfs, ctx, to_fs, source.size, received)?;
    {
        // The upload is committed by the flush; large ones can take a while.
        let _phase = ctx.enter_phase(JobPhase::Finishing, dst);
        output
            .flush()
            .map_err(|error| upload_failed(ctx, dst, error))?;
        drop(output);
    }
    if over {
        ctx.replaced(dst);
    }
    keep_modified(dst_vfs, dst, source.modified, options)?;
    if options.verify {
        let _phase = ctx.enter_phase(JobPhase::Verifying, dst);
        let mut actual = dst_vfs.open_read_with_cancel(dst, &ctx.cancel)?;
        let mut verifier = blake3::Hasher::new();
        loop {
            let count = actual
                .read(&mut buffer)
                .map_err(|error| VfsError::from_io(&dst.to_string(), error))?;
            if count == 0 {
                break;
            }
            verifier.update(&buffer[..count]);
        }
        if verifier.finalize() != hash.finalize() {
            return Err(VfsError::Io {
                location: dst.to_string(),
                source: std::io::Error::other(crate::i18n::gettext(
                    "post-copy verification failed",
                )),
            });
        }
    }
    Ok(())
}

/// Bytes written between `fdatasync` calls when copying onto a slow destination.
pub(super) const SYNC_INTERVAL: u64 = 16 * 1024 * 1024;

/// Whether `file` lives on a network or FUSE filesystem, where buffered writes
/// complete long before the data reaches the destination.
#[cfg(target_os = "linux")]
pub(super) fn destination_needs_sync(file: &File) -> bool {
    rustix::fs::fstatfs(file).is_ok_and(|stat| {
        #[allow(clippy::cast_sign_loss, clippy::unnecessary_cast)]
        let kind = (stat.f_type as u64) & 0xFFFF_FFFF;
        is_network_fs_magic(kind)
    })
}

/// Filesystem magic numbers (`statfs.f_type`) of network and FUSE filesystems.
#[cfg(target_os = "linux")]
pub(super) fn is_network_fs_magic(kind: u64) -> bool {
    const CIFS: u64 = 0xFF53_4D42; // CIFS_SUPER_MAGIC (kernel cifs, vers=1)
    const SMB2: u64 = 0xFE53_4D42; // SMB2_SUPER_MAGIC (kernel cifs, vers>=2)
    const SMB: u64 = 0x517B;
    const NFS: u64 = 0x6969;
    const FUSE: u64 = 0x6573_5546;
    const AFS: u64 = 0x5346_414F;
    const CEPH: u64 = 0x00C3_6400;
    const NINEP: u64 = 0x0102_1997;
    matches!(kind, CIFS | SMB2 | SMB | NFS | FUSE | AFS | CEPH | NINEP)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn destination_needs_sync(_file: &File) -> bool {
    false
}

/// Counts `written` bytes and commits them to the destination every
/// `SYNC_INTERVAL`, so the caller's progress reflects accepted data.
pub(super) fn sync_periodically(
    file: &File,
    unsynced: &std::cell::Cell<u64>,
    written: u64,
    dst: &Location,
) -> Result<(), VfsError> {
    let total = unsynced.get().saturating_add(written);
    if total < SYNC_INTERVAL {
        unsynced.set(total);
        return Ok(());
    }
    unsynced.set(0);
    file.sync_data()
        .map_err(|error| VfsError::from_io(&dst.to_string(), error))
}

/// Tries the kernel copy chain for a regular local source. Returns whether the
/// data was copied; `false` means the caller must use the userspace loop.
pub(super) fn try_native_copy(
    src_path: &Path,
    output: &File,
    src: &Location,
    dst: &Location,
    ctx: &JobCtx,
    options: &CopyOptions,
    sync: Option<&std::cell::Cell<u64>>,
) -> Result<bool, VfsError> {
    let Ok(input) = File::open(src_path) else {
        return Ok(false);
    };
    match input.metadata() {
        Ok(metadata) if metadata.is_file() && metadata.len() > 0 => {}
        _ => return Ok(false),
    }
    let check = || {
        if let Location::Local(path) = dst {
            fault::hit(Point::Write, path)
                .map_err(|error| VfsError::from_io(&dst.to_string(), error))?;
        }
        ctx.wait_if_paused();
        if ctx.cancel.is_cancelled() {
            Err(VfsError::Cancelled)
        } else {
            Ok(())
        }
    };
    let advance = |delta: i64| {
        if let Some(unsynced) = sync
            && delta > 0
        {
            // A failure surfaces again when the file is synced at the end.
            let _ = sync_periodically(output, unsynced, delta.unsigned_abs(), dst);
        }
        let mut progress = ctx.progress();
        let apply = |value: u64| {
            if delta >= 0 {
                value.saturating_add(delta.unsigned_abs())
            } else {
                value.saturating_sub(delta.unsigned_abs())
            }
        };
        progress.bytes_done = apply(progress.bytes_done);
        progress.current_bytes_done = apply(progress.current_bytes_done);
        progress.current = Some(src.clone());
        ctx.set_progress(progress);
    };
    let hooks = native_copy::Hooks {
        check: &check,
        advance: &advance,
    };
    match native_copy::copy_data(&input, output, &options.native_strategy, &hooks)? {
        Some(method) => {
            options.method_counts.record(method);
            native_copy_debug(method, src, dst);
            Ok(true)
        }
        None => Ok(false),
    }
}

/// Prints which method copied a file when `LCMD_DEBUG_COPY` is set.
pub(super) fn native_copy_debug(method: native_copy::Method, src: &Location, dst: &Location) {
    if std::env::var_os("LCMD_DEBUG_COPY").is_some() {
        eprintln!("lcmd copy: {} {src} -> {dst}", method.name());
    }
}

/// Why writing or completing an upload failed: cancelling stops it, and is no
/// error of the target then.
fn upload_failed(ctx: &JobCtx, dst: &Location, error: std::io::Error) -> VfsError {
    if ctx.cancel.is_cancelled() {
        VfsError::Cancelled
    } else {
        VfsError::from_io(&dst.to_string(), error)
    }
}

/// Removes the temporary file `temp` after `error`, which is returned. One
/// that cannot be removed now is tried again later ([`JobCtx::left_behind`]).
pub(super) fn cleanup_remote_temp(
    ctx: &JobCtx,
    vfs: &dyn crate::Vfs,
    temp: &Location,
    error: VfsError,
) -> VfsError {
    // After a cancel the job's end removes it, which does not wait long for
    // a server that stopped answering.
    if ctx.cancel.is_cancelled() {
        ctx.left_behind(temp);
        return error;
    }
    match vfs.remove(temp, false) {
        Ok(()) => {}
        Err(missing) if is_gone(vfs, temp, &missing) => {}
        Err(_) => ctx.left_behind(temp),
    }
    error
}

/// Notes the local temporary file `temp` (a mounted share that dropped) when
/// removing it failed.
fn remove_temp_file(ctx: &JobCtx, temp: &Location, removed: std::io::Result<()>) {
    // A share that went away says "not found" too, on Windows: then the
    // folder is not there either.
    let folder_there =
        || matches!(temp, Location::Local(path) if path.parent().is_some_and(Path::is_dir));
    if removed.is_err_and(|error| error.kind() != std::io::ErrorKind::NotFound || !folder_there()) {
        ctx.left_behind(temp);
    }
}

fn is_taken(error: &VfsError) -> bool {
    matches!(error, VfsError::Io { source, .. } if source.kind() == std::io::ErrorKind::AlreadyExists)
}

/// The longest name a temporary file may have: `NAME_MAX` of Linux file
/// systems, in bytes. A name of so many bytes also fits the 255 UTF-16 units of
/// Windows.
const NAME_LIMIT: usize = 255;

/// `name`, cut at a character where `name` and `extra` more bytes would be
/// longer than a name may be.
pub(super) fn shortened(name: &str, extra: usize) -> &str {
    let mut end = name.len().min(NAME_LIMIT.saturating_sub(extra));
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    &name[..end]
}

/// The partial file a local copy writes before it takes the name of `dst`.
fn temporary_local_sibling(dst: &Path, ctx: &JobCtx) -> std::path::PathBuf {
    let tail = format!("lcmd-part-{}-{}", std::process::id(), ctx.id);
    let extension = dst.extension().and_then(|s| s.to_str()).unwrap_or("tmp");
    let temp = dst.with_extension(format!("{extension}.{tail}"));
    match temp.file_name() {
        Some(name) if name.len() > NAME_LIMIT => {
            let name = dst.file_name().unwrap_or(name).to_string_lossy();
            temp.with_file_name(format!("{}.{tail}", shortened(&name, tail.len() + 1)))
        }
        _ => temp,
    }
}

pub(crate) fn temporary_remote_sibling(
    dst: &Location,
    vfs: &dyn crate::Vfs,
    ctx: &JobCtx,
) -> Result<Location, VfsError> {
    let source_name = source_name(dst);
    let name = source_name.to_string_lossy();
    for index in 0..100 {
        let tail = format!(".lcmd-part-{}-{}-{index}", std::process::id(), ctx.id);
        let candidate = format!(".{}{tail}", shortened(&name, tail.len() + 1));
        let location = rename_sibling(dst, &candidate)?;
        match vfs.stat_with_cancel(&location, &ctx.cancel) {
            Err(missing) if missing.is_not_found() => return Ok(location),
            Ok(_) => {}
            Err(error) => return Err(error),
        }
    }
    Err(VfsError::Io {
        location: dst.to_string(),
        source: std::io::Error::other(crate::i18n::gettext(
            "could not reserve a temporary destination",
        )),
    })
}

pub(super) fn preserve_local_metadata(
    src: &Path,
    dst: &Path,
    options: &CopyOptions,
) -> Result<(), VfsError> {
    let metadata = fs::symlink_metadata(src)
        .map_err(|error| VfsError::from_io(&src.display().to_string(), error))?;
    fault::hit(Point::Utimes, dst)
        .map_err(|error| VfsError::from_io(&dst.display().to_string(), error))?;
    // Times first: on Windows a read-only file cannot be opened for writing
    // (which setting its times needs), so the permissions come last.
    if options.preserve_times
        && let Ok(modified) = metadata.modified()
        && let Ok(file) = open_for_times(dst)
    {
        crate::perms::set_file_modified(&file, modified)
            .map_err(|error| VfsError::from_io(&dst.display().to_string(), error))?;
    }
    // A source without Unix permissions (an SMB share, FAT) has made-up mode
    // bits: the copy keeps the mode it was created with instead.
    if options.preserve_permissions && (cfg!(not(unix)) || crate::LocalVfs::keeps_unix_modes(src)) {
        #[cfg(unix)]
        let permissions = {
            use std::os::unix::fs::PermissionsExt;
            fs::Permissions::from_mode(settable(dst, metadata.permissions().mode()))
        };
        #[cfg(not(unix))]
        let permissions = {
            let mut permissions = metadata.permissions();
            if options.without_read_only {
                // Windows only here: no Unix mode is opened up.
                #[allow(clippy::permissions_set_readonly_false)]
                permissions.set_readonly(false);
            }
            permissions
        };
        set_mode(dst, permissions)?;
    }
    let _ = SystemTime::now();
    Ok(())
}

/// Sets `permissions` on the local file `path`; one on a file system without
/// permissions, which may refuse them, goes without.
fn set_mode(path: &Path, permissions: fs::Permissions) -> Result<(), VfsError> {
    match fault::hit(Point::Chmod, path).and_then(|()| fs::set_permissions(path, permissions)) {
        Err(error) if cfg!(not(unix)) || crate::LocalVfs::keeps_unix_modes(path) => {
            Err(VfsError::from_io(&path.display().to_string(), error))
        }
        _ => Ok(()),
    }
}

/// The bits of `mode` to set on the local file `path`.
#[cfg(unix)]
pub(crate) fn settable(path: &Path, mode: u32) -> u32 {
    settable_mode(mode, || crate::LocalVfs::keeps_unix_modes(path))
}

/// The permission bits of `mode` a file system takes: one without permissions
/// (FAT, exFAT) ignores the `rwx` bits, but the kernel refuses set-ID and
/// sticky bits there, which must not fail the copy.
fn settable_mode(mode: u32, keeps_modes: impl FnOnce() -> bool) -> u32 {
    if mode & 0o7000 != 0 && !keeps_modes() {
        mode & 0o777
    } else {
        mode & 0o7777
    }
}

/// Gives the copy `dst` (on a backend other than local files) the source's
/// modification time `modified`, when the options keep times and the backend
/// can set them ([`crate::Vfs::set_modified`]; others keep their own time).
pub(super) fn keep_modified(
    dst_vfs: &dyn crate::Vfs,
    dst: &Location,
    modified: Option<SystemTime>,
    options: &CopyOptions,
) -> Result<(), VfsError> {
    let (true, Some(modified)) = (options.preserve_times, modified) else {
        return Ok(());
    };
    match dst_vfs.set_modified(dst, modified) {
        Ok(()) | Err(VfsError::Unsupported) => Ok(()),
        Err(error) => Err(error),
    }
}

/// The bits of `mode` that [`keep_mode`] sets. What administrator mode writes
/// (`elevated`) belongs to root unless its owner was changed: no program may run
/// as root for having been copied.
fn kept_mode(mode: u32, elevated: bool, keeps_modes: impl FnOnce() -> bool) -> u32 {
    settable_mode(if elevated { mode & 0o1777 } else { mode }, keeps_modes)
}

/// Gives the copy `dst` (through a backend, not `std::fs`) the source's permission
/// bits `mode` when the options keep permissions and the backend can set them
/// ([`crate::Vfs::set_permissions`]).
pub(super) fn keep_mode(
    dst_vfs: &dyn crate::Vfs,
    dst: &Location,
    mode: Option<u32>,
    options: &CopyOptions,
) -> Result<(), VfsError> {
    let (true, Some(mode)) = (options.preserve_permissions, mode) else {
        return Ok(());
    };
    let elevated = dst_vfs.capabilities().contains(crate::VfsCaps::ELEVATED);
    let mode = kept_mode(mode, elevated, || match dst {
        Location::Local(path) => crate::LocalVfs::keeps_unix_modes(path),
        _ => true,
    });
    match dst_vfs.set_permissions(dst, mode) {
        Ok(()) | Err(VfsError::Unsupported) => Ok(()),
        Err(error) => Err(error),
    }
}

/// Gives the copy `dst` of the file `src`, whose metadata is `source`, its
/// permission bits as [`keep_mode`] does, and in administrator mode its owner
/// (`by_helper`: the helper copied it itself).
fn settle_file(
    ctx: &JobCtx,
    src: &Location,
    dst: &Location,
    to_fs: &CopyDest<'_>,
    source: &crate::Entry,
    by_helper: bool,
    options: &CopyOptions,
) -> Result<(), VfsError> {
    let mode = source.attrs.unix_mode;
    let Some(owners) = ctx.owners_at(dst) else {
        return keep_mode(to_fs.vfs, dst, mode, options);
    };
    owners.settle(
        ctx,
        dst,
        &Made {
            src: Some(src),
            recorded: owner::recorded(src, source),
            by_helper,
            mode: mode.filter(|_| options.preserve_permissions),
        },
    )
}

/// Opens `path` so that `File::set_times` works: Windows needs write access
/// for it, Unix does not.
pub(super) fn open_for_times(path: &Path) -> std::io::Result<File> {
    if cfg!(windows) {
        fs::OpenOptions::new().write(true).open(path)
    } else {
        File::open(path)
    }
}

pub(super) fn hash_file(path: &Path, buffer_size: usize) -> Result<[u8; 32], VfsError> {
    let mut file =
        File::open(path).map_err(|error| VfsError::from_io(&path.display().to_string(), error))?;
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0u8; buffer_size];
    loop {
        let count = file
            .read(&mut buffer)
            .map_err(|error| VfsError::from_io(&path.display().to_string(), error))?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(*hasher.finalize().as_bytes())
}

/// Creates `dst` as a copy of the symbolic link `source` whose text is
/// `target`. The text is kept as it is, as on Unix: a relative link keeps
/// pointing at its neighbour in the copy instead of at the original. Windows
/// has two kinds of links, so the target is resolved from the source's folder
/// only to find out whether it is a folder.
#[cfg(windows)]
fn create_copied_symlink(source: &Path, target: &OsStr, dst: &Path) -> std::io::Result<()> {
    use std::os::windows::fs::FileTypeExt;
    let resolved = source
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(target);
    // A link to a folder that is gone is still one.
    let folder = resolved.is_dir()
        || fs::symlink_metadata(source).is_ok_and(|found| found.file_type().is_symlink_dir());
    if !folder {
        return std::os::windows::fs::symlink_file(target, dst);
    }
    match std::os::windows::fs::symlink_dir(target, dst) {
        // A junction needs no privilege and leads to the same folder.
        Err(error) if is_privilege_error(&error) && create_junction(target, dst) => Ok(()),
        result => result,
    }
}

/// Makes the junction `dst` to `target`, a folder given with its drive (a
/// junction can neither be relative nor lead to a network share), and says
/// whether it did. The standard library makes none in stable Rust, so `mklink`
/// of the command processor does. The paths go through its environment: with
/// delayed expansion it takes them as they are, whatever `%`, `&` or `^` they hold.
#[cfg(windows)]
fn create_junction(target: &OsStr, dst: &Path) -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let bytes = target.as_encoded_bytes();
    let on_drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    let Some(system) = std::env::var_os("SystemRoot") else {
        return false;
    };
    if !on_drive || !dst.is_absolute() {
        return false;
    }
    let system = Path::new(&system).join("System32");
    std::process::Command::new(system.join("cmd.exe"))
        .raw_arg(r#"/d /v:on /c mklink /J "!LCMD_LINK!" "!LCMD_TARGET!""#)
        .env("LCMD_LINK", dst)
        .env("LCMD_TARGET", target)
        .current_dir(system)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(all(test, unix))]
mod mode_tests {
    use super::settable_mode;

    #[test]
    fn set_id_bits_are_left_out_where_modes_are_not_kept() {
        assert_eq!(settable_mode(0o104_755, || true), 0o4755);
        assert_eq!(settable_mode(0o104_755, || false), 0o755);
        assert_eq!(settable_mode(0o1777, || false), 0o777);
        // Through a backend, too; what stays with root keeps no set-ID bits.
        assert_eq!(super::kept_mode(0o102_755, false, || true), 0o2755);
        assert_eq!(super::kept_mode(0o106_755, true, || true), 0o755);
        assert_eq!(super::kept_mode(0o101_777, true, || true), 0o1777);
        for elevated in [false, true] {
            assert_eq!(super::kept_mode(0o107_755, elevated, || false), 0o755);
        }
        // The file system is looked up only for such a mode.
        assert_eq!(settable_mode(0o100_640, || panic!("looked up")), 0o640);
    }
}

#[cfg(all(test, windows))]
mod windows_link_tests {
    use std::os::windows::fs::FileTypeExt;

    use super::*;

    /// `VfsRegistry::check` then asks the volume about the junction itself.
    #[test]
    fn a_junction_is_not_described_by_its_folder() {
        use crate::Vfs as _;
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("folder");
        let link = root.path().join("junction");
        std::fs::create_dir(&folder).unwrap();
        assert!(create_junction(folder.as_os_str(), &link));
        assert!(crate::LocalVfs.described_by_folder(&Location::local(&folder)));
        assert!(!crate::LocalVfs.described_by_folder(&Location::local(&link)));
    }

    /// What a copy does where symbolic links are not allowed.
    #[test]
    fn a_junction_is_made_whatever_its_names_hold() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("to & %PATH% !x! ^(a)");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("file.txt"), "data").unwrap();
        let link = dir.path().join("link & %TEMP% !y! ^");
        assert!(create_junction(folder.as_os_str(), &link));
        assert_eq!(fs::read_link(&link).unwrap(), folder);
        assert_eq!(fs::read_to_string(link.join("file.txt")).unwrap(), "data");
        // Never over something, never relative or to a share.
        assert!(!create_junction(folder.as_os_str(), &link));
        let other = dir.path().join("other");
        for target in ["folder", "..\\folder", "\\\\server\\share", "C:folder"] {
            assert!(!create_junction(OsStr::new(target), &other), "{target}");
            assert!(fs::symlink_metadata(&other).is_err(), "{target}");
        }
    }

    /// Copying over a link to a folder replaces the link, not the folder.
    #[test]
    fn a_link_to_a_folder_is_removed_as_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("file.txt"), "data").unwrap();
        let link = dir.path().join("link");
        assert!(create_junction(folder.as_os_str(), &link));
        remove_file_or_link(&link).unwrap();
        assert!(fs::symlink_metadata(&link).is_err());
        assert_eq!(fs::read_to_string(folder.join("file.txt")).unwrap(), "data");
        assert!(remove_file_or_link(&folder).is_err());
    }

    #[test]
    fn a_copied_link_keeps_its_relative_target_and_kind() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("src/folder")).unwrap();
        fs::create_dir_all(root.join("dst")).unwrap();
        fs::write(root.join("src/file.txt"), "data").unwrap();
        let links = [
            ("file-link", "file.txt", false),
            ("folder-link", "folder", true),
        ];
        for (name, target, is_dir) in links {
            let source = root.join("src").join(name);
            let made = if is_dir {
                std::os::windows::fs::symlink_dir(target, &source)
            } else {
                std::os::windows::fs::symlink_file(target, &source)
            };
            if made.is_err() {
                eprintln!("skipped: no symbolic link privilege (Developer Mode or elevation)");
                return;
            }
            let copy = root.join("dst").join(name);
            create_copied_symlink(&source, OsStr::new(target), &copy).unwrap();
            assert_eq!(fs::read_link(&copy).unwrap(), Path::new(target));
            // The kind follows the source: a folder link opens as a folder.
            assert_eq!(
                fs::symlink_metadata(&copy)
                    .unwrap()
                    .file_type()
                    .is_symlink_dir(),
                is_dir
            );
        }
    }
}

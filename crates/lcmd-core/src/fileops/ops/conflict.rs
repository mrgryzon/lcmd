//! Carrying out the answers of the "already exists" question beyond Skip,
//! Overwrite and Rename: the size rules ("overwrite if smaller", "overwrite if
//! larger"), renaming the file that is already there, and resuming a copy that
//! stopped part-way.

use std::io::{Read, Seek, SeekFrom, Write};
use std::time::{Duration, SystemTime};

use super::CopyOptions;
use super::filtered::auto_rename_from;
use super::locations::local_path;
use super::transfer::{
    CopyDest, arrived_whole, keep_mode, keep_modified, location_exists, preserve_local_metadata,
    rename_sibling,
};
use crate::i18n::gettext;
use crate::jobs::{Answer, ConflictOffers, JobCtx, JobPhase};
use crate::policy::{self, FsOperation};
use crate::{EntryKind, Location, VfsError};

/// The most bytes of the end of the target that are compared with the source
/// before a resume continues after them.
const TAIL_BYTES: u64 = 1024 * 1024;

/// What a copy or move job can carry out for a conflict between `src` and the
/// existing `dst`; the resume only where the target can append.
pub(super) fn offers(
    src_vfs: &dyn crate::Vfs,
    src: &Location,
    dst_vfs: &dyn crate::Vfs,
    dst: &Location,
    with_resume: bool,
) -> ConflictOffers {
    let is_folder =
        |vfs: &dyn crate::Vfs, location| vfs.stat(location).is_ok_and(|entry| entry.is_dir());
    ConflictOffers {
        folders: is_folder(src_vfs, src) && is_folder(dst_vfs, dst),
        sizes: true,
        rename_existing: true,
        resume: with_resume && resumable(src_vfs, src, dst_vfs, dst),
        same: Some(same_files(src_vfs, src, dst_vfs, dst)),
    }
}

/// Whether `src` and `dst` are files of the same size and modification time
/// (the contents are never read). A size or time that is not known is not the
/// same, and neither is anything about a folder or a link.
pub(super) fn same_files(
    src_vfs: &dyn crate::Vfs,
    src: &Location,
    dst_vfs: &dyn crate::Vfs,
    dst: &Location,
) -> bool {
    let (Ok(source), Ok(target)) = (src_vfs.stat(src), dst_vfs.stat(dst)) else {
        return false;
    };
    same_entries(src_vfs, src, &source, dst_vfs, dst, &target)
}

/// [`same_files`] for entries that were read already.
pub(super) fn same_entries(
    src_vfs: &dyn crate::Vfs,
    src: &Location,
    source: &crate::Entry,
    dst_vfs: &dyn crate::Vfs,
    dst: &Location,
    target: &crate::Entry,
) -> bool {
    let plain = |entry: &crate::Entry| !entry.is_dir() && !entry.is_link();
    plain(source)
        && plain(target)
        && same_size_and_time(&Compared::of(source), &Compared::of(target), || {
            // The coarser of the two: a time stored on the other side, or
            // taken from it, cannot be more exact.
            let resolution = |vfs: &dyn crate::Vfs, at| vfs.info(at).traits.mtime_resolution;
            resolution(src_vfs, src).max(resolution(dst_vfs, dst))
        })
}

/// Whether both sizes are known and equal, and both times are known and no
/// further apart than `resolution` (only asked for when they are not equal).
pub(super) fn same_size_and_time(
    new: &Compared,
    old: &Compared,
    resolution: impl FnOnce() -> Duration,
) -> bool {
    let (Some(new_size), Some(old_size)) = (new.size, old.size) else {
        return false;
    };
    let (Some(new_time), Some(old_time)) = (new.modified, old.modified) else {
        return false;
    };
    !new.is_dir
        && !old.is_dir
        && new_size == old_size
        && (new_time == old_time
            || new_time
                .duration_since(old_time)
                .unwrap_or_else(|earlier| earlier.duration())
                <= resolution())
}

/// Whether `dst` looks like the beginning of `src`: both are files, `dst` is
/// not empty and smaller, and its file system appends. Archives (as source or
/// target), disk images and cloud storage never qualify.
pub(super) fn resumable(
    src_vfs: &dyn crate::Vfs,
    src: &Location,
    dst_vfs: &dyn crate::Vfs,
    dst: &Location,
) -> bool {
    if matches!(src, Location::Archive { .. } | Location::Virtual { .. })
        || !dst_vfs.supports_append(dst)
    {
        return false;
    }
    let (Ok(source), Ok(target)) = (src_vfs.stat(src), dst_vfs.stat(dst)) else {
        return false;
    };
    matches!(
        (&source.kind, &target.kind),
        (EntryKind::File, EntryKind::File)
    ) && matches!((source.size, target.size), (Some(total), Some(have)) if 0 < have && have < total)
}

/// What a conditional answer ("if newer", "if smaller", "if larger") does
/// with one item that is there already.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Ruling {
    Replace,
    /// The item that is there stays; the new one is reported as skipped.
    Keep,
    /// A folder onto a folder: merged, the rule decides for what is inside.
    Merge,
}

/// The ruling for a source a copy or move job names itself (what is inside its
/// folders is ruled by [`ruling_inside`]). The folders themselves are never
/// compared: a folder is merged into a folder, and neither a folder nor what
/// is not one replaces the other.
pub(super) fn ruling(
    answer: &Answer,
    src_vfs: &dyn crate::Vfs,
    src: &Location,
    dst_vfs: &dyn crate::Vfs,
    dst: &Location,
    follow_symlinks: bool,
) -> Ruling {
    let (Ok(source), Ok(target)) = (src_vfs.stat(src), dst_vfs.stat(dst)) else {
        return if matches!(answer, Answer::OverwriteOlder | Answer::SkipSame) {
            Ruling::Keep
        } else {
            Ruling::Replace
        };
    };
    // A link to a folder is copied as a folder when links are followed, and
    // out of an archive.
    let folder = source.is_dir()
        || (source.is_dir_like() && (follow_symlinks || matches!(src, Location::Archive { .. })));
    // A link to a folder at the destination is merged into, as "Overwrite"
    // does.
    if folder && target.is_dir_like() {
        Ruling::Merge
    } else if !folder
        && !target.is_dir()
        && rule_allows(answer, &Compared::of(&source), &Compared::of(&target))
    {
        Ruling::Replace
    } else {
        Ruling::Keep
    }
}

/// The ruling for an entry inside a folder being merged: `kind` is what is
/// copied (a link that is followed counts as what it leads to). Links and
/// what is of another kind than what is there stay as they are.
pub(super) fn ruling_inside(
    answer: &Answer,
    kind: &EntryKind,
    source: &crate::Entry,
    target: &crate::Entry,
) -> Ruling {
    let folder = matches!(kind, EntryKind::Dir);
    if folder && target.is_dir_like() {
        Ruling::Merge
    } else if folder
        || matches!(kind, EntryKind::Symlink { .. })
        || target.is_dir()
        || target.is_link()
        || !rule_allows(answer, &Compared::of(source), &Compared::of(target))
    {
        Ruling::Keep
    } else {
        Ruling::Replace
    }
}

/// Whether the new file may replace the existing one under `answer`: always
/// for the plain answers; for "if newer", "if smaller" and "if larger" when the
/// rule holds. A file never replaces a folder under these. A file is not known to
/// be newer when either time is unknown; an unknown size does not stop the
/// replacement.
pub(super) fn replaces(
    answer: &Answer,
    src_vfs: &dyn crate::Vfs,
    src: &Location,
    dst_vfs: &dyn crate::Vfs,
    dst: &Location,
) -> bool {
    if !matches!(
        answer,
        Answer::OverwriteOlder
            | Answer::OverwriteSmaller
            | Answer::OverwriteLarger
            | Answer::SkipSame
    ) {
        return true;
    }
    let (Ok(source), Ok(target)) = (src_vfs.stat(src), dst_vfs.stat(dst)) else {
        return !matches!(answer, Answer::OverwriteOlder | Answer::SkipSame);
    };
    (source.is_dir() || !target.is_dir())
        && rule_allows(answer, &Compared::of(&source), &Compared::of(&target))
}

/// What the rules of [`rule_allows`] look at.
pub(crate) struct Compared {
    pub(crate) is_dir: bool,
    pub(crate) size: Option<u64>,
    pub(crate) modified: Option<SystemTime>,
}

impl Compared {
    fn of(entry: &crate::Entry) -> Self {
        Self {
            is_dir: entry.is_dir(),
            size: entry.size,
            modified: entry.modified,
        }
    }
}

/// [`replaces`] for what is known of the new file and the existing one.
pub(crate) fn rule_allows(answer: &Answer, new: &Compared, old: &Compared) -> bool {
    match answer {
        // It never replaces by itself: what differs is asked about.
        Answer::SkipSame => false,
        Answer::OverwriteOlder => match (new.modified, old.modified) {
            (Some(new), Some(old)) => new > old,
            _ => false,
        },
        Answer::OverwriteSmaller | Answer::OverwriteLarger if new.is_dir || old.is_dir => true,
        Answer::OverwriteSmaller | Answer::OverwriteLarger => match (new.size, old.size) {
            (Some(new), Some(old)) if matches!(answer, Answer::OverwriteSmaller) => old < new,
            (Some(new), Some(old)) => old > new,
            _ => true,
        },
        _ => true,
    }
}

/// `location` with the typed `name`, which must be free: "Rename" never writes
/// over another file.
pub(super) fn free_sibling(
    vfs: &dyn crate::Vfs,
    location: &Location,
    name: &str,
) -> Result<Location, VfsError> {
    let renamed = rename_sibling(location, name)?;
    if location_exists(vfs, &renamed)? {
        return Err(VfsError::Io {
            location: renamed.to_string(),
            source: std::io::Error::other(gettext("Renamed destination already exists")),
        });
    }
    Ok(renamed)
}

/// Renames the entry `existing` to `name` (empty: `name (2).ext`, the first
/// free one) in its folder, so that the new file can take its place; returns
/// the new location of the old entry. The entry is not touched when the new
/// name is taken.
///
/// # Errors
/// The name is invalid or taken, the policy refuses renaming there, or the
/// file system's error.
pub(super) fn rename_existing(
    dst_vfs: &dyn crate::Vfs,
    existing: &Location,
    name: &str,
) -> Result<Location, VfsError> {
    policy::check(
        FsOperation::Rename,
        &policy::OpContext::new().source(&dst_vfs.info(existing)),
    )
    .map_err(VfsError::Denied)?;
    let _released = crate::platform::folder_watch::release_locations([existing]);
    loop {
        let aside = if name.is_empty() {
            auto_rename_from(existing, dst_vfs, 2)?
        } else {
            free_sibling(dst_vfs, existing, name)?
        };
        match rename_to_free(dst_vfs, existing, &aside) {
            // Taken since it was found free: the next one.
            Err(error)
                if name.is_empty()
                    && error.is_already_exists()
                    && location_exists(dst_vfs, &aside)? => {}
            renamed => return renamed.map(|()| aside),
        }
    }
}

/// Renames `from` to `to`, which was free a moment ago; local files never over
/// something else.
pub(crate) fn rename_to_free(
    vfs: &dyn crate::Vfs,
    from: &Location,
    to: &Location,
) -> Result<(), VfsError> {
    match (from, to) {
        (Location::Local(_), Location::Local(_)) => vfs.rename_new(from, to),
        _ => vfs.rename(from, to),
    }
}

/// An entry renamed by [`rename_existing`] that goes back to its name when
/// this value is dropped before [`Self::keep`] (the new file could not be
/// written, or the job was cancelled): the old entry is never left under
/// another name.
pub(super) struct RenamedAside {
    vfs: std::sync::Arc<dyn crate::Vfs>,
    original: Location,
    pub(super) aside: Location,
    kept: bool,
}

impl RenamedAside {
    pub(super) fn new(
        vfs: std::sync::Arc<dyn crate::Vfs>,
        original: Location,
        aside: Location,
    ) -> Self {
        Self {
            vfs,
            original,
            aside,
            kept: false,
        }
    }

    /// The new file is in place: the old entry stays under its new name.
    pub(super) fn keep(&mut self) {
        self.kept = true;
    }

    /// [`Self::keep`] where the undo journal records nothing of it: what was
    /// at the old name counts as replaced.
    pub(super) fn keep_unrecorded(&mut self, ctx: &JobCtx) {
        ctx.replaced(&self.original);
        self.keep();
    }
}

impl Drop for RenamedAside {
    fn drop(&mut self) {
        if !self.kept
            && self
                .vfs
                .stat(&self.original)
                .is_err_and(|e| e.is_not_found())
        {
            let _ = rename_to_free(self.vfs.as_ref(), &self.aside, &self.original);
        }
    }
}

/// The outcome of [`resume_file`].
pub(super) enum Resumed {
    Done,
    /// The target is not the beginning of the source.
    NotPartial,
}

/// Continues the copy of the file `src` that stopped part-way and left `dst`:
/// keeps the bytes of `dst` and writes the rest of `src` after them, then sets
/// the times and permissions as a copy does. Before that the last bytes of
/// `dst` are compared with the same range of `src`; when they differ (or `dst`
/// is no file smaller than `src`) nothing is written and `NotPartial` says so.
/// With "Verify after copy" the whole file is read again and compared. A cancel
/// leaves the partial file for the next resume.
///
/// # Errors
/// The error of a file system, or of the verification.
pub(super) fn resume_file(
    src: &Location,
    dst: &Location,
    ctx: &JobCtx,
    options: &CopyOptions,
    src_vfs: &dyn crate::Vfs,
    to_fs: &CopyDest<'_>,
) -> Result<Resumed, VfsError> {
    let dst_vfs = to_fs.vfs();
    if !resumable(src_vfs, src, dst_vfs, dst) {
        return Ok(Resumed::NotPartial);
    }
    let source = src_vfs.stat(src)?;
    let target = dst_vfs.stat(dst)?;
    let (Some(total), Some(have)) = (source.size, target.size) else {
        return Ok(Resumed::NotPartial);
    };
    let mut input = src_vfs.open_read_with_cancel(src, &ctx.cancel)?;
    let tail = have.min(TAIL_BYTES);
    if !same_range(&mut *input, src, dst_vfs, dst, have - tail, tail)? {
        return Ok(Resumed::NotPartial);
    }
    input
        .seek(SeekFrom::Start(have))
        .map_err(|error| VfsError::from_io(&src.to_string(), error))?;
    let mut progress = ctx.progress();
    progress.current = Some(src.clone());
    progress.current_bytes_total = total;
    progress.current_bytes_done = have;
    progress.bytes_done = progress.bytes_done.saturating_add(have);
    ctx.set_progress(progress);
    let mut output = dst_vfs.open_append_with_cancel(dst, have, &ctx.cancel)?;
    let mut buffer = vec![0u8; options.buffer_size];
    loop {
        ctx.wait_if_paused();
        if ctx.cancel.is_cancelled() {
            let _ = output.flush();
            return Err(VfsError::Cancelled);
        }
        let count = input
            .read(&mut buffer)
            .map_err(|error| VfsError::from_io(&src.to_string(), error))?;
        if count == 0 {
            break;
        }
        output
            .write_all(&buffer[..count])
            .map_err(|error| VfsError::from_io(&dst.to_string(), error))?;
        let mut progress = ctx.progress();
        progress.bytes_done = progress.bytes_done.saturating_add(count as u64);
        progress.current_bytes_done = progress.current_bytes_done.saturating_add(count as u64);
        ctx.set_progress(progress);
    }
    let received = ctx.progress().current_bytes_done;
    arrived_whole(src, src_vfs, ctx, to_fs, Some(total), received)?;
    {
        let _phase = ctx.enter_phase(JobPhase::Finishing, dst);
        output.flush().map_err(|error| {
            if ctx.cancel.is_cancelled() {
                VfsError::Cancelled
            } else {
                VfsError::from_io(&dst.to_string(), error)
            }
        })?;
        drop(output);
    }
    if let (Some(from), Some(to)) = (local_path(ctx, src), local_path(ctx, dst)) {
        preserve_local_metadata(from, to, options)?;
    } else {
        keep_modified(dst_vfs, dst, source.modified, options)?;
        // The file was there and keeps its owner, who may be another one than
        // that of the source: `keep_mode` gives it no set-ID bits then.
        keep_mode(dst_vfs, dst, source.attrs.unix_mode, options)?;
    }
    if options.verify {
        let _phase = ctx.enter_phase(JobPhase::Verifying, dst);
        let same = hash_all(src_vfs, src, options)? == hash_all(dst_vfs, dst, options)?;
        if !same {
            return Err(VfsError::Io {
                location: dst.to_string(),
                source: std::io::Error::other(gettext("post-copy verification failed")),
            });
        }
    }
    Ok(Resumed::Done)
}

/// Whether `length` bytes of the open source from `start` equal the same range
/// of the file `dst`.
fn same_range(
    input: &mut (dyn crate::vfs::ReadSeek + Send),
    src: &Location,
    dst_vfs: &dyn crate::Vfs,
    dst: &Location,
    start: u64,
    length: u64,
) -> Result<bool, VfsError> {
    let Ok(length) = usize::try_from(length) else {
        return Ok(false);
    };
    let mut ours = vec![0u8; length];
    let mut target = dst_vfs.open_read(dst)?;
    target
        .seek(SeekFrom::Start(start))
        .and_then(|_| target.read_exact(&mut ours))
        .map_err(|error| VfsError::from_io(&dst.to_string(), error))?;
    let mut theirs = vec![0u8; length];
    input
        .seek(SeekFrom::Start(start))
        .and_then(|_| input.read_exact(&mut theirs))
        .map_err(|error| VfsError::from_io(&src.to_string(), error))?;
    Ok(ours == theirs)
}

fn hash_all(
    vfs: &dyn crate::Vfs,
    location: &Location,
    options: &CopyOptions,
) -> Result<[u8; 32], VfsError> {
    let mut reader = vfs.open_read(location)?;
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0u8; options.buffer_size];
    loop {
        let count = reader
            .read(&mut buffer)
            .map_err(|error| VfsError::from_io(&location.to_string(), error))?;
        if count == 0 {
            return Ok(*hasher.finalize().as_bytes());
        }
        hasher.update(&buffer[..count]);
    }
}

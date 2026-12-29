//! Packing and unpacking in an elevated session.
//!
//! The packers and unpackers read and write native paths (and some run external
//! tools such as 7-Zip), which work only on files lcmd's own process may use. In
//! an elevated session the local files are the elevation helper's
//! ([`crate::VfsRegistry::native_path`] is `None`), so these jobs stage the work
//! in a private folder of the user's:
//!
//! - **Unpack:** the archive file is read through the helper into the staging
//!   folder, unpacked there with the normal (checked) extraction, and the result
//!   is copied into the target by the copy engine, which copies through the
//!   helper ([`crate::Vfs::copy_file`] in the helper, asking about conflicts as a
//!   copy does).
//! - **Pack:** the sources are read through the helper into the staging folder
//!   (with their modes, times and links), packed there, and the archive (or its
//!   volumes) is copied to the output folder through the helper.
//!
//! The staging folder is in the user's temporary folder, owned by the user, and
//! removed with the job. It needs room for the data once more.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::extract::open_staged_folders;
use super::{copy_cancellable, io_error, make_symlink, set_metadata};
use crate::error::Refused;
use crate::i18n::{Fill, gettext};
use crate::jobs::FailureText;
use crate::jobs::{Answer, ConflictPolicy, JobCtx, Operation, Outcome};
use crate::ops::{Copy, CopyOptions, owner};
use crate::{EntryKind, Location, Vfs, VfsError};

/// A private folder for the staged files; removed when dropped.
#[derive(Debug)]
pub(super) struct Staging {
    dir: tempfile::TempDir,
}

impl Staging {
    pub(super) fn new() -> Result<Self, VfsError> {
        let dir = lcmd_vfs::temp::staging("lcmd-elevated-")
            .map_err(|error| io_error(&std::env::temp_dir(), error))?;
        Ok(Self { dir })
    }

    /// A folder `name` in the staging folder (created when missing).
    pub(super) fn folder(&self, name: &str) -> Result<PathBuf, VfsError> {
        let path = self.dir.path().join(name);
        fs::create_dir_all(&path).map_err(|error| io_error(&path, error))?;
        Ok(path)
    }
}

impl Drop for Staging {
    /// A copied folder may be closed to its owner; what is in it could not be
    /// removed then.
    fn drop(&mut self) {
        let _ = open_staged_folders(self.dir.path());
    }
}

/// Whether a job on these local paths has to stage its work: the session is
/// elevated, so lcmd's process cannot use them directly.
pub(super) fn needs_staging(ctx: &JobCtx, paths: &[&Path]) -> bool {
    paths
        .iter()
        .any(|path| ctx.registry.native_path(&Location::local(path)).is_none())
}

/// Why nothing more can be written to the temporary folder when it is full.
fn temporary_full() -> String {
    // Translators: {folder} is the folder for temporary files, such as /tmp.
    gettext(
        "The temporary folder {folder} is full: working as administrator needs room there for a copy of the files",
    )
    .fill(&[("folder", &std::env::temp_dir().display())])
}

/// `error` of a copy into the staging folder: that it is full is said so,
/// not as a failure of the file being copied.
fn staging_error(error: VfsError) -> VfsError {
    match error {
        VfsError::Io { location, source }
            if matches!(
                source.kind(),
                io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded
            ) =>
        {
            VfsError::Io {
                location,
                source: io::Error::new(source.kind(), Refused(temporary_full())),
            }
        }
        error => error,
    }
}

/// The message of a packer that failed to write into the staging folder.
pub(super) fn staging_failure(message: FailureText) -> FailureText {
    // ENOSPC and EDQUOT; on Windows ERROR_HANDLE_DISK_FULL and ERROR_DISK_FULL.
    let full: [i32; 2] = if cfg!(windows) { [39, 112] } else { [28, 122] };
    if full
        .iter()
        .any(|code| message.contains(&io::Error::from_raw_os_error(*code).to_string()))
    {
        temporary_full().into()
    } else {
        message
    }
}

/// Reads `src` (a file, link or folder tree) through `vfs` into the new native
/// path `dst`, keeping modes, modification times and links. Special files are
/// left out.
pub(super) fn download(
    vfs: &dyn Vfs,
    src: &Location,
    dst: &Path,
    ctx: &JobCtx,
) -> Result<(), VfsError> {
    download_entry(vfs, src, dst, ctx).map_err(staging_error)
}

fn download_entry(vfs: &dyn Vfs, src: &Location, dst: &Path, ctx: &JobCtx) -> Result<(), VfsError> {
    if ctx.cancel.is_cancelled() {
        return Err(VfsError::Cancelled);
    }
    ctx.wait_if_paused();
    let entry = vfs.stat_with_cancel(src, &ctx.cancel)?;
    let mode = entry.attrs.unix_mode.unwrap_or(match entry.kind {
        EntryKind::Dir => 0o755,
        _ => 0o644,
    });
    match &entry.kind {
        EntryKind::Dir => {
            fs::create_dir(dst).map_err(|error| io_error(dst, error))?;
            let mut children = Vec::new();
            vfs.read_dir(src, &ctx.cancel, &mut |entries| {
                children.extend(
                    entries
                        .into_iter()
                        .map(|entry| (entry.name, entry.location)),
                );
            })?;
            for (name, location) in children {
                // A name is one component (the helper lists a real folder); refuse
                // anything else rather than write outside the staging folder.
                if !super::super::is_single_component(&name) {
                    return Err(VfsError::Unsupported);
                }
                download_entry(vfs, &location, &dst.join(&name), ctx)?;
            }
            set_metadata(dst, mode, entry.modified)
        }
        EntryKind::Symlink { target, .. } => {
            make_symlink(Path::new(target), dst).map_err(|error| io_error(dst, error))
        }
        EntryKind::File => {
            let mut input = vfs.open_read_with_cancel(src, &ctx.cancel)?;
            let mut output = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(dst)
                .map_err(|error| io_error(dst, error))?;
            copy_cancellable(&mut input, &mut output, dst, ctx)?;
            drop(output);
            set_metadata(dst, mode, entry.modified)
        }
        EntryKind::Special => Ok(()),
    }
}

/// Creates the folder `folder` and its missing parents (an archive's own
/// folder may be below a destination that does not exist yet).
pub(super) fn create_missing(
    ctx: &JobCtx,
    vfs: &dyn Vfs,
    folder: &Location,
) -> Result<(), VfsError> {
    if let Some(owners) = ctx.owners_at(folder) {
        return owners.make_missing(ctx, folder);
    }
    match vfs.stat(folder) {
        Ok(_) => Ok(()),
        Err(VfsError::NotFound(_)) => {
            if let Location::Local(path) = folder
                && let Some(parent) = path.parent()
            {
                create_missing(ctx, vfs, &Location::local(parent))?;
            }
            vfs.create_dir(folder)
        }
        Err(error) => Err(error),
    }
}

/// Copies the entries of the native folder `folder` into `target` through the
/// copy engine (in an elevated session: by the helper), with `policy` for
/// existing names, keeping modes and times. An answer given "to all" holds for
/// the other archives of the batch too, as in an ordinary unpack. The job's
/// progress starts again for this phase.
pub(super) fn upload(
    folder: &Path,
    target: &Path,
    policy: ConflictPolicy,
    ctx: &mut JobCtx,
) -> Outcome {
    let mut sources = Vec::new();
    match fs::read_dir(folder) {
        Ok(entries) => {
            for entry in entries {
                match entry {
                    Ok(entry) => sources.push(entry.path()),
                    Err(error) => {
                        return Outcome::Failed(FailureText::of(&io_error(folder, error)));
                    }
                }
            }
        }
        Err(error) => return Outcome::Failed(FailureText::of(&io_error(folder, error))),
    }
    if sources.is_empty() {
        return Outcome::Ok;
    }
    sources.sort();
    let sources: Vec<Location> = sources.into_iter().map(Location::Local).collect();
    let target = Location::local(target);
    let vfs = ctx.registry.resolve(&target);
    // An unpack decided about the owner in its plan; a packed archive is new.
    owner::leave(ctx);
    if let Err(error) = create_missing(ctx, vfs.as_ref(), &target) {
        return Outcome::Failed(FailureText::of(&error));
    }
    let options = CopyOptions {
        conflict_policy: policy,
        preserve_permissions: true,
        preserve_times: true,
        ..CopyOptions::default()
    };
    let mut copy = Copy::with_options(sources, target, options);
    if policy == ConflictPolicy::Ask
        && let Some(answer) = ctx.batch_conflict()
    {
        copy.answer_all_with(answer);
    }
    // A name typed in is for one entry only.
    let share = |copy: &Copy, ctx: &JobCtx| {
        if let Some(answer) = copy.answer_to_all().filter(|answer| {
            !matches!(answer, Answer::Rename(name) | Answer::RenameExisting(name) if !name.is_empty())
        }) {
            ctx.remember_batch_conflict(&answer);
        }
    };
    let mut progress = ctx.progress();
    progress.bytes_done = 0;
    progress.files_done = 0;
    progress.current_bytes_done = 0;
    ctx.set_progress(progress);
    match copy.plan(ctx) {
        Ok(plan) => {
            // This second part of the job counts from the start.
            let mut progress = ctx.progress();
            progress.files_total = plan.files;
            progress.bytes_total = plan.bytes;
            ctx.set_progress(progress);
            share(&copy, ctx);
            let outcome = copy.run(ctx);
            share(&copy, ctx);
            outcome
        }
        Err(VfsError::Cancelled) => Outcome::Cancelled,
        Err(error) => Outcome::Failed(FailureText::of(&error)),
    }
}

/// The outcome of a staged job: the outcome of its staged part, then of copying
/// the result in place (`skipped` are the entries the first part skipped).
pub(super) fn combine(first: Outcome, second: Outcome) -> Outcome {
    match (first, second) {
        (
            Outcome::Partial {
                errors,
                skipped,
                links,
            },
            Outcome::Partial {
                errors: more_errors,
                skipped: more_skipped,
                links: more_links,
            },
        ) => Outcome::Partial {
            errors: errors.into_iter().chain(more_errors).collect(),
            skipped: skipped.into_iter().chain(more_skipped).collect(),
            links,
        }
        .with_links(more_links),
        (first @ Outcome::Partial { .. }, Outcome::Ok) => first,
        (_, second) => second,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_temporary_folder_is_named_as_such() {
        let full = io::Error::from_raw_os_error(if cfg!(windows) { 112 } else { 28 });
        let message = io_error(Path::new("/srv/file"), full).to_string();
        let named = staging_failure(message.into());
        assert!(named.contains("temporary folder"), "{named}");
        let error = staging_error(io_error(
            Path::new("/srv/file"),
            io::Error::from(io::ErrorKind::StorageFull),
        ));
        assert!(error.to_string().contains("temporary folder"), "{error}");
        let other = "permission denied".to_owned();
        assert_eq!(staging_failure(other.clone().into()), other);
    }
}

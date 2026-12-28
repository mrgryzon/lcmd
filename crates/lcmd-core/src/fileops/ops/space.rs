//! What a copy or move checks before it starts writing: whether the destination
//! has room for it, and whether it can store the files at all (FAT stops at
//! 4 GiB per file). Both are asked about rather than refused: the sizes are
//! approximate (files that will be overwritten, block sizes, compression), and
//! the user may know better or want the rest of the files copied.

use std::fs;

use super::CopyOptions;
use super::transfer::{concerns_entry_only, unless_unreadable};
use crate::jobs::JobCtx;
use crate::platform::FreeSpace;
use crate::policy;
use crate::{Location, VfsError};

/// How many of the files that are too large the question names.
pub(crate) const NAMED_FILES: usize = 5;

/// What a job is going to write to the destination.
#[derive(Debug, Default)]
pub(super) struct Incoming {
    /// Bytes of all the files, those too large included.
    pub bytes: u64,
    /// Files above the size limit of the destination: the first few, how many,
    /// and their bytes.
    large: Vec<Location>,
    large_count: usize,
    large_bytes: u64,
}

impl Incoming {
    /// The incoming data when the byte total is known already (the job's plan);
    /// the files above the destination's limit are added by [`Self::find_large`].
    pub(super) fn of_bytes(bytes: u64) -> Self {
        Self {
            bytes,
            ..Self::default()
        }
    }

    /// Adds a file of `size` bytes; `limit` is the largest size the destination
    /// stores. `count_bytes` is false when the total is known already.
    pub(super) fn file(
        &mut self,
        location: &Location,
        size: u64,
        limit: Option<u64>,
        count_bytes: bool,
    ) {
        if count_bytes {
            self.bytes = self.bytes.saturating_add(size);
        }
        if limit.is_some_and(|max| size > max) {
            self.large_count += 1;
            self.large_bytes = self.large_bytes.saturating_add(size);
            if self.large.len() < NAMED_FILES {
                self.large.push(location.clone());
            }
        }
    }

    /// Adds `src` (a file, or everything in a folder) to the total.
    pub(super) fn add_tree(
        &mut self,
        ctx: &JobCtx,
        src: &Location,
        limit: Option<u64>,
    ) -> Result<(), VfsError> {
        self.walk(ctx, src, limit, true)
    }

    /// Notes the files in `src` that are above `limit` (the bytes are known).
    pub(super) fn find_large(
        &mut self,
        ctx: &JobCtx,
        src: &Location,
        limit: u64,
    ) -> Result<(), VfsError> {
        self.walk(ctx, src, Some(limit), false)
    }

    fn walk(
        &mut self,
        ctx: &JobCtx,
        src: &Location,
        limit: Option<u64>,
        count_bytes: bool,
    ) -> Result<(), VfsError> {
        let vfs = ctx.registry.resolve(src);
        let found = ctx.with_archive_password(|| {
            let mut found = Self::default();
            let first = vfs.stat(src)?;
            if !first.is_dir() {
                found.file(src, first.size.unwrap_or(0), limit, count_bytes);
                return Ok(found);
            }
            let mut pending = vec![src.clone()];
            while let Some(folder) = pending.pop() {
                if ctx.cancel.is_cancelled() {
                    return Err(VfsError::Cancelled);
                }
                let listed = vfs.read_dir(&folder, &ctx.cancel, &mut |entries| {
                    for entry in entries {
                        if entry.is_dir() {
                            pending.push(entry.location.clone());
                        } else {
                            found.file(
                                &entry.location,
                                entry.size.unwrap_or(0),
                                limit,
                                count_bytes,
                            );
                        }
                    }
                });
                // What cannot be listed is asked about by the run.
                if folder == *src {
                    unless_unreadable(listed, src, vfs.as_ref())?;
                } else if let Err(error) = listed
                    && !concerns_entry_only(&error, &folder, src, true, vfs.as_ref())
                {
                    return Err(error);
                }
            }
            Ok(found)
        })?;
        self.bytes = self.bytes.saturating_add(found.bytes);
        self.large_count += found.large_count;
        self.large_bytes = self.large_bytes.saturating_add(found.large_bytes);
        let room = NAMED_FILES.saturating_sub(self.large.len());
        self.large.extend(found.large.into_iter().take(room));
        Ok(())
    }

    /// The bytes that are still written when the files that are too large are left out.
    fn writable_bytes(&self) -> u64 {
        self.bytes.saturating_sub(self.large_bytes)
    }
}

/// The largest file the destination `target` stores (`None`: no limit).
pub(super) fn size_limit(ctx: &JobCtx, target: &Location) -> Option<u64> {
    ctx.registry.info(target).traits.max_file_size
}

/// Whether moving `src` to `dst` writes the data anew (another device, or
/// unknown) instead of renaming it; a move within one file system needs no room.
pub(super) fn crosses_devices(src: &Location, dst: &Location) -> bool {
    #[cfg(unix)]
    if let (Location::Local(from), Location::Local(to)) = (src, dst) {
        use std::os::unix::fs::MetadataExt;
        let nearest = to
            .ancestors()
            .skip(1)
            .find_map(|folder| fs::symlink_metadata(folder).ok());
        if let (Ok(from), Some(to)) = (fs::symlink_metadata(from), nearest) {
            return from.dev() != to.dev();
        }
    }
    #[cfg(windows)]
    if let (Location::Local(from), Location::Local(to)) = (src, dst) {
        let nearest = to
            .ancestors()
            .skip(1)
            .find(|folder| fs::symlink_metadata(folder).is_ok());
        if let (Some(from), Some(to)) = (volume_serial(from), nearest.and_then(volume_serial)) {
            return from != to;
        }
    }
    let _ = (src, dst);
    true
}

/// The serial number of the volume that holds `path` itself (not what a
/// symbolic link there points to): equal for paths on one volume.
#[cfg(windows)]
pub(super) fn volume_serial(path: &std::path::Path) -> Option<u64> {
    let metadata = fs::symlink_metadata(path).ok()?;
    crate::file_id::FileId::of(path, &metadata)
        .ok()
        .map(crate::file_id::FileId::device)
}

/// The free space of the volume that will hold `target`; `None` when unknown.
fn free_space(ctx: &JobCtx, target: &Location) -> Option<FreeSpace> {
    let location = match target {
        // The folder may not exist yet: its nearest existing parent decides.
        Location::Local(path) => Location::local(
            path.ancestors()
                .find(|folder| fs::symlink_metadata(folder).is_ok())?,
        ),
        Location::Remote { .. } => target.clone(),
        Location::Archive { .. } | Location::Virtual { .. } => return None,
    };
    // Free space that cannot be read, or that is reported as a size of zero
    // (many network places and cloud storage), is not checked.
    ctx.platform
        .free_space(&location)
        .ok()
        .filter(|space| space.total > 0)
}

/// Asks, before `incoming` is written to `target`, about what cannot work: files
/// the destination cannot store (answer Skip leaves them out for the rest of
/// the job, through `options.skip_too_large`), then too little free space
/// (answer Retry goes on). Cancelling cancels the job. `moving` only changes
/// the wording of the questions.
pub(super) fn confirm_room(
    ctx: &JobCtx,
    target: &Location,
    options: &CopyOptions,
    incoming: &Incoming,
    moving: bool,
) -> Result<(), VfsError> {
    if incoming.large_count > 0 {
        let info = ctx.registry.info(target);
        let reason = info
            .traits
            .max_file_size
            .and_then(|max| policy::check_file_size(max.saturating_add(1), &info).err())
            .map(|denial| denial.reason)
            .unwrap_or_default();
        if !ctx.ask_files_too_large(
            target.clone(),
            incoming.large.clone(),
            incoming.large_count,
            reason,
            moving,
        ) {
            return Err(cancelled(ctx));
        }
        options
            .skip_too_large
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
    let needed = incoming.writable_bytes();
    if needed > 0
        && let Some(space) = free_space(ctx, target)
        && space.available < needed
        && !ctx.ask_not_enough_space(target.clone(), needed, space.available, moving)
    {
        return Err(cancelled(ctx));
    }
    Ok(())
}

fn cancelled(ctx: &JobCtx) -> VfsError {
    ctx.cancel.cancel();
    VfsError::Cancelled
}

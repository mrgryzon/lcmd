//! Symbolic links while copying and moving: copied as links (the default), or
//! replaced by what they point to ("Copy what symbolic links point to", and
//! the answer to the question about destinations that hold no links).
//!
//! Following a link to a folder must end: a link to a folder that holds it (or
//! any folder above it) is a loop and is skipped with an error. A link whose
//! target does not exist is reported like a read error.

use std::fs;
use std::path::PathBuf;

use super::CopyOptions;
use super::locations::link_path;
use super::transfer::{CopyDest, concerns_entry_only};
use crate::i18n::{Fill, gettext};
use crate::jobs::{ItemErrors, JobCtx, LinkAction};
use crate::{Entry, EntryKind, Location, VfsCaps, VfsError};

/// Links to folders followed from a backend without native paths (so their
/// loops cannot be recognised by the folders they lead to) stop at this
/// nesting depth.
pub(super) const MAX_REMOTE_DEPTH: usize = 128;

/// What to do with a symbolic link that is being copied.
pub(super) enum LinkPlan {
    /// Create a link at the destination.
    AsLink,
    /// Copy what the link points to. `resolved` is where that is when the
    /// source has native paths (the link's target, fully resolved); `kind` is
    /// `Dir` or `File`.
    Follow {
        resolved: Option<Location>,
        kind: EntryKind,
    },
    /// Nothing to copy: the link was skipped (and reported where needed).
    Skipped,
}

/// Whether the destination can hold the link `src`: a link is recreated only
/// between local places, the trash being one, and only where the target file
/// system has links (not FAT or exFAT).
fn can_store_link(src: &Location, dst: &Location, to_fs: &CopyDest<'_>) -> bool {
    (matches!(src, Location::Local(_)) || crate::trash::is_trash(src))
        && matches!(dst, Location::Local(_))
        && to_fs.info().allows(VfsCaps::SYMLINK)
}

/// Decides what the copy does with the link `src` (`entry` is its own entry,
/// not its target's), asking once per job when the destination holds no links.
pub(super) fn plan_link(
    src: &Location,
    dst: &Location,
    entry: &Entry,
    ctx: &JobCtx,
    options: &CopyOptions,
    to_fs: &CopyDest<'_>,
) -> Result<LinkPlan, VfsError> {
    if !options.follow_symlinks {
        if can_store_link(src, dst, to_fs) {
            return Ok(LinkPlan::AsLink);
        }
        match ctx.resolve_links(src.clone()) {
            LinkAction::CopyTargets => {}
            LinkAction::Skip => {
                to_fs.record_skipped(
                    src,
                    gettext("not copied: the destination cannot hold symbolic links"),
                );
                return Ok(LinkPlan::Skipped);
            }
            LinkAction::Abort => {
                ctx.cancel.cancel();
                return Err(VfsError::Cancelled);
            }
        }
    }
    let mut item_errors = ItemErrors::default();
    let (resolved, kind) = loop {
        match target_of(src, entry, ctx) {
            Ok(target) => break target,
            Err(message) => {
                if !to_fs.ask_unreadable(ctx, src, &message, &mut item_errors)? {
                    return Ok(LinkPlan::Skipped);
                }
            }
        }
    };
    if matches!(kind, EntryKind::Dir) && leads_into_open_folder(ctx, resolved.as_ref(), to_fs) {
        to_fs.record_skipped(src, loop_message());
        return Ok(LinkPlan::Skipped);
    }
    Ok(LinkPlan::Follow { resolved, kind })
}

/// Why a link that leads to a folder holding it is left out.
pub(super) fn loop_message() -> String {
    gettext("not copied: the symbolic link leads to a folder that contains it (a loop)")
}

/// What the link `src` leads to: its fully resolved location (for local
/// sources) and whether that is a file or a folder; the error is the reason
/// it cannot be read (a dangling link, a loop of links, a device).
fn target_of(
    src: &Location,
    entry: &Entry,
    ctx: &JobCtx,
) -> Result<(Option<Location>, EntryKind), String> {
    let EntryKind::Symlink {
        target,
        broken,
        to_dir,
    } = &entry.kind
    else {
        return Ok((None, entry.kind.clone()));
    };
    let Some(path) = link_path(ctx, src) else {
        if *broken {
            return Err(dangling(src, &target.to_string_lossy()));
        }
        let kind = if *to_dir {
            EntryKind::Dir
        } else {
            EntryKind::File
        };
        return Ok((None, kind));
    };
    let read_error = |error: std::io::Error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            dangling(src, &target.to_string_lossy())
        } else {
            VfsError::from_io(src, error).to_string()
        }
    };
    let metadata = fs::metadata(&path).map_err(read_error)?;
    let kind = if metadata.is_dir() {
        EntryKind::Dir
    } else if metadata.is_file() {
        EntryKind::File
    } else {
        // Translators: {link} is the path of a symbolic link.
        return Err(gettext(
            "the symbolic link {link} leads to something that is neither a file nor a folder",
        )
        .fill(&[("link", &src.to_string())]));
    };
    let resolved = fs::canonicalize(&path).map_err(read_error)?;
    Ok((Some(Location::Local(resolved)), kind))
}

fn dangling(src: &Location, target: &str) -> String {
    // Translators: {link} is the path of a symbolic link, {target} where it points.
    gettext("the symbolic link {link} points to “{target}”, which does not exist")
        .fill(&[("link", &src.to_string()), ("target", &target)])
}

/// Whether the folder a link leads to is, or holds, a folder the copy is
/// inside of (so copying it would copy the link again, forever).
fn leads_into_open_folder(ctx: &JobCtx, resolved: Option<&Location>, to_fs: &CopyDest<'_>) -> bool {
    let open = to_fs.open_folders();
    let Some(Location::Local(target)) = resolved else {
        // Without native paths the target cannot be compared: stop at a depth.
        return open.len() >= MAX_REMOTE_DEPTH;
    };
    open.iter().any(|folder| {
        link_path(ctx, folder)
            .and_then(|path| fs::canonicalize(path).ok())
            .is_some_and(|folder| folder.starts_with(target))
    })
}

/// The folder a link at `src` leads to, resolved, when it leads to one.
pub(super) fn linked_folder(ctx: &JobCtx, src: &Location, entry: &Entry) -> Option<Location> {
    if !matches!(
        entry.kind,
        EntryKind::Symlink {
            to_dir: true,
            broken: false,
            ..
        }
    ) {
        return None;
    }
    let path = link_path(ctx, src)?;
    fs::canonicalize(path).ok().map(Location::Local)
}

/// The number of entries and bytes of `src` (an entry's own entry) as a copy
/// that follows links will copy them, for the plan of a job: links count as
/// what they point to, and a link to a folder that holds it is not entered.
/// A folder counts its contents only (the caller counts the folder itself).
pub(super) fn scan_following(
    ctx: &JobCtx,
    vfs: &dyn crate::Vfs,
    src: &Location,
    entry: &Entry,
) -> Result<(u64, u64), VfsError> {
    let mut open = Vec::new();
    match &entry.kind {
        EntryKind::Dir => scan_folder(ctx, vfs, src, &mut open),
        EntryKind::Symlink { .. } => {
            let Some(path) = link_path(ctx, src) else {
                return Ok((1, entry.size.unwrap_or(0)));
            };
            match fs::metadata(path) {
                Ok(metadata) if metadata.is_dir() => scan_folder(ctx, vfs, src, &mut open),
                Ok(metadata) => Ok((1, metadata.len())),
                Err(_) => Ok((1, 0)),
            }
        }
        _ => Ok((1, entry.size.unwrap_or(0))),
    }
}

fn scan_folder(
    ctx: &JobCtx,
    vfs: &dyn crate::Vfs,
    folder: &Location,
    open: &mut Vec<PathBuf>,
) -> Result<(u64, u64), VfsError> {
    let canonical = link_path(ctx, folder).and_then(|path| fs::canonicalize(path).ok());
    let depth = open.len();
    if let Some(canonical) = canonical {
        open.push(canonical);
    } else if depth >= MAX_REMOTE_DEPTH {
        return Ok((0, 0));
    } else {
        // Keeps the depth count of backends without native paths.
        open.push(PathBuf::new());
    }
    let mut files = 0u64;
    let mut bytes = 0u64;
    let mut failure = None;
    let result = vfs.read_dir(folder, &ctx.cancel, &mut |entries| {
        if failure.is_some() {
            return;
        }
        for entry in entries {
            let counted = match &entry.kind {
                EntryKind::Dir => Some(true),
                EntryKind::Symlink {
                    to_dir: true,
                    broken: false,
                    ..
                } => linked_folder(ctx, &entry.location, &entry)
                    .map(|target| {
                        let Location::Local(target) = target else {
                            return false;
                        };
                        !open.iter().any(|folder| folder.starts_with(&target))
                    })
                    .or(Some(false)),
                _ => None,
            };
            match counted {
                Some(true) => {
                    files = files.saturating_add(1);
                    match scan_folder(ctx, vfs, &entry.location, open) {
                        Ok((child_files, child_bytes)) => {
                            files = files.saturating_add(child_files);
                            bytes = bytes.saturating_add(child_bytes);
                        }
                        // The run asks about it.
                        Err(error)
                            if concerns_entry_only(&error, &entry.location, folder, true, vfs) => {}
                        Err(error) => {
                            failure = Some(error);
                            return;
                        }
                    }
                }
                Some(false) => files = files.saturating_add(1),
                None => {
                    files = files.saturating_add(1);
                    bytes = bytes.saturating_add(linked_size(ctx, &entry));
                }
            }
        }
    });
    open.pop();
    result?;
    if let Some(error) = failure {
        return Err(error);
    }
    Ok((files, bytes))
}

/// The size of a file, or of what a link to a file points to.
pub(super) fn linked_size(ctx: &JobCtx, entry: &Entry) -> u64 {
    if entry.is_link()
        && let Some(path) = link_path(ctx, &entry.location)
    {
        return fs::metadata(path).map_or(0, |metadata| metadata.len());
    }
    entry.size.unwrap_or(0)
}

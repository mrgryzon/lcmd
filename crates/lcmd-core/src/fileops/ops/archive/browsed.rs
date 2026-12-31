//! Unpacking and testing CD images (CUE sheets with their track files, raw CD
//! images), e-mail messages, archives a plugin reads, and 7z and RAR archives with names Windows does
//! not allow, through the archive browser: the job's
//! [`crate::vfs::ArchiveVfs`] lists and reads them exactly as the panel shows them
//! (data tracks as their files, audio tracks as WAV files), and the files are
//! extracted with
//! the same checks as ZIP and TAR (`shown_member`, `ensure_safe_parent`,
//! `symlink_target_safe`, `extracted_mode` through `set_metadata`,
//! `Conflicts::finish_folders` for folders, a member never larger than it was listed). Images are never written.
//!
//! A data track whose file system cannot be read is skipped when the whole
//! image is unpacked, and refused with the reason when selected or tested. A
//! folder a plugin cannot list fails the job.
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::jobs::{JobCtx, Plan};
use crate::location::ArchivePath;
use crate::property::{PropertyValue, keys};
use crate::vfs::archive::ArchivePass;
use crate::vfs::{ArchiveVfs, Vfs};
use crate::{Entry, EntryKind, Location, VfsError};

use super::conflicts::Member;
use super::disc::create_links;
use super::extract::{ensure_safe_parent, write_extracted};
use super::left_out::link_target;
use super::{
    COPY_BUFFER, Conflicts, Earlier, MAX_ARCHIVE_ENTRIES, PendingLink, Stored, invalid, io_error,
    plain_member, selected_member, selected_path, shown_member,
};

/// What an entry of the image is.
enum ItemKind {
    Dir,
    File,
    Link(PathBuf),
}

/// One checked entry of the image.
struct Item {
    member: PathBuf,
    location: Location,
    kind: ItemKind,
    size: u64,
    modified: Option<SystemTime>,
    mode: Option<u32>,
    /// The name stored in the archive, when it is not the one shown.
    stored: Option<String>,
}

/// Every entry of the image, and the folders that could not be listed with the
/// reason.
struct Listing {
    /// A plugin reads the archive.
    plugin: bool,
    items: Vec<Item>,
    unreadable: Vec<(PathBuf, VfsError)>,
}

fn at(container: &Location, inner: &Path) -> Location {
    Location::Archive {
        container: Box::new(container.clone()),
        inner: ArchivePath(inner.to_path_buf()),
    }
}

fn item(container: &Location, member: PathBuf, entry: &Entry) -> Item {
    let mode = match entry.property(keys::UNIX_MODE) {
        Some(PropertyValue::Mode(mode)) => Some(mode),
        _ => None,
    };
    let kind = match &entry.kind {
        EntryKind::Dir => ItemKind::Dir,
        EntryKind::Symlink { target, .. } => ItemKind::Link(PathBuf::from(target)),
        _ => ItemKind::File,
    };
    Item {
        location: at(container, &member),
        member,
        kind,
        size: entry.size.unwrap_or(0),
        modified: entry.modified,
        mode,
        stored: entry
            .property(crate::vfs::archive::keys::STORED_NAME)
            .and_then(|value| value.as_text().map(str::to_owned)),
    }
}

/// Lists the image at `path` through `vfs`, checking every name as extraction
/// does. Folders that cannot be listed (a damaged or unsupported file system)
/// are returned in [`Listing::unreadable`]; other errors fail.
fn list(vfs: &ArchiveVfs, path: &Path, ctx: &JobCtx) -> Result<Listing, VfsError> {
    let container = Location::local(path);
    let plugin = vfs.is_plugin_archive(&container, &ctx.cancel)?;
    let mut listing = Listing {
        plugin,
        items: Vec::new(),
        unreadable: Vec::new(),
    };
    let mut folders = vec![PathBuf::new()];
    while let Some(folder) = folders.pop() {
        if ctx.cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        let mut entries = Vec::new();
        let result = ctx.with_archive_password(|| {
            entries.clear();
            vfs.read_dir(&at(&container, &folder), &ctx.cancel, &mut |batch| {
                entries.extend(batch);
            })
        });
        match result {
            Ok(()) => {}
            Err(error @ VfsError::InvalidArchive { .. })
                if !plugin && !folder.as_os_str().is_empty() =>
            {
                listing.unreadable.push((folder, error));
                continue;
            }
            Err(error) => return Err(error),
        }
        for entry in entries {
            if listing.items.len() >= MAX_ARCHIVE_ENTRIES {
                return Err(invalid(path, "archive entry limit exceeded"));
            }
            let member = folder.join(&entry.name);
            let member = if plugin {
                // The index made the name; it need not be text.
                plain_member(&member, path)?;
                member
            } else {
                shown_member(&member, path)?
            };
            let item = item(&container, member, &entry);
            match &item.kind {
                ItemKind::Dir => folders.push(item.member.clone()),
                ItemKind::Link(_) | ItemKind::File => {}
            }
            listing.items.push(item);
        }
    }
    listing.items.sort_by(|a, b| a.member.cmp(&b.member));
    Ok(listing)
}

/// The listing of the image at `path` for an unpack of `selected`: a selected
/// path inside a folder that cannot be listed fails with the reason, as does
/// one that does not exist.
fn listing_for(
    vfs: &ArchiveVfs,
    path: &Path,
    selected: Option<&[PathBuf]>,
    ctx: &JobCtx,
) -> Result<Listing, VfsError> {
    let mut listing = list(vfs, path, ctx)?;
    if let Some(selected) = selected {
        for selected in selected {
            let selected = if listing.plugin {
                selected_member(selected, path)?
            } else {
                shown_member(selected, path)?
            };
            if let Some(index) = listing.unreadable.iter().position(|(folder, _)| {
                selected.starts_with(folder) || folder.starts_with(&selected)
            }) {
                return Err(listing.unreadable.swap_remove(index).1);
            }
            if !listing
                .items
                .iter()
                .any(|item| item.member == selected || item.member.starts_with(&selected))
            {
                return Err(invalid(path, "selected archive member was not found"));
            }
        }
    }
    Ok(listing)
}

/// Prepares for reading `files` of the archive at `path` in one pass, where its
/// format needs that, and puts them in the order of the archive then.
fn start_pass(
    vfs: &ArchiveVfs,
    path: &Path,
    files: &mut [&Item],
    ctx: &JobCtx,
) -> Option<ArchivePass> {
    let members = files.iter().map(|item| item.member.as_path());
    let pass = vfs.start_pass(&Location::local(path), members, &ctx.cancel)?;
    files.sort_by_key(|item| pass.place(&item.member));
    Some(pass)
}

/// The files and bytes an unpack of the image at `path` writes.
pub(super) fn plan(
    path: &Path,
    selected: Option<&[PathBuf]>,
    ctx: &JobCtx,
) -> Result<Plan, VfsError> {
    let vfs = ctx.registry.archives();
    let mut plan = Plan::default();
    for item in listing_for(&vfs, path, selected, ctx)?.items {
        if selected_path(selected, &item.member) && matches!(item.kind, ItemKind::File) {
            plan.files += 1;
            plan.bytes = plan.bytes.saturating_add(item.size);
        }
    }
    Ok(plan)
}

/// Extracts the image at `path` (or the `selected` members) into `root`.
/// Returns the files and bytes written.
pub(super) fn extract(
    path: &Path,
    root: &Path,
    selected: Option<&[PathBuf]>,
    conflicts: &mut Conflicts,
    ctx: &JobCtx,
    skipped: &mut Vec<Location>,
) -> Result<(u64, u64), VfsError> {
    let vfs = ctx.registry.archives();
    let listing = listing_for(&vfs, path, selected, ctx)?;
    let wanted: Vec<&Item> = listing
        .items
        .iter()
        .filter(|item| selected_path(selected, &item.member))
        .collect();
    ctx.set_progress(crate::JobProgress {
        files_total: wanted
            .iter()
            .filter(|item| !matches!(item.kind, ItemKind::Dir))
            .count() as u64,
        bytes_total: wanted.iter().map(|item| item.size).sum(),
        current: Some(Location::local(path)),
        ..crate::JobProgress::default()
    });
    fs::create_dir_all(root).map_err(|error| io_error(root, error))?;
    let mut links = Vec::new();
    let mut progress = (0_u64, 0_u64);
    let (mut files, others): (Vec<&Item>, Vec<&Item>) = wanted
        .into_iter()
        .partition(|item| matches!(item.kind, ItemKind::File));
    let _pass = start_pass(&vfs, path, &mut files, ctx);
    for item in others.into_iter().chain(files) {
        if ctx.cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        ctx.wait_if_paused();
        let Some(destination) = conflicts.place(root, &item.member, path, ctx, skipped)? else {
            continue;
        };
        // What was stored is shown as text; a name that is not text is the
        // stored one as it is.
        if let (Some(stored), Some(_)) = (&item.stored, item.member.to_str()) {
            ctx.note_member_name(stored.as_bytes(), &item.member);
        }
        if !conflicts.parent(root, &destination)? {
            continue;
        }
        match &item.kind {
            ItemKind::Dir => {
                let stored = Stored {
                    mode: item.mode.unwrap_or(0o755),
                    times: item.modified.into(),
                };
                conflicts.directory(&destination, Some(stored))?;
            }
            ItemKind::File => {
                ensure_safe_parent(root, &destination)?;
                let Some(destination) = conflicts.destination(
                    &destination,
                    &Member {
                        archive: path,
                        path: &item.member,
                        size: Some(item.size),
                        modified: item.modified,
                    },
                    ctx,
                    skipped,
                )?
                else {
                    ctx.item_done();
                    continue;
                };
                let before = progress;
                let written = ctx.with_archive_password(|| {
                    progress = before;
                    let reader = vfs.open_read_with_cancel(&item.location, &ctx.cancel)?;
                    write_extracted(
                        reader,
                        item.size,
                        &destination,
                        path,
                        item.mode.unwrap_or(0o644),
                        item.modified,
                        conflicts.asks_below(),
                        ctx,
                        &mut progress,
                    )
                });
                conflicts.placed(&destination, written, ctx)?;
            }
            ItemKind::Link(target) => {
                match link_target(&item.member, target.as_os_str().as_encoded_bytes()) {
                    Ok(target) => links.push(PendingLink {
                        member: item.member.clone(),
                        target,
                        modified: item.modified,
                        earlier: Earlier::default(),
                    }),
                    Err(reason) => {
                        conflicts.links.add(&item.member, reason);
                    }
                }
            }
        }
    }
    create_links(root, path, links, conflicts, ctx, skipped, &mut progress)?;
    conflicts.finish_folders()?;
    Ok((progress.1, progress.0))
}

/// Reads every file of the image at `path` to its end; a data track whose
/// file system cannot be read fails the test.
pub(super) fn test(path: &Path, ctx: &JobCtx) -> Result<(), VfsError> {
    let vfs = ctx.registry.archives();
    let mut listing = list(&vfs, path, ctx)?;
    if let Some((_, error)) = listing.unreadable.pop() {
        return Err(error);
    }
    let mut files: Vec<&Item> = listing
        .items
        .iter()
        .filter(|item| matches!(item.kind, ItemKind::File))
        .collect();
    let _pass = start_pass(&vfs, path, &mut files, ctx);
    let files_total = files.len() as u64;
    let bytes_total = files.iter().map(|item| item.size).sum();
    let mut buffer = vec![0_u8; COPY_BUFFER];
    let (mut files_done, mut bytes_done) = (0_u64, 0_u64);
    for item in files {
        let before = bytes_done;
        ctx.with_archive_password(|| {
            bytes_done = before;
            let mut reader = vfs.open_read_with_cancel(&item.location, &ctx.cancel)?;
            loop {
                if ctx.cancel.is_cancelled() {
                    return Err(VfsError::Cancelled);
                }
                ctx.wait_if_paused();
                let count = reader
                    .read(&mut buffer)
                    .map_err(|error| io_error(path, error))?;
                if count == 0 {
                    return Ok(());
                }
                bytes_done = bytes_done.saturating_add(count as u64);
                ctx.set_progress(crate::JobProgress {
                    files_done,
                    files_total,
                    bytes_done,
                    bytes_total,
                    current: Some(Location::local(path)),
                    ..crate::JobProgress::default()
                });
            }
        })?;
        files_done += 1;
    }
    Ok(())
}

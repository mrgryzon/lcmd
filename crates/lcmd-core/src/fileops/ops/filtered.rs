use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self};
use std::path::{Path, PathBuf};
use std::time::Instant;

use super::blocked;
use super::conflict;
use super::durable::{self, Taken};
use super::follow;
use super::in_place::{self, InPlace};
use super::late::Destination;
use super::locations::{
    destination_name, link_path, local_path, location_is_within, percent_decode_segment,
    remote_child_location, split_uri_suffix,
};
use super::move_op::path_of;
use super::same::Sources;
use super::space;
use super::transfer::{
    CopyDest, concerns_entry_only, copy_location_recursive_with_vfs, existing_entry, is_file,
    location_exists, make_folder, metadata_summary_with_vfs, rename_sibling,
};
use super::{CopyOptions, FolderAttributes, not_kept, owner};
use crate::comments::CommentBatch;
use crate::fileops::fault::{self, Point};
use crate::i18n::gettext;
use crate::jobs::FailureText;
use crate::jobs::{
    Answer, ErrorAction, ItemErrors, JobCtx, JobError, JobPhase, LeftOutLinks, Outcome, Plan,
};
use crate::names::Placed;
use crate::vfs::DirectoryModel;
use crate::{CancelToken, EntryKind, Location, Mask, VfsError};

#[derive(Clone)]
pub(super) struct FilteredFile {
    src: Location,
    dst: Location,
    size: u64,
    src_vfs: std::sync::Arc<dyn crate::Vfs>,
    dst_vfs: std::sync::Arc<dyn crate::Vfs>,
    /// The entry is a symbolic link (it matched the mask by its own name).
    link: bool,
    /// Reached through this [`LinkedFolder`]: copied, never moved, because the
    /// source is what the link points to.
    via: Option<usize>,
}

/// A symbolic link to a folder that is copied as what it points to, as far as
/// a move has to know about it. Only links that are not themselves behind
/// another link: nothing behind a link is ever removed.
struct LinkedFolder {
    link: Location,
    dst: Location,
    src_vfs: std::sync::Arc<dyn crate::Vfs>,
    /// Something behind the link is not copied: a file the mask does not take,
    /// a folder without files, a loop.
    left_out: bool,
    /// The files behind the link that are not transferred yet.
    pending: usize,
}

/// What a masked copy or move takes.
#[derive(Default)]
struct Selection {
    files: Vec<FilteredFile>,
    links: Vec<LinkedFolder>,
    /// The folders that are walked, by where they go, with their sources.
    folders: HashMap<Location, (Location, FolderAttributes)>,
    /// What is left out with an error: links that lead into a folder holding
    /// them, and folders that cannot be listed.
    errors: Vec<JobError>,
}

/// `path` made absolute with `.` and `..` removed, without asking the file system.
pub(super) fn lexical_path(path: &Path) -> std::path::PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut result = std::path::PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::ParentDir => {
                result.pop();
            }
            std::path::Component::CurDir => {}
            other => result.push(other),
        }
    }
    result
}

pub(super) fn resolved_path(path: &Path) -> Result<std::path::PathBuf, VfsError> {
    let absolute =
        std::path::absolute(path).map_err(|error| VfsError::from_io(&path.display(), error))?;
    for ancestor in absolute.ancestors() {
        if let Ok(mut resolved) = fs::canonicalize(ancestor) {
            let suffix = absolute
                .strip_prefix(ancestor)
                .map_err(|_| VfsError::Unsupported)?;
            for component in suffix.components() {
                match component {
                    std::path::Component::Normal(name) => resolved.push(name),
                    std::path::Component::ParentDir => {
                        resolved.pop();
                    }
                    _ => {}
                }
            }
            return Ok(resolved);
        }
    }
    Err(VfsError::NotFound(path.display().to_string()))
}

/// Walks one source of a masked copy or move.
struct Collector<'a> {
    mask: &'a Mask,
    options: &'a CopyOptions,
    follow: bool,
    ctx: &'a JobCtx,
    src_vfs: std::sync::Arc<dyn crate::Vfs>,
    dst_vfs: std::sync::Arc<dyn crate::Vfs>,
    /// The folders being listed, outermost first, resolved where the backend
    /// has native paths (only when links are followed).
    open: Vec<PathBuf>,
    /// The index of the [`LinkedFolder`] the walk is behind.
    via: Option<usize>,
    /// Ask about a folder that cannot be listed: the run does, the plan
    /// (which walks the same way) passes over it.
    ask: bool,
}

impl Collector<'_> {
    fn collect(
        &mut self,
        src: &Location,
        dst: &Location,
        selection: &mut Selection,
    ) -> Result<(), VfsError> {
        if self.ctx.cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        self.ctx.wait_if_paused();
        let metadata = self.src_vfs.stat(src)?;
        // A link to a folder that is followed is a folder here: the mask
        // applies to what is inside, not to the name of the link. (Links of
        // archives have their own rules.)
        let folder_link = self.follow
            && !matches!(src, Location::Archive { .. })
            && matches!(
                metadata.kind,
                EntryKind::Symlink {
                    to_dir: true,
                    broken: false,
                    ..
                }
            );
        if folder_link {
            let resolved = follow::linked_folder(self.ctx, src, &metadata);
            // A native link that cannot be resolved stays a file of its own,
            // so that copying it reports why.
            if resolved.is_some() || link_path(self.ctx, src).is_none() {
                return self.collect_linked(src, dst, resolved.as_ref(), selection);
            }
        }
        if metadata.is_dir() {
            self.note_folder(src, &metadata, dst, selection);
            self.collect_folder(src, dst, selection)?;
        } else if self.mask.matches(&metadata.name.to_string_lossy()) {
            let link = metadata.is_link();
            let size = if self.follow && link {
                follow::linked_size(self.ctx, &metadata)
            } else {
                metadata.size.unwrap_or(0)
            };
            if let Some(via) = self.via {
                selection.links[via].pending += 1;
            }
            selection.files.push(FilteredFile {
                src: src.clone(),
                dst: dst.clone(),
                size,
                src_vfs: self.src_vfs.clone(),
                dst_vfs: self.dst_vfs.clone(),
                link,
                via: self.via,
            });
        } else {
            self.leave_out(selection);
        }
        if self.ctx.cancel.is_cancelled() {
            Err(VfsError::Cancelled)
        } else {
            Ok(())
        }
    }

    /// Lists what the link `link` leads to (`resolved` on native paths, else
    /// through the link itself) as the folder `dst`.
    fn collect_linked(
        &mut self,
        link: &Location,
        dst: &Location,
        resolved: Option<&Location>,
        selection: &mut Selection,
    ) -> Result<(), VfsError> {
        let loops = match resolved {
            Some(Location::Local(target)) => {
                self.open.iter().any(|folder| folder.starts_with(target))
            }
            _ => self.open.len() >= follow::MAX_REMOTE_DEPTH,
        };
        if loops {
            selection.errors.push(JobError {
                location: link.clone(),
                message: follow::loop_message().into(),
            });
            self.leave_out(selection);
            return Ok(());
        }
        let outer = self.via;
        if outer.is_none() {
            self.via = Some(selection.links.len());
            selection.links.push(LinkedFolder {
                link: link.clone(),
                dst: dst.clone(),
                src_vfs: self.src_vfs.clone(),
                left_out: false,
                pending: 0,
            });
        }
        // What a link in the trash leads to is not in the trash.
        let inside = self.src_vfs.clone();
        if let Some(folder) = resolved {
            self.src_vfs = self.ctx.registry.resolve(folder);
        }
        if let Some(folder) = resolved
            && let Ok(metadata) = self.src_vfs.stat(folder)
        {
            self.note_folder(folder, &metadata, dst, selection);
        }
        let result = self.collect_folder(resolved.unwrap_or(link), dst, selection);
        self.src_vfs = inside;
        self.via = outer;
        result
    }

    /// Remembers what the folder `dst`, if it has to be made, gets of `src`:
    /// a move changes the times of the source folders.
    fn note_folder(
        &self,
        src: &Location,
        entry: &crate::Entry,
        dst: &Location,
        selection: &mut Selection,
    ) {
        let attributes = FolderAttributes::of(src, entry, self.options);
        selection
            .folders
            .insert(dst.clone(), (src.clone(), attributes));
    }

    fn collect_folder(
        &mut self,
        src: &Location,
        dst: &Location,
        selection: &mut Selection,
    ) -> Result<(), VfsError> {
        if self.follow {
            let resolved = link_path(self.ctx, src).and_then(|path| fs::canonicalize(path).ok());
            self.open.push(resolved.unwrap_or_default());
        }
        let result = self.collect_entries(src, dst, selection);
        if self.follow {
            self.open.pop();
        }
        result
    }

    fn collect_entries(
        &mut self,
        src: &Location,
        dst: &Location,
        selection: &mut Selection,
    ) -> Result<(), VfsError> {
        let Some(entries) = self.list(src, selection)? else {
            self.leave_out(selection);
            return Ok(());
        };
        // A folder without files is not created.
        if entries.is_empty() {
            self.leave_out(selection);
        }
        for entry in entries {
            let child = child_location(dst, &entry.name)?;
            self.collect(&entry.location, &child, selection)?;
        }
        Ok(())
    }

    /// The entries of `folder`; `None` when it cannot be listed and is left
    /// out, alone.
    fn list(
        &self,
        folder: &Location,
        selection: &mut Selection,
    ) -> Result<Option<Vec<crate::Entry>>, VfsError> {
        let mut item_errors = ItemErrors::default();
        loop {
            let mut entries = Vec::new();
            let listed = self
                .src_vfs
                .read_dir(folder, &self.ctx.cancel, &mut |batch| {
                    entries.extend(batch);
                });
            let Err(error) = listed else {
                return Ok(Some(entries));
            };
            let own = crate::parent_location(folder).is_some_and(|parent| {
                concerns_entry_only(&error, folder, &parent, true, self.src_vfs.as_ref())
            });
            if !own {
                return Err(error);
            }
            if !self.ask {
                return Ok(None);
            }
            let compat = crate::jobs::VfsErrorCompat::of(&error, folder);
            match self
                .ctx
                .resolve_error(folder.clone(), &compat, &mut item_errors)
            {
                ErrorAction::Retry => {}
                ErrorAction::Skip => {
                    selection.errors.push(JobError {
                        location: folder.clone(),
                        message: self.ctx.error_text(&compat),
                    });
                    return Ok(None);
                }
                ErrorAction::Abort => {
                    self.ctx.cancel.cancel();
                    return Err(VfsError::Cancelled);
                }
            }
        }
    }

    fn leave_out(&self, selection: &mut Selection) {
        if let Some(via) = self.via {
            selection.links[via].left_out = true;
        }
    }
}

/// Creates the folder `location` is in (with its missing parents) through `vfs`
/// when it does not exist.
pub(super) fn ensure_parent(
    ctx: &JobCtx,
    vfs: &dyn crate::Vfs,
    location: &Location,
) -> Result<(), VfsError> {
    let Some(parent) = crate::parent_location(location) else {
        return Ok(());
    };
    match vfs.stat(&parent) {
        Ok(_) => Ok(()),
        Err(missing) if missing.is_not_found() => match ctx.owners_at(location) {
            Some(owners) => owners.make_missing(ctx, &parent),
            None => vfs.create_dir(&parent),
        },
        Err(error) => Err(error),
    }
}

/// The location of `name` in the folder `parent`. Structural: local paths, remote
/// URIs and folders inside archives can be extended here. Whether the destination
/// may be written at all is the policy's decision
/// ([`VfsRegistry::check`](crate::VfsRegistry::check) in the jobs' `plan`), so
/// read-only archives and virtual targets never get this far.
pub(super) fn child_location(parent: &Location, name: &OsStr) -> Result<Location, VfsError> {
    match parent {
        Location::Local(path) => Ok(Location::Local(path.join(name))),
        Location::Remote { .. } => remote_child_location(parent, name),
        Location::Archive { container, inner } => {
            if !is_single_component(name) {
                return Err(VfsError::Unsupported);
            }
            Ok(Location::Archive {
                container: container.clone(),
                inner: crate::location::ArchivePath(inner.0.join(name)),
            })
        }
        Location::Virtual { .. } => Err(VfsError::Unsupported),
    }
}

/// Whether `name` is one plain path component (not empty, `.`, `..` or a path).
pub(super) fn is_single_component(name: &OsStr) -> bool {
    matches!(
        Path::new(name).components().collect::<Vec<_>>().as_slice(),
        [std::path::Component::Normal(component)] if *component == name
    )
}

fn filtered_selection(
    sources: &[Location],
    target: &Location,
    options: &CopyOptions,
    mask: &Mask,
    ctx: &JobCtx,
    ask: bool,
) -> Result<Selection, VfsError> {
    let mut selection = Selection::default();
    for src in sources {
        let dst = destination_name(src, target, options, ctx)?;
        let src_vfs = ctx.registry.resolve(src);
        let dst_vfs = ctx.registry.resolve(target);
        let metadata = src_vfs.stat(src)?;
        // The folder a followed link leads to counts like a folder.
        let linked = if options.follow_symlinks {
            follow::linked_folder(ctx, src, &metadata)
        } else {
            None
        };
        if (metadata.is_dir() && location_is_within(&dst, src, ctx))
            || linked.is_some_and(|folder| location_is_within(&dst, &folder, ctx))
        {
            return Err(VfsError::Io {
                location: dst.to_string(),
                source: std::io::Error::other(crate::i18n::gettext(
                    "cannot copy or move a folder into itself",
                )),
            });
        }
        let mut collector = Collector {
            mask,
            options,
            follow: options.follow_symlinks,
            ctx,
            src_vfs,
            dst_vfs,
            open: Vec::new(),
            via: None,
            ask,
        };
        collector.collect(src, &dst, &mut selection)?;
    }
    Ok(selection)
}

pub(super) fn filtered_plan(
    sources: &[Location],
    target: &Location,
    options: &CopyOptions,
    mask: &Mask,
    ctx: &JobCtx,
    moving: bool,
) -> Result<Plan, VfsError> {
    let files = filtered_selection(sources, target, options, mask, ctx, false)?.files;
    // What gets written: a move renames the files that stay on their device
    // (never what is behind a link).
    let limit = space::size_limit(ctx, target);
    let mut incoming = space::Incoming::default();
    for file in &files {
        if !moving || file.via.is_some() || space::crosses_devices(&file.src, &file.dst) {
            incoming.file(&file.src, file.size, limit, true);
        }
    }
    if !moving {
        owner::decide(
            ctx,
            &[owner::Written::new(
                files.iter().map(|file| file.src.clone()).collect(),
                target,
            )],
            options.follow_symlinks,
        )?;
    }
    space::confirm_room(ctx, target, options, &incoming, moving)?;
    Ok(Plan {
        files: files.len() as u64,
        bytes: files
            .iter()
            .fold(0u64, |sum, file| sum.saturating_add(file.size)),
    })
}

/// The folders a masked copy or move makes on the way to its files.
struct Folders {
    /// Those of the sources, by where they go ([`Selection::folders`]).
    sources: HashMap<Location, (Location, FolderAttributes)>,
    /// The folders that are there by now.
    present: HashSet<Location>,
    /// Those the job made, the outer ones first.
    made: Vec<(Location, Location, FolderAttributes)>,
}

impl Folders {
    /// Makes those of `folders` that are missing, the outermost first; each is
    /// given with the name it has without changes to it.
    fn make(
        &mut self,
        ctx: &JobCtx,
        vfs: &dyn crate::Vfs,
        folders: &[(Location, Location)],
    ) -> Result<(), VfsError> {
        for (folder, natural) in folders {
            if self.present.contains(folder) {
                continue;
            }
            let Some((src, attributes)) = self.sources.get(natural) else {
                continue;
            };
            if make_folder(src, folder, ctx, vfs, attributes)? {
                self.made
                    .push((src.clone(), folder.clone(), attributes.clone()));
            }
            self.present.insert(folder.clone());
        }
        Ok(())
    }

    /// Gives the folders the job made the attributes of their sources, the
    /// innermost first, now that nothing more is written into them.
    fn finish(&mut self, ctx: &JobCtx, vfs: &dyn crate::Vfs, errors: &mut Vec<JobError>) {
        for (src, folder, attributes) in self.made.drain(..).rev() {
            if let Err(error) = attributes.finish_in(ctx, vfs, &folder) {
                errors.push(JobError {
                    location: src,
                    message: not_kept(&error),
                });
            }
        }
    }
}

/// Where a file goes, and the folders on the way to it.
struct Placement {
    dst: Location,
    /// From the target down, each with the name it has without changes to it.
    folders: Vec<(Location, Location)>,
}

/// The destination of `file` with the names the target refuses changed
/// ([`JobCtx::place_name`]), folder by folder from `target` down; `None` when
/// the user leaves it, or a folder on the way, out.
fn placed_destination(
    ctx: &JobCtx,
    file: &FilteredFile,
    target: &Location,
    info: &crate::FsInfo,
) -> Result<Option<Placement>, VfsError> {
    // The entries below the target, deepest first, with their names there.
    let mut levels = Vec::new();
    let (mut src, mut dst) = (file.src.clone(), file.dst.clone());
    let base = loop {
        let Some(parent) = crate::parent_location(&dst) else {
            break None;
        };
        levels.push((src.clone(), dst.clone()));
        if parent == *target || dst == *target {
            break Some(parent);
        }
        let Some(source_parent) = crate::parent_location(&src) else {
            break None;
        };
        (src, dst) = (source_parent, parent);
    };
    let Some(mut placed) = base else {
        return Ok(Some(Placement {
            dst: file.dst.clone(),
            folders: Vec::new(),
        }));
    };
    let mut folders = Vec::with_capacity(levels.len());
    for (src, unchanged) in levels.into_iter().rev() {
        let natural = child_location(&placed, &source_name(&unchanged))?;
        placed = match super::transfer::place(
            ctx,
            &src,
            &natural,
            file.src_vfs.as_ref(),
            file.dst_vfs.as_ref(),
            info,
            false,
        )? {
            Placed::Keep => natural,
            Placed::Renamed(renamed) => renamed,
            Placed::Skip(_) => return Ok(None),
        };
        folders.push((placed.clone(), unchanged));
    }
    // The last one is the file.
    folders.pop();
    Ok(Some(Placement {
        dst: placed,
        folders,
    }))
}

/// The answer to the conflict of `file` with the entry `existing` (its
/// destination as the file system names it).
pub(super) fn filtered_conflict(
    file: &FilteredFile,
    dst: &Location,
    (existing, target): (&Location, &crate::Entry),
    guard: &Sources,
    options: &CopyOptions,
    apply_all: &mut Option<Answer>,
    ctx: &JobCtx,
) -> Answer {
    let clash = blocked::Clash {
        // What the mask takes is no folder, unless a link leads to one.
        folder: (!file.link).then_some(false),
        target: Some(target),
        src: &file.src,
        src_vfs: file.src_vfs.as_ref(),
        dst,
        existing,
        dst_vfs: file.dst_vfs.as_ref(),
    };
    let given = apply_all
        .clone()
        .or_else(|| options.conflict_policy.answer());
    let answer = clash.answer(ctx, guard, options, given).unwrap_or_else(|| {
        ctx.ask_conflict_offering(
            file.src.clone(),
            existing.clone(),
            metadata_summary_with_vfs(&file.src, file.src_vfs.as_ref()),
            metadata_summary_with_vfs(existing, file.dst_vfs.as_ref()),
            conflict::offers(
                file.src_vfs.as_ref(),
                &file.src,
                file.dst_vfs.as_ref(),
                existing,
                false,
            ),
        )
    });
    if let Answer::ApplyToAll(answer) = answer {
        *apply_all = Some(*answer.clone());
        *answer
    } else {
        answer
    }
}

/// What [`transfer_filtered_file`] did.
enum Transferred {
    Done,
    /// Moved by copying a symbolic link (or what it points to): the link is
    /// still to be removed.
    LinkToRemove,
    /// Moved by copying: the source is still to be removed.
    Copied,
    /// Could not be moved and was not copied, with the reason.
    LeftInPlace(FailureText),
}

/// Moves `file` to `dst` by renaming it. `None` when it is to be copied.
fn rename_filtered_file(
    file: &FilteredFile,
    ctx: &JobCtx,
    renamed: InPlace,
) -> Result<Option<Transferred>, VfsError> {
    match renamed {
        InPlace::Renamed => {
            let mut progress = ctx.progress();
            progress.bytes_done = progress.bytes_done.saturating_add(file.size);
            progress.current_bytes_done = file.size;
            ctx.set_progress(progress);
            Ok(Some(Transferred::Done))
        }
        // `Taken` is dealt with before (`rename_to_free_name`).
        InPlace::CopyInstead(_) | InPlace::Taken => Ok(None),
        InPlace::Skipped(message) => Ok(Some(Transferred::LeftInPlace(message))),
        InPlace::Cancelled => Err(VfsError::Cancelled),
    }
}

/// [`rename_filtered_file`] of what `attempt` did, which gets the name and
/// whether nothing is to have it. When something has it by then, that is a
/// conflict like any other.
fn rename_to_free_name(
    file: &FilteredFile,
    dst: &Location,
    options: &CopyOptions,
    ctx: &JobCtx,
    to_fs: &CopyDest<'_>,
    mut attempt: impl FnMut(&Location, bool) -> InPlace,
) -> Result<Option<Transferred>, VfsError> {
    let mut ended = None;
    let named = to_fs.give_name(
        ctx,
        file.src_vfs.as_ref(),
        &file.src,
        dst,
        &EntryKind::File,
        options,
        |dst, replace| match attempt(dst, !replace) {
            InPlace::Renamed => Ok(()),
            InPlace::Taken => Err(super::late::taken(dst)),
            other => {
                ended = Some(other);
                Err(VfsError::Unsupported)
            }
        },
    );
    match (named, ended) {
        (Ok(Some(_)), _) => rename_filtered_file(file, ctx, InPlace::Renamed),
        // Left out, which the job sees by what the copy noted.
        (Ok(None), _) => Ok(Some(Transferred::Done)),
        (Err(_), Some(ended)) => rename_filtered_file(file, ctx, ended),
        (Err(error), None) => Err(error),
    }
}

/// Copies or moves one file.
fn transfer_filtered_file(
    file: &FilteredFile,
    dst: &Location,
    options: &CopyOptions,
    ctx: &JobCtx,
    moving: bool,
    to_fs: &CopyDest<'_>,
    make_folders: impl FnOnce() -> Result<(), VfsError>,
) -> Result<Transferred, VfsError> {
    if file.src_vfs.stat(&file.src)?.is_dir() {
        return Err(VfsError::Io {
            location: file.src.to_string(),
            source: std::io::Error::other(crate::i18n::gettext("matched file became a folder")),
        });
    }
    make_folders()?;
    // A file does not replace a folder by a rename, and Windows answers that
    // as it answers a file in use.
    let onto_folder = moving && file.dst_vfs.stat(dst).is_ok_and(|entry| entry.is_dir());
    // Archive members are extracted through `copy_archive_file`, which creates the
    // parents itself without following destination symlinks (security), so only
    // other local copies create them here.
    if let Some(dst_path) = local_path(ctx, dst) {
        if !matches!(file.src, Location::Archive { .. }) {
            ctx.make_target_ready(dst_path)?;
        }
    } else if matches!(dst, Location::Local(_)) {
        // Through the elevation helper, which creates the missing parents.
        ensure_parent(ctx, file.dst_vfs.as_ref(), dst)?;
        if moving
            && let (Location::Local(src_path), Location::Local(dst_path)) = (&file.src, dst)
            && std::sync::Arc::ptr_eq(&file.src_vfs, &file.dst_vfs)
        {
            if lexical_path(src_path) == lexical_path(dst_path) {
                return Ok(Transferred::Done);
            }
            if !onto_folder
                && let Some(done) =
                    rename_to_free_name(file, dst, options, ctx, to_fs, |dst, free| {
                        let vfs = file.src_vfs.as_ref();
                        in_place::rename_through(ctx, &file.src, false, vfs, dst, free)
                    })?
            {
                return Ok(done);
            }
        }
    }
    if moving
        && let Some(src_path) = local_path(ctx, &file.src)
        && let Some(dst_path) = local_path(ctx, dst)
    {
        let same_entry = match (
            src_path.parent(),
            dst_path.parent(),
            src_path.file_name(),
            dst_path.file_name(),
        ) {
            (Some(src_parent), Some(dst_parent), Some(src_name), Some(dst_name)) => {
                src_name == dst_name && resolved_path(src_parent)? == resolved_path(dst_parent)?
            }
            _ => false,
        };
        if same_entry {
            return Ok(Transferred::Done);
        }
        if !onto_folder
            && let Some(done) = rename_to_free_name(file, dst, options, ctx, to_fs, |dst, free| {
                let to = local_path(ctx, dst).unwrap_or(dst_path);
                in_place::rename_local(ctx, &file.src, false, src_path, to, free)
            })?
        {
            return Ok(done);
        }
    }
    copy_location_recursive_with_vfs(&file.src, dst, ctx, options, file.src_vfs.as_ref(), to_fs)?;
    // A link that was skipped was not copied, so it stays.
    if !moving || to_fs.has_skipped() {
        return Ok(Transferred::Done);
    }
    // Removed after all files are done: other links may lead through it.
    if file.link {
        return Ok(Transferred::LinkToRemove);
    }
    Ok(Transferred::Copied)
}

/// A copied file of a move, still to be removed.
struct Removal {
    src: Location,
    dst: Location,
    replaced: bool,
    /// Whether nothing was at `dst`.
    fresh: bool,
    aside: Option<conflict::RenamedAside>,
    src_vfs: std::sync::Arc<dyn crate::Vfs>,
    taken: Option<Taken>,
    bytes: u64,
    since: Instant,
}

/// As in a move without a mask: files wait for each other, so that their
/// copies are written to the disk together.
fn removals_due(waiting: &[Removal]) -> bool {
    durable::due(
        waiting.len(),
        waiting.iter().map(|removal| removal.bytes).sum(),
        waiting.first().map(|removal| removal.since),
    )
}

/// The copies of a cancelled move that are not known to be on their disks: the
/// new ones are removed, the others named. The sources stay.
fn give_up_files(
    waiting: &mut Vec<Removal>,
    ctx: &JobCtx,
    batch: &mut CommentBatch,
    unfinished: &mut Vec<JobError>,
) {
    for mut removal in waiting.drain(..) {
        let local = local_path(ctx, &removal.dst).is_some();
        if local
            && removal.fresh
            && removal
                .taken
                .as_ref()
                .is_some_and(|taken| taken.remove_copies(&removal.src))
        {
            // An entry renamed to make room gets its name back.
            continue;
        }
        if local {
            unfinished.push(durable::unfinished_copy(&removal.dst));
        }
        if let Some(renamed) = &mut removal.aside {
            renamed.keep();
        }
        batch.copied(&removal.src, &removal.dst, removal.replaced);
    }
}

/// Writes the waiting copies to their disk, then removes their sources. After a
/// Cancel while they are written, the sources stay and the new copies go; the
/// others are named in `unfinished`.
fn remove_copied_files(
    waiting: &mut Vec<Removal>,
    ctx: &JobCtx,
    batch: &mut CommentBatch,
    errors: &mut Vec<JobError>,
    unfinished: &mut Vec<JobError>,
) {
    let cancelled_before = ctx.cancel.is_cancelled();
    let durable = {
        let _phase = waiting
            .last()
            .map(|removal| ctx.enter_phase(JobPhase::Finishing, &removal.dst));
        durable::make_durable_unless_cancelled(
            &ctx.cancel,
            waiting
                .iter()
                .filter_map(|removal| local_path(ctx, &removal.dst))
                .map(Path::to_path_buf)
                .collect(),
        )
    };
    let Some(durable) = durable else {
        give_up_files(waiting, ctx, batch, unfinished);
        return;
    };
    // Abort: the sources after it stay too.
    let mut aborted = false;
    for mut removal in waiting.drain(..) {
        if let Some(renamed) = &mut removal.aside {
            renamed.keep();
        }
        // No source is removed after a Cancel, also when its copy is whole.
        aborted |= !cancelled_before && ctx.cancel.is_cancelled() && durable.is_ok();
        // A source that stays makes this a copy, for the comments too.
        if aborted {
            batch.copied(&removal.src, &removal.dst, removal.replaced);
            continue;
        }
        if let Err(error) = &durable {
            errors.push(durable::kept_unwritten(&removal.src, error));
            batch.copied(&removal.src, &removal.dst, removal.replaced);
            continue;
        }
        if let Some(taken) = &removal.taken
            && let Some(kept) = taken.why_kept(&removal.src, removal.src_vfs.as_ref(), &ctx.cancel)
        {
            errors.push(kept);
            batch.copied(&removal.src, &removal.dst, removal.replaced);
            continue;
        }
        let mut item_errors = ItemErrors::default();
        loop {
            let removed = fault::hit(Point::Unlink, path_of(&removal.src))
                .map_err(|error| VfsError::from_io(&removal.src.to_string(), error))
                .and_then(|()| removal.src_vfs.remove(&removal.src, false));
            let Err(error) = removed else {
                batch.moved(&removal.src, &removal.dst, removal.replaced);
                break;
            };
            let compat = crate::jobs::VfsErrorCompat::of(&error, &removal.src);
            match ctx.resolve_error(removal.src.clone(), &compat, &mut item_errors) {
                ErrorAction::Retry => {}
                action => {
                    errors.push(JobError {
                        location: removal.src.clone(),
                        message: ctx.error_text(&compat),
                    });
                    batch.copied(&removal.src, &removal.dst, removal.replaced);
                    if action == ErrorAction::Abort {
                        ctx.cancel.cancel();
                        aborted = true;
                    }
                    break;
                }
            }
        }
    }
}

pub(super) fn filtered_run(
    sources: &[Location],
    target: &Location,
    options: &CopyOptions,
    mask: &Mask,
    ctx: &JobCtx,
    moving: bool,
    batch: &mut CommentBatch,
) -> Outcome {
    let Selection {
        mut files,
        mut links,
        folders,
        mut errors,
    } = match filtered_selection(sources, target, options, mask, ctx, true) {
        Ok(selection) => selection,
        Err(VfsError::Cancelled) => return Outcome::Cancelled,
        Err(error) => return Outcome::Failed(FailureText::of(&error)),
    };
    if files.is_empty() && errors.is_empty() {
        return Outcome::NoMatches;
    }
    if moving {
        // What is read through a link goes first: moving the real files could
        // take it away.
        files.sort_by_key(|file| (file.via.is_none(), !file.link));
    }
    let target_info = ctx.registry.info(target);
    let size_limit = target_info.traits.max_file_size;
    let mut folders = Folders {
        // An object store has no folders to make.
        sources: if target_info.traits.directories == DirectoryModel::Emulated {
            HashMap::new()
        } else {
            folders
        },
        present: HashSet::new(),
        made: Vec::new(),
    };
    let mut skipped = Vec::new();
    let mut unsafe_links = LeftOutLinks::default();
    let mut apply_all = None;
    let guard = Sources::new(sources, options.follow_symlinks);
    // Moved links that are still to be removed, after all files.
    let mut moved_links: Vec<Removal> = Vec::new();
    // Copied files of a move that are still to be removed.
    let mut waiting: Vec<Removal> = Vec::new();
    // Copies that a Cancel left unfinished and that are still there.
    let mut unfinished = Vec::new();
    let mut cancelled = false;
    let mut lost = false;
    // The count at the end of the files before the current one.
    let mut counted = ctx.progress().files_done;
    'files: for file in files {
        ctx.wait_if_paused();
        if ctx.cancel.is_cancelled() {
            {
                cancelled = true;
                break 'files;
            }
        }
        // Whatever happened to them, the earlier files are finished.
        ctx.items_done(counted);
        counted = counted.saturating_add(1);
        let mut progress = ctx.progress();
        progress.current = Some(file.src.clone());
        progress.current_bytes_done = 0;
        progress.current_bytes_total = file.size;
        ctx.set_progress(progress);
        let mut dst = file.dst.clone();
        if moving && file.src == dst {
            continue;
        }
        let on_the_way;
        match placed_destination(ctx, &file, target, &target_info) {
            Ok(Some(placement)) => {
                dst = placement.dst;
                on_the_way = placement.folders;
            }
            Ok(None) => {
                skipped.push(file.src);
                continue;
            }
            Err(VfsError::Cancelled) => {
                cancelled = true;
                break 'files;
            }
            Err(error) => {
                errors.push(JobError {
                    location: file.src,
                    message: FailureText::of(&error),
                });
                continue;
            }
        }
        // The user chose to leave out the files the target cannot store.
        if size_limit.is_some_and(|max| file.size > max)
            && options
                .skip_too_large
                .load(std::sync::atomic::Ordering::Relaxed)
        {
            skipped.push(file.src);
            continue;
        }
        // A folder on the way leads back into what is being copied.
        if guard.leads_back(ctx, &dst, target) {
            errors.push(Sources::report(&file.src));
            continue;
        }
        let existing = match existing_entry(file.dst_vfs.as_ref(), &dst) {
            Ok(existing) => existing,
            Err(error) => {
                errors.push(JobError {
                    location: file.src,
                    message: FailureText::of(&error),
                });
                continue;
            }
        };
        if moving
            && existing
                .as_ref()
                .is_some_and(|(existing, _)| *existing == file.src)
        {
            continue;
        }
        let mut fresh = existing.is_none();
        let mut replaced = false;
        let mut aside: Option<conflict::RenamedAside> = None;
        if let Some((existing, target)) = existing {
            replaced = batch.enabled() && is_file(file.dst_vfs.as_ref(), &existing);
            let answer = filtered_conflict(
                &file,
                &dst,
                (&existing, &target),
                &guard,
                options,
                &mut apply_all,
                ctx,
            );
            let itself = match &answer {
                Answer::Overwrite
                | Answer::OverwriteOlder
                | Answer::OverwriteSmaller
                | Answer::OverwriteLarger
                | Answer::Resume
                | Answer::Retry => guard.is_at(ctx, &file.src, &dst),
                Answer::RenameExisting(_) => Sources::is_entry(&file.src, &existing),
                _ => false,
            };
            if itself {
                errors.push(Sources::report(&file.src));
                continue;
            }
            match answer {
                // It is given for folders only, and a mask takes files.
                Answer::Skip | Answer::SkipSame => {
                    skipped.push(file.src);
                    continue;
                }
                answer @ (Answer::OverwriteOlder
                | Answer::OverwriteSmaller
                | Answer::OverwriteLarger)
                    if !conflict::replaces(
                        &answer,
                        file.src_vfs.as_ref(),
                        &file.src,
                        file.dst_vfs.as_ref(),
                        &dst,
                    ) =>
                {
                    skipped.push(file.src);
                    continue;
                }
                Answer::RenameExisting(name) => {
                    fresh = true;
                    replaced = false;
                    match conflict::rename_existing(file.dst_vfs.as_ref(), &existing, &name) {
                        Ok(moved) => {
                            aside = Some(conflict::RenamedAside::new(
                                file.dst_vfs.clone(),
                                existing.clone(),
                                moved,
                            ));
                        }
                        Err(error) => {
                            errors.push(JobError {
                                location: file.src,
                                message: FailureText::of(&error),
                            });
                            continue;
                        }
                    }
                }
                Answer::Rename(name) => {
                    fresh = true;
                    replaced = false;
                    dst = if name.is_empty() {
                        match auto_rename(&dst, file.dst_vfs.as_ref()) {
                            Ok(destination) => destination,
                            Err(error) => {
                                errors.push(JobError {
                                    location: file.src,
                                    message: FailureText::of(&error),
                                });
                                continue;
                            }
                        }
                    } else {
                        // `free_sibling` builds the path (local and remote only;
                        // other targets were refused by the policy in `plan`).
                        match conflict::free_sibling(file.dst_vfs.as_ref(), &dst, &name) {
                            Ok(destination) => destination,
                            Err(error) => {
                                errors.push(JobError {
                                    location: file.src,
                                    message: FailureText::of(&error),
                                });
                                continue;
                            }
                        }
                    };
                    match location_exists(file.dst_vfs.as_ref(), &dst) {
                        Ok(true) => {
                            errors.push(JobError {
                                location: file.src,
                                message: gettext("Renamed destination already exists").into(),
                            });
                            continue;
                        }
                        Ok(false) => {}
                        Err(error) => {
                            errors.push(JobError {
                                location: file.src,
                                message: FailureText::of(&error),
                            });
                            continue;
                        }
                    }
                }
                Answer::Abort
                | Answer::Delete
                | Answer::CopyTargets
                | Answer::TargetOwner
                | Answer::OriginalOwner
                | Answer::ApplyToAll(_)
                | Answer::Password(_) => {
                    cancelled = true;
                    break 'files;
                }
                Answer::Overwrite
                | Answer::OverwriteOlder
                | Answer::OverwriteSmaller
                | Answer::OverwriteLarger
                | Answer::Retry
                | Answer::Resume => {}
            }
        }
        if durable::replaces_waiting(&dst, waiting.iter().map(|removal| &removal.dst)) {
            remove_copied_files(&mut waiting, ctx, batch, &mut errors, &mut unfinished);
        }
        let mut to_fs = CopyDest::new(file.dst_vfs.as_ref(), &target_info);
        let mut item_errors = ItemErrors::default();
        // What is behind a link is copied; the link itself goes at the end.
        let move_file = moving && file.via.is_none();
        if move_file
            && (local_path(ctx, &file.src).is_some() || matches!(file.src, Location::Remote { .. }))
        {
            to_fs.track();
        }
        batch.capture(&file.src, !move_file);
        let start_bytes = ctx.progress().bytes_done;
        loop {
            let given = apply_all.clone();
            to_fs
                .names
                .expect(fresh, given.or_else(|| options.conflict_policy.answer()));
            let make_folders = || folders.make(ctx, file.dst_vfs.as_ref(), &on_the_way);
            let transferred =
                transfer_filtered_file(&file, &dst, options, ctx, move_file, &to_fs, make_folders);
            let mut late = to_fs.names.take_late();
            if let Some(answer) = late.for_all.take() {
                apply_all = Some(answer);
            }
            late.settle(
                &mut Destination {
                    at: &mut dst,
                    fresh: &mut fresh,
                    replaced: &mut replaced,
                    aside: &mut aside,
                },
                batch.enabled(),
            );
            match transferred {
                Ok(_) if !late.left.is_empty() => {
                    skipped.append(&mut late.left);
                    break;
                }
                Ok(Transferred::LeftInPlace(message)) => {
                    errors.push(JobError {
                        location: file.src.clone(),
                        message,
                    });
                    break;
                }
                Ok(transferred) => {
                    // A link the copy left out (dangling, not storable).
                    let left_out = to_fs.take_skipped();
                    let links_left_out = to_fs.take_links();
                    if !left_out.is_empty() || !links_left_out.is_empty() {
                        unsafe_links.append(links_left_out);
                        errors.extend(left_out);
                        break;
                    }
                    // A copy still waiting to be written takes it along.
                    if !matches!(transferred, Transferred::Copied | Transferred::LinkToRemove)
                        && let Some(renamed) = &mut aside
                    {
                        renamed.keep();
                    }
                    if let Some(via) = file.via {
                        links[via].pending -= 1;
                    }
                    if matches!(transferred, Transferred::Copied | Transferred::LinkToRemove) {
                        let link = matches!(transferred, Transferred::LinkToRemove);
                        let local = local_path(ctx, &dst).is_some();
                        let removal = Removal {
                            src: file.src.clone(),
                            dst: dst.clone(),
                            replaced,
                            fresh,
                            aside: aside.take(),
                            src_vfs: file.src_vfs.clone(),
                            taken: to_fs.take_taken(),
                            bytes: file.size,
                            since: Instant::now(),
                        };
                        if link {
                            moved_links.push(removal);
                        } else {
                            waiting.push(removal);
                            // Elsewhere there is nothing to wait for.
                            if !local || removals_due(&waiting) {
                                remove_copied_files(
                                    &mut waiting,
                                    ctx,
                                    batch,
                                    &mut errors,
                                    &mut unfinished,
                                );
                            }
                        }
                    } else if move_file {
                        batch.moved(&file.src, &dst, replaced);
                    } else {
                        batch.copied(&file.src, &dst, replaced);
                    }
                    break;
                }
                Err(VfsError::Cancelled) => {
                    cancelled = true;
                    break 'files;
                }
                Err(error) => {
                    let compat = crate::jobs::VfsErrorCompat::of(&error, &file.src);
                    match ctx.resolve_error(file.src.clone(), &compat, &mut item_errors) {
                        ErrorAction::Retry => {
                            ctx.rewind(counted - 1, start_bytes);
                            continue;
                        }
                        ErrorAction::Skip => errors.push(JobError {
                            location: file.src.clone(),
                            message: ctx.error_text(&compat),
                        }),
                        ErrorAction::Abort => {
                            cancelled = true;
                            break 'files;
                        }
                    }
                    // The others would fail the same way.
                    if ctx.is_target_lost(target) {
                        lost = true;
                        break 'files;
                    }
                    break;
                }
            }
        }
    }
    // Also after a cancel: what was copied completely is moved.
    remove_copied_files(&mut waiting, ctx, batch, &mut errors, &mut unfinished);
    // The last removals may have been aborted.
    if cancelled || ctx.cancel.is_cancelled() {
        // The links are not moved any more.
        give_up_files(&mut moved_links, ctx, batch, &mut unfinished);
        return cancelled_move(ctx, errors, skipped, unsafe_links, unfinished);
    }
    if lost {
        return Outcome::from_results(errors, skipped).with_links(unsafe_links);
    }
    folders.finish(ctx, ctx.registry.resolve(target).as_ref(), &mut errors);
    ctx.items_done(counted);
    ctx.publish_progress();
    if moving {
        // A link to a folder goes only when all it stands for arrived.
        for folder in links {
            if !folder.left_out && folder.pending == 0 {
                moved_links.push(Removal {
                    src: folder.link,
                    dst: folder.dst,
                    replaced: false,
                    fresh: false,
                    aside: None,
                    src_vfs: folder.src_vfs,
                    taken: None,
                    bytes: 0,
                    since: Instant::now(),
                });
            }
        }
        remove_copied_files(&mut moved_links, ctx, batch, &mut errors, &mut unfinished);
        if ctx.cancel.is_cancelled() {
            return cancelled_move(ctx, errors, skipped, unsafe_links, unfinished);
        }
    }
    Outcome::from_results(errors, skipped).with_links(unsafe_links)
}

/// The outcome of a cancelled copy or move with a mask.
fn cancelled_move(
    ctx: &JobCtx,
    mut errors: Vec<JobError>,
    skipped: Vec<Location>,
    links: LeftOutLinks,
    mut unfinished: Vec<JobError>,
) -> Outcome {
    if unfinished.is_empty() {
        return Outcome::Cancelled;
    }
    // "Cancelled" alone would not say that a copy is left.
    ctx.report_despite_cancel();
    errors.append(&mut unfinished);
    Outcome::from_results(errors, skipped).with_links(links)
}

pub(crate) fn auto_rename(dst: &Location, vfs: &dyn crate::Vfs) -> Result<Location, VfsError> {
    auto_rename_from(dst, vfs, 1)
}

/// The first free `name (N).ext` next to `dst`, counting from `first`.
pub(crate) fn auto_rename_from(
    dst: &Location,
    vfs: &dyn crate::Vfs,
    first: u32,
) -> Result<Location, VfsError> {
    free_numbered(dst, vfs, first, false)
}

/// The first free `name (N)` next to the folder `dst`: a dot in the name of a
/// folder starts no extension.
pub(super) fn auto_rename_folder(
    dst: &Location,
    vfs: &dyn crate::Vfs,
) -> Result<Location, VfsError> {
    free_numbered(dst, vfs, 1, true)
}

fn free_numbered(
    dst: &Location,
    vfs: &dyn crate::Vfs,
    first: u32,
    whole: bool,
) -> Result<Location, VfsError> {
    match dst {
        Location::Local(path) if vfs.native_paths() => {
            let parent = path.parent().unwrap_or_else(|| Path::new("."));
            let name = path
                .file_name()
                .unwrap_or_else(|| std::ffi::OsStr::new("file"));
            let stem = Path::new(name)
                .file_stem()
                .filter(|_| !whole)
                .unwrap_or(name);
            let extension = Path::new(name).extension().filter(|_| !whole);
            for index in first..10000 {
                let mut candidate = stem.to_os_string();
                candidate.push(format!(" ({index})"));
                if let Some(extension) = extension {
                    candidate.push(".");
                    candidate.push(extension);
                }
                let path = parent.join(candidate);
                if fs::symlink_metadata(&path).is_err() {
                    return Ok(Location::Local(path));
                }
            }
            Err(VfsError::Io {
                location: dst.to_string(),
                source: std::io::Error::other(crate::i18n::gettext(
                    "could not find an available conflict name",
                )),
            })
        }
        Location::Local(_) | Location::Remote { .. } | Location::Archive { .. } => {
            let name = source_name(dst).to_string_lossy().into_owned();
            let path = Path::new(&name);
            let stem = path
                .file_stem()
                .and_then(OsStr::to_str)
                .filter(|_| !whole)
                .unwrap_or(&name);
            let extension = path.extension().and_then(OsStr::to_str).filter(|_| !whole);
            for index in first..10000 {
                let candidate = match extension {
                    Some(extension) => format!("{stem} ({index}).{extension}"),
                    None => format!("{stem} ({index})"),
                };
                let location = rename_sibling(dst, &candidate)?;
                match vfs.stat(&location) {
                    Err(missing) if missing.is_not_found() => return Ok(location),
                    Ok(_) => {}
                    Err(error) => return Err(error),
                }
            }
            Err(VfsError::Io {
                location: dst.to_string(),
                source: std::io::Error::other(crate::i18n::gettext(
                    "could not find an available conflict name",
                )),
            })
        }
        Location::Virtual { .. } => Err(VfsError::Unsupported),
    }
}

pub(crate) fn source_name(src: &Location) -> OsString {
    if let Location::Local(path) = src {
        return path.file_name().unwrap_or_default().to_os_string();
    }
    if let Location::Archive { inner, .. } = src {
        return inner.0.file_name().unwrap_or_default().to_os_string();
    }
    if let Location::Remote { uri } = src {
        // A bucket or container is named by its URI's last segment before
        // the trailing `/` (`s3://bucket/`).
        if let Ok(cloud) = crate::network::CloudUri::parse(uri)
            && cloud.is_root()
        {
            return cloud.container.into();
        }
        let (base, _) = split_uri_suffix(uri);
        return base
            .rsplit('/')
            .next()
            .map(percent_decode_segment)
            .unwrap_or_default()
            .into();
    }
    src.to_string()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .into()
}

pub(super) fn scan_location(
    vfs: &dyn crate::Vfs,
    location: &Location,
    cancel: &CancelToken,
) -> Result<(u64, u64), VfsError> {
    let mut files = 0u64;
    let mut bytes = 0u64;
    let mut child_error = None;
    vfs.read_dir(location, cancel, &mut |entries| {
        if child_error.is_some() {
            return;
        }
        for entry in entries {
            if entry.is_dir() {
                files = files.saturating_add(1);
                match scan_location(vfs, &entry.location, cancel) {
                    Ok((child_files, child_bytes)) => {
                        files = files.saturating_add(child_files);
                        bytes = bytes.saturating_add(child_bytes);
                    }
                    // The run asks about it.
                    Err(error)
                        if concerns_entry_only(&error, &entry.location, location, true, vfs) => {}
                    Err(error) => {
                        child_error = Some(error);
                        return;
                    }
                }
            } else {
                files = files.saturating_add(1);
                bytes = bytes.saturating_add(entry.size.unwrap_or(0));
            }
        }
    })?;
    if let Some(error) = child_error {
        return Err(error);
    }
    Ok((files, bytes))
}

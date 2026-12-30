//! Restoring items from the trash ([`Restore`]).

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use super::Remembered;
use super::conflict::{self, RenamedAside, Ruling};
use super::durable;
use super::in_place::{self, InPlace};
use super::merge;
use super::same::Sources;
use super::{
    CopyDest, CopyOptions, auto_rename, copy_location_recursive_with_vfs,
    metadata_summary_with_vfs, remove_moved_source,
};
use crate::i18n::{Fill, gettext};
use crate::jobs::FailureText;
use crate::jobs::{
    Answer, Blocked, ConflictPolicy, JobCtx, JobError, JobKind, JobQuestion, Operation, Outcome,
    Plan,
};
use crate::policy::FsOperation;
use crate::trash::{self, APP_TRASH_PATH, validate_original};
use crate::{Entry, LocalVfs, Location, PropertyValue, Vfs, VfsError, VfsRegistry};

/// Moves trash items back to the paths they were deleted from.
///
/// Every item is handled on its own: an original path that fails [`validate_original`]
/// is an error of that item; a missing folder is created; a name that is taken goes
/// through the conflict question, as for a move, and nothing is overwritten without an
/// answer; where what is there can be neither replaced nor merged into, the question
/// offers only what leaves it ([`JobQuestion::NameTaken`]). A folder is merged into the
/// folder that is there: "Overwrite" replaces the files of the same name, a conditional
/// rule decides for each file, and what is only at the destination stays. What the rule
/// keeps stays in the trash and is reported as skipped. A file that is replaced is put
/// aside until the restored one is in place. The item is renamed out of the trash when
/// the file system allows it, else copied, with its permissions and times, and then
/// deleted from the trash.
#[derive(Clone)]
pub struct Restore {
    /// Locations of top-level trash items.
    pub sources: Vec<Location>,
    pub options: CopyOptions,
    /// The view of the trash this job looks items up in ([`job_trash`]).
    pub(crate) trash: Option<Arc<dyn Vfs>>,
    /// The answers for all to taken names; an undo hands them on.
    pub(crate) remembered: Remembered,
    undo: Option<crate::undo::UndoRecorder>,
}

impl std::fmt::Debug for Restore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Restore")
            .field("sources", &self.sources)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl Restore {
    pub fn new(sources: Vec<Location>) -> Self {
        Self {
            sources,
            // As a rename keeps them.
            options: CopyOptions {
                preserve_permissions: true,
                preserve_times: true,
                ..CopyOptions::default()
            },
            trash: None,
            remembered: Remembered::default(),
            undo: None,
        }
    }

    fn trash(&mut self, ctx: &JobCtx) -> Arc<dyn Vfs> {
        self.trash
            .get_or_insert_with(|| job_trash(&ctx.registry))
            .clone()
    }
}

/// The trash for one job: it lists itself once, however many items are looked up.
pub(crate) fn job_trash(registry: &VfsRegistry) -> Arc<dyn Vfs> {
    registry.for_job().resolve(&trash::root())
}

/// The vetted original path of the trash item `entry` at `source`.
fn original_of(trash: &dyn Vfs, source: &Location, entry: &Entry) -> Result<PathBuf, String> {
    let Some(PropertyValue::Text(text)) = entry.extra.get(APP_TRASH_PATH) else {
        return Err(gettext("The original location of this item is unknown"));
    };
    // The text of a name that is none would restore under another one.
    let path = trash
        .trash_original(source)
        .unwrap_or_else(|| PathBuf::from(&**text));
    validate_original(&path).map_err(|error| error.translated())
}

/// `location` below the content `root` of the trash item `item`, as a location
/// in the trash.
fn in_trash(item: &Location, root: &Location, location: &Location) -> Location {
    if let (Location::Local(root), Location::Local(path), Some(item)) =
        (root, location, trash::parse(item))
        && let (Ok(below), Some(id)) = (path.strip_prefix(root), item.id)
    {
        let rest: Vec<_> = below.iter().map(ToOwned::to_owned).collect();
        return trash::item_location(&id, &rest);
    }
    location.clone()
}

/// Whether the data of `item` left the trash and is at `destination`.
fn has_arrived(item: &Item<'_>, destination: &Location) -> bool {
    matches!(destination, Location::Local(path) if fs::symlink_metadata(path).is_ok())
        && item
            .data_vfs
            .stat(&item.data)
            .is_err_and(|error| error.is_not_found())
}

/// `location` in the trash item `item`, which was at `original`, as the place
/// it was at; `location` as it is when it is not in that item.
fn named(location: &Location, item: &Location, original: &std::path::Path) -> Location {
    match (trash::parse(location), trash::parse(item)) {
        (Some(place), Some(item)) if place.id == item.id && place.id.is_some() => Location::Local(
            place
                .rest
                .iter()
                .fold(original.to_path_buf(), |path, name| path.join(name)),
        ),
        _ => location.clone(),
    }
}

/// What one item of a restore works on.
struct Item<'a> {
    /// The item in the trash.
    source: &'a Location,
    trash: &'a dyn Vfs,
    /// Where its data is read from, and by what: the real files where the
    /// backend shows them, else the item itself.
    data: Location,
    data_vfs: Arc<dyn Vfs>,
}

impl Operation for Restore {
    fn kind(&self) -> JobKind {
        JobKind::Restore
    }

    fn set_undo(&mut self, recorder: crate::undo::UndoRecorder) {
        self.undo = Some(recorder);
    }

    fn route(&self) -> Option<crate::jobs::Route> {
        crate::jobs::Route::of(&self.sources, None)
    }

    fn locations(&self) -> Option<Vec<Location>> {
        Some(self.sources.clone())
    }

    fn plan(&mut self, ctx: &JobCtx) -> Result<Plan, VfsError> {
        ctx.registry
            .check(FsOperation::Restore, &self.sources, None)
            .map_err(VfsError::Denied)?;
        let trash = self.trash(ctx);
        let mut plan = Plan::default();
        for source in &self.sources {
            if ctx.cancel.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            let entry = trash.stat(source)?;
            plan.files += 1;
            plan.bytes = plan.bytes.saturating_add(entry.size.unwrap_or(0));
        }
        Ok(plan)
    }

    fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
        if self.options.conflict_policy == ConflictPolicy::SkipSame {
            ctx.skip_same_files();
        }
        let trash = self.trash(ctx);
        let mut errors = Vec::new();
        let mut skipped = Vec::new();
        let mut remembered = std::mem::take(&mut self.remembered);
        let mut counted = ctx.progress().files_done;
        // The planned sizes of the items so far: a rename out of the trash
        // moves no bytes, yet the bar has to advance.
        let mut bytes = ctx.progress().bytes_done;
        for source in &self.sources.clone() {
            ctx.wait_if_paused();
            // Whatever happened to them, the earlier items are finished.
            ctx.items_done(counted);
            if ctx.cancel.is_cancelled() {
                ctx.publish_progress();
                return Outcome::Cancelled;
            }
            let mut progress = ctx.progress();
            progress.bytes_done = progress.bytes_done.max(bytes);
            progress.current = Some(source.clone());
            let mut original = None;
            if let Ok(entry) = trash.stat(source) {
                bytes = bytes.saturating_add(entry.size.unwrap_or(0));
                // Its name in the trash is an id: show where it goes.
                if let Ok(path) = original_of(trash.as_ref(), source, &entry) {
                    progress.current = Some(Location::Local(path.clone()));
                    original = Some(path);
                }
            }
            let reported = (errors.len(), skipped.len());
            ctx.set_progress(progress);
            counted = counted.saturating_add(1);
            // What is copied inside an item is not an item of its own.
            ctx.count_entries_up_to(Some(counted.saturating_sub(1)));
            let (data, data_vfs) = trash
                .backing(source)
                .unwrap_or_else(|| (source.clone(), trash.clone()));
            let item = Item {
                source,
                trash: trash.as_ref(),
                data,
                data_vfs,
            };
            let result = self.restore_item(ctx, &item, &mut remembered, &mut errors, &mut skipped);
            ctx.count_entries_up_to(None);
            match result {
                Ok(()) => {
                    let left = !skipped.contains(source)
                        && errors.iter().all(|error| error.location != *source);
                    if left && let Some(recorder) = &self.undo {
                        // Of a merged folder, what was kept is still there.
                        let gone = trash.stat(source).is_err_and(|error| error.is_not_found());
                        recorder.left_trash(gone.then(|| source.clone()));
                    }
                }
                Err(VfsError::Cancelled) => {
                    ctx.publish_progress();
                    return Outcome::Cancelled;
                }
                Err(error) => errors.push(JobError {
                    location: source.clone(),
                    message: FailureText::of(&error),
                }),
            }
            // What is reported is named by where it was, not by the address
            // of its record in the trash.
            if let Some(original) = &original {
                for error in &mut errors[reported.0..] {
                    let named = named(&error.location, source, original);
                    let (address, name) = (error.location.to_string(), named.to_string());
                    error.message = error
                        .message
                        .clone()
                        .retold(|text| text.replace(&address, &name));
                    error.location = named;
                }
                for location in &mut skipped[reported.1..] {
                    *location = named(location, source, original);
                }
            }
        }
        self.remembered = remembered;
        ctx.items_done(counted);
        ctx.publish_progress();
        Outcome::from_results(errors, skipped)
    }
}

impl Restore {
    /// Restores one item. `Err(Cancelled)` ends the job.
    fn restore_item(
        &self,
        ctx: &mut JobCtx,
        item: &Item<'_>,
        remembered: &mut Remembered,
        errors: &mut Vec<JobError>,
        skipped: &mut Vec<Location>,
    ) -> Result<(), VfsError> {
        let source = item.source;
        let entry = item.trash.stat(source)?;
        let fail = |errors: &mut Vec<JobError>, message: String| {
            errors.push(JobError {
                location: source.clone(),
                message: message.into(),
            });
        };
        let target = match original_of(item.trash, source, &entry) {
            Ok(target) => target,
            Err(message) => {
                fail(errors, message);
                return Ok(());
            }
        };
        if let Some(parent) = target.parent()
            && let Err(error) = fs::create_dir_all(parent)
        {
            fail(
                errors,
                // Translators: {folder} is a folder path, {error} the reason.
                gettext("Could not create the folder {folder}: {error}")
                    .fill(&[("folder", &parent.display()), ("error", &error)]),
            );
            return Ok(());
        }
        let local = LocalVfs;
        let mut destination = Location::Local(target);
        // The folder it goes back to may be on another file system by now.
        let info = crate::parent_location(&destination).map(|folder| local.info(&folder));
        if let Some(info) = &info {
            match super::transfer::place(
                ctx,
                source,
                &destination,
                item.data_vfs.as_ref(),
                &local,
                info,
                false,
            )? {
                crate::names::Placed::Keep => {}
                crate::names::Placed::Renamed(renamed) => destination = renamed,
                crate::names::Placed::Skip(_) => {
                    skipped.push(source.clone());
                    return Ok(());
                }
            }
        }
        // The file that is there, under another name until the restored one is
        // in place; it goes back if that fails.
        let mut replaced: Option<RenamedAside> = None;
        let exists =
            matches!(&destination, Location::Local(path) if fs::symlink_metadata(path).is_ok());
        if exists {
            let folder = entry.is_dir();
            let there = local.stat(&destination)?;
            let folders = folder && there.is_dir_like();
            // The Recycle Bin does not show the files of a folder to merge.
            let replaceable = if folders {
                item.trash.backing(source).is_some()
            } else {
                !folder && !there.is_dir()
            };
            let answer = remembered.answer(replaceable).cloned();
            let answer = match answer
                .unwrap_or_else(|| self.ask(ctx, item, &destination, replaceable, folders))
            {
                Answer::ApplyToAll(answer) => {
                    remembered.remember(&answer, replaceable);
                    *answer
                }
                answer => answer,
            };
            match answer {
                Answer::Skip | Answer::Resume => {
                    skipped.push(source.clone());
                    return Ok(());
                }
                Answer::Abort
                | Answer::Delete
                | Answer::CopyTargets
                | Answer::TargetOwner
                | Answer::OriginalOwner
                | Answer::ApplyToAll(_)
                | Answer::Password(_) => return Err(VfsError::Cancelled),
                Answer::Rename(name) => {
                    destination = if name.is_empty() {
                        auto_rename(&destination, &local)?
                    } else {
                        conflict::free_sibling(&local, &destination, &name)?
                    };
                }
                Answer::RenameExisting(name) => {
                    let aside = conflict::rename_existing(&local, &destination, &name)?;
                    replaced = Some(RenamedAside::new(
                        Arc::new(LocalVfs),
                        destination.clone(),
                        aside,
                    ));
                    // It keeps its new name, unless the restore fails.
                    return self.bring_back(ctx, item, &destination, replaced, false, errors);
                }
                Answer::OverwriteOlder
                | Answer::OverwriteSmaller
                | Answer::OverwriteLarger
                | Answer::SkipSame => {
                    let ruling = conflict::ruling(
                        &answer,
                        item.data_vfs.as_ref(),
                        &item.data,
                        &local,
                        &destination,
                        false,
                    );
                    match ruling {
                        Ruling::Merge => {
                            return self.merge(
                                ctx,
                                item,
                                &destination,
                                Some(answer),
                                errors,
                                skipped,
                            );
                        }
                        Ruling::Replace => replaced = Some(put_aside(&destination)?),
                        Ruling::Keep => {
                            skipped.push(source.clone());
                            return Ok(());
                        }
                    }
                }
                Answer::Overwrite | Answer::Retry => {
                    if folders {
                        return self.merge(ctx, item, &destination, None, errors, skipped);
                    }
                    // As in a move, a folder and a file never replace each other.
                    if folder || there.is_dir() {
                        fail(
                            errors,
                            // Translators: {path} is the path an item is restored to.
                            gettext("Could not restore to {path}: a folder and a file cannot replace each other")
                                .fill(&[("path", &destination)]),
                        );
                        return Ok(());
                    }
                    replaced = Some(put_aside(&destination)?);
                }
            }
        }
        self.bring_back(ctx, item, &destination, replaced, true, errors)
    }

    /// The answer to the taken name of `destination`: by what can be
    /// `replaceable` (replaced, or merged into), and by `folders`, both being one.
    fn ask(
        &self,
        ctx: &mut JobCtx,
        item: &Item<'_>,
        destination: &Location,
        replaceable: bool,
        folders: bool,
    ) -> Answer {
        let src_meta = metadata_summary_with_vfs(&item.data, item.data_vfs.as_ref());
        let dst_meta = metadata_summary_with_vfs(destination, &LocalVfs);
        match self.options.conflict_policy {
            ConflictPolicy::Ask | ConflictPolicy::SkipSame if !replaceable => {
                let why = if folders {
                    Blocked::TrashedFolder
                } else if item
                    .trash
                    .stat(item.source)
                    .is_ok_and(|entry| entry.is_dir())
                {
                    Blocked::FolderOverFile
                } else {
                    Blocked::FileOverFolder
                };
                ctx.conflict_policy.answer().unwrap_or_else(|| {
                    ctx.ask(JobQuestion::NameTaken {
                        src: item.source.clone(),
                        dst: destination.clone(),
                        src_meta,
                        dst_meta,
                        why,
                    })
                })
            }
            ConflictPolicy::Ask | ConflictPolicy::SkipSame => ctx.ask_conflict_offering(
                item.source.clone(),
                destination.clone(),
                src_meta,
                dst_meta,
                conflict::offers(
                    item.data_vfs.as_ref(),
                    &item.data,
                    &LocalVfs,
                    destination,
                    false,
                ),
            ),
            policy => policy.answer().unwrap_or(Answer::Abort),
        }
    }

    /// Takes the whole item out of the trash to the free path `destination`.
    /// `discard`: the entry put aside goes once the item is there.
    fn bring_back(
        &self,
        ctx: &mut JobCtx,
        item: &Item<'_>,
        destination: &Location,
        mut replaced: Option<RenamedAside>,
        discard: bool,
        errors: &mut Vec<JobError>,
    ) -> Result<(), VfsError> {
        let Location::Local(path) = destination else {
            return Ok(());
        };
        let source = item.source;
        let failures = errors.len();
        let folder = item
            .data_vfs
            .stat(&item.data)
            .is_ok_and(|entry| entry.is_dir());
        // Back in place with only its record in the trash left over.
        let mut record_left = None;
        let rename = in_place::rename(ctx, source, folder, || {
            match item.trash.rename(source, destination) {
                Err(error) if has_arrived(item, destination) => {
                    record_left = Some(error);
                    Ok(())
                }
                renamed => renamed,
            }
        });
        if let Some(error) = record_left {
            errors.push(JobError {
                location: destination.clone(),
                message: FailureText::of(&error).map(|error| {
                    // Translators: {name} is a file or folder name, {error}
                    // the reason.
                    gettext("“{name}” was restored, but the record of its deletion could not be removed: {error}")
                        .fill(&[("name", &crate::ops::source_name(destination).to_string_lossy()), ("error", &error)])
                }),
            });
        }
        let moved = match rename {
            InPlace::Renamed => Ok(()),
            InPlace::Taken => return Err(super::late::taken(destination)),
            InPlace::Cancelled => return Err(VfsError::Cancelled),
            InPlace::Skipped(message) => {
                errors.push(not_restored(source, path, &message));
                return Ok(());
            }
            InPlace::CopyInstead(error) => match error {
                // Another file system than the trash's: copy, then delete from the trash.
                VfsError::Io { .. } | VfsError::Unsupported if item.trash.stat(source).is_ok() => {
                    let local = LocalVfs;
                    let info = local.info(
                        &crate::parent_location(destination)
                            .unwrap_or_else(|| Location::local("/")),
                    );
                    let mut to_fs = CopyDest::new(&local, &info);
                    to_fs.rename_refused = true;
                    copy_location_recursive_with_vfs(
                        &item.data,
                        destination,
                        ctx,
                        &self.options,
                        item.data_vfs.as_ref(),
                        &to_fs,
                    )
                    // On the disk before it leaves the trash.
                    .and_then(|()| {
                        copy_is_durable(path, destination).inspect_err(|_| {
                            // The item is still whole in the trash, and what
                            // was there gets its name back.
                            if replaced.is_some() && !folder {
                                let _ = fs::remove_file(path);
                            }
                        })
                    })
                    .map(|()| {
                        let skipped = to_fs.take_skipped();
                        remove_moved_source(
                            source,
                            item.trash,
                            skipped,
                            None,
                            false,
                            errors,
                            &ctx.cancel,
                        );
                    })
                }
                error => Err(error),
            },
        };
        match moved {
            Ok(()) => {
                if let Some(aside) = &mut replaced {
                    aside.keep_unrecorded(ctx);
                    if discard && let Err(error) = LocalVfs.remove(&aside.aside, false) {
                        errors.push(JobError {
                            location: aside.aside.clone(),
                            message: FailureText::of(&error),
                        });
                    }
                }
            }
            Err(VfsError::Cancelled) => return Err(VfsError::Cancelled),
            Err(error) => {
                errors.insert(
                    failures,
                    not_restored(source, path, &FailureText::of(&error)),
                );
            }
        }
        Ok(())
    }

    /// Merges the trashed folder into the folder at `destination`: it is copied,
    /// then what was copied leaves the trash. What `answer` keeps stays there, and
    /// the item with it.
    fn merge(
        &self,
        ctx: &mut JobCtx,
        item: &Item<'_>,
        destination: &Location,
        answer: Option<Answer>,
        errors: &mut Vec<JobError>,
        skipped: &mut Vec<Location>,
    ) -> Result<(), VfsError> {
        let source = item.source;
        if item.trash.backing(source).is_none() {
            errors.push(JobError {
                location: source.clone(),
                // Translators: {path} is the path an item is restored to.
                message: gettext("Could not restore to {path}: the folder cannot be merged into the one that is there")
                    .fill(&[("path", destination)]).into(),
            });
            return Ok(());
        }
        let local = LocalVfs;
        let info = local.info(destination);
        // Never writes into the trashed folder itself, reached through a link.
        let sources = Sources::new(std::slice::from_ref(&item.data), false);
        let mut to_fs = CopyDest::new(&local, &info);
        to_fs.guard(&sources);
        to_fs.merge_with(answer);
        let copied = copy_location_recursive_with_vfs(
            &item.data,
            destination,
            ctx,
            &self.options,
            item.data_vfs.as_ref(),
            &to_fs,
        );
        let mut same = to_fs.take_same();
        let merged = to_fs.take_merge();
        if let Err(error) = copied {
            // The trash still holds the whole item.
            errors.extend(to_fs.take_skipped());
            return Err(error);
        }
        let Some(mut merged) = merged else {
            return Ok(());
        };
        let failures = errors.len();
        if let Location::Local(path) = destination {
            copy_is_durable(path, destination)?;
        }
        if merged.kept.is_empty() && same.is_empty() {
            let skipped = to_fs.take_skipped();
            remove_moved_source(
                source,
                item.trash,
                skipped,
                None,
                false,
                errors,
                &ctx.cancel,
            );
        } else if matches!(item.data, Location::Local(_)) {
            merge::remove_copied(
                &item.data,
                item.data_vfs.as_ref(),
                to_fs.take_skipped(),
                None,
                false,
                &merged,
                errors,
                &ctx.cancel,
            );
        } else {
            // Nothing below an item can be removed there: it stays whole.
            errors.extend(to_fs.take_skipped());
        }
        for error in errors.iter_mut().skip(failures).chain(&mut same) {
            error.location = in_trash(source, &item.data, &error.location);
        }
        errors.append(&mut same);
        for kept in &mut merged.kept {
            *kept = in_trash(source, &item.data, kept);
        }
        skipped.extend(merged.kept_without(errors));
        Ok(())
    }
}

fn copy_is_durable(path: &std::path::Path, destination: &Location) -> Result<(), VfsError> {
    durable::make_durable(std::iter::once(path))
        .map_err(|error| VfsError::from_io(&destination.to_string(), error))
}

fn not_restored(source: &Location, path: &std::path::Path, error: &FailureText) -> JobError {
    JobError {
        location: source.clone(),
        message: error.map(|error| {
            // Translators: {path} is the path an item is restored to, {error} the reason.
            gettext("Could not restore to {path}: {error}")
                .fill(&[("path", &path.display()), ("error", &error)])
        }),
    }
}

/// Renames what is at `destination` out of the way, to be removed once the new
/// file is in place.
fn put_aside(destination: &Location) -> Result<RenamedAside, VfsError> {
    let aside = conflict::rename_existing(&LocalVfs, destination, "")?;
    Ok(RenamedAside::new(
        Arc::new(LocalVfs),
        destination.clone(),
        aside,
    ))
}

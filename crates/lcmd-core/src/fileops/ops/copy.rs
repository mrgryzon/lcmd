use std::path::Path;
use std::sync::Mutex;

use super::CopyOptions;
use super::blocked;
use super::conflict::{self, Resumed};
use super::filtered::{
    auto_rename, auto_rename_folder, filtered_plan, filtered_run, scan_location, source_name,
};
use super::follow;
use super::late::Destination;
use super::locations::{destination_name, location_is_within, reservation_target};
use super::merge;
use super::move_op::own_name_in_another_case;
use super::owner;
use super::same::{Sources, may_be_within};
use super::space::{self, Incoming};
use super::transfer::{
    CopyDest, copy_location_recursive_with_vfs, existing_entry, is_file, metadata_summary,
    metadata_summary_with_vfs, name_refused, place, unless_unreadable, unlock_archives, vanished,
};
use crate::clipboard_files::already_in;
use crate::comments::{CommentBatch, CommentSync};
use crate::i18n::gettext;
use crate::jobs::FailureText;
use crate::jobs::{
    Answer, ConflictPolicy, ErrorAction, ItemErrors, JobCtx, JobError, JobKind, LeftOutLinks,
    Operation, Outcome, Plan,
};
use crate::names::Placed;
use crate::policy::FsOperation;
use crate::undo::{Action, UndoRecorder};
use crate::{EntryKind, Location, VfsError};

#[derive(Clone, Debug)]
pub struct Copy {
    pub sources: Vec<Location>,
    pub target: Location,
    pub options: CopyOptions,
    apply_all: std::sync::Arc<Mutex<Option<Answer>>>,
    conflict_answers: std::sync::Arc<Mutex<std::collections::HashMap<Location, Answer>>>,
    undo: Option<UndoRecorder>,
    comment_sync: Option<CommentSync>,
    /// The items the plan counted for each source.
    planned: Vec<u64>,
    /// Whether each source is a folder, as the plan saw it.
    folders: Vec<Option<bool>>,
}

impl Copy {
    pub fn new(sources: Vec<Location>, target: Location) -> Self {
        Self {
            sources,
            target,
            options: CopyOptions::default(),
            apply_all: std::sync::Arc::new(Mutex::new(None)),
            conflict_answers: std::sync::Arc::new(Mutex::new(std::collections::HashMap::new())),
            undo: None,
            comment_sync: None,
            planned: Vec::new(),
            folders: Vec::new(),
        }
    }

    pub fn with_options(sources: Vec<Location>, target: Location, options: CopyOptions) -> Self {
        Self {
            sources,
            target,
            options,
            apply_all: std::sync::Arc::new(Mutex::new(None)),
            conflict_answers: std::sync::Arc::new(Mutex::new(std::collections::HashMap::new())),
            undo: None,
            comment_sync: None,
            planned: Vec::new(),
            folders: Vec::new(),
        }
    }
}

pub type CopyOperation = Copy;

/// Sources a job leaves out because the comment sync carries their content:
/// the `descript.ion` of a folder when other items of that folder are
/// copied or moved with it (copying it too would overwrite the comments of
/// the target folder).
pub(super) fn without_stray_comment_files(sources: &mut Vec<Location>, sync: CommentSync) {
    if sync.storage() != crate::config::CommentStorage::DescriptIon {
        return;
    }
    let all = sources.clone();
    sources.retain(|source| {
        let comment_file = matches!(source, Location::Local(_) | Location::Remote { .. })
            && source_name(source)
                .to_str()
                .is_some_and(crate::comments::is_file_name);
        !(comment_file
            && all.iter().any(|other| {
                other != source && crate::parent_location(other) == crate::parent_location(source)
            }))
    });
}

impl Copy {
    fn leave_comment_files_to_the_sync(&mut self) {
        if let Some(sync) = self.comment_sync {
            without_stray_comment_files(&mut self.sources, sync);
        }
    }
}

impl Operation for Copy {
    fn kind(&self) -> JobKind {
        JobKind::Copy
    }

    fn sources(&self) -> &[Location] {
        &self.sources
    }

    fn route(&self) -> Option<crate::jobs::Route> {
        crate::jobs::Route::of(&self.sources, Some(self.target.clone()))
    }
    fn set_undo(&mut self, recorder: UndoRecorder) {
        // A copy with a mask goes through the filtered path, which is not recorded.
        self.undo = Some(recorder);
    }
    fn locations(&self) -> Option<Vec<Location>> {
        let mut locations = self.sources.clone();
        locations.push(self.target.clone());
        locations.push(reservation_target(&self.target));
        Some(locations)
    }

    fn plan(&mut self, ctx: &JobCtx) -> Result<Plan, VfsError> {
        if self.options.conflict_policy == ConflictPolicy::SkipSame {
            ctx.skip_same_files();
        }
        ctx.start_target(&self.target);
        unlock_archives(std::slice::from_ref(&self.target), ctx)?;
        ctx.registry
            .check(FsOperation::Copy, &self.sources, Some(&self.target))
            .map_err(VfsError::Denied)?;
        if let Some(mask) = &self.options.mask {
            return filtered_plan(&self.sources, &self.target, &self.options, mask, ctx, false);
        }
        let mut bytes: u64 = 0;
        let mut files = 0u64;
        let cancel = &ctx.cancel;
        self.planned.clear();
        self.folders.clear();
        // What is not left out.
        let mut written = Vec::new();
        let mut aborted = false;
        let mut lost = Vec::new();
        let sources = Sources::new(&self.sources, self.options.follow_symlinks);
        // Once: on Windows it asks the volume, too slow for every source.
        let target_info = ctx.registry.info(&self.target);
        for src in &self.sources {
            let before = files;
            if cancel.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            let vfs = ctx.registry.resolve(src);
            let metadata = match ctx.with_archive_password(|| vfs.stat(src)) {
                Ok(metadata) => metadata,
                Err(error) if vanished(&error, src, vfs.as_ref()) => {
                    lost.push(error);
                    files += 1;
                    self.planned.push(1);
                    self.folders.push(None);
                    continue;
                }
                Err(error) => return Err(error),
            };
            let destination = destination_name(src, &self.target, &self.options, ctx)?;
            // Copied into its own folder: a new name, chosen when it runs.
            let in_place = self.duplicates(src);
            // Where case is ignored, `Docs` is `docs` itself: no second folder
            // can have that name.
            if metadata.is_dir()
                && self.sources.len() == 1
                && self.options.rename_mask.is_none()
                && own_name_in_another_case(ctx, src, &self.target, &target_info).is_some()
            {
                return Err(VfsError::Io {
                    location: destination.to_string(),
                    source: std::io::Error::other(gettext(
                        "a copy cannot differ from the original only in upper and lower case here",
                    )),
                });
            }
            if !in_place
                && metadata.is_dir()
                && destination != *src
                && (location_is_within(&destination, src, ctx)
                    || may_be_within(ctx, src, &self.target, &destination))
            {
                return Err(VfsError::Io {
                    location: destination.to_string(),
                    source: std::io::Error::other(crate::i18n::gettext(
                        "copying a folder into itself is not allowed",
                    )),
                });
            }
            if self.options.follow_symlinks && metadata.is_link() {
                // A link to a folder that the destination is inside of would
                // copy that folder into itself.
                if let Some(folder) = follow::linked_folder(ctx, src, &metadata)
                    && location_is_within(&destination, &folder, ctx)
                {
                    return Err(VfsError::Io {
                        location: destination.to_string(),
                        source: std::io::Error::other(crate::i18n::gettext(
                            "copying a folder into itself is not allowed",
                        )),
                    });
                }
                let scan = unless_unreadable(
                    follow::scan_following(ctx, vfs.as_ref(), src, &metadata),
                    src,
                    vfs.as_ref(),
                )?;
                files = files.saturating_add(scan.0);
                bytes = bytes.saturating_add(scan.1);
            } else if matches!(metadata.kind, EntryKind::Dir) {
                let scan = if self.options.follow_symlinks {
                    follow::scan_following(ctx, vfs.as_ref(), src, &metadata)
                } else {
                    scan_location(vfs.as_ref(), src, cancel)
                };
                let scan = unless_unreadable(scan, src, vfs.as_ref())?;
                files = files.saturating_add(scan.0);
                bytes = bytes.saturating_add(scan.1);
            } else {
                files += 1;
                bytes = bytes.saturating_add(metadata.size.unwrap_or(0));
            }
            self.planned.push(files - before);
            let folder = blocked::is_folder(src, &metadata, self.options.follow_symlinks);
            self.folders.push(Some(folder));
            written.push(src.clone());
            if in_place {
                continue;
            }

            // Conflict detection is up front, before any run-phase writes.
            let target_vfs = ctx.registry.resolve(&self.target);
            // A name the target refuses is asked about when its turn comes;
            // looking it up could fail for it.
            if crate::names::refuses(&destination, &target_info) {
                continue;
            }
            let existing = existing_entry(target_vfs.as_ref(), &destination)?;
            if existing.is_some()
                || (matches!(destination, Location::Local(_)) && destination == *src)
            {
                if self.options.conflict_policy.answer().is_some()
                    || self.apply_all.lock().unwrap().is_some()
                {
                    let answer = self.apply_all.lock().unwrap().clone();
                    if answer.or_else(|| self.options.conflict_policy.answer())
                        == Some(Answer::Skip)
                    {
                        written.pop();
                    }
                    continue;
                }
                let (existing, target) = match existing {
                    Some((existing, entry)) => (existing, Some(entry)),
                    None => (destination.clone(), None),
                };
                let clash = blocked::Clash {
                    folder: Some(folder),
                    target: target.as_ref(),
                    src,
                    src_vfs: vfs.as_ref(),
                    dst: &destination,
                    existing: &existing,
                    dst_vfs: target_vfs.as_ref(),
                };
                let answer = clash
                    .answer(ctx, &sources, &self.options, None)
                    .unwrap_or_else(|| {
                        ctx.ask_conflict_offering(
                            src.clone(),
                            existing.clone(),
                            metadata_summary(src, ctx),
                            metadata_summary_with_vfs(&existing, target_vfs.as_ref()),
                            conflict::offers(
                                vfs.as_ref(),
                                src,
                                target_vfs.as_ref(),
                                &existing,
                                true,
                            ),
                        )
                    });
                aborted |= matches!(&answer, Answer::Abort);
                if matches!(&answer, Answer::Skip)
                    || matches!(&answer, Answer::ApplyToAll(answer) if **answer == Answer::Skip)
                {
                    written.pop();
                }
                match answer {
                    Answer::ApplyToAll(answer) => {
                        *self.apply_all.lock().unwrap() = Some(*answer.clone());
                    }
                    answer => {
                        self.conflict_answers
                            .lock()
                            .unwrap()
                            .insert(destination, answer);
                    }
                }
            }
        }
        // With no source left there is nothing to go on with.
        if lost.len() == self.sources.len()
            && let Some(error) = lost.pop()
        {
            return Err(error);
        }
        if !aborted {
            owner::decide(
                ctx,
                &[owner::Written::new(written, &self.target)],
                self.options.follow_symlinks,
            )?;
        }
        // Room for it, asked about now that earlier jobs of the queue are done.
        let mut incoming = Incoming::of_bytes(bytes);
        if let Some(limit) = space::size_limit(ctx, &self.target) {
            for src in &self.sources {
                incoming.find_large(ctx, src, limit)?;
            }
        }
        space::confirm_room(ctx, &self.target, &self.options, &incoming, false)?;
        Ok(Plan { files, bytes })
    }

    fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
        if self.options.conflict_policy == ConflictPolicy::SkipSame {
            ctx.skip_same_files();
        }
        // For an archive that can only be read from its start to its end.
        let _pass = ctx
            .registry
            .archives()
            .start_pass_for(&self.sources, &ctx.cancel);
        let mut batch = CommentBatch::new(self.comment_sync);
        let outcome = self.run_items(ctx, &mut batch);
        let warning = batch.finish(&ctx.registry, &ctx.cancel);
        crate::comments::with_warning(outcome, warning)
    }

    fn set_comment_sync(&mut self, sync: CommentSync) {
        self.comment_sync = Some(sync);
        self.leave_comment_files_to_the_sync();
    }
}

impl Copy {
    /// The answer the user gave for every further conflict of this copy.
    pub(super) fn answer_to_all(&self) -> Option<Answer> {
        self.apply_all.lock().unwrap().clone()
    }

    /// Goes by `answer` in every conflict instead of asking.
    pub(super) fn answer_all_with(&self, answer: Answer) {
        *self.apply_all.lock().unwrap() = Some(answer);
    }

    fn duplicates(&self, source: &Location) -> bool {
        self.options.duplicate_in_place && already_in(source, &self.target)
    }

    fn run_items(&mut self, ctx: &mut JobCtx, batch: &mut CommentBatch) -> Outcome {
        if let Some(mask) = &self.options.mask {
            return filtered_run(
                &self.sources,
                &self.target,
                &self.options,
                mask,
                ctx,
                false,
                batch,
            );
        }
        let mut errors = Vec::new();
        let mut skipped = Vec::new();
        let mut links = LeftOutLinks::default();
        // Set when a cancel cut an item short. A cancel that arrives after the
        // last item was committed does not change the outcome: the files are
        // in place, so the job reports what is on disk.
        let mut interrupted = false;
        let target_vfs = ctx.registry.resolve(&self.target);
        let target_info = target_vfs.info(&self.target);
        // The count at the end of the sources before the current one.
        let mut counted = ctx.progress().files_done;
        let mut aborted = false;
        let sources = Sources::new(&self.sources, self.options.follow_symlinks);
        'sources: for (index, src) in self.sources.clone().into_iter().enumerate() {
            if ctx.cancel.is_cancelled() {
                return Outcome::Cancelled;
            }
            // Whatever happened to them, the earlier sources are finished.
            ctx.items_done(counted);
            let before = counted;
            counted = counted.saturating_add(self.planned.get(index).copied().unwrap_or(0));
            ctx.count_entries_up_to(Some(counted));
            ctx.wait_if_paused();
            let mut destination = match destination_name(&src, &self.target, &self.options, ctx) {
                Ok(destination) => destination,
                Err(error) => {
                    errors.push(JobError {
                        location: src,
                        message: FailureText::of(&error),
                    });
                    continue;
                }
            };
            if destination != src {
                let src_vfs = ctx.registry.resolve(&src);
                match place(
                    ctx,
                    &src,
                    &destination,
                    src_vfs.as_ref(),
                    target_vfs.as_ref(),
                    &target_info,
                    false,
                ) {
                    Ok(Placed::Keep) => {}
                    Ok(Placed::Renamed(renamed)) => destination = renamed,
                    Ok(Placed::Skip(_)) => {
                        skipped.push(src);
                        continue;
                    }
                    Err(VfsError::Cancelled) => return Outcome::Cancelled,
                    Err(error) => {
                        errors.push(JobError {
                            location: src,
                            message: FailureText::of(&error),
                        });
                        continue;
                    }
                }
            }
            let mut fresh = true;
            let in_place = self.duplicates(&src);
            if in_place {
                let folder = ctx
                    .registry
                    .resolve(&src)
                    .stat(&src)
                    .is_ok_and(|entry| entry.is_dir_like());
                let free = if folder {
                    auto_rename_folder(&destination, target_vfs.as_ref())
                } else {
                    auto_rename(&destination, target_vfs.as_ref())
                };
                destination = match free {
                    Ok(free) => free,
                    Err(error) => {
                        errors.push(JobError {
                            location: src,
                            message: FailureText::of(&error),
                        });
                        continue;
                    }
                };
            }
            // The free name is free: nothing to ask about.
            let existing = match existing_entry(target_vfs.as_ref(), &destination) {
                Ok(Some((existing, entry))) => Some((existing, Some(entry))),
                Ok(None) => (matches!(destination, Location::Local(_)) && destination == src)
                    .then(|| (destination.clone(), None)),
                Err(error) => {
                    errors.push(JobError {
                        location: src,
                        message: FailureText::of(&error),
                    });
                    continue;
                }
            };
            let mut replaced = false;
            // The old entry after "Rename the existing file", and the answer
            // "Resume".
            let mut aside: Option<conflict::RenamedAside> = None;
            let mut resume = false;
            // A conditional answer to a folder onto a folder.
            let mut merging = None;
            let mut merging_folder = false;
            if let Some((existing, target)) = existing {
                // Whatever was there is replaced or merged into: not undoable,
                // unless the copy gets a new name below.
                fresh = false;
                replaced = batch.enabled() && is_file(target_vfs.as_ref(), &existing);
                let given = self
                    .conflict_answers
                    .lock()
                    .unwrap()
                    .remove(&destination)
                    .or_else(|| self.apply_all.lock().unwrap().clone())
                    .or_else(|| self.options.conflict_policy.answer());
                let src_vfs = ctx.registry.resolve(&src);
                let clash = blocked::Clash {
                    folder: self.folders.get(index).copied().flatten(),
                    target: target.as_ref(),
                    src: &src,
                    src_vfs: src_vfs.as_ref(),
                    dst: &destination,
                    existing: &existing,
                    dst_vfs: target_vfs.as_ref(),
                };
                let answer = clash
                    .answer(ctx, &sources, &self.options, given)
                    .unwrap_or_else(|| {
                        ctx.ask_conflict_offering(
                            src.clone(),
                            existing.clone(),
                            metadata_summary(&src, ctx),
                            metadata_summary_with_vfs(&existing, target_vfs.as_ref()),
                            conflict::offers(
                                src_vfs.as_ref(),
                                &src,
                                target_vfs.as_ref(),
                                &existing,
                                true,
                            ),
                        )
                    });
                let answer = match answer {
                    Answer::ApplyToAll(answer) => {
                        *self.apply_all.lock().unwrap() = Some(*answer.clone());
                        *answer
                    }
                    answer => answer,
                };
                // Writing to the source, or renaming it away, is not offered
                // by any answer.
                let itself = match &answer {
                    Answer::Overwrite
                    | Answer::OverwriteOlder
                    | Answer::OverwriteSmaller
                    | Answer::OverwriteLarger
                    | Answer::SkipSame
                    | Answer::Resume
                    | Answer::Retry => sources.is_at(ctx, &src, &destination),
                    Answer::RenameExisting(_) => Sources::is_entry(ctx, &src, &existing),
                    _ => false,
                };
                if itself {
                    errors.push(Sources::report(&src));
                    continue;
                }
                // What is there is a folder: merged into, file by file.
                merging_folder = matches!(answer, Answer::Overwrite | Answer::Retry)
                    && target_vfs
                        .stat(&destination)
                        .is_ok_and(|entry| entry.is_dir_like());
                match answer {
                    Answer::Skip => {
                        skipped.push(src.clone());
                        continue;
                    }
                    Answer::Rename(name) => {
                        fresh = true;
                        replaced = false;
                        destination = if name.is_empty() {
                            match auto_rename(&destination, target_vfs.as_ref()) {
                                Ok(destination) => destination,
                                Err(error) => {
                                    errors.push(JobError {
                                        location: src.clone(),
                                        message: FailureText::of(&error),
                                    });
                                    continue;
                                }
                            }
                        } else {
                            // Security: a name from an archive must stay one component.
                            if matches!(src, Location::Archive { .. })
                                && Path::new(&name).file_name() != Some(std::ffi::OsStr::new(&name))
                            {
                                errors.push(JobError {
                                    location: src.clone(),
                                    message: gettext("Invalid conflict rename").into(),
                                });
                                continue;
                            }
                            match conflict::free_sibling(target_vfs.as_ref(), &destination, &name) {
                                Ok(destination) => destination,
                                Err(error) => {
                                    errors.push(JobError {
                                        location: src.clone(),
                                        message: FailureText::of(&error),
                                    });
                                    continue;
                                }
                            }
                        };
                    }
                    Answer::RenameExisting(name) => {
                        match conflict::rename_existing(target_vfs.as_ref(), &existing, &name) {
                            Ok(moved) => {
                                fresh = true;
                                replaced = false;
                                aside = Some(conflict::RenamedAside::new(
                                    target_vfs.clone(),
                                    existing.clone(),
                                    moved,
                                ));
                            }
                            Err(error) => {
                                errors.push(JobError {
                                    location: src.clone(),
                                    message: FailureText::of(&error),
                                });
                                continue;
                            }
                        }
                    }
                    Answer::Resume => resume = true,
                    answer @ (Answer::OverwriteOlder
                    | Answer::OverwriteSmaller
                    | Answer::OverwriteLarger
                    | Answer::SkipSame) => match conflict::ruling(
                        &answer,
                        ctx.registry.resolve(&src).as_ref(),
                        &src,
                        target_vfs.as_ref(),
                        &destination,
                        self.options.follow_symlinks,
                    ) {
                        // The time compared was not that of the source.
                        conflict::Ruling::Replace
                            if matches!(answer, Answer::OverwriteOlder) && ctx.is_undated(&src) =>
                        {
                            skipped.push(src.clone());
                            continue;
                        }
                        conflict::Ruling::Replace => {}
                        conflict::Ruling::Merge => merging = Some(answer),
                        conflict::Ruling::Keep => {
                            skipped.push(src.clone());
                            continue;
                        }
                    },
                    Answer::Overwrite | Answer::Retry => {}
                    Answer::Abort
                    | Answer::Delete
                    | Answer::CopyTargets
                    | Answer::TargetOwner
                    | Answer::OriginalOwner
                    | Answer::ApplyToAll(_)
                    | Answer::Password(_) => {
                        return Outcome::Cancelled;
                    }
                }
            }

            let src_vfs = ctx.registry.resolve(&src);
            let mut to_fs = CopyDest::new(target_vfs.as_ref(), &target_info);
            to_fs.guard(&sources);
            to_fs.rename_refused = true;
            let mut system_refused = false;
            let mut item_errors = ItemErrors::default();
            if merging.is_some() || merging_folder {
                to_fs.merge_with(merging);
            }
            batch.capture(&src, true);
            let start_bytes = ctx.progress().bytes_done;
            loop {
                let given = self.apply_all.lock().unwrap().clone();
                to_fs.names.expect(
                    fresh,
                    given.or_else(|| self.options.conflict_policy.answer()),
                );
                let result = if resume {
                    match conflict::resume_file(
                        &src,
                        &destination,
                        ctx,
                        &self.options,
                        src_vfs.as_ref(),
                        &to_fs,
                    ) {
                        Ok(Resumed::Done) => {
                            ctx.replaced(&destination);
                            Ok(())
                        }
                        Ok(Resumed::NotPartial) => {
                            match ctx.ask_not_partial_copy(src.clone(), destination.clone()) {
                                Answer::Overwrite => {
                                    resume = false;
                                    continue;
                                }
                                Answer::Skip => {
                                    skipped.push(src.clone());
                                    break;
                                }
                                _ => return Outcome::Cancelled,
                            }
                        }
                        Err(error) => Err(error),
                    }
                } else {
                    copy_location_recursive_with_vfs(
                        &src,
                        &destination,
                        ctx,
                        &self.options,
                        src_vfs.as_ref(),
                        &to_fs,
                    )
                };
                // Kept aside: a retry of the source records them anew.
                let left_out = to_fs.take_skipped();
                let itself = to_fs.left_out_itself(&src);
                let unsafe_links = to_fs.take_links();
                let same = to_fs.take_same();
                let mut late = to_fs.names.take_late();
                if let Some(answer) = late.for_all.take() {
                    *self.apply_all.lock().unwrap() = Some(answer);
                }
                late.settle(
                    &mut Destination {
                        at: &mut destination,
                        fresh: &mut fresh,
                        replaced: &mut replaced,
                        aside: &mut aside,
                    },
                    batch.enabled(),
                );
                match result {
                    Ok(()) if late.left_itself(&src) => {
                        skipped.push(src);
                        break;
                    }
                    Ok(()) => {
                        skipped.append(&mut late.left);
                        errors.extend(left_out);
                        links.append(unsafe_links);
                        let nothing = itself || same.iter().any(|error| error.location == src);
                        errors.extend(same);
                        if nothing {
                            break;
                        }
                        if let Some(renamed) = &mut aside {
                            if fresh && matches!(destination, Location::Local(_)) {
                                renamed.keep();
                            } else {
                                renamed.keep_unrecorded(ctx);
                            }
                        }
                        if let Some(merged) = to_fs.take_merge() {
                            merge::carry_comments(batch, &src, &merged);
                            skipped.extend(merged.kept_without(&errors));
                        }
                        batch.copied(&src, &destination, replaced);
                        if fresh && let Some(recorder) = &self.undo {
                            match &aside {
                                Some(renamed) => recorder.created_after_renaming(
                                    ctx,
                                    Action::Copy,
                                    &destination,
                                    &renamed.aside,
                                ),
                                None => recorder.created(ctx, Action::Copy, &destination),
                            }
                        }
                        break;
                    }
                    // Cancelled (also by "abort" on a refused entry): nothing to ask.
                    Err(VfsError::Cancelled) if ctx.cancel.is_cancelled() => {
                        errors.extend(left_out);
                        links.append(unsafe_links);
                        errors.extend(same);
                        interrupted = true;
                        break 'sources;
                    }
                    Err(error) if !system_refused && name_refused(&error, &destination) => {
                        system_refused = true;
                        match to_fs.place(ctx, &src, &destination, src_vfs.as_ref(), true) {
                            Ok(Placed::Renamed(renamed)) => {
                                destination = renamed;
                                fresh = true;
                                replaced = false;
                            }
                            Ok(Placed::Keep) => {}
                            Ok(Placed::Skip(_)) => {
                                errors.extend(left_out);
                                skipped.push(src);
                                break;
                            }
                            Err(_) => return Outcome::Cancelled,
                        }
                    }
                    Err(error) => {
                        interrupted |= matches!(error, VfsError::Cancelled);
                        let compat = crate::jobs::VfsErrorCompat::of(&error, &src);
                        match ctx.resolve_error(src.clone(), &compat, &mut item_errors) {
                            // Everything inside is copied again.
                            ErrorAction::Retry => {
                                to_fs.merge_rewind(merge::Mark::default());
                                ctx.rewind(before, start_bytes);
                            }
                            ErrorAction::Skip => {
                                errors.extend(left_out);
                                links.append(unsafe_links);
                                errors.extend(same);
                                errors.push(JobError {
                                    location: src,
                                    message: ctx.error_text(&compat),
                                });
                                // The others would fail the same way.
                                if ctx.is_target_lost(&self.target) {
                                    aborted = true;
                                    break 'sources;
                                }
                                break;
                            }
                            ErrorAction::Abort => {
                                errors.extend(left_out);
                                links.append(unsafe_links);
                                errors.extend(same);
                                errors.push(JobError {
                                    location: src,
                                    message: ctx.error_text(&compat),
                                });
                                aborted = true;
                                break 'sources;
                            }
                        }
                    }
                }
            }
        }
        ctx.count_entries_up_to(None);
        if !interrupted && !aborted {
            ctx.items_done(counted);
            ctx.publish_progress();
        }
        if interrupted && ctx.cancel.is_cancelled() {
            Outcome::Cancelled
        } else {
            Outcome::from_results(errors, skipped).with_links(links)
        }
    }
}

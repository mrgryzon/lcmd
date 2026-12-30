use std::cell::OnceCell;
use std::ffi::OsStr;
use std::fs::{self};
use std::time::Instant;

use super::MoveOptions;
use super::blocked;
use super::conflict::{self, Resumed};
use super::copy::without_stray_comment_files;
use super::durable::{self, Taken};
use super::filtered::{
    auto_rename, ensure_parent, filtered_plan, filtered_run, scan_location, source_name,
};
use super::follow;
use super::in_place::{self, InPlace};
use super::late::Destination;
use super::locations::{
    Resolved, destination_name, local_path, location_is_within, require_removable,
    reservation_target,
};
use super::merge;
use super::owner;
use super::same::{Sources, may_be_within};
use super::space::{self, Incoming};
use super::transfer::{
    CopyDest, copy_location_recursive_with_vfs, existing_entry, is_file, metadata_summary,
    metadata_summary_with_vfs, name_refused, place, unless_unreadable, unlock_archives, vanished,
};
use crate::comments::{CommentBatch, CommentSync};
use crate::fileops::fault::{self, Point};
use crate::i18n::gettext;
use crate::jobs::FailureText;
use crate::jobs::{
    Answer, ErrorAction, ItemErrors, JobCtx, JobError, JobKind, JobPhase, LeftOutLinks, Operation,
    Outcome, Plan,
};
use crate::names::Placed;
use crate::platform::folder_watch;
use crate::policy::{self, FsOperation};
use crate::undo::UndoRecorder;
use crate::{CancelToken, CaseSensitivity, FsInfo, Location, VfsCaps, VfsError};

#[derive(Clone, Debug)]
pub struct Move {
    pub sources: Vec<Location>,
    pub target: Location,
    pub options: MoveOptions,
    undo: Option<UndoRecorder>,
    comment_sync: Option<CommentSync>,
    /// What the plan counted for each source.
    planned: Vec<PlannedSource>,
    /// The answers for all to taken names; an undo hands them on.
    pub(crate) remembered: super::Remembered,
}

/// The share of one source in the plan of a move.
#[derive(Clone, Copy, Debug, Default)]
struct PlannedSource {
    items: u64,
    bytes: u64,
    /// Planned as a copy and a delete: its entries are counted one by one.
    copied: bool,
    /// Whether it is a folder, as the plan saw it.
    folder: Option<bool>,
}

impl Move {
    fn leave_comment_files_to_the_sync(&mut self) {
        if let Some(sync) = self.comment_sync {
            without_stray_comment_files(&mut self.sources, sync);
        }
    }

    pub fn new(sources: Vec<Location>, target: Location) -> Self {
        Self {
            sources,
            target,
            options: MoveOptions::default(),
            undo: None,
            comment_sync: None,
            planned: Vec::new(),
            remembered: super::Remembered::default(),
        }
    }
}

pub type MoveOperation = Move;

impl Operation for Move {
    fn kind(&self) -> JobKind {
        JobKind::Move
    }

    fn sources(&self) -> &[Location] {
        &self.sources
    }

    fn route(&self) -> Option<crate::jobs::Route> {
        crate::jobs::Route::of(&self.sources, Some(self.target.clone()))
    }
    fn set_undo(&mut self, recorder: UndoRecorder) {
        self.undo = Some(recorder);
    }
    fn locations(&self) -> Option<Vec<Location>> {
        let mut locations = self.sources.clone();
        locations.push(self.target.clone());
        locations.push(reservation_target(&self.target));
        Some(locations)
    }

    fn plan(&mut self, ctx: &JobCtx) -> Result<Plan, VfsError> {
        if self.options.copy_options.conflict_policy == crate::ConflictPolicy::SkipSame {
            ctx.skip_same_files();
        }
        ctx.start_target(&self.target);
        unlock_archives(std::slice::from_ref(&self.target), ctx)?;
        unlock_archives(&self.sources, ctx)?;
        ctx.registry
            .check(FsOperation::Move, &self.sources, Some(&self.target))
            .map_err(VfsError::Denied)?;
        // Before anything is copied: what was copied could not be taken away.
        for source in &self.sources {
            require_removable(ctx, source, true)?;
        }
        owner::keep_for_move(ctx, &self.target);
        if let Some(mask) = &self.options.copy_options.mask {
            return filtered_plan(
                &self.sources,
                &self.target,
                &self.options.copy_options,
                mask,
                ctx,
                true,
            );
        }
        // `docs` moved to `Docs` where case is ignored: the new name leads to
        // the folder itself, not to a folder to move it into (F2 says the same
        // with an exact destination).
        if let [source] = self.sources.as_slice()
            && self.options.copy_options.rename_mask.is_none()
            && let Some(renamed) = own_name_in_another_case(
                ctx,
                source,
                &self.target,
                &ctx.registry.info(&self.target),
            )
        {
            self.target = renamed;
            self.options.copy_options.exact_destination = true;
        }
        let mut plan = Plan::default();
        let limit = space::size_limit(ctx, &self.target);
        let mut incoming = Incoming::default();
        self.planned.clear();
        let mut lost = Vec::new();
        for src in &self.sources {
            let vfs = ctx.registry.resolve(src);
            let metadata = match vfs.stat(src) {
                Ok(metadata) => metadata,
                Err(error) if vanished(&error, src, vfs.as_ref()) => {
                    lost.push(error);
                    plan.files = plan.files.saturating_add(1);
                    self.planned.push(PlannedSource {
                        items: 1,
                        bytes: 0,
                        copied: false,
                        folder: None,
                    });
                    continue;
                }
                Err(error) => return Err(error),
            };
            let destination = destination_name(src, &self.target, &self.options.copy_options, ctx)?;
            if metadata.is_dir()
                && destination != *src
                && (location_is_within(&destination, src, ctx)
                    || may_be_within(ctx, src, &self.target, &destination))
                && !renames_itself(ctx, src, &destination, &ctx.registry.info(&self.target))
            {
                return Err(VfsError::Io {
                    location: destination.to_string(),
                    source: std::io::Error::other(crate::i18n::gettext(
                        "copying a folder into itself is not allowed",
                    )),
                });
            }
            let planned = planned_source(
                ctx,
                vfs.as_ref(),
                src,
                &destination,
                &metadata,
                self.options.copy_options.follow_symlinks,
            )?;
            plan.files = plan.files.saturating_add(planned.items);
            plan.bytes = plan.bytes.saturating_add(planned.bytes);
            let follow = self.options.copy_options.follow_symlinks;
            self.planned.push(PlannedSource {
                folder: Some(blocked::is_folder(src, &metadata, follow)),
                ..planned
            });
            // Only what leaves its file system is written anew.
            if destination != *src && space::crosses_devices(src, &destination) {
                incoming.add_tree(ctx, src, limit)?;
            }
        }
        // With no source left there is nothing to go on with.
        if lost.len() == self.sources.len()
            && let Some(error) = lost.pop()
        {
            return Err(error);
        }
        space::confirm_room(
            ctx,
            &self.target,
            &self.options.copy_options,
            &incoming,
            true,
        )?;
        Ok(plan)
    }

    fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
        if self.options.copy_options.conflict_policy == crate::ConflictPolicy::SkipSame {
            ctx.skip_same_files();
        }
        let _released = folder_watch::release_locations(&self.sources);
        let mut batch = CommentBatch::new(self.comment_sync);
        let outcome = self.run_items(ctx, &mut batch);
        // What a cancelled move says.
        ctx.set_moved(batch.moved_count());
        if let Some(recorder) = &self.undo {
            recorder.moved_from_trash(ctx, &self.sources);
        }
        let warning = batch.finish(&ctx.registry, &ctx.cancel);
        crate::comments::with_warning(outcome, warning)
    }

    fn set_comment_sync(&mut self, sync: CommentSync) {
        self.comment_sync = Some(sync);
        self.leave_comment_files_to_the_sync();
    }
}

impl Move {
    fn run_items(&mut self, ctx: &mut JobCtx, batch: &mut CommentBatch) -> Outcome {
        if let Some(mask) = &self.options.copy_options.mask {
            return filtered_run(
                &self.sources,
                &self.target,
                &self.options.copy_options,
                mask,
                ctx,
                true,
                batch,
            );
        }
        let mut report = Report::default();
        let mut waiting = Vec::new();
        let cancelled = self.move_sources(ctx, batch, &mut waiting, &mut report);
        // Also after a cancel: what was copied completely is moved.
        finish_waiting(&mut waiting, ctx, batch, self.undo.as_ref(), &mut report);
        if !report.unfinished.is_empty() {
            // "Cancelled" alone would not say that a copy is left.
            ctx.report_despite_cancel();
            report.errors.append(&mut report.unfinished);
        } else if cancelled {
            return Outcome::Cancelled;
        }
        ctx.publish_progress();
        Outcome::from_results(report.errors, report.skipped).with_links(report.links)
    }

    /// Moves the sources one after the other; those copied to a local place
    /// wait in `waiting` for [`finish_waiting`]. Returns whether it was
    /// cancelled.
    #[allow(clippy::too_many_lines)]
    fn move_sources(
        &mut self,
        ctx: &mut JobCtx,
        batch: &mut CommentBatch,
        waiting: &mut Vec<Copied>,
        report: &mut Report,
    ) -> bool {
        let sources = Sources::new(&self.sources, self.options.copy_options.follow_symlinks);
        let target_vfs = ctx.registry.resolve(&self.target);
        let target_info = target_vfs.info(&self.target);
        // Where the count and the bytes end after the sources before the
        // current one.
        let start = ctx.progress();
        let (mut counted, mut counted_bytes) = (start.files_done, start.bytes_done);
        let list = self.sources.clone();
        let mut next = 0;
        while let Some(src) = list.get(next) {
            let index = next;
            next += 1;
            ctx.wait_if_paused();
            if ctx.cancel.is_cancelled() {
                return true;
            }
            finish_sources(ctx, counted, counted_bytes);
            // A source inside a waiting one, or holding it, sees it gone as if
            // each were removed at once.
            // Resolved once here, not for each that waits.
            let resolved = OnceCell::new();
            let within = |copied: &Copied| {
                let resolved = resolved.get_or_init(|| Resolved::new(src, ctx));
                resolved.is_within(&copied.resolved) || copied.resolved.is_within(resolved)
            };
            if due(waiting) || waiting.iter().any(within) {
                finish_waiting(waiting, ctx, batch, self.undo.as_ref(), report);
            }
            let (before, before_bytes) = (counted, counted_bytes);
            let planned = self.planned.get(index).copied().unwrap_or_default();
            counted = counted.saturating_add(planned.items);
            counted_bytes = counted_bytes.saturating_add(planned.bytes);
            ctx.count_entries_up_to(planned.copied.then_some(counted));
            let mut dst = match destination_name(src, &self.target, &self.options.copy_options, ctx)
            {
                Ok(dst) => dst,
                Err(error) => {
                    report.errors.push(JobError {
                        location: src.clone(),
                        message: FailureText::of(&error),
                    });
                    continue;
                }
            };
            if &dst == src {
                continue;
            }
            // A plugin said to tell case apart may still lead to the source.
            let respelled = plugin_spelling(ctx, src, &dst) == Some(Spelled::Source);
            // A name the file system of the source already holds needs no look
            // when the item is only renamed on it, nor does a change of case.
            if !respelled
                && !is_case_only_rename(src, &dst, &target_info)
                && (source_name(src) != source_name(&dst) || space::crosses_devices(src, &dst))
            {
                let src_vfs = ctx.registry.resolve(src);
                match place(
                    ctx,
                    src,
                    &dst,
                    src_vfs.as_ref(),
                    target_vfs.as_ref(),
                    &target_info,
                    false,
                ) {
                    Ok(Placed::Keep) => {}
                    Ok(Placed::Renamed(renamed)) => dst = renamed,
                    Ok(Placed::Skip(_)) => {
                        report.skipped.push(src.clone());
                        continue;
                    }
                    Err(VfsError::Cancelled) => return true,
                    Err(error) => {
                        report.errors.push(JobError {
                            location: src.clone(),
                            message: FailureText::of(&error),
                        });
                        continue;
                    }
                }
            }
            // A name that differs only in case from the source's in the same folder
            // is the source itself on a case-insensitive file system: rename it in
            // place instead of reporting a conflict (overwriting would copy the file
            // onto itself and then remove it).
            if respelled || is_case_only_rename(src, &dst, &target_info) {
                let src_vfs = ctx.registry.resolve(src);
                let folder = src_vfs.stat(src).is_ok_and(|entry| entry.is_dir());
                let message = match in_place::rename(ctx, src, folder, || src_vfs.rename(src, &dst))
                {
                    InPlace::Renamed => {
                        batch.moved(src, &dst, false);
                        if let Some(recorder) = &self.undo {
                            recorder.moved(ctx, src, &dst);
                        }
                        None
                    }
                    InPlace::CopyInstead(error) => Some(FailureText::of(&error)),
                    InPlace::Skipped(message) => Some(message),
                    InPlace::Taken => None,
                    InPlace::Cancelled => return true,
                };
                report.errors.extend(message.map(|message| JobError {
                    location: src.clone(),
                    message,
                }));
                continue;
            }
            let existing = match existing_entry(target_vfs.as_ref(), &dst) {
                Ok(existing) => existing,
                Err(error) => {
                    report.errors.push(JobError {
                        location: src.clone(),
                        message: FailureText::of(&error),
                    });
                    continue;
                }
            };
            // The source itself under another spelling of a folder on a file
            // system that ignores case: nothing to move (overwriting would
            // copy it onto itself and then remove it).
            if existing
                .as_ref()
                .is_some_and(|(existing, _)| existing == src)
            {
                continue;
            }
            // An existing destination is replaced or merged into: not undoable,
            // unless the item gets a new name below.
            let mut fresh = existing.is_none();
            let mut replaced = false;
            // The old entry after "Rename the existing file", and the answer
            // "Resume" (copy the rest of the source, then remove it).
            let mut aside: Option<conflict::RenamedAside> = None;
            let mut resume = false;
            // A conditional answer to a folder onto a folder: merged by
            // copying, never renamed over what is there.
            let mut merging = None;
            let mut merging_folder = false;
            if let Some((existing, target)) = existing {
                replaced = batch.enabled() && is_file(target_vfs.as_ref(), &existing);
                let options = &self.options.copy_options;
                let given = self
                    .remembered
                    .answer(true)
                    .cloned()
                    .or_else(|| options.conflict_policy.answer());
                let src_vfs = ctx.registry.resolve(src);
                let clash = blocked::Clash {
                    folder: planned.folder,
                    target: Some(&target),
                    src,
                    src_vfs: src_vfs.as_ref(),
                    dst: &dst,
                    existing: &existing,
                    dst_vfs: target_vfs.as_ref(),
                };
                let answer = clash
                    .answer(ctx, &sources, options, given)
                    .unwrap_or_else(|| {
                        ctx.ask_conflict_offering(
                            src.clone(),
                            existing.clone(),
                            metadata_summary(src, ctx),
                            metadata_summary_with_vfs(&existing, target_vfs.as_ref()),
                            conflict::offers(
                                src_vfs.as_ref(),
                                src,
                                target_vfs.as_ref(),
                                &existing,
                                true,
                            ),
                        )
                    });
                let answer = match answer {
                    Answer::ApplyToAll(answer) => {
                        self.remembered.remember(&answer, true);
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
                    | Answer::Retry => sources.is_at(ctx, src, &dst),
                    Answer::RenameExisting(_) => Sources::is_entry(ctx, src, &existing),
                    _ => false,
                };
                if itself {
                    report.errors.push(Sources::report(src));
                    continue;
                }
                merging_folder = matches!(answer, Answer::Overwrite | Answer::Retry)
                    && target_vfs.stat(&dst).is_ok_and(|entry| entry.is_dir_like());
                dst = match answer {
                    Answer::Skip => {
                        report.skipped.push(src.clone());
                        continue;
                    }
                    Answer::Abort
                    | Answer::Delete
                    | Answer::CopyTargets
                    | Answer::TargetOwner
                    | Answer::OriginalOwner
                    | Answer::ApplyToAll(_)
                    | Answer::Password(_) => {
                        return true;
                    }
                    Answer::Rename(name) => {
                        fresh = true;
                        replaced = false;
                        if name.is_empty() {
                            match auto_rename(&dst, target_vfs.as_ref()) {
                                Ok(dst) => dst,
                                Err(error) => {
                                    report.errors.push(JobError {
                                        location: src.clone(),
                                        message: FailureText::of(&error),
                                    });
                                    continue;
                                }
                            }
                        } else {
                            match conflict::free_sibling(target_vfs.as_ref(), &dst, &name) {
                                Ok(dst) => dst,
                                Err(error) => {
                                    report.errors.push(JobError {
                                        location: src.clone(),
                                        message: FailureText::of(&error),
                                    });
                                    continue;
                                }
                            }
                        }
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
                                dst.clone()
                            }
                            Err(error) => {
                                report.errors.push(JobError {
                                    location: src.clone(),
                                    message: FailureText::of(&error),
                                });
                                continue;
                            }
                        }
                    }
                    Answer::Resume => {
                        resume = true;
                        dst.clone()
                    }
                    answer @ (Answer::OverwriteOlder
                    | Answer::OverwriteSmaller
                    | Answer::OverwriteLarger
                    | Answer::SkipSame) => match conflict::ruling(
                        &answer,
                        ctx.registry.resolve(src).as_ref(),
                        src,
                        target_vfs.as_ref(),
                        &dst,
                        self.options.copy_options.follow_symlinks,
                    ) {
                        conflict::Ruling::Replace => dst.clone(),
                        conflict::Ruling::Merge => {
                            merging = Some(answer);
                            dst.clone()
                        }
                        conflict::Ruling::Keep => {
                            report.skipped.push(src.clone());
                            continue;
                        }
                    },
                    Answer::Overwrite | Answer::Retry => dst.clone(),
                };
            }
            // Onto a folder, or a folder onto what exists, there is nothing to
            // rename: the two are merged or replaced by copying. Windows answers
            // such a rename as it answers one of a folder in use.
            let onto = !fresh
                && (target_vfs.stat(&dst).is_ok_and(|entry| entry.is_dir())
                    || ctx
                        .registry
                        .resolve(src)
                        .stat(src)
                        .is_ok_and(|entry| entry.is_dir()));
            if !resume
                && !onto
                && merging.is_none()
                && local_path(ctx, src).is_none()
                && matches!((src, &dst), (Location::Local(_), Location::Local(_)))
                && target_info.allows(VfsCaps::MOVE)
            {
                // Local files through the elevation helper: renamed there when
                // both are on one file system, else copied below.
                let src_vfs = ctx.registry.resolve(src);
                if std::sync::Arc::ptr_eq(&src_vfs, &target_vfs) {
                    if let Err(error) = ensure_parent(ctx, target_vfs.as_ref(), &dst) {
                        report.errors.push(JobError {
                            location: src.clone(),
                            message: FailureText::of(&error),
                        });
                        continue;
                    }
                    let folder = src_vfs.stat(src).is_ok_and(|entry| entry.is_dir());
                    let to = target_vfs.as_ref();
                    match in_place::rename_through(ctx, src, folder, to, &dst, fresh) {
                        InPlace::Renamed => {
                            if !fresh {
                                ctx.replaced(&dst);
                            }
                            batch.moved(src, &dst, replaced);
                            record_moved(self.undo.as_ref(), ctx, src, &dst, fresh, &mut aside);
                            continue;
                        }
                        InPlace::CopyInstead(_) => {}
                        InPlace::Taken => {
                            // Something came there meanwhile: from the start.
                            if let Some(renamed) = &mut aside {
                                renamed.keep_unrecorded(ctx);
                            }
                            (next, counted, counted_bytes) = (index, before, before_bytes);
                            continue;
                        }
                        InPlace::Skipped(message) => {
                            report.errors.push(JobError {
                                location: src.clone(),
                                message,
                            });
                            continue;
                        }
                        InPlace::Cancelled => return true,
                    }
                }
            }
            if !resume
                && !onto
                && merging.is_none()
                && let (Some(src_path), Some(dst_path)) =
                    (local_path(ctx, src), local_path(ctx, &dst))
            {
                let mut item_errors = ItemErrors::default();
                if let Err(error) = ctx.make_target_ready(dst_path) {
                    let compat = crate::jobs::VfsErrorCompat::of(&error, src);
                    match ctx.resolve_error(src.clone(), &compat, &mut item_errors) {
                        ErrorAction::Retry => {
                            (next, counted, counted_bytes) = (index, before, before_bytes);
                            continue;
                        }
                        ErrorAction::Skip => report.errors.push(JobError {
                            location: src.clone(),
                            message: ctx.error_text(&compat),
                        }),
                        ErrorAction::Abort => return true,
                    }
                    if ctx.is_target_lost(&self.target) {
                        break;
                    }
                    continue;
                }
                if let Ok(metadata) = fs::symlink_metadata(src_path) {
                    let folder = metadata.is_dir();
                    match in_place::rename_local(ctx, src, folder, src_path, dst_path, fresh) {
                        InPlace::Renamed => {
                            if !fresh {
                                ctx.replaced(&dst);
                            }
                            batch.moved(src, &dst, replaced);
                            record_moved(self.undo.as_ref(), ctx, src, &dst, fresh, &mut aside);
                            continue;
                        }
                        InPlace::CopyInstead(_) => {}
                        InPlace::Taken => {
                            // Something came there meanwhile: from the start.
                            if let Some(renamed) = &mut aside {
                                renamed.keep_unrecorded(ctx);
                            }
                            (next, counted, counted_bytes) = (index, before, before_bytes);
                            continue;
                        }
                        InPlace::Skipped(message) => {
                            report.errors.push(JobError {
                                location: src.clone(),
                                message,
                            });
                            continue;
                        }
                        InPlace::Cancelled => return true,
                    }
                }
            }
            // Within one archive changed in place: renamed, not copied (the
            // backend says `Unsupported` across archives).
            if fresh
                && !resume
                && target_info.allows(VfsCaps::MOVE)
                && matches!(
                    (src, &dst),
                    (Location::Archive { .. }, Location::Archive { .. })
                )
            {
                match target_vfs.rename(src, &dst) {
                    Ok(()) => {
                        if let Some(renamed) = &mut aside {
                            renamed.keep_unrecorded(ctx);
                        }
                        continue;
                    }
                    Err(VfsError::Unsupported) => {}
                    Err(error) => {
                        report.errors.push(JobError {
                            location: src.clone(),
                            message: FailureText::of(&error),
                        });
                        continue;
                    }
                }
            }
            // Before anything is copied: the source could not be taken away.
            match refuse_mounted(ctx, src) {
                Err(VfsError::Cancelled) => return true,
                Err(error @ VfsError::Mounted(_)) => {
                    report.errors.push(JobError {
                        location: src.clone(),
                        message: FailureText::of(&error),
                    });
                    continue;
                }
                // Anything else the copy runs into by itself.
                _ => {}
            }
            if durable::replaces_waiting(ctx, &dst, waiting.iter().map(|copied| &copied.dst)) {
                finish_waiting(waiting, ctx, batch, self.undo.as_ref(), report);
            }
            let src_vfs = ctx.registry.resolve(src);
            let mut to_fs = CopyDest::new(target_vfs.as_ref(), &target_info);
            to_fs.guard(&sources);
            to_fs.rename_refused = true;
            to_fs.track(ctx);
            let mut system_refused = false;
            let mut item_errors = ItemErrors::default();
            batch.capture(
                src,
                merging.is_some() || merging_folder || on_other_device(src, &dst),
            );
            if merging.is_some() || merging_folder {
                to_fs.merge_with(merging);
            }
            let start_bytes = ctx.progress().bytes_done;
            let mut target_lost = false;
            loop {
                let given = self.remembered.answer(true).cloned();
                to_fs.names.expect(
                    fresh,
                    given.or_else(|| self.options.copy_options.conflict_policy.answer()),
                );
                let result = if resume {
                    match to_fs.noting(src, &dst, || {
                        conflict::resume_file(
                            src,
                            &dst,
                            ctx,
                            &self.options.copy_options,
                            src_vfs.as_ref(),
                            &to_fs,
                        )
                    }) {
                        Ok(Resumed::Done) => {
                            ctx.replaced(&dst);
                            Ok(())
                        }
                        Ok(Resumed::NotPartial) => {
                            match ctx.ask_not_partial_copy(src.clone(), dst.clone()) {
                                Answer::Overwrite => {
                                    resume = false;
                                    continue;
                                }
                                Answer::Skip => {
                                    report.skipped.push(src.clone());
                                    break;
                                }
                                _ => return true,
                            }
                        }
                        Err(error) => Err(error),
                    }
                } else {
                    copy_location_recursive_with_vfs(
                        src,
                        &dst,
                        ctx,
                        &self.options.copy_options,
                        src_vfs.as_ref(),
                        &to_fs,
                    )
                };
                // The move of a link that is left out ends here.
                let itself = to_fs.left_out_itself(src);
                let unsafe_links = to_fs.take_links();
                let mut late = to_fs.names.take_late();
                if let Some(answer) = late.for_all.take() {
                    self.remembered.remember(&answer, true);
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
                // What was left out for something that came there stays at the
                // source, and the folders it is in with it.
                let incomplete = !unsafe_links.is_empty() || !late.left.is_empty();
                match result {
                    Ok(()) if late.left_itself(src) => {
                        report.skipped.push(src.clone());
                        break;
                    }
                    Ok(()) => {
                        report.links.append(unsafe_links);
                        if itself {
                            break;
                        }
                        report.skipped.append(&mut late.left);
                        let same = to_fs.take_same();
                        if same.iter().any(|error| error.location == *src) {
                            report.errors.extend(same);
                            break;
                        }
                        let copied = Copied {
                            src: src.clone(),
                            resolved: resolved
                                .into_inner()
                                .unwrap_or_else(|| Resolved::new(src, ctx)),
                            dst: dst.clone(),
                            src_vfs: src_vfs.clone(),
                            skipped: to_fs.take_skipped(),
                            incomplete,
                            same,
                            merged: to_fs.take_merge(),
                            taken: to_fs.take_taken(),
                            bytes: ctx.progress().bytes_done.saturating_sub(start_bytes),
                            fresh,
                            replaced,
                            aside: aside.take(),
                            since: Instant::now(),
                        };
                        let local = matches!(dst, Location::Local(_));
                        waiting.push(copied);
                        // Elsewhere there is nothing to wait for.
                        if !local {
                            finish_waiting(waiting, ctx, batch, self.undo.as_ref(), report);
                        }
                        break;
                    }
                    Err(VfsError::Cancelled) => return true,
                    Err(error) if !system_refused && name_refused(&error, &dst) => {
                        system_refused = true;
                        match to_fs.place(ctx, src, &dst, src_vfs.as_ref(), true) {
                            Ok(Placed::Renamed(renamed)) => {
                                dst = renamed;
                                fresh = true;
                                replaced = false;
                            }
                            Ok(Placed::Keep) => {}
                            Ok(Placed::Skip(_)) => {
                                report.skipped.push(src.clone());
                                break;
                            }
                            Err(_) => return true,
                        }
                    }
                    Err(error) => {
                        let compat = crate::jobs::VfsErrorCompat::of(&error, src);
                        match ctx.resolve_error(src.clone(), &compat, &mut item_errors) {
                            ErrorAction::Retry => {
                                // Recorded anew by the retry.
                                to_fs.take_skipped();
                                to_fs.take_same();
                                to_fs.merge_rewind(merge::Mark::default());
                                ctx.rewind(before, start_bytes);
                            }
                            ErrorAction::Skip => {
                                report.links.append(unsafe_links);
                                report.errors.extend(to_fs.take_skipped());
                                report.errors.extend(to_fs.take_same());
                                report.errors.push(JobError {
                                    location: src.clone(),
                                    message: ctx.error_text(&compat),
                                });
                                target_lost = ctx.is_target_lost(&self.target);
                                break;
                            }
                            ErrorAction::Abort => return true,
                        }
                    }
                }
            }
            // The others would fail the same way.
            if target_lost {
                break;
            }
        }
        ctx.count_entries_up_to(None);
        finish_sources(ctx, counted, counted_bytes);
        false
    }
}

/// What a move reports.
#[derive(Default)]
struct Report {
    errors: Vec<JobError>,
    skipped: Vec<Location>,
    links: LeftOutLinks,
    /// Copies that a Cancel left unfinished and that are still there.
    unfinished: Vec<JobError>,
}

/// A source that is copied and not yet removed.
struct Copied {
    src: Location,
    resolved: Resolved,
    dst: Location,
    src_vfs: std::sync::Arc<dyn crate::Vfs>,
    /// What inside it was not copied.
    skipped: Vec<JobError>,
    incomplete: bool,
    same: Vec<JobError>,
    merged: Option<merge::Merge>,
    taken: Option<Taken>,
    bytes: u64,
    fresh: bool,
    replaced: bool,
    aside: Option<conflict::RenamedAside>,
    since: Instant,
}

fn due(waiting: &[Copied]) -> bool {
    durable::due(
        waiting.len(),
        waiting.iter().map(|copied| copied.bytes).sum(),
        waiting.first().map(|copied| copied.since),
    )
}

/// Writes the waiting copies to their disk, then removes their sources. After a
/// Cancel while they are written, the sources stay and the copies go.
fn finish_waiting(
    waiting: &mut Vec<Copied>,
    ctx: &JobCtx,
    batch: &mut CommentBatch,
    undo: Option<&UndoRecorder>,
    report: &mut Report,
) {
    if waiting.is_empty() {
        return;
    }
    let cancelled_before = ctx.cancel.is_cancelled();
    let durable = {
        let _phase = waiting
            .last()
            .map(|copied| ctx.enter_phase(JobPhase::Finishing, &copied.dst));
        durable::make_durable_unless_cancelled(
            ctx,
            waiting
                .iter()
                .map(|copied| (&copied.dst, copied.taken.as_ref())),
        )
    };
    let Some(durable) = durable else {
        for copied in waiting.drain(..) {
            give_up(copied, ctx, batch, report);
        }
        return;
    };
    for (number, copied) in waiting.drain(..).enumerate() {
        if let Some(error) = durable::why_unwritten(&durable, number) {
            report
                .errors
                .push(durable::kept_unwritten(&copied.src, error));
            keep_source(copied, ctx, batch, report);
        } else if !cancelled_before && ctx.cancel.is_cancelled() {
            // Both are whole, and no source is removed after a Cancel.
            keep_source(copied, ctx, batch, report);
        } else {
            remove_copy_source(copied, ctx, batch, undo, report);
        }
    }
}

/// The source of `copied` stays: that makes it a copy, for the comments too.
fn keep_source(mut copied: Copied, ctx: &JobCtx, batch: &mut CommentBatch, report: &mut Report) {
    report.errors.append(&mut copied.skipped);
    report.errors.append(&mut copied.same);
    batch.copied(&copied.src, &copied.dst, copied.replaced);
    if let Some(merged) = copied.merged.take() {
        merge::carry_comments(batch, &copied.src, &merged);
        report.skipped.extend(merged.kept_without(&report.errors));
    }
    if let Some(renamed) = &mut copied.aside {
        renamed.keep_unrecorded(ctx);
    }
}

/// A copy that is not known to be on its disk when the job is cancelled: it is
/// removed where it is all new, else named. The source stays.
fn give_up(copied: Copied, ctx: &JobCtx, batch: &mut CommentBatch, report: &mut Report) {
    let local = matches!(copied.dst, Location::Local(_));
    if local
        && copied.fresh
        && copied.merged.is_none()
        && copied.same.is_empty()
        && copied
            .taken
            .as_ref()
            .is_some_and(|taken| taken.remove_copies(&copied.src))
    {
        // Dropped with `copied`: an entry renamed to make room gets its name
        // back.
        return;
    }
    if local {
        report
            .unfinished
            .push(durable::unfinished_copy(&copied.dst));
    }
    keep_source(copied, ctx, batch, report);
}

fn remove_copy_source(
    mut copied: Copied,
    ctx: &JobCtx,
    batch: &mut CommentBatch,
    undo: Option<&UndoRecorder>,
    report: &mut Report,
) {
    let (src, dst) = (copied.src.clone(), copied.dst.clone());
    let errors = &mut report.errors;
    let failures = errors.len();
    let same = std::mem::take(&mut copied.same);
    let inside = std::mem::take(&mut copied.skipped);
    // What is the source itself, or was kept by the rule, stays: then only what
    // was copied is removed.
    let merged = copied.merged.take();
    let stayed = !same.is_empty()
        || merged
            .as_ref()
            .is_some_and(|merged| !merged.kept.is_empty());
    // After a merge of local folders one item at a time, so that what cannot be
    // removed is named.
    let one_by_one = merged.is_some() && matches!(src, Location::Local(_));
    let taken = copied.taken.as_ref();
    if !stayed && !one_by_one {
        remove_moved_source(
            &src,
            copied.src_vfs.as_ref(),
            inside,
            taken,
            copied.incomplete,
            errors,
            &ctx.cancel,
        );
    } else if let Some(merged) = &merged {
        merge::remove_copied(
            &src,
            copied.src_vfs.as_ref(),
            inside,
            taken,
            copied.incomplete,
            merged,
            errors,
            &ctx.cancel,
        );
    } else {
        errors.extend(inside);
    }
    errors.extend(same);
    if let Some(merged) = merged {
        merge::carry_comments(batch, &src, &merged);
        report.skipped.extend(merged.kept_without(errors));
    }
    let moved = errors.len() == failures && !stayed;
    if moved {
        batch.moved(&src, &dst, copied.replaced);
        record_moved(undo, ctx, &src, &dst, copied.fresh, &mut copied.aside);
    } else {
        // A source that stayed behind makes this a copy, not a move.
        batch.copied(&src, &dst, copied.replaced);
        if let Some(renamed) = &mut copied.aside {
            renamed.keep_unrecorded(ctx);
        }
    }
}

/// What a move of `src` to `destination` counts in its plan. A rename in one
/// step is one item with no bytes to transfer; what has to be copied counts
/// what a copy counts.
fn planned_source(
    ctx: &JobCtx,
    vfs: &dyn crate::Vfs,
    src: &Location,
    destination: &Location,
    metadata: &crate::Entry,
    follow_symlinks: bool,
) -> Result<PlannedSource, VfsError> {
    let renamed = destination == src
        || match (src, destination) {
            // A folder is not renamed onto a folder that holds something: the
            // two are merged by copying.
            (Location::Local(_), Location::Local(to)) => {
                !(space::crosses_devices(src, destination) || metadata.is_dir() && to.is_dir())
            }
            (
                Location::Archive { container, .. },
                Location::Archive {
                    container: other, ..
                },
            ) => container == other,
            _ => false,
        };
    if renamed {
        return Ok(PlannedSource {
            items: 1,
            bytes: 0,
            copied: false,
            folder: None,
        });
    }
    let follows_link =
        follow_symlinks && metadata.is_link() && !matches!(src, Location::Archive { .. });
    let (items, bytes) = if follows_link || (metadata.is_dir() && follow_symlinks) {
        unless_unreadable(follow::scan_following(ctx, vfs, src, metadata), src, vfs)?
    } else if metadata.is_dir() {
        unless_unreadable(scan_location(vfs, src, &ctx.cancel), src, vfs)?
    } else {
        (1, metadata.size.unwrap_or(0))
    };
    Ok(PlannedSource {
        items,
        bytes,
        copied: true,
        folder: None,
    })
}

/// Counts the sources finished so far; the bytes of a source that was renamed
/// or left out count as done with it.
fn finish_sources(ctx: &JobCtx, items: u64, bytes: u64) {
    let mut progress = ctx.progress();
    if bytes > progress.bytes_done {
        progress.bytes_done = bytes;
        ctx.set_progress(progress);
    }
    ctx.items_done(items);
}

/// Records the undo of a finished move of `src` to `dst`: a plain move when
/// `fresh`, and with the old entry that was renamed to make room
/// ("Rename the existing file"), which then stays under its new name.
fn record_moved(
    recorder: Option<&UndoRecorder>,
    ctx: &JobCtx,
    src: &Location,
    dst: &Location,
    fresh: bool,
    aside: &mut Option<conflict::RenamedAside>,
) {
    if let Some(renamed) = aside {
        renamed.keep();
        if let Some(recorder) = recorder {
            recorder.moved_after_renaming(ctx, src, dst, &renamed.aside);
        }
    } else if fresh && let Some(recorder) = recorder {
        recorder.moved(ctx, src, dst);
    }
}

/// Whether moving `src` to `dst` crosses file systems (a copy and a delete,
/// not a rename), as far as local devices tell; true when unknown.
pub(super) fn on_other_device(src: &Location, dst: &Location) -> bool {
    #[cfg(unix)]
    if let (Location::Local(from), Location::Local(to)) = (src, dst) {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(from), Some(Ok(to))) = (
            fs::symlink_metadata(from),
            to.parent().map(fs::symlink_metadata),
        ) {
            return from.dev() != to.dev();
        }
    }
    #[cfg(windows)]
    if let (Location::Local(from), Location::Local(to)) = (src, dst)
        && let (Some(from), Some(to)) = (
            space::volume_serial(from),
            to.parent().and_then(space::volume_serial),
        )
    {
        return from != to;
    }
    let _ = (src, dst);
    true
}

/// [`VfsError::Mounted`] when something is mounted at the local `src` or inside,
/// so that it cannot be removed after its copy.
fn refuse_mounted(ctx: &JobCtx, src: &Location) -> Result<(), VfsError> {
    match (src, ctx.registry.elevation()) {
        (Location::Local(_), Some(helper)) => helper.refuse_mounted(src, &ctx.cancel),
        (Location::Local(path), None) => crate::vfs::refuse_mounted(path, &ctx.cancel),
        _ => Ok(()),
    }
}

/// The path of a local location, for the fault points of the tests.
pub(super) fn path_of(location: &Location) -> &std::path::Path {
    match location {
        Location::Local(path) => path,
        _ => std::path::Path::new(""),
    }
}

/// Removes a moved source after its copy, unless entries inside it were skipped
/// (they exist only in the source then) or links in it were left out
/// (`incomplete`); the skipped entries become job errors.
pub(super) fn remove_moved_source(
    src: &Location,
    src_vfs: &dyn crate::Vfs,
    skipped: Vec<JobError>,
    taken: Option<&Taken>,
    incomplete: bool,
    errors: &mut Vec<JobError>,
    cancel: &CancelToken,
) {
    if skipped.is_empty() && !incomplete {
        if let Some(taken) = taken {
            let kept = taken.kept_in(src, src_vfs, cancel);
            if !kept.is_empty() {
                errors.extend(kept);
                return;
            }
        }
        if let Err(error) = fault::hit(Point::Unlink, path_of(src))
            .map_err(|error| VfsError::from_io(&src.to_string(), error))
            .and_then(|()| src_vfs.remove(src, true))
        {
            errors.push(JobError {
                location: src.clone(),
                message: FailureText::of(&error),
            });
        }
        return;
    }
    errors.extend(skipped);
    errors.push(JobError {
        location: src.clone(),
        message: gettext("The source was kept because some of its items were not moved").into(),
    });
}

/// Whether `dst` is the entry `src` itself, for which [`is_case_only_rename`] finds
/// another case of its name. A link to it is not.
fn renames_itself(ctx: &JobCtx, src: &Location, dst: &Location, info: &FsInfo) -> bool {
    is_case_only_rename(src, dst, info) && Sources::is_entry(ctx, src, dst)
}

/// Where `target` is `src` under another case of its name, as a new name typed
/// for it: that name in the folder of `src`, however `target` spells the folder.
/// `None` for any other target, also an existing folder of that name elsewhere.
pub(super) fn own_name_in_another_case(
    ctx: &JobCtx,
    src: &Location,
    target: &Location,
    info: &FsInfo,
) -> Option<Location> {
    let (name, new_name) = (source_name(src), source_name(target));
    if name == new_name {
        return None;
    }
    if !policy::same_name(&name, &new_name, info) {
        return (plugin_spelling(ctx, src, target) == Some(Spelled::Source))
            .then(|| target.clone());
    }
    let (folder, new_folder) = (
        crate::parent_location(src)?,
        crate::parent_location(target)?,
    );
    match (src, &folder) {
        (Location::Local(_), Location::Local(path)) => (Sources::is_entry(ctx, src, target)
            && (folder == new_folder
                // In administrator mode a folder that cannot be looked at
                // counts as the same one, which is not safe here.
                || (ctx.registry.native_path(src).is_some()
                    && Sources::is_entry(ctx, &folder, &new_folder))))
        .then(|| Location::local(path.join(&new_name))),
        // Elsewhere only the listing tells: a server said to ignore case may
        // still hold both names.
        _ if folder == new_folder => {
            let (_, listed) = listed(ctx, &folder, &name, &new_name)?;
            (!listed).then(|| target.clone())
        }
        _ => None,
    }
}

/// Which of `name` and `other` the listing of `folder` holds, spelled exactly so;
/// `None` when it cannot be listed to the end.
fn listed(ctx: &JobCtx, folder: &Location, name: &OsStr, other: &OsStr) -> Option<(bool, bool)> {
    let mut found = (false, false);
    ctx.registry
        .resolve(folder)
        .read_dir(folder, &ctx.cancel, &mut |entries| {
            for entry in entries {
                found.0 |= entry.name == name;
                found.1 |= entry.name == other;
            }
        })
        .ok()?;
    Some(found)
}

/// What is at a name that differs only in case from the source's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Spelled {
    /// The source itself.
    Source,
    /// Another item, which the folder lists under that name.
    Another,
    /// It cannot be told: nothing may be replaced.
    Unknown,
}

/// What `dst` is in a plugin place that counts as case-sensitive, when it
/// differs from `src`, in the same folder, only in case: the folder behind the
/// plugin may ignore case all the same (a plugin for local folders on Windows).
/// `None` for every other pair, and when nothing is at `dst`.
pub(super) fn plugin_spelling(ctx: &JobCtx, src: &Location, dst: &Location) -> Option<Spelled> {
    if !matches!(src, Location::Remote { .. }) {
        return None;
    }
    let (name, new_name) = (source_name(src), source_name(dst));
    let folder = crate::parent_location(src)?;
    if name == new_name || crate::parent_location(dst).as_ref() != Some(&folder) {
        return None;
    }
    let vfs = ctx.registry.resolve(src);
    let mut info = vfs.info(src);
    if info.kind.family() != "plugin" || info.traits.case != CaseSensitivity::Sensitive {
        return None;
    }
    info.traits.case = CaseSensitivity::InsensitivePreserving;
    if !policy::same_name(&name, &new_name, &info) {
        return None;
    }
    match vfs.stat(dst) {
        Ok(_) => {}
        Err(error) if error.is_not_found() => return None,
        Err(_) => return Some(Spelled::Unknown),
    }
    Some(match listed(ctx, &folder, &name, &new_name) {
        Some((_, true)) => Spelled::Another,
        Some((true, false)) => Spelled::Source,
        // A listing without the source says nothing about what it leaves out.
        _ => Spelled::Unknown,
    })
}

/// Whether moving `src` to `dst` only changes the case of its name in the same
/// folder on a file system that ignores case ([`policy::same_name`]).
pub(super) fn is_case_only_rename(src: &Location, dst: &Location, info: &FsInfo) -> bool {
    let (src_name, dst_name) = (source_name(src), source_name(dst));
    src_name != dst_name
        && policy::same_name(&src_name, &dst_name, info)
        && crate::parent_location(src).is_some()
        && crate::parent_location(src) == crate::parent_location(dst)
}

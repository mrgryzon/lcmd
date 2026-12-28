use super::CopyOptions;
use super::filtered::source_name;
use super::locations::reservation_target;
use super::move_op::{is_case_only_rename, remove_moved_source};
use super::same::Sources;
use super::transfer::{CopyDest, copy_location_recursive_with_vfs};
use crate::comments::{CommentBatch, CommentSync};
use crate::jobs::FailureText;
use crate::jobs::{JobCtx, JobError, JobKind, Operation, Outcome, Plan, VfsErrorCompat};
use crate::policy::{self, FsOperation};
use crate::undo::UndoRecorder;
use crate::{FsInfo, Location, VfsError};

#[derive(Clone, Debug)]
pub struct Rename {
    pub from: Location,
    pub to: Location,
    undo: Option<UndoRecorder>,
    comment_sync: Option<CommentSync>,
}

impl Rename {
    pub fn new(from: Location, to: Location) -> Self {
        Self {
            from,
            to,
            undo: None,
            comment_sync: None,
        }
    }
}

pub type RenameOperation = Rename;

/// Whether renaming a folder on this file system means copying every entry in it
/// and deleting the originals (object stores, whose folders are only key
/// prefixes): such a rename runs entry by entry with progress, and is not atomic.
pub(super) fn renames_by_copying(info: &FsInfo) -> bool {
    info.traits.directories == crate::vfs::DirectoryModel::Emulated
}

impl Rename {
    /// Renames a folder of an object store: copies it entry by entry (on the server
    /// where it can, [`copy_on_server`]) with progress, then deletes the original.
    /// Interrupted, both names hold part of the entries.
    fn rename_by_copying(
        &self,
        ctx: &JobCtx,
        vfs: &dyn crate::Vfs,
        info: &FsInfo,
        batch: &mut CommentBatch,
    ) -> Outcome {
        let target_info = crate::parent_location(&self.to)
            .map_or_else(|| info.clone(), |parent| vfs.info(&parent));
        let mut to_fs = CopyDest::new(vfs, &target_info);
        // What changes on the server while it is copied stays.
        to_fs.track(ctx);
        let options = CopyOptions::default();
        let mut errors = Vec::new();
        match copy_location_recursive_with_vfs(&self.from, &self.to, ctx, &options, vfs, &to_fs) {
            Ok(()) => {
                let skipped = to_fs.take_skipped();
                let taken = to_fs.take_taken();
                remove_moved_source(
                    &self.from,
                    vfs,
                    skipped,
                    taken.as_ref(),
                    false,
                    &mut errors,
                    &ctx.cancel,
                );
                if errors.is_empty() {
                    batch.moved(&self.from, &self.to, false);
                }
                if errors.is_empty()
                    && let Some(recorder) = &self.undo
                {
                    recorder.moved(ctx, &self.from, &self.to);
                }
            }
            Err(VfsError::Cancelled) => return Outcome::Cancelled,
            Err(error) => errors.push(JobError {
                location: self.from.clone(),
                message: FailureText::of(&error),
            }),
        }
        Outcome::from_results(errors, Vec::new())
    }
}

impl Operation for Rename {
    fn kind(&self) -> JobKind {
        JobKind::Rename
    }

    fn route(&self) -> Option<crate::jobs::Route> {
        crate::jobs::Route::of(std::slice::from_ref(&self.from), Some(self.to.clone()))
    }
    fn set_undo(&mut self, recorder: UndoRecorder) {
        self.undo = Some(recorder);
    }
    fn locations(&self) -> Option<Vec<Location>> {
        Some(vec![
            self.from.clone(),
            self.to.clone(),
            reservation_target(&self.to),
        ])
    }

    fn plan(&mut self, ctx: &JobCtx) -> Result<Plan, VfsError> {
        ctx.registry
            .check(FsOperation::Rename, std::slice::from_ref(&self.from), None)
            .map_err(VfsError::Denied)?;
        if let Some(parent) = crate::parent_location(&self.to) {
            policy::check_name(source_name(&self.to), &ctx.registry.info(&parent))
                .map_err(VfsError::Denied)?;
        }
        let vfs = ctx.registry.resolve(&self.from);
        let entry = vfs.stat(&self.from)?;
        if entry.is_dir() && renames_by_copying(&vfs.info(&self.from)) {
            let size = crate::vfs::calculate_directory_size(vfs.as_ref(), &self.from, &ctx.cancel)?;
            return Ok(Plan {
                files: size.files.max(1),
                bytes: size.bytes,
            });
        }
        Ok(Plan { files: 1, bytes: 0 })
    }

    fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
        let _released = crate::platform::folder_watch::release_locations([&self.from]);
        let mut batch = CommentBatch::new(self.comment_sync);
        let outcome = self.run_items(ctx, &mut batch);
        let warning = batch.finish(&ctx.registry, &ctx.cancel);
        crate::comments::with_warning(outcome, warning)
    }

    fn set_comment_sync(&mut self, sync: CommentSync) {
        self.comment_sync = Some(sync);
    }
}

impl Rename {
    /// Never over something else: this job asks nothing.
    pub(super) fn rename(
        &self,
        ctx: &JobCtx,
        vfs: &dyn crate::Vfs,
        info: &FsInfo,
    ) -> Result<(), VfsError> {
        match (&self.from, &self.to) {
            (Location::Local(_), Location::Local(_))
                if !is_case_only_rename(&self.from, &self.to, info)
                    && !Sources::is_entry(ctx, &self.from, &self.to) =>
            {
                vfs.rename_new(&self.from, &self.to)
            }
            _ => vfs.rename(&self.from, &self.to),
        }
    }

    fn run_items(&mut self, ctx: &mut JobCtx, batch: &mut CommentBatch) -> Outcome {
        if ctx.cancel.is_cancelled() {
            return Outcome::Cancelled;
        }
        let vfs = ctx.registry.resolve(&self.from);
        let info = vfs.info(&self.from);
        if renames_by_copying(&info) && vfs.stat(&self.from).is_ok_and(|entry| entry.is_dir()) {
            return self.rename_by_copying(ctx, vfs.as_ref(), &info, batch);
        }
        // An encrypted archive may need its password.
        match ctx.with_archive_password(|| self.rename(ctx, vfs.as_ref(), &info)) {
            Ok(()) => {
                batch.moved(&self.from, &self.to, false);
                if let Some(recorder) = &self.undo {
                    recorder.moved(ctx, &self.from, &self.to);
                }
                Outcome::Ok
            }
            Err(error) => Outcome::Partial {
                errors: vec![JobError {
                    location: self.from.clone(),
                    message: ctx.error_text(&VfsErrorCompat::of(&error, &self.from)),
                }],
                skipped: Vec::new(),
                links: crate::jobs::LeftOutLinks::default(),
            },
        }
    }
}

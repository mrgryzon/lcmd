use super::DeleteOptions;
use super::locations::require_removable;
use super::not_recycled::NotRecycled;
use super::transfer::unlock_archives;
use super::transfer::vanished;
use crate::comments::{CommentBatch, CommentSync};
use crate::jobs::{
    ErrorAction, ItemErrors, JobCtx, JobError, JobKind, JobPhase, Operation, Outcome, Plan,
};
use crate::policy::FsOperation;
use crate::undo::UndoRecorder;
use crate::{Location, VfsError};

/// How many sources one call of the trash gets.
pub(crate) const TRASH_AT_ONCE: usize = 100;

#[derive(Clone, Debug)]
pub struct Delete {
    pub sources: Vec<Location>,
    pub options: DeleteOptions,
    undo: Option<UndoRecorder>,
    comment_sync: Option<CommentSync>,
}

impl Delete {
    pub fn new(sources: Vec<Location>) -> Self {
        Self {
            sources,
            options: DeleteOptions::default(),
            undo: None,
            comment_sync: None,
        }
    }

    pub fn with_options(sources: Vec<Location>, options: DeleteOptions) -> Self {
        Self {
            sources,
            options,
            undo: None,
            comment_sync: None,
        }
    }

    pub fn permanent(sources: Vec<Location>) -> Self {
        Self {
            sources,
            options: DeleteOptions {
                mode: crate::jobs::DeleteMode::Permanent,
                ..DeleteOptions::default()
            },
            undo: None,
            comment_sync: None,
        }
    }

    pub fn trash(sources: Vec<Location>) -> Self {
        Self {
            sources,
            options: DeleteOptions {
                mode: crate::jobs::DeleteMode::Trash,
                ..DeleteOptions::default()
            },
            undo: None,
            comment_sync: None,
        }
    }
}

pub type DeleteOperation = Delete;

impl Operation for Delete {
    fn kind(&self) -> JobKind {
        JobKind::Delete {
            mode: self.options.mode,
        }
    }

    fn sources(&self) -> &[Location] {
        &self.sources
    }

    fn route(&self) -> Option<crate::jobs::Route> {
        let trash = self.options.mode == crate::jobs::DeleteMode::Trash;
        crate::jobs::Route::of(&self.sources, trash.then(crate::trash::root))
    }
    fn set_undo(&mut self, recorder: UndoRecorder) {
        // Only a move to the trash can be undone; a permanent delete never records.
        if self.options.mode == crate::jobs::DeleteMode::Trash {
            self.undo = Some(recorder);
        }
    }
    fn locations(&self) -> Option<Vec<Location>> {
        Some(self.sources.clone())
    }

    fn plan(&mut self, ctx: &JobCtx) -> Result<Plan, VfsError> {
        let operation = match self.options.mode {
            crate::jobs::DeleteMode::Permanent => FsOperation::Delete,
            crate::jobs::DeleteMode::Trash => FsOperation::Trash,
        };
        unlock_archives(&self.sources, ctx)?;
        ctx.registry
            .check(operation, &self.sources, None)
            .map_err(VfsError::Denied)?;
        let mut plan = Plan::default();
        let mut lost = Vec::new();
        for location in &self.sources {
            if ctx.cancel.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            // An item of the trash is what was listed: asking about each of very
            // many took minutes before the first one was deleted. One that has
            // gone since is reported when its turn comes.
            if is_trash_item(location) {
                plan.files += 1;
                continue;
            }
            let vfs = ctx.registry.resolve(location);
            // Only the items are counted: nothing is transferred, so bytes
            // would leave the progress bar empty.
            match vfs.stat(location) {
                Ok(_) => {}
                // Gone since it was marked: the run says so, the others go.
                Err(error) if vanished(&error, location, vfs.as_ref()) => {
                    lost.push(error);
                    plan.files += 1;
                    continue;
                }
                Err(error) => return Err(error),
            }
            if self.options.mode == crate::jobs::DeleteMode::Permanent {
                require_removable(ctx, location, false)?;
            }
            plan.files += 1;
        }
        // With no source left there is nothing to go on with.
        if lost.len() == self.sources.len()
            && let Some(error) = lost.pop()
        {
            return Err(error);
        }
        Ok(plan)
    }

    fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
        let _released = crate::platform::folder_watch::release_locations(&self.sources);
        let mut batch = CommentBatch::new(self.comment_sync);
        let outcome = self.run_items(ctx, &mut batch);
        let warning = batch.finish(&ctx.registry, &ctx.cancel);
        crate::comments::with_warning(outcome, warning)
    }

    fn set_comment_sync(&mut self, sync: CommentSync) {
        self.comment_sync = Some(sync);
    }
}

impl Delete {
    pub(super) fn run_items(&mut self, ctx: &mut JobCtx, batch: &mut CommentBatch) -> Outcome {
        if ctx.cancel.is_cancelled() {
            return Outcome::Cancelled;
        }
        if self.options.mode == crate::jobs::DeleteMode::Trash {
            // The trash takes several sources in one call, which one that is
            // gone would fail for all of them.
            let mut errors = Vec::new();
            let mut sources = Vec::with_capacity(self.sources.len());
            for source in &self.sources {
                let vfs = ctx.registry.resolve(source);
                match vfs.stat(source) {
                    Err(error) if vanished(&error, source, vfs.as_ref()) => errors.push(JobError {
                        location: source.clone(),
                        message: ctx.error_text(&crate::jobs::VfsErrorCompat::of(&error, source)),
                    }),
                    _ => sources.push(source.clone()),
                }
            }
            if sources.is_empty() {
                return Outcome::from_results(errors, Vec::new());
            }
            // The trash names what it receives: compare its items before and after,
            // so exactly the new items are journaled.
            let watch = self
                .undo
                .as_ref()
                .and_then(|_| crate::undo::TrashWatch::before(ctx, &sources));
            let gone = errors.len() as u64;
            let start = ctx.progress().files_done;
            // In parts: the job has progress to show and Cancel stops it.
            let mut taken = 0;
            let mut cancelled = false;
            let mut failed = None;
            let mut not_recycled = NotRecycled::default();
            for part in sources.chunks(TRASH_AT_ONCE) {
                ctx.wait_if_paused();
                if ctx.cancel.is_cancelled() {
                    cancelled = true;
                    break;
                }
                taken += part.len();
                let mut progress = ctx.progress();
                progress.current = part.first().cloned();
                ctx.set_progress(progress);
                let refused = not_recycled.len();
                if let Err(error) = ctx.platform.trash(part) {
                    failed = not_recycled.sort_out(ctx, part, error);
                    if failed.is_some() {
                        break;
                    }
                }
                ctx.items_done(start.saturating_add(taken as u64 - not_recycled.len()));
                ctx.publish_progress();
                for source in part {
                    if not_recycled.added_since(refused, source) {
                        continue;
                    }
                    batch.deleted(source);
                }
            }
            if let (Some(recorder), Some(watch)) = (&self.undo, watch) {
                watch.record(ctx, recorder, &sources[..taken]);
            }
            if cancelled {
                return Outcome::Cancelled;
            }
            let mut skipped = Vec::new();
            if !not_recycled.resolve(ctx, &self.options, batch, &mut errors, &mut skipped) {
                return Outcome::Cancelled;
            }
            if let Some((part, error)) = failed {
                errors.push(JobError {
                    location: part.first().cloned().unwrap_or_else(|| Location::Virtual {
                        id: "trash".to_owned(),
                    }),
                    message: ctx.error_text(&crate::jobs::VfsErrorCompat::of_all(&error, part)),
                });
                return Outcome::Partial {
                    errors,
                    skipped,
                    links: crate::jobs::LeftOutLinks::default(),
                };
            }
            ctx.items_done(start.saturating_add(taken as u64 + gone));
            ctx.publish_progress();
            return Outcome::from_results(errors, skipped);
        }
        let mut errors = Vec::new();
        let mut skipped = Vec::new();
        let mut counted = ctx.progress().files_done;
        let mut aborted = false;
        'locations: for location in &self.sources {
            ctx.wait_if_paused();
            if ctx.cancel.is_cancelled() {
                return Outcome::Cancelled;
            }
            // Each is one quick step: it is named with the count, which is
            // published a few times a second.
            let trashed = is_trash_item(location);
            if trashed {
                ctx.name_current(location);
            }
            ctx.items_done(counted);
            counted = counted.saturating_add(1);
            let mut item_errors = ItemErrors::default();
            // Read-only folders of the user inside: asked about once per job (see
            // `JobCtx::resolve_read_only`), found before anything is removed.
            let mut read_only = crate::ReadOnlyFolders::Ask;
            loop {
                let vfs = ctx.registry.resolve(location);
                let result = if self.options.recursive && !trashed {
                    remove_tree_reporting(ctx, vfs.as_ref(), location, read_only)
                } else {
                    vfs.remove(location, trashed && self.options.recursive)
                };
                let error = match result {
                    Ok(()) => {
                        batch.deleted(location);
                        break;
                    }
                    Err(VfsError::ReadOnlyFolders(_)) => {
                        match ctx.resolve_read_only(location.clone()) {
                            crate::ReadOnlyAction::Delete => {
                                read_only = crate::ReadOnlyFolders::MakeWritable;
                                continue;
                            }
                            crate::ReadOnlyAction::Skip => {
                                skipped.push(location.clone());
                                break;
                            }
                            crate::ReadOnlyAction::Abort => {
                                ctx.cancel.cancel();
                                break 'locations;
                            }
                        }
                    }
                    // Cancelled while it was removed: nothing to ask about.
                    Err(VfsError::Cancelled) => return Outcome::Cancelled,
                    Err(error) => error,
                };
                let compat = crate::jobs::VfsErrorCompat::of(&error, location);
                let action = ctx.resolve_error(location.clone(), &compat, &mut item_errors);
                if action != ErrorAction::Retry {
                    errors.push(JobError {
                        location: location.clone(),
                        message: ctx.error_text(&compat),
                    });
                }
                match action {
                    ErrorAction::Retry => {}
                    ErrorAction::Skip => break,
                    ErrorAction::Abort => {
                        aborted = true;
                        break 'locations;
                    }
                }
            }
        }
        if !aborted && !ctx.cancel.is_cancelled() {
            ctx.items_done(counted);
            ctx.publish_progress();
        }
        if ctx.cancel.is_cancelled() {
            Outcome::Cancelled
        } else {
            Outcome::from_results(errors, skipped)
        }
    }
}

/// Whether `location` is a whole item of the trash.
fn is_trash_item(location: &Location) -> bool {
    crate::trash::parse(location).is_some_and(|path| path.id.is_some() && path.rest.is_empty())
}

/// How often the progress of a tree being removed is published.
const REPORT_EVERY: std::time::Duration = std::time::Duration::from_millis(100);

/// [`crate::Vfs::remove_tree`] that tells the job how many entries are gone while
/// the one call runs (it may take long on a big folder), and stops at once when the
/// job is cancelled (the token is passed to the walk). One that is over before
/// the first report (a file, a small folder) publishes nothing: with very many of
/// them the window could not keep up, and the reports waiting for it took memory.
fn remove_tree_reporting(
    ctx: &JobCtx,
    vfs: &dyn crate::Vfs,
    location: &Location,
    read_only: crate::ReadOnlyFolders,
) -> Result<(), VfsError> {
    let token = ctx.cancel.child();
    let before = token.progress();
    let finished = std::sync::atomic::AtomicBool::new(false);
    let mut base = ctx.progress();
    base.phase = JobPhase::Removing;
    base.phase_target = Some(location.clone());
    let publish = |done: u64| {
        let mut progress = base.clone();
        progress.files_done = done;
        ctx.set_progress(progress);
    };
    let (result, published) = std::thread::scope(|scope| {
        let reporter = scope.spawn(|| {
            let mut shown = None;
            loop {
                // Woken at once when the removal ends.
                std::thread::park_timeout(REPORT_EVERY);
                if finished.load(std::sync::atomic::Ordering::Acquire) {
                    return shown.is_some();
                }
                let done = token.progress().saturating_sub(before);
                if shown != Some(done) {
                    shown = Some(done);
                    publish(done);
                }
            }
        });
        let result = vfs.remove_tree(location, read_only, &token);
        finished.store(true, std::sync::atomic::Ordering::Release);
        reporter.thread().unpark();
        (result, reporter.join().unwrap_or(true))
    });
    if !published {
        return result;
    }
    let mut progress = ctx.progress();
    progress.phase = JobPhase::Transferring;
    progress.phase_target = None;
    // Back to the count of the chosen items.
    progress.files_done = base.files_done;
    ctx.set_progress(progress);
    result
}

//! Multi-renames and their undo as jobs of the queue.
//!
//! What such a job did is not in its outcome but in its [`RenameResults`], also when
//! it was cancelled or failed: what can be undone is exactly what is renamed.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::execute::{Batch, Change, End, Watch, execute};
use super::{RenameError, RenameLog, RenamePlan, RenameRecord, paths};
use crate::comments::{CommentBatch, CommentSync, with_warning};
use crate::i18n::{Fill, gettext, ngettext};
use crate::jobs::FailureText;
use crate::jobs::{JobCtx, JobError, JobKind, Operation, Outcome, Plan, Route};
use crate::platform::folder_watch;
use crate::undo::UndoRecorder;
use crate::vfs::CancelToken;
use crate::{Location, VfsError};

/// How often a job publishes its progress at most.
const PUBLISH_EVERY: Duration = Duration::from_millis(100);

/// What a multi-rename or its undo did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RenameResult {
    /// What can be undone now: after a multi-rename what it renamed, after an undo
    /// what it left renamed. `None` when that is nothing.
    pub record: Option<RenameRecord>,
    /// The items that are elsewhere than before the job: where they were and where
    /// they are.
    pub moved: Vec<(PathBuf, PathBuf)>,
    /// Folders an undo kept because they are not empty.
    pub kept_dirs: Vec<PathBuf>,
    /// Everything was done.
    pub complete: bool,
}

/// The [`RenameResult`] of a job, shared with whoever started it; there is none when
/// the job ended before it began to rename.
#[derive(Clone, Debug, Default)]
pub struct RenameResults(Arc<Mutex<Option<RenameResult>>>);

impl RenameResults {
    fn set(&self, result: RenameResult) {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(result);
    }

    #[must_use]
    pub fn get(&self) -> Option<RenameResult> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

type Rename<'a> = &'a mut dyn FnMut(&Path, &Path) -> std::io::Result<()>;

fn moved(changes: &[Change], at: Vec<PathBuf>) -> Vec<(PathBuf, PathBuf)> {
    changes
        .iter()
        .zip(at)
        .filter(|(change, at)| change.from != *at)
        .map(|(change, at)| (change.from.clone(), at))
        .collect()
}

/// Carries out `plan`.
pub(super) fn apply(
    fs: paths::RenameFs<'_>,
    plan: &RenamePlan,
    rename: Rename<'_>,
    watch: &dyn Watch,
) -> (RenameResult, End) {
    let changes = match plan.changes() {
        Ok(changes) => changes,
        Err(error) => return (RenameResult::default(), End::Failed(error)),
    };
    let Batch { at, created, end } = execute(fs, &changes, rename, watch);
    let moved = moved(&changes, at);
    let result = RenameResult {
        record: (!moved.is_empty()).then(|| RenameRecord {
            changes: moved.clone(),
            created_dirs: created,
        }),
        moved,
        kept_dirs: Vec::new(),
        complete: matches!(end, End::Complete),
    };
    (result, end)
}

/// Gives the items of `record` their old names again; when all have them, the
/// folders the batch created go too.
pub(super) fn take_back(
    fs: paths::RenameFs<'_>,
    record: &RenameRecord,
    rename: Rename<'_>,
    watch: &dyn Watch,
) -> (RenameResult, End) {
    let untouched = || RenameResult {
        record: Some(record.clone()),
        ..RenameResult::default()
    };
    let changes = match record.reversed() {
        Ok(changes) => changes,
        Err(error) => return (untouched(), End::Failed(error)),
    };
    let Batch { at, created, end } = execute(fs, &changes, rename, watch);
    let left: Vec<(PathBuf, PathBuf)> = record
        .changes
        .iter()
        .zip(&at)
        .filter(|((original, _), at)| original != *at)
        .map(|((original, _), at)| (original.clone(), at.clone()))
        .collect();
    // Restoring originals creates nothing (their folders exist), but be thorough.
    let folders = record.created_dirs.iter().chain(&created);
    let mut kept_dirs = Vec::new();
    let complete = matches!(end, End::Complete);
    let record = if complete {
        for folder in folders.rev() {
            if !paths::remove_created_dir(fs, folder) {
                kept_dirs.push(folder.clone());
            }
        }
        kept_dirs.reverse();
        None
    } else {
        Some(RenameRecord {
            changes: left,
            created_dirs: folders.cloned().collect(),
        })
    };
    let result = RenameResult {
        record,
        moved: moved(&changes, at),
        kept_dirs,
        complete,
    };
    (result, end)
}

/// Follows a batch for the job that carries it out.
struct JobWatch<'a> {
    ctx: &'a JobCtx,
    published: Cell<Option<Instant>>,
}

impl<'a> JobWatch<'a> {
    const fn new(ctx: &'a JobCtx) -> Self {
        Self {
            ctx,
            published: Cell::new(None),
        }
    }
}

impl Watch for JobWatch<'_> {
    fn stop(&self) -> bool {
        self.ctx.wait_if_paused();
        self.ctx.is_cancelled()
    }

    fn cancelled(&self) -> bool {
        self.ctx.is_cancelled()
    }

    fn renaming(&self, path: &Path, done: usize) {
        self.ctx.name_current(&Location::local(path));
        // Also goes down, when the batch is taken back.
        self.ctx.rewind(done as u64, 0);
        if self
            .published
            .get()
            .is_none_or(|at| at.elapsed() >= PUBLISH_EVERY)
        {
            self.published.set(Some(Instant::now()));
            self.ctx.publish_progress();
        }
    }
}

/// The folders of `items`, each once.
fn folders<'a>(items: impl Iterator<Item = &'a PathBuf>) -> Vec<Location> {
    let mut seen = std::collections::HashSet::new();
    items
        .filter_map(|item| item.parent())
        .filter(|folder| seen.insert(*folder))
        .map(Location::local)
        .collect()
}

/// Runs `work` with the backend of `folder`, moves the comments along and says how
/// the job ended.
fn run(
    ctx: &JobCtx,
    folder: Option<&Location>,
    sync: Option<CommentSync>,
    work: impl FnOnce(paths::RenameFs<'_>, &dyn Watch) -> (RenameResult, End),
) -> (RenameResult, Outcome) {
    let vfs = folder.map_or_else(
        || ctx.registry.local(),
        |folder| ctx.registry.resolve(folder),
    );
    let (result, end) = work(paths::RenameFs(vfs.as_ref()), &JobWatch::new(ctx));
    ctx.publish_progress();
    let outcome = match end {
        End::Complete => Outcome::Ok,
        End::Cancelled => Outcome::Cancelled,
        End::Failed(error) => {
            // Cancelled meanwhile or not: why the names are what they are.
            ctx.report_despite_cancel();
            error.into_outcome(folder)
        }
    };
    let mut comments = CommentBatch::new(sync);
    for (from, to) in &result.moved {
        comments.moved(&Location::local(from), &Location::local(to), false);
    }
    // Not the token of the job: what was renamed before it was cancelled keeps its
    // comments.
    let warning = comments.finish(&ctx.registry, &CancelToken::default());
    (result, with_warning(outcome, warning))
}

/// Carries out a [`RenamePlan`].
#[derive(Debug)]
pub struct MultiRename {
    plan: RenamePlan,
    results: RenameResults,
    undo: Option<UndoRecorder>,
    comment_sync: Option<CommentSync>,
}

impl MultiRename {
    /// The job for `plan`, and where it says what it did.
    #[must_use]
    pub fn new(plan: RenamePlan) -> (Self, RenameResults) {
        let results = RenameResults::default();
        let job = Self {
            plan,
            results: results.clone(),
            undo: None,
            comment_sync: None,
        };
        (job, results)
    }

    fn changing(&self) -> impl Iterator<Item = &PathBuf> {
        self.plan
            .items
            .iter()
            .filter(|item| item.from != item.to)
            .map(|item| &item.from)
    }
}

impl Operation for MultiRename {
    fn kind(&self) -> JobKind {
        JobKind::MultiRename
    }

    fn route(&self) -> Option<Route> {
        Some(Route {
            source: Location::local(self.changing().next()?),
            items: self.changing().count() as u64,
            destination: None,
        })
    }

    fn locations(&self) -> Option<Vec<Location>> {
        Some(folders(self.changing()))
    }

    fn set_undo(&mut self, recorder: UndoRecorder) {
        self.undo = Some(recorder);
    }

    fn set_comment_sync(&mut self, sync: CommentSync) {
        self.comment_sync = Some(sync);
    }

    fn plan(&mut self, _ctx: &JobCtx) -> Result<Plan, VfsError> {
        Ok(Plan {
            files: self.changing().count() as u64,
            bytes: 0,
        })
    }

    fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
        let _released = folder_watch::release_below(&self.changing().cloned().collect::<Vec<_>>());
        let folder = folders(self.changing()).into_iter().next();
        let (result, outcome) = run(ctx, folder.as_ref(), self.comment_sync, |fs, watch| {
            apply(fs, &self.plan, &mut |from, to| fs.rename(from, to), watch)
        });
        if let (Some(recorder), Some(record)) = (&self.undo, &result.record) {
            recorder.multi_renamed(&record.changes);
        }
        self.results.set(result);
        outcome
    }
}

/// Undoes a batch of a [`RenameLog`]; settle the log with the result
/// ([`RenameLog::settle`]).
#[derive(Debug)]
pub struct UndoMultiRename {
    record: RenameRecord,
    results: RenameResults,
    comment_sync: Option<CommentSync>,
}

impl UndoMultiRename {
    /// The job that undoes `record`, and where it says what it did.
    #[must_use]
    pub fn new(record: RenameRecord) -> (Self, RenameResults) {
        let results = RenameResults::default();
        let job = Self {
            record,
            results: results.clone(),
            comment_sync: None,
        };
        (job, results)
    }
}

impl Operation for UndoMultiRename {
    fn kind(&self) -> JobKind {
        JobKind::Undo
    }

    fn route(&self) -> Option<Route> {
        Some(Route {
            source: Location::local(&self.record.changes.first()?.1),
            items: self.record.changes.len() as u64,
            destination: None,
        })
    }

    fn locations(&self) -> Option<Vec<Location>> {
        // The new names are in the same folders or below them.
        Some(folders(self.record.changes.iter().map(|(from, _)| from)))
    }

    fn set_comment_sync(&mut self, sync: CommentSync) {
        self.comment_sync = Some(sync);
    }

    fn plan(&mut self, _ctx: &JobCtx) -> Result<Plan, VfsError> {
        Ok(Plan {
            files: self.record.changes.len() as u64,
            bytes: 0,
        })
    }

    fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
        // The new names: those the items have now.
        let now: Vec<_> = self
            .record
            .changes
            .iter()
            .map(|(_, now)| now.clone())
            .collect();
        let _released = folder_watch::release_below(&now);
        let folder = self
            .locations()
            .and_then(|folders| folders.into_iter().next());
        let (result, outcome) = run(ctx, folder.as_ref(), self.comment_sync, |fs, watch| {
            take_back(fs, &self.record, &mut |from, to| fs.rename(from, to), watch)
        });
        self.results.set(result);
        outcome
    }
}

impl RenameError {
    /// The outcome of a batch that ended with this error; `folder` is what an error
    /// without a path is about.
    fn into_outcome(self, folder: Option<&Location>) -> Outcome {
        let Self::Rollback {
            primary,
            failures,
            kept_dirs,
            still_renamed,
        } = self
        else {
            return Outcome::Failed(self.to_string().into());
        };
        let place = || {
            folder
                .cloned()
                .unwrap_or_else(|| Location::local(PathBuf::new()))
        };
        let mut errors = vec![match *primary {
            Self::Io { path, source } => JobError {
                location: Location::Local(path),
                message: FailureText::of_io(&source),
            },
            other => JobError {
                location: place(),
                message: other.to_string().into(),
            },
        }];
        errors.extend(failures.into_iter().map(|failure| {
            JobError {
                location: Location::Local(failure.from),
                message: FailureText::of_io(&failure.source).map(|error| {
                    // Translators: {name} is the former name of a file, {error} the system's explanation.
                    gettext("Could not be renamed back to “{name}”: {error}").fill(&[
                        (
                            "name",
                            &failure.to.file_name().unwrap_or_default().to_string_lossy(),
                        ),
                        ("error", &error),
                    ])
                }),
            }
        }));
        errors.extend(kept_dirs.into_iter().map(|folder| JobError {
            location: Location::Local(folder),
            message: gettext("The new folder was kept because it is not empty").into(),
        }));
        if still_renamed > 0 {
            errors.push(JobError {
                location: place(),
                message: ngettext(
                    "Taking the renames back was cancelled: {n} item keeps its new name",
                    "Taking the renames back was cancelled: {n} items keep their new names",
                    still_renamed as u64,
                )
                .into(),
            });
        }
        Outcome::from_results(errors, Vec::new())
    }
}

impl RenameLog {
    /// Adds the batch of a finished [`MultiRename`].
    pub fn push(&mut self, record: RenameRecord) {
        if !record.changes.is_empty() {
            self.records.push(record);
        }
    }

    /// After an [`UndoMultiRename`] of `record`: `left` is what it left renamed.
    pub fn settle(&mut self, record: &RenameRecord, left: Option<RenameRecord>) {
        let Some(index) = self.records.iter().rposition(|known| known == record) else {
            return;
        };
        match left {
            Some(left) if !left.changes.is_empty() => self.records[index] = left,
            _ => {
                self.records.remove(index);
            }
        }
    }
}

#[cfg(test)]
#[path = "job/tests.rs"]
mod tests;

//! Multi-rename and its undo as jobs: the queue, the progress window, Cancel and
//! the questions of Quit treat them as any other job.
//!
//! What such a job did is settled here when it ends, whatever its outcome: the log
//! of the tool and the undo history hold exactly what is renamed then. The tool that
//! started the job shows the result itself while it is open; else, and for an undo
//! by a command, it is a notice as after other jobs.

use std::path::PathBuf;
use std::rc::Rc;

use lcmd_core::rename::{MultiRename, RenameResults, UndoMultiRename};
use lcmd_core::{JobId, Location, Outcome, RenamePlan, RenameRecord, RenameUndoReport};

use super::{JobName, Operations};
use crate::i18n::{gettext, ngettext};
use crate::window::LcmdWindow;

/// The most reasons the dialog of the tool lists; "Show last problems" has them all.
const REASONS_SHOWN: usize = 8;

/// What a multi-rename or its undo did, for the tool.
pub(crate) struct RenameOutcome {
    /// The items of the batch that are renamed now, old and new path.
    pub renamed: Vec<(PathBuf, PathBuf)>,
    /// The items that have their old name back after an undo: old path.
    pub restored: Vec<PathBuf>,
    /// Lines "old → new" for display and copying.
    pub list: String,
    pub end: RenameEnd,
}

/// How the job ended.
pub(crate) enum RenameEnd {
    /// Everything was done; an undo has a report to show.
    Complete(Option<String>),
    Cancelled,
    Failed(String),
}

/// Shows the result in the tool; `false` when the tool is gone.
pub(crate) type RenameDone = Box<dyn FnOnce(RenameOutcome) -> bool>;

/// A multi-rename or its undo in the queue.
pub(super) struct RenameJob {
    results: RenameResults,
    /// The batch being undone; `None` for a multi-rename.
    undoes: Option<RenameRecord>,
    /// The undo is that of the undo history (Ctrl+Z).
    from_history: bool,
    done: Option<RenameDone>,
}

/// What is left to say about a finished job once the panels are up to date.
pub(super) struct Settled {
    outcome: RenameOutcome,
    done: Option<RenameDone>,
    undo: bool,
}

impl Settled {
    /// Shows the result in the tool; `Ok` tells whether everything was done. When
    /// there is no tool, the usual notice is due: `Err` is its text where it is not
    /// the usual one.
    pub(super) fn tell(self) -> Result<bool, Option<String>> {
        let complete = matches!(self.outcome.end, RenameEnd::Complete(_));
        let report = match &self.outcome.end {
            RenameEnd::Complete(report) => report.clone(),
            _ => None,
        };
        let shown = self.done.is_some_and(|done| done(self.outcome));
        crate::tools::multi_rename::log_changed(self.undo && complete);
        if shown { Ok(complete) } else { Err(report) }
    }
}

/// The reasons of a batch that could not be taken back, for a dialog.
fn reasons(errors: &[lcmd_core::JobError]) -> String {
    let mut lines: Vec<String> = errors
        .iter()
        .take(REASONS_SHOWN)
        .map(super::failure_details::item_reason)
        .collect();
    let more = errors.len() - lines.len();
    if more > 0 {
        lines.push(ngettext("1 more error", "{n} more errors", more as u64));
    }
    lines.join("\n")
}

impl Operations {
    /// Starts the multi-rename `plan`; `done` runs when it has ended.
    pub(crate) fn start_multi_rename(self: &Rc<Self>, plan: RenamePlan, done: RenameDone) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let items = plan.items.iter().filter(|item| item.from != item.to);
        self.next_count.set(Some(items.count()));
        let (operation, results) = MultiRename::new(plan);
        let id = self.submit_with(
            operation,
            // Translators: the result of a finished multi-rename, followed by a count, e.g. "Renamed · 3 items".
            JobName::new(gettext("Multi-rename"), gettext("Renamed")),
            window.active(),
            Vec::new(),
            None,
            true,
            false,
        );
        self.rename_jobs.borrow_mut().insert(
            id,
            RenameJob {
                results,
                undoes: None,
                from_history: false,
                done: Some(done),
            },
        );
        self.show_progress_later(id);
    }

    /// Starts the undo of the last multi-rename; `Err` says why it does not.
    pub(super) fn start_rename_undo(
        self: &Rc<Self>,
        from_history: bool,
        done: Option<RenameDone>,
    ) -> Result<(), String> {
        let Some(window) = self.window.upgrade() else {
            return Ok(());
        };
        if self.undoing.get().is_some() {
            return Err(gettext("An undo is already running"));
        }
        // The batch to undo is the one that is not complete yet.
        if self
            .rename_jobs
            .borrow()
            .values()
            .any(|job| job.undoes.is_none())
        {
            return Err(gettext("A multi-rename is still running"));
        }
        let Some(record) = self.rename_log.borrow().last_record().cloned() else {
            return Err(gettext("There is no multi-rename to undo"));
        };
        self.next_count.set(Some(record.changes.len()));
        let (operation, results) = UndoMultiRename::new(record.clone());
        let id = self.submit_with(
            operation,
            JobName::new(gettext("Undo"), gettext("Multi-rename undone")),
            window.active(),
            Vec::new(),
            None,
            true,
            false,
        );
        self.undoing.set(Some(id));
        self.rename_jobs.borrow_mut().insert(
            id,
            RenameJob {
                results,
                undoes: Some(record),
                from_history,
                done,
            },
        );
        self.show_progress_later(id);
        Ok(())
    }

    /// What the finished job `id` moved back, when it is the undo of a multi-rename.
    pub(super) fn rename_undo_moves(&self, id: JobId) -> Vec<(Location, Location)> {
        let jobs = self.rename_jobs.borrow();
        jobs.get(&id)
            .filter(|job| job.undoes.is_some())
            .and_then(|job| job.results.get())
            .map(|result| {
                result
                    .moved
                    .iter()
                    .map(|(from, to)| (Location::local(from), Location::local(to)))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Brings the log and the undo history up to date with what the finished job
    /// `id` did, when it is a multi-rename or its undo.
    pub(super) fn settle_rename_job(&self, id: JobId, outcome: &Outcome) -> Option<Settled> {
        let RenameJob {
            results,
            undoes,
            from_history,
            done,
        } = self.rename_jobs.borrow_mut().remove(&id)?;
        // Without a result it ended before it began: nothing has changed.
        let result = results.get();
        let complete = result.as_ref().is_some_and(|result| result.complete);
        let result = result.unwrap_or_else(|| lcmd_core::rename::RenameResult {
            record: undoes.clone(),
            ..Default::default()
        });
        let end = if complete {
            RenameEnd::Complete(undoes.is_some().then(|| {
                RenameUndoReport {
                    kept_dirs: result.kept_dirs.clone(),
                }
                .message()
            }))
        } else {
            match outcome {
                Outcome::Failed(error) => {
                    RenameEnd::Failed(super::failure_details::ended(error).to_owned())
                }
                Outcome::Partial { errors, .. } => RenameEnd::Failed(reasons(errors)),
                _ => RenameEnd::Cancelled,
            }
        };
        if let Some(undone) = &undoes {
            // An undo that failed is not offered by Ctrl+Z again, so that what was
            // done before it can be undone; the tool still has it.
            let given_up = from_history && matches!(end, RenameEnd::Failed(_));
            let left = match &result.record {
                Some(record) if !given_up => record.changes.as_slice(),
                _ => &[],
            };
            {
                let mut journal = self.journal.borrow_mut();
                if given_up {
                    journal.give_up_multi_rename(&undone.changes);
                } else {
                    journal.settle_multi_rename(&undone.changes, left);
                }
            }
            self.rename_log
                .borrow_mut()
                .settle(undone, result.record.clone());
            if self.undoing.get() == Some(id) {
                self.undoing.set(None);
            }
            self.journal_changed();
        } else if let Some(record) = result.record.clone() {
            self.rename_log.borrow_mut().push(record);
        }
        let list = result
            .record
            .as_ref()
            .map(RenameRecord::result_list)
            .unwrap_or_default();
        let moved = result.moved.into_iter().map(|(_, to)| to);
        Some(Settled {
            undo: undoes.is_some(),
            outcome: RenameOutcome {
                restored: if undoes.is_some() {
                    moved.collect()
                } else {
                    Vec::new()
                },
                renamed: result
                    .record
                    .map(|record| record.changes)
                    .unwrap_or_default(),
                list,
                end,
            },
            done,
        })
    }

    /// Shows what a multi-rename changed in the panel it was started in.
    pub(super) fn refresh_after_rename(window: &LcmdWindow, job: &super::Job) {
        window.dispatch(lcmd_core::Msg::Refresh);
        if window.active() != job.side {
            window.refresh_shown(&job.directory);
        }
    }

    /// The command "Undo last multi-rename": works after the tool was closed.
    pub fn undo_multi_rename(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        if window.refuse_denied_action("multi-rename") {
            return;
        }
        if let Err(message) = self.start_rename_undo(false, None) {
            window.notify(crate::window::notice::Notice::new(message));
        }
    }
}

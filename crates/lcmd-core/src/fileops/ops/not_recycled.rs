//! A delete to the Recycle Bin of Windows that does not take every item: which ones
//! are left, and what the user wants done with them.

use super::DeleteOptions;
use super::delete::Delete;
use crate::comments::CommentBatch;
use crate::jobs::{Answer, DeleteMode, JobCtx, JobError, Operation as _, Outcome, VfsErrorCompat};
use crate::platform::cannot_recycle::CannotRecycle;
use crate::{Location, VfsError};

/// The items the Recycle Bin did not take, in their order.
#[derive(Default)]
pub(super) struct NotRecycled(Vec<(Location, CannotRecycle)>);

impl NotRecycled {
    /// How many there are.
    pub(super) fn len(&self) -> u64 {
        self.0.len() as u64
    }

    /// Whether `location` is one of those added since there were `before` of them.
    pub(super) fn added_since(&self, before: u64, location: &Location) -> bool {
        self.0
            .iter()
            .skip(usize::try_from(before).unwrap_or(usize::MAX))
            .any(|(kept, _)| kept == location)
    }

    /// Deals with `error` of one call for `part`. When it is a refusal, the others
    /// of the part are in the bin or may still go there, and each that is left is
    /// tried on its own for its own reason. Returns the error that stops the
    /// job, with the items it is about.
    pub(super) fn sort_out<'a>(
        &mut self,
        ctx: &JobCtx,
        part: &'a [Location],
        error: VfsError,
    ) -> Option<(&'a [Location], VfsError)> {
        let Some(reason) = CannotRecycle::of(&error) else {
            return Some((part, error));
        };
        if let [only] = part {
            self.0.push((only.clone(), reason));
            return None;
        }
        for location in part {
            let gone = ctx
                .registry
                .resolve(location)
                .stat(location)
                .is_err_and(|error| error.is_not_found());
            if gone || ctx.cancel.is_cancelled() {
                continue;
            }
            if let Err(error) = ctx.platform.trash(std::slice::from_ref(location)) {
                match CannotRecycle::of(&error) {
                    Some(reason) => self.0.push((location.clone(), reason)),
                    None => return Some((std::slice::from_ref(location), error)),
                }
            }
        }
        None
    }

    /// Asks once for each reason and deletes for good what the user says (a folder
    /// with something mounted inside is only reported); `false` when the job was cancelled.
    pub(super) fn resolve(
        self,
        ctx: &mut JobCtx,
        options: &DeleteOptions,
        batch: &mut CommentBatch,
        errors: &mut Vec<JobError>,
        skipped: &mut Vec<Location>,
    ) -> bool {
        for reason in CannotRecycle::ALL {
            let items: Vec<Location> = self
                .0
                .iter()
                .filter(|(_, other)| *other == reason)
                .map(|(location, _)| location.clone())
                .collect();
            if items.is_empty() {
                continue;
            }
            // Deleting for good does not enter a mount either: nothing to offer.
            if reason == CannotRecycle::Mounted {
                errors.extend(items.into_iter().map(|location| JobError {
                    location,
                    message: reason.explanation().into(),
                }));
                continue;
            }
            match ctx.ask_not_recyclable(&items, reason) {
                Answer::Delete => {}
                Answer::Skip => {
                    skipped.extend(items);
                    continue;
                }
                _ => {
                    ctx.cancel.cancel();
                    return false;
                }
            }
            let first = items[0].clone();
            let count = items.len();
            let before = errors.len() + skipped.len();
            let mut delete = Delete::with_options(
                items,
                DeleteOptions {
                    mode: DeleteMode::Permanent,
                    ..options.clone()
                },
            );
            let outcome = match delete.plan(ctx) {
                Ok(_) => delete.run_items(ctx, batch),
                Err(VfsError::Cancelled) => Outcome::Cancelled,
                Err(error) => {
                    errors.push(JobError {
                        message: ctx.error_text(&VfsErrorCompat::of(&error, &first)),
                        location: first,
                    });
                    continue;
                }
            };
            match outcome {
                Outcome::Cancelled => return false,
                Outcome::Partial {
                    errors: more,
                    skipped: left,
                    ..
                } => {
                    errors.extend(more);
                    skipped.extend(left);
                }
                Outcome::Failed(message) => errors.push(JobError {
                    location: first,
                    message,
                }),
                Outcome::Ok | Outcome::NoMatches => {}
            }
            let left = errors.len() + skipped.len() - before;
            let mut progress = ctx.progress();
            progress.erased += count.saturating_sub(left) as u64;
            ctx.set_progress(progress);
        }
        true
    }
}

#[cfg(test)]
#[path = "not_recycled_tests.rs"]
mod tests;

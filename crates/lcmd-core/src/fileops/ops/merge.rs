//! A folder onto a folder under a conditional answer ("Overwrite if newer",
//! "if smaller", "if larger", "Skip if same size and date"): the
//! folders are merged and the rule decides for
//! each entry inside, at every depth ([`super::conflict::ruling_inside`]).
//! What it keeps stays at the destination and is reported as skipped; a move
//! then takes away only what was copied.

use std::collections::HashSet;

use super::conflict::{self, Ruling};
use super::durable::Taken;
use super::filtered::{auto_rename, source_name};
use super::move_op::path_of;
use super::same::{self, Sources};
use super::transfer::{CopyDest, Unblocked, metadata_summary_with_vfs};
use crate::comments::CommentBatch;
use crate::fileops::fault::{self, Point};
use crate::i18n::gettext;
use crate::jobs::FailureText;
use crate::jobs::{Answer, ConflictOffers, JobCtx, JobError};
use crate::{CancelToken, Entry, EntryKind, Location, VfsError};

/// What the merge of one source did.
pub(super) struct Merge {
    /// The conditional answer, `None` under a plain "Overwrite".
    answer: Option<Answer>,
    /// The entries of the source that the rule left out.
    pub(super) kept: Vec<Location>,
    /// What was copied, a folder after what is in it.
    copied: Vec<Copied>,
    /// Followed links to folders behind which something was left out.
    held: Vec<Location>,
    /// How many followed links the copy is behind: what is there is not part
    /// of the source, and a move leaves it.
    behind: usize,
}

impl Merge {
    /// Whether everything is replaced ("Overwrite"), not decided by a rule.
    pub(super) fn overwrites(&self) -> bool {
        self.answer.is_none()
    }

    /// What was kept, without what `errors` name already.
    pub(super) fn kept_without(self, errors: &[JobError]) -> Vec<Location> {
        let named: HashSet<_> = errors.iter().map(|error| &error.location).collect();
        let mut kept = self.kept;
        kept.retain(|kept| !named.contains(kept));
        kept
    }
}

struct Copied {
    src: Location,
    dst: Location,
    folder: bool,
    /// Part of the source tree, so a move removes it.
    own: bool,
}

/// How far a [`Merge`] had got, to go back there before a retry.
#[derive(Clone, Copy, Default)]
pub(super) struct Mark {
    kept: usize,
    copied: usize,
    held: usize,
    behind: usize,
}

impl CopyDest<'_> {
    /// Merges the folder copied next into the one that is there, under the
    /// conditional `answer` if there is one.
    pub(super) fn merge_with(&self, answer: Option<Answer>) {
        *self.merge.borrow_mut() = Some(Merge {
            answer,
            kept: Vec::new(),
            copied: Vec::new(),
            held: Vec::new(),
            behind: self.names.links(),
        });
    }

    /// Notes `src` as left at the source.
    pub(super) fn merge_keep(&self, src: &Location) {
        if let Some(merge) = self.merge.borrow_mut().as_mut() {
            merge.kept.push(src.clone());
        }
    }

    pub(super) fn take_merge(&self) -> Option<Merge> {
        self.merge.take()
    }

    pub(super) fn merge_mark(&self) -> Mark {
        self.merge
            .borrow()
            .as_ref()
            .map_or_else(Mark::default, |merge| Mark {
                kept: merge.kept.len(),
                copied: merge.copied.len(),
                held: merge.held.len(),
                behind: merge.behind,
            })
    }

    pub(super) fn merge_rewind(&self, mark: Mark) {
        if let Some(merge) = self.merge.borrow_mut().as_mut() {
            merge.kept.truncate(mark.kept);
            merge.copied.truncate(mark.copied);
            merge.held.truncate(mark.held);
            merge.behind = mark.behind;
        }
    }

    /// What the rule of a merge says about the entry `src`, which goes to
    /// `dst`: written, or left out (noted then). Under "skip if same size and
    /// date" a file that differs is asked about, so it can also
    /// get another name. Only for entries inside the folders being copied:
    /// the job rules on its sources itself.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn ruled(
        &self,
        ctx: &JobCtx,
        src_vfs: &dyn crate::Vfs,
        src: &Location,
        dst: &Location,
        kind: &EntryKind,
        source: &Entry,
    ) -> Result<Unblocked, VfsError> {
        if self.open_folders().is_empty() {
            return Ok(Unblocked::Write);
        }
        let Some(Some(mut answer)) = self
            .merge
            .borrow()
            .as_ref()
            .map(|merge| merge.answer.clone())
        else {
            return Ok(Unblocked::Write);
        };
        let target = match self.vfs().stat(dst) {
            Ok(target) => target,
            Err(missing) if missing.is_not_found() => return Ok(Unblocked::Write),
            Err(error) => return Err(error),
        };
        let a_file = !matches!(kind, EntryKind::Dir | EntryKind::Symlink { .. });
        if answer == Answer::SkipSame && a_file && !target.is_dir() && !target.is_link() {
            if !ctx.is_undated(src)
                && conflict::same_entries(src_vfs, src, source, self.vfs(), dst, &target)
            {
                self.merge_keep(src);
                return Ok(Unblocked::Leave);
            }
            answer = ctx.ask_differing(
                src.clone(),
                dst.clone(),
                metadata_summary_with_vfs(src, src_vfs),
                metadata_summary_with_vfs(dst, self.vfs()),
                ConflictOffers {
                    sizes: true,
                    rename_existing: true,
                    ..ConflictOffers::default()
                },
            );
            match answer {
                Answer::Overwrite | Answer::Retry => {
                    self.names.allow(dst);
                    return Ok(Unblocked::Write);
                }
                Answer::Rename(name) => {
                    let renamed = if name.is_empty() {
                        auto_rename(dst, self.vfs())
                    } else {
                        // Security: one plain component, checked there.
                        conflict::free_sibling(self.vfs(), dst, &name)
                    };
                    return Ok(self.renamed(src, renamed.map(Unblocked::Elsewhere)));
                }
                Answer::RenameExisting(name) => {
                    let aside = conflict::rename_existing(self.vfs(), dst, &name).map(|moved| {
                        Unblocked::Aside(conflict::RenamedAside::new(
                            ctx.registry.resolve(dst),
                            dst.clone(),
                            moved,
                        ))
                    });
                    return Ok(self.renamed(src, aside));
                }
                Answer::Skip
                | Answer::OverwriteOlder
                | Answer::OverwriteSmaller
                | Answer::OverwriteLarger => {}
                _ => {
                    ctx.cancel.cancel();
                    return Err(VfsError::Cancelled);
                }
            }
        }
        if answer == Answer::Skip
            || conflict::ruling_inside(&answer, kind, source, &target) == Ruling::Keep
        {
            self.merge_keep(src);
            return Ok(Unblocked::Leave);
        }
        self.names.allow(dst);
        Ok(Unblocked::Write)
    }

    /// `renamed`, or `src` left out and reported when no name could be given.
    fn renamed(&self, src: &Location, renamed: Result<Unblocked, VfsError>) -> Unblocked {
        renamed.unwrap_or_else(|error| {
            self.record_skipped(src, FailureText::of(&error));
            Unblocked::Leave
        })
    }

    /// Whether what `src` would be written to at `dst` is the source itself
    /// or another part of what the job copies (noted and reported then).
    pub(super) fn leaves_alone(
        &self,
        ctx: &JobCtx,
        src: &Location,
        dst: &Location,
        kind: &EntryKind,
    ) -> bool {
        let Some(sources) = self.sources else {
            return false;
        };
        let depth = self.open_folders().len();
        let found = sources.is_at(ctx, src, dst)
            || (depth == 0 && sources.holds_folder_of(ctx, dst))
            // The folder being written comes up in the source: it lies
            // inside, through a bind mount or a followed link.
            || (depth > 0
                && *kind != EntryKind::File
                && matches!(src, Location::Local(path)
                    if self.top.get().is_some() && same::followed(ctx, path) == self.top.get()));
        if found {
            self.same.borrow_mut().push(Sources::report(src));
            if let Some(merge) = self.merge.borrow_mut().as_mut() {
                merge.kept.push(src.clone());
            }
        }
        found
    }

    /// Notes the folder made or merged into for the source itself.
    pub(super) fn entered(&self, ctx: &JobCtx, dst: &Location) {
        if self.open_folders().len() == 1
            && let Location::Local(path) = dst
        {
            self.top.set(same::followed(ctx, path));
        }
    }

    pub(super) fn take_same(&self) -> Vec<JobError> {
        self.same.take()
    }

    pub(super) fn same_mark(&self) -> usize {
        self.same.borrow().len()
    }

    pub(super) fn same_rewind(&self, mark: usize) {
        self.same.borrow_mut().truncate(mark);
    }

    /// Notes that `src` was copied to `dst` (a folder: with what is in it).
    pub(super) fn record_copied(&self, src: &Location, dst: &Location, folder: bool) {
        if let Some(merge) = self.merge.borrow_mut().as_mut() {
            merge.copied.push(Copied {
                src: src.clone(),
                dst: dst.clone(),
                folder,
                own: merge.behind == 0,
            });
        }
    }

    /// Goes behind a followed link to a folder or a file.
    pub(super) fn enter_link(&self) -> Mark {
        self.names.enter_link();
        let mark = self.merge_mark();
        if let Some(merge) = self.merge.borrow_mut().as_mut() {
            merge.behind += 1;
        }
        mark
    }

    /// Comes back from behind the link `link` (read at `resolved`, else
    /// through the link). The link counts as copied only when nothing behind
    /// it was left out.
    pub(super) fn leave_link(
        &self,
        mark: Mark,
        link: &Location,
        resolved: Option<&Location>,
        dst: &Location,
        done: bool,
    ) {
        self.names.leave_link();
        for error in self.same.borrow_mut().iter_mut() {
            if Some(&error.location) == resolved {
                error.location = link.clone();
            }
        }
        let whole = {
            let mut merge = self.merge.borrow_mut();
            let Some(merge) = merge.as_mut() else {
                return;
            };
            merge.behind -= 1;
            // Named as the source names it, not by where it leads.
            for kept in merge.kept.iter_mut().skip(mark.kept) {
                if Some(&*kept) == resolved {
                    *kept = link.clone();
                }
            }
            let whole = merge.kept.len() == mark.kept;
            if !whole {
                merge.held.push(link.clone());
            }
            whole
        };
        if whole && done {
            self.record_copied(link, dst, false);
        }
    }
}

/// Removes what a merging move copied, when the rule kept something. Each
/// entry is removed alone and a folder only when it is empty, so nothing that
/// was not copied goes. Entries that failed, and links that were left out
/// (`incomplete`), keep the whole source, as in any move.
#[allow(clippy::too_many_arguments)]
pub(super) fn remove_copied(
    src: &Location,
    src_vfs: &dyn crate::Vfs,
    skipped: Vec<JobError>,
    taken: Option<&Taken>,
    incomplete: bool,
    merged: &Merge,
    errors: &mut Vec<JobError>,
    cancel: &CancelToken,
) {
    if !skipped.is_empty() || incomplete {
        errors.extend(skipped);
        errors.push(JobError {
            location: src.clone(),
            message: gettext("The source was kept because some of its items were not moved").into(),
        });
        return;
    }
    // The folders that hold something that stays.
    let mut holding = HashSet::new();
    for stays in merged.kept.iter().chain(&merged.held) {
        let mut folder = crate::parent_location(stays);
        while let Some(current) = folder {
            folder = crate::parent_location(&current);
            if !holding.insert(current) {
                break;
            }
        }
    }
    for entry in merged.copied.iter().filter(|entry| entry.own) {
        if entry.folder && holding.contains(&entry.src) {
            continue;
        }
        // A file that changed since it was copied stays.
        let changed = match taken {
            Some(taken) if !entry.folder => taken.why_kept(&entry.src, src_vfs, cancel),
            _ => None,
        };
        let error = match changed {
            Some(kept) => kept,
            None => match fault::hit(Point::Unlink, path_of(&entry.src))
                .map_err(|error| VfsError::from_io(&entry.src.to_string(), error))
                .and_then(|()| src_vfs.remove(&entry.src, false))
            {
                Ok(()) => continue,
                // A folder of an archive goes with its last member.
                Err(error) if error.is_not_found() => continue,
                Err(error) => JobError {
                    location: entry.src.clone(),
                    message: FailureText::of(&error),
                },
            },
        };
        errors.push(error);
        // Its folders stay with it, which needs no report of its own.
        let mut folder = crate::parent_location(&entry.src);
        while let Some(current) = folder {
            folder = crate::parent_location(&current);
            holding.insert(current);
        }
    }
}

/// Comments of a merge. A comment file that the rule kept at the destination
/// still has to get the comments of the files copied next to it; comments
/// stored with the files are not put on what was kept.
pub(super) fn carry_comments(batch: &mut CommentBatch, src: &Location, merged: &Merge) {
    batch.leave_out(src, &merged.kept);
    if !batch.in_comment_files() {
        return;
    }
    let folders: HashSet<_> = merged
        .kept
        .iter()
        .filter(|kept| {
            source_name(kept)
                .to_str()
                .is_some_and(crate::comments::is_file_name)
        })
        .filter_map(crate::parent_location)
        .collect();
    for entry in &merged.copied {
        if crate::parent_location(&entry.src).is_some_and(|folder| folders.contains(&folder)) {
            batch.copied(&entry.src, &entry.dst, true);
        }
    }
}

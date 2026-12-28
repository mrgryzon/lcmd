//! What a copy or move cannot replace: a file onto a folder, a folder onto a
//! file, an item onto itself. An answer chosen in advance that would end in an
//! error there is not carried out; the job asks ([`JobCtx::ask_blocked`]).

use super::CopyOptions;
use super::same::Sources;
use super::transfer::{metadata_summary, metadata_summary_with_vfs};
use crate::jobs::{Answer, Blocked, JobCtx};
use crate::{Entry, Location};

/// Whether `source` is copied as a folder: a link to one only when it is
/// followed.
pub(super) fn is_folder(src: &Location, source: &Entry, follow: bool) -> bool {
    source.is_dir() || (source.is_dir_like() && (follow || matches!(src, Location::Archive { .. })))
}

/// Whether the source (a folder or not) and `target` are a folder and what is
/// not one, so that neither can take the place of the other. A link to a
/// folder at the target is merged into.
pub(super) fn kinds_clash(folder: bool, target: &Entry) -> Option<Blocked> {
    if folder && !target.is_dir_like() {
        Some(Blocked::FolderOverFile)
    } else if !folder && target.is_dir() {
        Some(Blocked::FileOverFolder)
    } else {
        None
    }
}

/// One source and the entry `existing` that is where it goes (`dst`).
pub(super) struct Clash<'a> {
    pub(super) src: &'a Location,
    pub(super) src_vfs: &'a dyn crate::Vfs,
    pub(super) dst: &'a Location,
    pub(super) existing: &'a Location,
    pub(super) dst_vfs: &'a dyn crate::Vfs,
    /// [`is_folder`] of the source and the entry at `existing`, where the
    /// caller looked them up already.
    pub(super) folder: Option<bool>,
    pub(super) target: Option<&'a Entry>,
}

impl Clash<'_> {
    fn why(&self, ctx: &JobCtx, sources: &Sources, follow: bool) -> Option<Blocked> {
        if sources.is_at(ctx, self.src, self.dst) {
            return Some(Blocked::Itself);
        }
        let looked_up;
        let target = if let Some(target) = self.target {
            target
        } else {
            looked_up = self.dst_vfs.stat(self.existing).ok()?;
            &looked_up
        };
        let folder = match self.folder {
            Some(folder) => folder,
            None => is_folder(self.src, &self.src_vfs.stat(self.src).ok()?, follow),
        };
        kinds_clash(folder, target)
    }

    /// The answer to go by instead of `given` (the policy or an answer for
    /// all): `None` when the question of any conflict is to be asked.
    pub(super) fn answer(
        &self,
        ctx: &JobCtx,
        sources: &Sources,
        options: &CopyOptions,
        given: Option<Answer>,
    ) -> Option<Answer> {
        if !options.ask_blocked {
            return given;
        }
        // Skip and a new name go anywhere: nothing to look up.
        if matches!(
            given,
            Some(Answer::Skip | Answer::Rename(_) | Answer::Abort)
        ) {
            return given;
        }
        let Some(why) = self.why(ctx, sources, options.follow_symlinks) else {
            return given;
        };
        if given
            .as_ref()
            .is_some_and(|answer| self.works(ctx, answer, why))
        {
            return given;
        }
        Some(ctx.ask_blocked(
            why,
            self.src.clone(),
            self.existing.clone(),
            metadata_summary(self.src, ctx),
            metadata_summary_with_vfs(self.existing, self.dst_vfs),
        ))
    }

    /// Whether `answer` can be carried out although of `why`. The rules of
    /// "if newer", "if smaller" and "if larger" keep a folder or a file that
    /// the other cannot replace.
    fn works(&self, ctx: &JobCtx, answer: &Answer, why: Blocked) -> bool {
        match answer {
            Answer::Overwrite | Answer::Retry | Answer::Resume => false,
            Answer::OverwriteOlder
            | Answer::OverwriteSmaller
            | Answer::OverwriteLarger
            | Answer::SkipSame => why != Blocked::Itself,
            Answer::RenameExisting(_) => {
                why != Blocked::Itself || !Sources::is_entry(ctx, self.src, self.existing)
            }
            _ => true,
        }
    }
}

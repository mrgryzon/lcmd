//! Names that were free when the job looked and are taken when an item is to
//! get one: another program was there first. Nothing is replaced then; the item
//! is a conflict like one found at the start, with the same question, rule or
//! answer for all, and what was already copied is used.
//!
//! Of local targets only: a server would be asked once more for every file.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::hash::{BuildHasher, RandomState};

use super::CopyOptions;
use super::blocked;
use super::conflict::{self, RenamedAside, Ruling};
use super::filtered::auto_rename;
use super::same::Sources;
use super::transfer::{
    CopyDest, Unblocked, existing_entry, metadata_summary, metadata_summary_with_vfs,
};
use crate::jobs::{Answer, JobCtx};
use crate::{EntryKind, Location, VfsError};

/// What a copy knows about the names it gives.
#[derive(Default)]
pub(super) struct Names {
    /// Whether nothing was where the source itself goes.
    free: Cell<bool>,
    /// The same of the names in the folders being copied, the outermost first.
    folders: RefCell<Vec<bool>>,
    /// The names that may be replaced all the same, as hashes: what the copy
    /// made itself (it is copied again after an error) and what a rule allowed.
    replaceable: RefCell<HashSet<u64>>,
    hasher: RandomState,
    /// The answer for all, or the one chosen before the job began.
    given: RefCell<Option<Answer>>,
    late: RefCell<Late>,
    /// How many followed links the copy is behind.
    links: Cell<usize>,
}

/// What came of the names that were taken late, for the job to go by.
#[derive(Default)]
pub(super) struct Late {
    /// An answer given for all.
    pub(super) for_all: Option<Answer>,
    /// The entries that were not copied.
    pub(super) left: Vec<Location>,
    /// Where the source itself went instead.
    placed: Option<Location>,
    /// What was there and made room for the source itself.
    aside: Option<RenamedAside>,
    /// The source itself replaced something, or was merged into it.
    replaced: bool,
    /// Something inside the new folder is not of this job, or replaced such.
    mixed: bool,
}

/// What a job knows of the destination of one source.
pub(super) struct Destination<'a> {
    pub(super) at: &'a mut Location,
    /// Nothing was there, so that an undo may take it away.
    pub(super) fresh: &'a mut bool,
    /// A file was replaced whose comment goes too.
    pub(super) replaced: &'a mut bool,
    pub(super) aside: &'a mut Option<RenamedAside>,
}

impl Late {
    /// Tells the job what became of `destination`; `comments`: it keeps count
    /// of replaced files.
    pub(super) fn settle(&mut self, destination: &mut Destination<'_>, comments: bool) {
        if let Some(placed) = self.placed.take() {
            *destination.at = placed;
        }
        if let Some(aside) = self.aside.take() {
            *destination.aside = Some(aside);
        }
        if self.replaced || self.mixed {
            *destination.fresh = false;
        }
        *destination.replaced |= self.replaced && comments;
    }

    /// Whether the source `src` itself was left where it is.
    pub(super) fn left_itself(&self, src: &Location) -> bool {
        self.left.first() == Some(src)
    }
}

/// A name in an open folder of [`Names`], until dropped.
pub(super) struct Inside<'a>(&'a Names);

impl Drop for Inside<'_> {
    fn drop(&mut self) {
        self.0.folders.borrow_mut().pop();
    }
}

impl Names {
    /// Before the source is copied: whether nothing is where it goes, and the
    /// answer to go by when something is there after all.
    pub(super) fn expect(&self, free: bool, given: Option<Answer>) {
        self.free.set(free);
        *self.given.borrow_mut() = given;
    }

    /// Goes into a folder, where only what the job made is known to be (`free`).
    pub(super) fn enter(&self, free: bool) -> Inside<'_> {
        self.folders.borrow_mut().push(free);
        Inside(self)
    }

    pub(super) fn at_top(&self) -> bool {
        self.folders.borrow().is_empty()
    }

    /// `dst` may be replaced.
    pub(super) fn allow(&self, dst: &Location) {
        let name = self.hasher.hash_one(dst);
        self.replaceable.borrow_mut().insert(name);
    }

    /// Whether nothing is to be at `dst`.
    pub(super) fn is_free(&self, dst: &Location) -> bool {
        let inside = self.folders.borrow().last().copied();
        matches!(dst, Location::Local(_))
            && inside.unwrap_or(self.free.get())
            && !self
                .replaceable
                .borrow()
                .contains(&self.hasher.hash_one(dst))
    }

    /// Notes that a folder of someone else is used inside the new one: what is
    /// in it is asked about item by item, also when it is copied again.
    pub(super) fn share(&self, folder: &Location) {
        let name = self.hasher.hash_one(folder);
        self.replaceable.borrow_mut().remove(&name);
        self.late.borrow_mut().mixed = true;
    }

    /// What a link led to was left out: the link is what the job knows.
    pub(super) fn left_link(&self, resolved: &Location, link: &Location) {
        for left in &mut self.late.borrow_mut().left {
            if left == resolved {
                *left = link.clone();
            }
        }
    }

    pub(super) fn enter_link(&self) {
        self.links.set(self.links.get() + 1);
    }

    pub(super) fn leave_link(&self) {
        self.links.set(self.links.get().saturating_sub(1));
    }

    pub(super) fn links(&self) -> usize {
        self.links.get()
    }

    /// What came of the late names since the last call.
    pub(super) fn take_late(&self) -> Late {
        self.links.set(0);
        self.late.take()
    }
}

/// The error of a name that is taken.
pub(super) fn taken(dst: &Location) -> VfsError {
    VfsError::from_io(dst, std::io::ErrorKind::AlreadyExists.into())
}

impl CopyDest<'_> {
    /// Gives `src`, a `kind`, its name with `put`, which gets the name and
    /// whether it may replace what is there; where it may not, it fails with
    /// "already exists". Returns the name in the end, `None` when `src` is left
    /// out.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn give_name(
        &self,
        ctx: &JobCtx,
        src_vfs: &dyn crate::Vfs,
        src: &Location,
        dst: &Location,
        kind: &EntryKind,
        options: &CopyOptions,
        mut put: impl FnMut(&Location, bool) -> Result<(), VfsError>,
    ) -> Result<Option<Location>, VfsError> {
        if !self.names.is_free(dst) {
            // Elsewhere than here it is not asked: a step of the journal at a
            // name that was free has lost its item anyway.
            let over = *kind != EntryKind::Dir
                && (!matches!(dst, Location::Local(_)) || self.vfs().stat(dst).is_ok());
            put(dst, true)?;
            if over {
                ctx.replaced(dst);
            }
            return Ok(Some(dst.clone()));
        }
        let mut name = dst.clone();
        let mut replace = false;
        let mut aside = None;
        loop {
            match put(&name, replace) {
                Ok(()) => break,
                Err(error) if !replace && error.is_already_exists() => {}
                Err(error) => return Err(error),
            }
            match self.late(ctx, src_vfs, src, &name, kind, options)? {
                Unblocked::Write => replace = true,
                Unblocked::Elsewhere(other) => name = other,
                Unblocked::Aside(old) => aside = Some(old),
                Unblocked::Leave => return Ok(None),
            }
        }
        self.names.allow(&name);
        if replace && *kind != EntryKind::Dir {
            ctx.replaced(&name);
        }
        let mut late = self.names.late.borrow_mut();
        if self.names.at_top() {
            late.replaced |= replace;
            if name != *dst {
                late.placed = Some(name.clone());
            }
            if aside.is_some() {
                late.aside = aside;
            }
        } else if let Some(old) = &mut aside {
            old.keep_unrecorded(ctx);
        }
        Ok(Some(name))
    }

    /// What to do about `src`, whose name `dst` is taken by now.
    fn late(
        &self,
        ctx: &JobCtx,
        src_vfs: &dyn crate::Vfs,
        src: &Location,
        dst: &Location,
        kind: &EntryKind,
        options: &CopyOptions,
    ) -> Result<Unblocked, VfsError> {
        let top = self.names.at_top();
        self.names.late.borrow_mut().mixed |= !top;
        let ruled = self
            .merge
            .borrow()
            .as_ref()
            .is_some_and(|merge| !merge.overwrites());
        if ruled && !top {
            return self.ruled(ctx, src_vfs, src, dst, kind, &src_vfs.stat(src)?);
        }
        // Gone again: nobody's.
        let Some((existing, target)) = existing_entry(self.vfs(), dst)? else {
            return Ok(Unblocked::Write);
        };
        let nothing = Sources::new(&[], options.follow_symlinks);
        let folder = *kind == EntryKind::Dir;
        let clash = blocked::Clash {
            src,
            src_vfs,
            dst,
            existing: &existing,
            dst_vfs: self.vfs(),
            folder: Some(folder),
            target: Some(&target),
        };
        let given = self.names.given.borrow().clone();
        let answer = clash
            .answer(ctx, self.sources.unwrap_or(&nothing), options, given)
            .unwrap_or_else(|| {
                ctx.ask_conflict_offering(
                    src.clone(),
                    existing.clone(),
                    metadata_summary(src, ctx),
                    metadata_summary_with_vfs(&existing, self.vfs()),
                    conflict::offers(src_vfs, src, self.vfs(), &existing, false),
                )
            });
        let answer = match answer {
            Answer::ApplyToAll(answer) => {
                *self.names.given.borrow_mut() = Some((*answer).clone());
                self.names.late.borrow_mut().for_all = Some((*answer).clone());
                *answer
            }
            answer => answer,
        };
        // Deeper down each item of the folder is asked about by itself.
        let merges = top && folder && target.is_dir_like();
        match answer {
            Answer::Skip => {}
            Answer::Overwrite | Answer::Retry | Answer::Resume => {
                if merges {
                    self.merge_with(None);
                }
                return Ok(Unblocked::Write);
            }
            answer @ (Answer::OverwriteOlder
            | Answer::OverwriteSmaller
            | Answer::OverwriteLarger
            | Answer::SkipSame) => {
                let follow = options.follow_symlinks;
                match conflict::ruling(&answer, src_vfs, src, self.vfs(), dst, follow) {
                    // The time compared was not that of the source.
                    Ruling::Replace if answer == Answer::OverwriteOlder && ctx.is_undated(src) => {}
                    Ruling::Replace => return Ok(Unblocked::Write),
                    Ruling::Merge => {
                        if merges {
                            self.merge_with(Some(answer));
                        }
                        return Ok(Unblocked::Write);
                    }
                    Ruling::Keep => {}
                }
            }
            Answer::Rename(name) if name.is_empty() => {
                return auto_rename(dst, self.vfs()).map(Unblocked::Elsewhere);
            }
            // Security: the name is one plain component, checked there.
            Answer::Rename(name) => {
                return conflict::free_sibling(self.vfs(), dst, &name).map(Unblocked::Elsewhere);
            }
            Answer::RenameExisting(name) => {
                let moved = conflict::rename_existing(self.vfs(), &existing, &name)?;
                let vfs = ctx.registry.resolve(dst);
                return Ok(Unblocked::Aside(RenamedAside::new(vfs, existing, moved)));
            }
            _ => {
                ctx.cancel.cancel();
                return Err(VfsError::Cancelled);
            }
        }
        if !top && self.merge.borrow().is_some() {
            self.merge_keep(src);
        } else {
            self.names.late.borrow_mut().left.push(src.clone());
        }
        Ok(Unblocked::Leave)
    }
}

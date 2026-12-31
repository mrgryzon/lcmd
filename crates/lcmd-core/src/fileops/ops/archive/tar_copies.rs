//! TAR members stored more than once, as F5 into the archive, `tar -r` and
//! `tar -u` leave them. The last copy counts (the browser shows it, `tar`
//! extracts it), but a stream does not tell which one is the last, so each copy
//! is written over the one before: over this unpack's own file, which is no
//! conflict. What was decided about a file that was there before the unpack
//! holds for the later copies too, and only the last copy is reported.
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::jobs::JobCtx;
use crate::{Location, VfsError};

use super::conflicts::{Conflicts, Decision, Destination, Member, Refusal};
use super::extract::{ExtractedFile, PendingLink, ensure_safe_parent, write_extracted};
use super::left_out::{LinksLeftOut, Ticket};

/// What earlier copies of a member leave for the next one.
#[derive(Clone, Debug, Default)]
pub(super) struct Earlier {
    /// The file written for one of them.
    file: Option<ExtractedFile>,
    /// The answer that left out the copy before.
    refusal: Option<Refusal>,
}

impl Earlier {
    /// Where the next copy goes: over the file of the earlier one if it is
    /// still there, else where `conflicts` decides.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn decide(
        self,
        root: &Path,
        target: &Path,
        member: &Member<'_>,
        conflicts: &mut Conflicts,
        ctx: &JobCtx,
        skipped: &mut Vec<Location>,
    ) -> Result<Decision, VfsError> {
        if let Some(file) = self.file.filter(|file| file.is_there(root)) {
            let destination = file.into_destination();
            conflicts.dated(&destination, member.modified);
            return Ok(Decision::Write(Destination::replacing(destination)));
        }
        conflicts.decide(target, member, self.refusal, ctx, skipped)
    }
}

/// A member whose last copy so far is not a file written.
enum Unwritten {
    /// Reported at this index of the skipped locations.
    Skipped(usize, Earlier),
    /// A link to be made at the end, at this index of [`Copies::links`].
    Link(usize),
    /// A link that is not made, reported in [`Conflicts::links`].
    LeftOut(Ticket, Earlier),
    /// Reported as failed; further copies are not tried.
    Failed,
}

/// A regular file (or hard link) member to write.
pub(super) struct FileCopy {
    pub(super) member: PathBuf,
    pub(super) target: PathBuf,
    pub(super) size: u64,
    pub(super) mode: u32,
    pub(super) modified: Option<SystemTime>,
}

/// The members of one unpack by the path the browser shows them at.
#[derive(Default)]
pub(super) struct Copies {
    /// The members whose last copy so far is a regular file, which a hard link
    /// may copy.
    files: HashMap<PathBuf, ExtractedFile>,
    unwritten: HashMap<PathBuf, Unwritten>,
    /// `None`: replaced by a later copy.
    links: Vec<Option<PendingLink>>,
    /// Reports about copies that a later one replaced.
    outdated: HashSet<usize>,
}

impl Copies {
    /// The file `member` was written as, if it is one so far.
    pub(super) fn file(&self, member: &Path) -> Option<&ExtractedFile> {
        self.files.get(member)
    }

    /// Takes back what was noted about the copies of `member` before this one;
    /// `None` when the member failed already.
    pub(super) fn next_copy(
        &mut self,
        member: &Path,
        left_out: &mut LinksLeftOut,
    ) -> Option<Earlier> {
        if let Some(file) = self.files.remove(member) {
            return Some(Earlier {
                file: Some(file),
                refusal: None,
            });
        }
        match self.unwritten.get(member) {
            None => return Some(Earlier::default()),
            Some(Unwritten::Failed) => return None,
            Some(_) => {}
        }
        Some(match self.unwritten.remove(member) {
            Some(Unwritten::Skipped(report, earlier)) => {
                self.outdated.insert(report);
                earlier
            }
            Some(Unwritten::LeftOut(ticket, earlier)) => {
                left_out.retract(ticket);
                earlier
            }
            Some(Unwritten::Link(index)) => self
                .links
                .get_mut(index)
                .and_then(Option::take)
                .map(|link| link.earlier)
                .unwrap_or_default(),
            Some(Unwritten::Failed) | None => Earlier::default(),
        })
    }

    /// `member` was reported as failed.
    pub(super) fn failed(&mut self, member: PathBuf) {
        self.unwritten.insert(member, Unwritten::Failed);
    }

    /// Reports `member`, which is not made, as skipped at `target`.
    pub(super) fn skip(
        &mut self,
        member: PathBuf,
        target: &Path,
        earlier: Earlier,
        skipped: &mut Vec<Location>,
    ) {
        skipped.push(Location::local(target));
        self.unwritten
            .insert(member, Unwritten::Skipped(skipped.len() - 1, earlier));
    }

    /// Reports the link `member` as one that is not made, for `reason`.
    pub(super) fn leave_out(
        &mut self,
        member: PathBuf,
        reason: String,
        earlier: Earlier,
        left_out: &mut LinksLeftOut,
    ) {
        let ticket = left_out.add(&member, reason);
        self.unwritten
            .insert(member, Unwritten::LeftOut(ticket, earlier));
    }

    /// Whether the last copy of `member` so far is a link that is not made.
    pub(super) fn is_left_out(&self, member: &Path) -> bool {
        matches!(self.unwritten.get(member), Some(Unwritten::LeftOut(..)))
    }

    /// `link` is made at the end unless a later copy replaces it.
    pub(super) fn link(&mut self, link: PendingLink) {
        self.unwritten
            .insert(link.member.clone(), Unwritten::Link(self.links.len()));
        self.links.push(Some(link));
    }

    /// The links to make, in the order of the archive.
    pub(super) fn take_links(&mut self) -> Vec<PendingLink> {
        std::mem::take(&mut self.links)
            .into_iter()
            .flatten()
            .collect()
    }

    /// Writes the file `copy` with the data `input`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn write<R: Read>(
        &mut self,
        input: R,
        copy: FileCopy,
        earlier: Earlier,
        root: &Path,
        source: &Path,
        conflicts: &mut Conflicts,
        ctx: &JobCtx,
        progress: &mut (u64, u64),
        skipped: &mut Vec<Location>,
    ) -> Result<(), VfsError> {
        let FileCopy {
            member,
            target,
            size,
            mode,
            modified,
        } = copy;
        ensure_safe_parent(root, &target)?;
        let about = Member {
            archive: source,
            path: &member,
            size: Some(size),
            modified,
        };
        let decision = earlier.decide(root, &target, &about, conflicts, ctx, skipped)?;
        let destination = match decision {
            Decision::Write(destination) => destination,
            Decision::Skip(refusal) => {
                let earlier = Earlier {
                    file: None,
                    refusal: Some(refusal),
                };
                // Reported by `decide`.
                self.unwritten
                    .insert(member, Unwritten::Skipped(skipped.len() - 1, earlier));
                ctx.item_done();
                return Ok(());
            }
            Decision::Fail => {
                self.failed(member);
                ctx.item_done();
                return Ok(());
            }
        };
        let written = write_extracted(
            input,
            size,
            &destination,
            source,
            mode,
            modified,
            conflicts.asks_below(),
            ctx,
            progress,
        );
        if !conflicts.placed(&destination, written, ctx)? {
            self.failed(member);
            return Ok(());
        }
        let file = ExtractedFile::new(destination.into_path(), size, mode, modified)?;
        self.files.insert(member, file);
        Ok(())
    }

    /// Removes the reports about replaced copies from `skipped`.
    pub(super) fn drop_outdated(&self, skipped: &mut Vec<Location>) {
        if self.outdated.is_empty() {
            return;
        }
        let mut index = 0;
        skipped.retain(|_| {
            let keep = !self.outdated.contains(&index);
            index += 1;
            keep
        });
    }
}

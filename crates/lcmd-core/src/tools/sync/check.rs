//! What a step of a synchronization expects to find. The comparison is a
//! snapshot: right before a step copies over or deletes anything, the item is
//! looked at again, and one that changed meanwhile is left alone.
//!
//! - A target must still be as the comparison saw it: absent, or of the same
//!   kind, size and modification time (within the date tolerance of the
//!   comparison). A folder that stays only has to be a folder. A backend whose
//!   listings give coarser times than it says about one file (FTP without
//!   `MLSD`) states that as its `mtime_resolution`, which then counts too.
//! - A source must still be there and of the same kind. That it changed
//!   otherwise is fine: the newer one is copied.
//! - A folder that is deleted with its contents must not have gained an item
//!   the comparison does not know, nor hold one that changed.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::{resolve_link, same_kind, sizes_differ, time_delta};
use crate::jobs::JobCtx;
use crate::vfs::Vfs;
use crate::{Entry, EntryKind, Location, VfsError};

/// An item as the comparison saw it.
#[derive(Clone, Debug)]
pub(super) struct Seen {
    pub(super) at: Location,
    pub(super) entry: Entry,
    /// A link that was followed: the entry says what it points to.
    pub(super) via_link: bool,
}

/// What the comparison saw inside a folder.
#[derive(Debug, Default)]
pub(super) struct Known {
    /// By path relative to the folder, as its side spells it.
    entries: HashMap<PathBuf, (Entry, bool)>,
}

impl Known {
    pub(super) fn add(&mut self, path: &Path, entry: Entry, via_link: bool) {
        self.entries.insert(path.to_path_buf(), (entry, via_link));
    }
}

/// What a step needs at the place it changes.
// Windows paths are longer in memory, which tips the lint there. One of these
// is kept per planned step, next to far larger listings.
#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
pub(super) enum Target {
    /// Nothing was there (under any spelling, where case is ignored: the
    /// comparison would have paired it).
    Absent(Location),
    Present {
        seen: Seen,
        /// The contents of a folder that is deleted with them.
        below: Option<Known>,
        /// A folder that is deleted with contents the comparison did not list
        /// (it replaces a file or the other way round): its own time is all
        /// that tells whether something was added to it.
        dated: bool,
    },
    /// A folder to be made: nothing, or a folder.
    Folder(Location),
}

/// What a step expects before it runs.
#[derive(Debug)]
pub(super) struct Check {
    /// The date tolerance of the comparison.
    pub(super) tolerance: u64,
    /// What a copy reads.
    pub(super) source: Option<Seen>,
    pub(super) target: Option<Target>,
}

/// What is not as the comparison saw it.
pub(super) enum Stale {
    Source(Location),
    Target(Location),
    /// Items in a folder that is to be deleted, and the folder.
    Contents {
        folder: Location,
        items: Vec<Location>,
    },
}

/// The most items inside one folder that are named.
const NAMED: usize = 100;

impl Check {
    /// A check of nothing (the step looks itself).
    pub(super) fn none() -> Self {
        Self {
            tolerance: 0,
            source: None,
            target: None,
        }
    }

    /// Whether the step writes only where nothing is.
    pub(super) fn expects_absent(&self) -> Option<&Location> {
        match &self.target {
            Some(Target::Absent(at)) => Some(at),
            _ => None,
        }
    }

    /// Where the step puts what it copies.
    pub(super) fn place(&self) -> Option<&Location> {
        match &self.target {
            Some(Target::Absent(at) | Target::Folder(at)) => Some(at),
            Some(Target::Present { seen, .. }) => Some(&seen.at),
            None => None,
        }
    }

    /// `None` when everything is as expected.
    pub(super) fn run(&self, ctx: &JobCtx) -> Result<Option<Stale>, VfsError> {
        if let Some(source) = &self.source {
            let now = look(ctx, &source.at, source.via_link)?;
            if !now.is_some_and(|now| same_kind(&source.entry.kind, &now.kind)) {
                return Ok(Some(Stale::Source(source.at.clone())));
            }
        }
        match &self.target {
            None => Ok(None),
            Some(Target::Folder(at)) => Ok(look(ctx, at, false)?
                .filter(|now| !now.is_dir())
                .map(|_| Stale::Target(at.clone()))),
            Some(Target::Absent(at)) => {
                Ok(look(ctx, at, false)?.map(|_| Stale::Target(at.clone())))
            }
            Some(Target::Present { seen, below, dated }) => {
                let same = look(ctx, &seen.at, seen.via_link)?.is_some_and(|now| {
                    self.within_tolerance(ctx, &seen.at, |tolerance| {
                        unchanged(&seen.entry, &now, tolerance)
                            && (!dated || same_time(seen.entry.modified, now.modified, tolerance))
                    })
                });
                if !same {
                    return Ok(Some(Stale::Target(seen.at.clone())));
                }
                self.check_contents(ctx, &seen.at, below.as_ref())
            }
        }
    }

    fn check_contents(
        &self,
        ctx: &JobCtx,
        folder: &Location,
        known: Option<&Known>,
    ) -> Result<Option<Stale>, VfsError> {
        let Some(known) = known else {
            return Ok(None);
        };
        let vfs = ctx.registry.resolve(folder);
        let mut items = Vec::new();
        self.walk(ctx, vfs.as_ref(), folder, Path::new(""), known, &mut items)?;
        Ok((!items.is_empty()).then(|| Stale::Contents {
            folder: folder.clone(),
            items,
        }))
    }

    /// Adds to `changed` what in `folder` the comparison does not know as it
    /// is now. An item that is gone is nothing to keep.
    fn walk(
        &self,
        ctx: &JobCtx,
        vfs: &dyn Vfs,
        folder: &Location,
        path: &Path,
        known: &Known,
        changed: &mut Vec<Location>,
    ) -> Result<(), VfsError> {
        let mut entries = Vec::new();
        let listed = ctx.with_archive_password(|| {
            entries.clear();
            vfs.read_dir(folder, &ctx.cancel, &mut |batch| entries.extend(batch))
        });
        match listed {
            Err(missing) if missing.is_not_found() => return Ok(()),
            listed => listed?,
        }
        // A listing, as the comparison read one.
        let tolerance = Duration::from_secs(self.tolerance);
        let mut folders: Vec<(Location, PathBuf)> = Vec::new();
        for entry in entries {
            if changed.len() >= NAMED {
                return Ok(());
            }
            let below = path.join(&entry.name);
            let as_seen = known.entries.get(&below).is_some_and(|(was, via_link)| {
                // A followed link: deleting it leaves what it points to.
                (*via_link && entry.is_link()) || unchanged(was, &entry, tolerance)
            });
            if !as_seen {
                changed.push(entry.location);
            } else if entry.is_dir() {
                folders.push((entry.location, below));
            }
        }
        for (location, below) in folders {
            self.walk(ctx, vfs, &location, &below, known, changed)?;
        }
        Ok(())
    }

    /// Whether what `stat` says of `at` now matches what was listed: within
    /// the tolerance of the comparison, or else within the resolution of the
    /// backend's listings (only asked for then).
    fn within_tolerance(
        &self,
        ctx: &JobCtx,
        at: &Location,
        matches: impl Fn(Duration) -> bool,
    ) -> bool {
        let tolerance = Duration::from_secs(self.tolerance);
        matches(tolerance) || {
            let info = ctx.registry.resolve(at).info(at);
            matches(tolerance.max(info.traits.mtime_resolution))
        }
    }
}

/// Whether `now` is what `was` was: the same kind, and for a file the same
/// size (where both are known) and time, for a link the same target.
fn unchanged(was: &Entry, now: &Entry, tolerance: Duration) -> bool {
    match (&was.kind, &now.kind) {
        (EntryKind::File, EntryKind::File) => {
            !sizes_differ(was.size, now.size) && same_time(was.modified, now.modified, tolerance)
        }
        (EntryKind::Symlink { target: was, .. }, EntryKind::Symlink { target: now, .. }) => {
            was == now
        }
        (was, now) => same_kind(was, now),
    }
}

fn same_time(was: Option<SystemTime>, now: Option<SystemTime>, tolerance: Duration) -> bool {
    match (was, now) {
        (Some(was), Some(now)) => time_delta(was, now) <= tolerance,
        (was, now) => was == now,
    }
}

/// What is at `location` now.
fn look(ctx: &JobCtx, location: &Location, via_link: bool) -> Result<Option<Entry>, VfsError> {
    let vfs = ctx.registry.resolve(location);
    match ctx.with_archive_password(|| vfs.stat_with_cancel(location, &ctx.cancel)) {
        Ok(entry) => Ok(Some(
            if via_link && vfs.native_paths() {
                resolve_link(&entry, &[])
            } else {
                None
            }
            .unwrap_or(entry),
        )),
        Err(missing) if missing.is_not_found() => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::Attrs;

    #[test]
    fn a_size_that_is_not_known_is_no_change() {
        let entry = |size| Entry {
            name: "file".into(),
            location: Location::local("/left/file"),
            kind: EntryKind::File,
            size,
            modified: Some(std::time::UNIX_EPOCH),
            created: None,
            attrs: Attrs::default(),
            content_type: None,
            extra: crate::property::Properties::default(),
        };
        let same = |was, now| unchanged(&entry(was), &entry(now), Duration::ZERO);
        assert!(same(Some(5), Some(5)));
        assert!(same(Some(5), None));
        assert!(same(None, Some(5)));
        assert!(!same(Some(5), Some(6)));
    }
}

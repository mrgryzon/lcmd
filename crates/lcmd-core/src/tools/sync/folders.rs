//! The folders a synchronization makes, and what they get of their sources: the
//! modification time and permissions (on Windows the attributes) when nothing more
//! is written into them; until then they are open to nobody the source is closed
//! to. (A folder that is copied whole gets them from the copy.)

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use super::plan::kept_attributes;
use super::run::{EmptyFolder, Role, SyncStep};
use crate::jobs::FailureText;
use crate::jobs::JobCtx;
use crate::ops::{FolderAttributes, not_kept, source_name};
use crate::{Location, Side, parent_location};

/// A folder that a step is about to make, or made.
pub(super) struct NewFolder {
    source: Location,
    at: Location,
    attributes: FolderAttributes,
    /// Its row.
    side: Side,
    path: PathBuf,
}

#[derive(Default)]
pub(super) struct NewFolders {
    /// The outer ones before those in them.
    made: Vec<NewFolder>,
    /// Folders that need no other look.
    present: HashSet<Location>,
}

impl NewFolders {
    /// The folders `step` will make, with what they get: those of its role, and
    /// the missing ones on the way to a local copy, which the copy makes.
    pub(super) fn missing(&mut self, ctx: &JobCtx, step: &SyncStep) -> Vec<NewFolder> {
        let mut wanted = Vec::new();
        match step.role {
            Role::Folder => {
                if let Some(source) = &step.check.source {
                    let (source, at) = (&source.at, &step.location);
                    if matches!(at, Location::Local(_)) {
                        wanted = folders_above(source, at, &step.path);
                    }
                    wanted.push((source.clone(), at.clone(), step.path.clone()));
                }
            }
            Role::EmptyFolders(_) => {
                for EmptyFolder { source, at, path } in &step.folders {
                    if matches!(at, Location::Local(_)) {
                        wanted.extend(folders_above(&source.at, at, path));
                    }
                    wanted.push((source.at.clone(), at.clone(), path.clone()));
                }
            }
            Role::Copy => {
                if let Some(at @ Location::Local(_)) = step.check.place() {
                    wanted = folders_above(&step.location, at, &step.path);
                }
            }
            Role::Delete | Role::ReplaceDelete { .. } | Role::Rename { .. } => {}
        }
        let mut seen = HashSet::new();
        wanted.retain(|(_, at, _)| !self.present.contains(at) && seen.insert(at.clone()));
        wanted
            .into_iter()
            .filter_map(|(source, at, path)| {
                match ctx.registry.resolve(&at).stat(&at) {
                    Err(missing) if missing.is_not_found() => {}
                    _ => {
                        self.present.insert(at);
                        return None;
                    }
                }
                Some(NewFolder {
                    attributes: FolderAttributes::of_source(ctx, &source, &kept_attributes()),
                    source,
                    at,
                    side: step.side,
                    path,
                })
            })
            .collect()
    }

    /// Makes those of `wanted` that are only on the way to what `step` makes: what
    /// makes that would make them open to others.
    pub(super) fn make_way(ctx: &JobCtx, step: &SyncStep, wanted: &[NewFolder]) {
        for folder in wanted {
            let own = match step.role {
                Role::Folder => folder.at == step.location,
                Role::EmptyFolders(_) => step.folders.iter().any(|empty| empty.at == folder.at),
                _ => false,
            };
            if !own {
                // The step meets the same trouble, and reports it.
                let vfs = ctx.registry.resolve(&folder.at);
                let _ = folder.attributes.create(vfs.as_ref(), &folder.at);
            }
        }
    }

    /// Notes which of `wanted` are there after `step` ran, and what it renamed.
    pub(super) fn made(
        &mut self,
        ctx: &JobCtx,
        step: &SyncStep,
        wanted: Vec<NewFolder>,
        succeeded: bool,
    ) {
        for folder in wanted {
            let made = ctx.registry.resolve(&folder.at).stat(&folder.at);
            if made.is_ok_and(|entry| entry.is_dir()) {
                self.present.insert(folder.at.clone());
                self.made.push(folder);
            }
        }
        if let Role::Rename { to, .. } = &step.role
            && succeeded
        {
            for folder in &mut self.made {
                if let Some(at) = moved_along(&folder.at, &step.location, to) {
                    folder.at = at;
                }
            }
        }
    }

    /// The folders made for the row `path` or below it are gone again.
    pub(super) fn forget(&mut self, side: Side, path: &Path) {
        self.made
            .retain(|folder| folder.side != side || !folder.path.starts_with(path));
        self.present.clear();
    }

    /// Gives the folders what they keep, the innermost first; `failed` gets
    /// the source and the message of one that refuses.
    pub(super) fn finish(self, ctx: &JobCtx, mut failed: impl FnMut(&Location, FailureText)) {
        for folder in self.made.into_iter().rev() {
            let vfs = ctx.registry.resolve(&folder.at);
            if let Err(error) = folder.attributes.finish_in(ctx, vfs.as_ref(), &folder.at)
                && !error.is_not_found()
            {
                failed(&folder.source, not_kept(&error));
            }
        }
    }
}

/// The folders between the root of the synchronization and `at`, the copy of
/// `source` for the row `path`, with their sources and rows, outermost first.
fn folders_above(
    source: &Location,
    at: &Location,
    path: &Path,
) -> Vec<(Location, Location, PathBuf)> {
    let mut folders = Vec::new();
    let (mut source, mut at, mut path) = (source.clone(), at.clone(), path);
    while let Some(row) = path.parent().filter(|row| !row.as_os_str().is_empty())
        && let (Some(from), Some(to)) = (parent_location(&source), parent_location(&at))
    {
        (source, at, path) = (from, to, row);
        folders.push((source.clone(), at.clone(), path.to_path_buf()));
    }
    folders.reverse();
    folders
}

/// Where `location` is after `from` was renamed to `to`; `None` when it is not
/// `from` or in it.
fn moved_along(location: &Location, from: &Location, to: &Location) -> Option<Location> {
    let mut names = Vec::new();
    let mut outer = location.clone();
    while outer != *from {
        names.push(source_name(&outer));
        outer = parent_location(&outer)?;
    }
    names.iter().rev().try_fold(to.clone(), |folder, name| {
        super::plan::join_relative(&folder, Path::new(name)).ok()
    })
}

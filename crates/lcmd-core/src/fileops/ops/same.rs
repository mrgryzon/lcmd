//! Whether something at a destination is the source itself, reached another
//! way: a link that leads back into the source, a hard link, a bind mount.
//! Such an item is left alone (writing to it would damage the source, and a
//! move would then remove the only copy). Files are compared by their
//! identity on the file system ([`FileId`]), never by the text of their paths.
//! Of servers and archives only the location itself is known.

use std::cell::OnceCell;
use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::Path;

use super::locations::local_path;
use crate::Location;
use crate::file_id::FileId;
use crate::i18n::gettext;
use crate::jobs::{JobCtx, JobError};

/// The identities of one entry: its own, and what it leads to.
struct Ids {
    own: Option<FileId>,
    followed: Option<FileId>,
    link: bool,
}

impl Ids {
    /// Fails when the entry may be there but cannot be looked at.
    fn of(path: &Path) -> io::Result<Self> {
        let metadata = fs::symlink_metadata(path)?;
        Ok(Self {
            own: FileId::of(path, &metadata).ok(),
            followed: FileId::of_path(path).ok(),
            link: metadata.file_type().is_symlink(),
        })
    }
}

/// What a job copies or moves, to recognise it at the destination.
pub(super) struct Sources {
    roots: Vec<Location>,
    follow: bool,
    /// Everything in the sources, read when first needed.
    tree: OnceCell<HashSet<FileId>>,
    /// The source folders themselves, looked up once: a job asks about them
    /// for every item it copies.
    folders: OnceCell<HashSet<FileId>>,
}

impl Sources {
    pub(super) fn new(roots: &[Location], follow: bool) -> Self {
        Self {
            roots: roots.to_vec(),
            follow,
            tree: OnceCell::new(),
            folders: OnceCell::new(),
        }
    }

    /// The report of an item that is left alone.
    pub(super) fn report(src: &Location) -> JobError {
        JobError {
            location: src.clone(),
            message: gettext("source and destination are the same").into(),
        }
    }

    /// Whether writing to `dst` would write to `src` or to something else the
    /// job copies.
    pub(super) fn is_at(&self, ctx: &JobCtx, src: &Location, dst: &Location) -> bool {
        if src == dst {
            return true;
        }
        match (src, dst) {
            (Location::Local(from), Location::Local(to)) => {
                let there = match Ids::of(to) {
                    Ok(there) => there,
                    // Through the administrator helper, between two folders
                    // the user cannot look into: it cannot be told, so
                    // nothing is risked.
                    Err(error) => {
                        return error.kind() == io::ErrorKind::PermissionDenied
                            && local_path(ctx, dst).is_none()
                            && Ids::of(from)
                                .is_err_and(|e| e.kind() == io::ErrorKind::PermissionDenied);
                    }
                };
                if let Ok(here) = Ids::of(from) {
                    if here.own.is_some() && here.own == there.own {
                        return true;
                    }
                    // A link written in the place of a link changes neither
                    // of the things they point to.
                    if here.link && there.link && !self.follow {
                        return false;
                    }
                    if (here.own.is_some() && here.own == there.followed)
                        // A link about to take the place of what it points to.
                        || (!there.link && here.followed.is_some() && here.followed == there.own)
                    {
                        return true;
                    }
                }
                let tree = self.tree(ctx);
                [there.own, there.followed]
                    .into_iter()
                    .flatten()
                    .any(|id| tree.contains(&id))
            }
            (Location::Archive { container, .. }, Location::Local(to)) => {
                matches!(container.as_ref(), Location::Local(archive)
                    if FileId::of_path(archive).is_ok_and(|id| FileId::of_path(to).ok() == Some(id)))
            }
            _ => false,
        }
    }

    /// Whether the entry `existing` itself (not what it leads to) is `src`, so
    /// that renaming it would rename the source.
    pub(super) fn is_entry(src: &Location, existing: &Location) -> bool {
        match (src, existing) {
            (Location::Local(from), Location::Local(to)) => Ids::of(from)
                .ok()
                .and_then(|from| from.own)
                .is_some_and(|id| Ids::of(to).is_ok_and(|to| to.own == Some(id))),
            _ => src == existing,
        }
    }

    /// Whether the folder `dst` would be made in lies inside a source folder
    /// (a link leading back).
    pub(super) fn holds_folder_of(&self, dst: &Location) -> bool {
        let Location::Local(path) = dst else {
            return false;
        };
        let roots = self.folders.get_or_init(|| {
            self.roots
                .iter()
                .filter_map(|root| match root {
                    Location::Local(root)
                        if fs::symlink_metadata(root).is_ok_and(|m| m.is_dir()) =>
                    {
                        FileId::of_path(root).ok()
                    }
                    _ => None,
                })
                .collect()
        });
        if roots.is_empty() {
            return false;
        }
        // The nearest folder that is there, with links resolved.
        path.ancestors()
            .skip(1)
            .find_map(|folder| fs::canonicalize(folder).ok())
            .is_some_and(|folder| {
                folder
                    .ancestors()
                    .any(|above| FileId::of_path(above).is_ok_and(|id| roots.contains(&id)))
            })
    }

    /// Whether a folder between `dst` and the target folder `target` is one of
    /// the source folders or inside one.
    pub(super) fn leads_back(&self, ctx: &JobCtx, dst: &Location, target: &Location) -> bool {
        let mut folder = crate::parent_location(dst);
        while let Some(Location::Local(path)) = &folder {
            if folder.as_ref() == Some(target) {
                break;
            }
            if let Ok(id) = FileId::of_path(path)
                && self.tree(ctx).contains(&id)
            {
                return true;
            }
            folder = folder.as_ref().and_then(crate::parent_location);
        }
        false
    }

    fn holds_a_root(&self, link: &Path) -> bool {
        let Ok(folder) = fs::canonicalize(link) else {
            return false;
        };
        self.roots.iter().any(|root| {
            matches!(root, Location::Local(root)
                if fs::canonicalize(root).is_ok_and(|root| root.starts_with(&folder)))
        })
    }

    fn tree(&self, ctx: &JobCtx) -> &HashSet<FileId> {
        self.tree.get_or_init(|| {
            let mut found = HashSet::new();
            let mut pending: Vec<_> = self
                .roots
                .iter()
                .filter_map(|root| match root {
                    Location::Local(path) => Some(path.clone()),
                    _ => None,
                })
                .collect();
            while let Some(path) = pending.pop() {
                if ctx.cancel.is_cancelled() {
                    break;
                }
                let Ok(metadata) = fs::symlink_metadata(&path) else {
                    continue;
                };
                // A folder is entered once, however many links lead to it.
                let mut enter = false;
                if let Ok(id) = FileId::of(&path, &metadata) {
                    enter = found.insert(id) && metadata.is_dir();
                }
                // A link that leads to a folder holding a source is a loop,
                // which no copy follows (the destination may be in it).
                if self.follow
                    && metadata.file_type().is_symlink()
                    && !self.holds_a_root(&path)
                    && let Ok(id) = FileId::of_path(&path)
                {
                    enter = found.insert(id) && path.is_dir();
                }
                if enter && let Ok(entries) = fs::read_dir(&path) {
                    pending.extend(entries.filter_map(|entry| Some(entry.ok()?.path())));
                }
            }
            found
        })
    }
}

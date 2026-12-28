//! Which file is which in administrator mode: the identities of entries as the
//! elevation helper sees them. This process may not be allowed to look at them,
//! and what it cannot see is no proof that two entries are not the same.
//!
//! Nothing but the helper's usual `stat` and listings is asked, which tell the
//! device and the inode of every entry. A link is followed here, one step after
//! the other.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::same::Ids;
use crate::file_id::FileId;
use crate::jobs::JobCtx;
use crate::platform::elevate::helper::HelperVfs;
use crate::{Entry, EntryKind, Location, Vfs, VfsError};

/// As many links as Linux follows in one path.
const MAX_LINKS: u32 = 40;

pub(super) struct HelperLook(Arc<HelperVfs>);

impl HelperLook {
    /// `None` without administrator mode.
    pub(super) fn of(ctx: &JobCtx) -> Option<Self> {
        ctx.registry.elevation().map(Self)
    }

    /// The identities of the entry at `path`, `None` when nothing is there.
    /// What the helper cannot look at (a FUSE mount of the user) this process may
    /// know. Fails when neither can tell.
    pub(super) fn ids(&self, path: &Path) -> Result<Option<Ids>, VfsError> {
        match self.ids_in_helper(path) {
            Ok(Some(ids)) if ids.hidden => Ok(ids_here(path).unwrap_or(None).or(Some(ids))),
            Err(error) => ids_here(path).map_err(|_| error),
            told => told,
        }
    }

    fn ids_in_helper(&self, path: &Path) -> Result<Option<Ids>, VfsError> {
        let Some(entry) = self.stat(path)? else {
            return Ok(None);
        };
        let own = identity(&entry)?;
        let link = entry.is_link();
        let followed = if link {
            self.target(path, entry)
                .and_then(|target| target.as_ref().map(identity).transpose())
        } else {
            Ok(Some(own))
        };
        Ok(Some(Ids {
            own: Some(own),
            hidden: followed.is_err(),
            followed: followed.unwrap_or(None),
            link,
        }))
    }

    fn stat(&self, path: &Path) -> Result<Option<Entry>, VfsError> {
        match self.0.stat(&Location::Local(path.to_path_buf())) {
            Ok(entry) => Ok(Some(entry)),
            Err(error) if is_absent(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// What `entry` at `path` leads to in the end, `None` when that is nothing.
    fn target(&self, path: &Path, mut entry: Entry) -> Result<Option<Entry>, VfsError> {
        let mut path = path.to_path_buf();
        for _ in 0..=MAX_LINKS {
            let EntryKind::Symlink { target, .. } = &entry.kind else {
                return Ok(Some(entry));
            };
            if target.is_empty() {
                // It could not be read.
                return Err(VfsError::Unsupported);
            }
            path = path.parent().unwrap_or(Path::new("/")).join(target);
            match self.stat(&path)? {
                Some(next) => entry = next,
                None => return Ok(None),
            }
        }
        Ok(None)
    }

    /// The nearest folder above `path` that is there and all folders that one is
    /// in, with links resolved.
    pub(super) fn folders_above(&self, path: &Path) -> Result<Vec<FileId>, VfsError> {
        for folder in path.ancestors().skip(1) {
            if self.stat(&folder.join("."))?.is_some() {
                return self.with_folders_above(folder);
            }
        }
        Ok(Vec::new())
    }

    fn with_folders_above(&self, folder: &Path) -> Result<Vec<FileId>, VfsError> {
        let look = |path: &Path| identity(&self.0.stat(&Location::Local(path.to_path_buf()))?);
        let root = look(Path::new("/"))?;
        let mut found = Vec::new();
        let mut path = folder.join(".");
        loop {
            let id = look(&path)?;
            // Only `/` is its own parent. A folder mounted in itself looks so too.
            if id == root && found.last() == Some(&id) {
                return Ok(found);
            }
            found.push(id);
            path.push("..");
        }
    }

    /// The folders among `roots`, not links to one.
    pub(super) fn folders(&self, roots: &[Location]) -> HashSet<FileId> {
        roots
            .iter()
            .filter_map(|root| match root {
                Location::Local(path) => self.stat(path).ok().flatten(),
                _ => None,
            })
            .filter(Entry::is_dir)
            .filter_map(|entry| FileId::of_entry(&entry))
            .collect()
    }

    /// Everything in `roots`, with `follow` also what links in them lead to.
    pub(super) fn tree(&self, ctx: &JobCtx, roots: &[Location], follow: bool) -> HashSet<FileId> {
        let mut found = HashSet::new();
        let mut pending: Vec<PathBuf> = Vec::new();
        let mut above = HashSet::new();
        let mut tops = Vec::new();
        for root in roots {
            let Location::Local(path) = root else {
                continue;
            };
            if let Ok(Some(entry)) = self.stat(path) {
                if follow {
                    let folders = if entry.is_dir_like() {
                        self.with_folders_above(path)
                    } else {
                        self.folders_above(path)
                    };
                    above.extend(folders.unwrap_or_default());
                }
                tops.push((path.clone(), entry));
            }
        }
        let mut note = |path: PathBuf, entry: Entry, pending: &mut Vec<PathBuf>| {
            // A folder is entered once, however many links lead to it.
            let mut enter = FileId::of_entry(&entry).is_some_and(|id| found.insert(id));
            enter &= entry.is_dir();
            // A link that leads to a folder holding a source is a loop, which no
            // copy follows.
            if follow
                && entry.is_link()
                && let Ok(Some(target)) = self.target(&path, entry)
                && let Some(id) = FileId::of_entry(&target)
                && !above.contains(&id)
            {
                enter = found.insert(id) && target.is_dir();
            }
            if enter {
                pending.push(path);
            }
        };
        for (path, entry) in tops {
            note(path, entry, &mut pending);
        }
        while let Some(folder) = pending.pop() {
            if ctx.cancel.is_cancelled() {
                break;
            }
            // What the helper cannot list it does not copy either.
            let _ = self
                .0
                .read_dir(&Location::Local(folder), &ctx.cancel, &mut |entries| {
                    for entry in entries {
                        if let Location::Local(path) = &entry.location {
                            note(path.clone(), entry, &mut pending);
                        }
                    }
                });
        }
        found
    }
}

fn identity(entry: &Entry) -> Result<FileId, VfsError> {
    FileId::of_entry(entry).ok_or(VfsError::Unsupported)
}

/// [`HelperLook::ids`] with the rights of this process.
fn ids_here(path: &Path) -> io::Result<Option<Ids>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if is_missing(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    let followed = FileId::of_path(path);
    Ok(Some(Ids {
        own: Some(FileId::of(path, &metadata)?),
        hidden: followed.as_ref().is_err_and(|error| !is_missing(error)),
        followed: followed.ok(),
        link: metadata.file_type().is_symlink(),
    }))
}

fn is_missing(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

fn is_absent(error: &VfsError) -> bool {
    error.is_not_found() || matches!(error, VfsError::Io { source, .. } if is_missing(source))
}

//! The folders an unpack makes, and what they get of the archive.
//!
//! A folder is never open to more people than in the end, by the rule of
//! [`FolderAttributes`]: it is made with the mode it is to have, which always
//! lets its owner write ([`extracted_folder_mode`]), and gets its times when
//! all is in it. A folder that only the names of its members imply so far may
//! still have an entry of its own later in the archive, so it is private until
//! the end; without one it then gets the mode a new folder has in its place.
//! An unpack that is cancelled or fails half way leaves the folders as closed
//! as they are by then.
//!
//! A folder that was there before the unpack is not changed.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::file_id::FileId;
use crate::ops::folder_attributes::FolderAttributes;
use crate::{LocalVfs, Location, VfsError};

use super::extract::{Times, extracted_folder_mode, set_folder_metadata};
use super::names::invalid;

/// The mode bits and times the entry of a folder stores.
#[derive(Clone, Copy, Debug)]
pub(super) struct Stored {
    pub(super) mode: u32,
    pub(super) times: Times,
}

struct Made {
    path: PathBuf,
    /// What the last entry of the folder says; `None`: it has none.
    stored: Option<Stored>,
}

#[derive(Default)]
pub(super) struct MadeFolders {
    made: Vec<Made>,
    by_path: HashMap<PathBuf, usize>,
    /// Finds a folder again under another spelling, where case is ignored.
    by_id: HashMap<FileId, usize>,
}

impl MadeFolders {
    /// Makes the folder `path` for an entry of the archive, with its missing
    /// parents. A link already at that path (left by the user, or by an earlier
    /// run) is refused instead of followed: the folder's mode and times would
    /// otherwise be applied to where it points.
    pub(super) fn add(&mut self, path: &Path, stored: Option<Stored>) -> Result<(), VfsError> {
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                Err(invalid(path, "archive path traverses a symlink"))
            }
            Ok(metadata) if metadata.is_dir() => {
                if let (Some(stored), Some(index)) = (stored, self.find(path, &metadata)) {
                    self.made[index].stored = Some(stored);
                    #[cfg(unix)]
                    close(path, &metadata, extracted_folder_mode(stored.mode))?;
                }
                Ok(())
            }
            Ok(_) => Err(invalid(path, "archive folder conflicts with a file")),
            Err(_) => {
                self.add_parents(path)?;
                self.create(path, stored)
            }
        }
    }

    /// Makes the missing folders `path` is to be in.
    pub(super) fn add_parents(&mut self, path: &Path) -> Result<(), VfsError> {
        let missing: Vec<_> = path
            .ancestors()
            .skip(1)
            .take_while(|folder| {
                !folder.as_os_str().is_empty() && fs::symlink_metadata(folder).is_err()
            })
            .collect();
        for folder in missing.into_iter().rev() {
            self.create(folder, None)?;
        }
        Ok(())
    }

    fn create(&mut self, path: &Path, stored: Option<Stored>) -> Result<(), VfsError> {
        let mode = stored.map_or(0o700, |stored| extracted_folder_mode(stored.mode));
        let attributes = FolderAttributes::with_mode(mode);
        if !attributes.create(&LocalVfs, &Location::local(path))? {
            // Someone else was faster: it is theirs.
            return Ok(());
        }
        let index = self.made.len();
        if let Ok(id) = fs::symlink_metadata(path).and_then(|metadata| FileId::of(path, &metadata))
        {
            self.by_id.insert(id, index);
        }
        self.by_path.insert(path.to_path_buf(), index);
        self.made.push(Made {
            path: path.to_path_buf(),
            stored,
        });
        Ok(())
    }

    /// The folder at `path` if this unpack made it.
    fn find(&self, path: &Path, metadata: &fs::Metadata) -> Option<usize> {
        self.by_path.get(path).copied().or_else(|| {
            let id = FileId::of(path, metadata).ok()?;
            self.by_id.get(&id).copied()
        })
    }

    /// Gives the folders their modes and times, once everything is in them:
    /// the deepest first, as a change in a folder changes its time.
    pub(super) fn finish(&mut self) -> Result<(), VfsError> {
        #[cfg(unix)]
        self.open_implied()?;
        self.by_path.clear();
        self.by_id.clear();
        let mut made = std::mem::take(&mut self.made);
        made.sort_by_key(|folder| std::cmp::Reverse(folder.path.components().count()));
        for Made { path, stored } in made {
            if let Some(Stored { mode, times }) = stored {
                set_folder_metadata(&path, mode, times)?;
            }
        }
        Ok(())
    }

    /// Gives the folders without an entry the mode that a new folder has where
    /// they are.
    #[cfg(unix)]
    fn open_implied(&self) -> Result<(), VfsError> {
        use std::os::unix::fs::PermissionsExt;
        let mut usual = HashMap::new();
        for folder in self.made.iter().filter(|folder| folder.stored.is_none()) {
            let Ok(metadata) = fs::symlink_metadata(&folder.path) else {
                continue;
            };
            // What new folders inherit comes from the first one that was there.
            let Some(there) = folder
                .path
                .ancestors()
                .skip(1)
                .find(|parent| !self.by_path.contains_key(*parent))
            else {
                continue;
            };
            let mode = *usual
                .entry(there)
                .or_insert_with(|| usual_folder_mode(there));
            if metadata.permissions().mode() & 0o7777 != mode {
                FolderAttributes::with_mode(mode)
                    .finish(&LocalVfs, &Location::local(&folder.path))?;
            }
        }
        Ok(())
    }
}

/// Takes from the folder `path` the access that `mode` does not give. What
/// it gives more comes at the end.
#[cfg(unix)]
fn close(path: &Path, metadata: &fs::Metadata, mode: u32) -> Result<(), VfsError> {
    use std::os::unix::fs::PermissionsExt;
    let now = metadata.permissions().mode() & 0o777;
    if now & !mode == 0 {
        return Ok(());
    }
    crate::perms::chmod_no_follow(path, now & mode)
        .map_err(|error| super::names::io_error(path, error))
}

/// The mode a new folder gets in `parent`: by the umask, or by the default ACL
/// of `parent`, with the set-group-ID bit it hands down. Tried with a folder,
/// as neither can be read.
#[cfg(unix)]
fn usual_folder_mode(parent: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    tempfile::Builder::new()
        .prefix(".lcmd-mode-")
        .permissions(fs::Permissions::from_mode(0o777))
        .tempdir_in(parent)
        .and_then(|probe| fs::symlink_metadata(probe.path()))
        .map_or_else(
            |_| extracted_folder_mode(0o777),
            |metadata| metadata.permissions().mode() & 0o7777,
        )
}

#[cfg(all(test, unix))]
#[path = "made_folders_tests.rs"]
mod tests;

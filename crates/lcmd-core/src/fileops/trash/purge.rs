//! Deleting an item of a freedesktop.org trash directory for good (Linux).
//!
//! The `trash` crate removes `files/<name>` with [`std::fs::remove_dir_all`], which
//! fails as soon as the trashed folder holds a read-only folder. This removes the
//! data with the descriptor-based walk of [`crate::vfs::local::read_only`], which
//! makes the user's own read-only folders inside the item writable first (never
//! following links, never leaving the item's file system, never changing another
//! user's folder or the trash's own `files/` and `info/`).
//!
//! What cannot be removed is reported with its path and a reason; the rest of the
//! item is still removed. The item's `.trashinfo` is removed only after all of its
//! data is gone, so a partly removed item stays listed and can be deleted again.

use std::io;
use std::path::Path;

use crate::VfsError;
use crate::vfs::local::read_only::{current_user, remove_tree};

/// Deletes the trashed item whose record is `info` and whose data is `data`
/// (`…/info/<name>.trashinfo` and `…/files/<name>`); see the module documentation.
/// A missing `data` is no error (a record without data is removed).
///
/// # Errors
///
/// The first entry that could not be removed, with the reason; the record then stays.
pub fn purge_local(info: &Path, data: &Path) -> Result<(), VfsError> {
    purge_as(info, data, current_user())
}

/// [`purge_local`] as the user `owner`: only folders owned by `owner` are made
/// writable. Tests pass another user to simulate folders they cannot own.
pub(super) fn purge_as(info: &Path, data: &Path, owner: u32) -> Result<(), VfsError> {
    remove_tree(data, owner, true, &crate::CancelToken::default())?;
    match std::fs::remove_file(info) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(VfsError::from_io(&info.display(), error)),
    }
}

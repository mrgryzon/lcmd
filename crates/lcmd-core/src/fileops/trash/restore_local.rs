//! Taking an item of a freedesktop.org trash directory back out (Linux).

use std::ffi::OsStr;
use std::io;
use std::os::fd::AsFd;
use std::path::Path;

use rustix::fs::{AtFlags, CWD, RenameFlags, renameat, renameat_with, statat};
use rustix::io::Errno;

use crate::VfsError;
use crate::fileops::fault::{self, Point};
use crate::vfs::local::read_only::{current_user, make_movable};

/// Renames the trashed item whose record is `info` and whose data is `data`
/// (`…/info/<name>.trashinfo` and `…/files/<name>`) to `destination` and removes
/// the record. Nothing is overwritten.
///
/// # Errors
///
/// [`VfsError::Io`] when the rename fails (`destination` is taken, or on another
/// file system: the item then stays in the trash) or when the record of the restored item cannot be removed.
pub fn restore_local(info: &Path, data: &Path, destination: &Path) -> Result<(), VfsError> {
    {
        // A read-only folder moves to another parent only while writable.
        let _movable = make_movable(data, current_user());
        fault::hit(Point::Rename, data)
            .and_then(|()| rename_new(data, destination))
            .map_err(|error| VfsError::from_io(&destination.display(), error))?;
    }
    // The record goes after the data: a crash in between leaves a record without
    // a file, which the trash lists as broken, never data without a record that
    // nothing can find again.
    fault::hit(Point::Unlink, info)
        .and_then(|()| std::fs::remove_file(info))
        .map_err(|error| VfsError::from_io(&info.display(), error))
}

/// A rename that fails when `to` exists. A file system that cannot promise that
/// in the rename itself (NFS, some FUSE) is asked just before.
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    rename_new_at(CWD, from.as_os_str(), CWD, to.as_os_str())
}

/// [`rename_new`] of names in open folders.
pub(crate) fn rename_new_at(
    from_dir: impl AsFd,
    from: &OsStr,
    to_dir: impl AsFd,
    to: &OsStr,
) -> io::Result<()> {
    let (from_dir, to_dir) = (from_dir.as_fd(), to_dir.as_fd());
    match renameat_with(from_dir, from, to_dir, to, RenameFlags::NOREPLACE) {
        Err(Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP) => {
            match statat(to_dir, to, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(_) => Err(io::ErrorKind::AlreadyExists.into()),
                Err(Errno::NOENT) => Ok(renameat(from_dir, from, to_dir, to)?),
                Err(error) => Err(error.into()),
            }
        }
        result => Ok(result?),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn takes_the_item_out_and_never_overwrites() {
        let folder = tempfile::tempdir().unwrap();
        let (info, data) = (folder.path().join("a.trashinfo"), folder.path().join("a"));
        let destination = folder.path().join("back");
        fs::write(&info, "record").unwrap();
        fs::write(&data, "old").unwrap();

        fs::write(&destination, "there").unwrap();
        assert!(matches!(
            restore_local(&info, &data, &destination),
            Err(VfsError::Io { source, .. }) if source.kind() == io::ErrorKind::AlreadyExists
        ));
        assert_eq!(fs::read_to_string(&destination).unwrap(), "there");
        assert!(info.exists() && data.exists());

        // An empty folder, which a plain rename of a folder would replace.
        fs::remove_file(&destination).unwrap();
        fs::remove_file(&data).unwrap();
        fs::create_dir(&data).unwrap();
        fs::create_dir(&destination).unwrap();
        assert!(restore_local(&info, &data, &destination).is_err());
        assert!(info.exists() && data.exists());

        fs::remove_dir(&destination).unwrap();
        restore_local(&info, &data, &destination).unwrap();
        assert!(destination.is_dir());
        assert!(!info.exists() && !data.exists());
    }
}

//! Removing read-only files and folders on Windows.
//!
//! On NTFS `std` deletes a file with the read-only attribute set. On FAT32
//! and exFAT (a USB stick, an SD card) the same call fails with "permission
//! denied", although Explorer deletes such a file after a confirmation. These
//! helpers try the plain removal first and, only when it is refused for a
//! read-only entry, clear the attribute and try once more, so every other
//! failure is reported as before.
// Only Windows uses these outside the tests; they compile everywhere so the
// logic is tested on every platform.
#![cfg_attr(not(windows), allow(dead_code))]

use std::fs;
use std::io;
use std::path::Path;

use crate::CancelToken;

/// Removes one file, folder link or empty folder with `remove`; when that is
/// refused with permission denied and the entry is read-only, clears the
/// attribute and tries once more. Links are never changed.
fn clearing_readonly(path: &Path, remove: &dyn Fn(&Path) -> io::Result<()>) -> io::Result<()> {
    let error = match remove(path) {
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => error,
        other => return other,
    };
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return Err(error);
    };
    if metadata.is_symlink() || !metadata.permissions().readonly() {
        return Err(error);
    }
    let mut permissions = metadata.permissions();
    #[allow(clippy::permissions_set_readonly_false)] // Windows: only the attribute.
    permissions.set_readonly(false);
    if fs::set_permissions(path, permissions).is_err() {
        return Err(error);
    }
    remove(path)
}

/// A file (or a link to one).
pub(super) fn remove_file(path: &Path) -> io::Result<()> {
    clearing_readonly(path, &|path| fs::remove_file(path))
}

/// An empty folder.
pub(super) fn remove_dir(path: &Path) -> io::Result<()> {
    clearing_readonly(path, &|path| fs::remove_dir(path))
}

/// A folder and everything in it, links as themselves. `std` goes first (it
/// is fast and handles every case but this one); when it is refused, the tree
/// is walked and read-only entries are made writable as they are met.
pub(super) fn remove_dir_all(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            remove_tree_with(path, &|path| fs::remove_file(path), &|path| {
                fs::remove_dir(path)
            })
        }
        other => other,
    }
}

/// Why [`remove_tree_cancellable`] stopped.
#[derive(Debug)]
pub(super) enum Stopped {
    Cancelled,
    Io(io::Error),
}

impl From<io::Error> for Stopped {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Whether the entry is a link of any kind: a symbolic link, or on Windows a
/// junction or any other reparse point. Such an entry is removed as itself and
/// never walked into.
fn is_link(kind: fs::FileType, metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        kind.is_symlink() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        let _ = metadata;
        kind.is_symlink()
    }
}

/// Removes the folder `path` and everything in it, depth first. `cancel` is
/// checked for every entry; each entry removed is reported to it
/// ([`CancelToken::add_progress`]). Links are removed as links. Read-only
/// entries are made writable when the plain removal is refused.
pub(super) fn remove_tree(path: &Path, cancel: &CancelToken) -> Result<(), Stopped> {
    remove_tree_cancellable(path, cancel, &|path| fs::remove_file(path), &|path| {
        fs::remove_dir(path)
    })
}

fn remove_tree_cancellable(
    path: &Path,
    cancel: &CancelToken,
    file: &dyn Fn(&Path) -> io::Result<()>,
    dir: &dyn Fn(&Path) -> io::Result<()>,
) -> Result<(), Stopped> {
    for entry in fs::read_dir(path)? {
        if cancel.is_cancelled() {
            return Err(Stopped::Cancelled);
        }
        let entry = entry?;
        let child = entry.path();
        let kind = entry.file_type()?;
        let metadata = entry.metadata()?;
        if is_link(kind, &metadata) {
            // A link to a folder is removed like a folder, without following it.
            if clearing_readonly(&child, file).is_err() {
                clearing_readonly(&child, dir)?;
            }
        } else if kind.is_dir() {
            remove_tree_cancellable(&child, cancel, file, dir)?;
            continue;
        } else {
            clearing_readonly(&child, file)?;
        }
        cancel.add_progress(1);
    }
    if cancel.is_cancelled() {
        return Err(Stopped::Cancelled);
    }
    clearing_readonly(path, dir)?;
    cancel.add_progress(1);
    Ok(())
}

/// Walks `path` bottom-up; `file` removes files and links, `dir` empty folders.
fn remove_tree_with(
    path: &Path,
    file: &dyn Fn(&Path) -> io::Result<()>,
    dir: &dyn Fn(&Path) -> io::Result<()>,
) -> io::Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let child = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            remove_tree_with(&child, file, dir)?;
        } else if kind.is_symlink() {
            // A link to a folder is removed like a folder, without following it.
            if clearing_readonly(&child, file).is_err() {
                clearing_readonly(&child, dir)?;
            }
        } else {
            clearing_readonly(&child, file)?;
        }
    }
    clearing_readonly(path, dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// Removers that refuse read-only entries as FAT32 does.
    fn strict_file(path: &Path) -> io::Result<()> {
        if fs::symlink_metadata(path)?.permissions().readonly() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        fs::remove_file(path)
    }

    fn strict_dir(path: &Path) -> io::Result<()> {
        if fs::symlink_metadata(path)?.permissions().readonly() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        fs::remove_dir(path)
    }

    fn make_readonly(path: &Path) {
        let mut permissions = fs::metadata(path).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(path, permissions).unwrap();
    }

    #[test]
    fn a_read_only_file_is_made_writable_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("ro.txt");
        fs::write(&file, "x").unwrap();
        make_readonly(&file);
        assert!(strict_file(&file).is_err(), "the fake FAT32 refuses it");
        clearing_readonly(&file, &strict_file).unwrap();
        assert!(!file.exists());
    }

    #[test]
    fn a_read_only_folder_is_made_writable_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("ro");
        fs::create_dir(&folder).unwrap();
        make_readonly(&folder);
        assert!(strict_dir(&folder).is_err());
        clearing_readonly(&folder, &strict_dir).unwrap();
        assert!(!folder.exists());
    }

    #[test]
    fn other_errors_are_reported_and_nothing_is_retried() {
        let dir = tempfile::tempdir().unwrap();
        let calls = RefCell::new(0);
        let missing = dir.path().join("missing");
        let error = clearing_readonly(&missing, &|path| {
            *calls.borrow_mut() += 1;
            fs::remove_file(path)
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(*calls.borrow(), 1);

        // Permission denied for a writable entry stays an error, tried once.
        let writable = dir.path().join("rw.txt");
        fs::write(&writable, "x").unwrap();
        *calls.borrow_mut() = 0;
        let error = clearing_readonly(&writable, &|_| {
            *calls.borrow_mut() += 1;
            Err(io::ErrorKind::PermissionDenied.into())
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(*calls.borrow(), 1);
        assert!(writable.exists());
    }

    #[test]
    fn a_tree_with_read_only_entries_is_removed_as_a_whole() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("tree");
        fs::create_dir_all(root.join("sub/empty")).unwrap();
        for name in ["a.txt", "sub/b.txt", "sub/c.txt"] {
            fs::write(root.join(name), name).unwrap();
        }
        make_readonly(&root.join("a.txt"));
        make_readonly(&root.join("sub/b.txt"));
        make_readonly(&root.join("sub/empty"));
        // Removers that refuse read-only entries, like FAT32: the walk clears
        // the attribute of each one and tries again.
        remove_tree_with(&root, &strict_file, &strict_dir).unwrap();
        assert!(!root.exists());
    }

    fn tree_of(root: &Path, files: usize) {
        fs::create_dir_all(root.join("sub")).unwrap();
        for index in 0..files {
            fs::write(root.join("sub").join(format!("f{index}")), "x").unwrap();
        }
    }

    #[test]
    fn the_walk_removes_a_tree_and_counts_its_entries() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("tree");
        tree_of(&root, 3);
        make_readonly(&root.join("sub/f0"));
        let cancel = CancelToken::default();
        remove_tree(&root, &cancel).unwrap();
        assert!(!root.exists());
        // Three files, `sub` and the root.
        assert_eq!(cancel.progress(), 5);
    }

    #[test]
    fn a_cancelled_walk_stops_and_leaves_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("tree");
        tree_of(&root, 5);
        let cancel = CancelToken::default();
        let seen = RefCell::new(0);
        let result = remove_tree_cancellable(
            &root,
            &cancel,
            &|path| {
                *seen.borrow_mut() += 1;
                if *seen.borrow() == 2 {
                    cancel.cancel();
                }
                fs::remove_file(path)
            },
            &|path| fs::remove_dir(path),
        );
        assert!(matches!(result, Err(Stopped::Cancelled)));
        assert!(root.exists());
        assert_eq!(fs::read_dir(root.join("sub")).unwrap().count(), 3);
    }

    #[test]
    fn a_folder_link_is_removed_without_touching_its_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("keep.txt"), "keep").unwrap();
        let root = dir.path().join("tree");
        fs::create_dir(&root).unwrap();
        let link = root.join("link");
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(&target, &link).is_ok();
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_dir(&target, &link).is_ok() || {
            // Without the right to create symbolic links: a junction.
            std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .arg(&link)
                .arg(&target)
                .output()
                .is_ok_and(|output| output.status.success())
        };
        if !made {
            eprintln!("skipped: cannot create a folder link here");
            return;
        }
        fs::write(root.join("file.txt"), "x").unwrap();
        remove_tree(&root, &CancelToken::default()).unwrap();
        assert!(!root.exists());
        assert_eq!(fs::read_to_string(target.join("keep.txt")).unwrap(), "keep");
    }

    #[test]
    fn a_missing_tree_is_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let error =
            remove_tree_with(&dir.path().join("gone"), &strict_file, &strict_dir).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }
}

//! The identity of a file on its file system, the same on every platform:
//! whether two paths (or a path and an open file) are the same file, and
//! whether a file was replaced between a check and its use.
//!
//! Unix: the device and inode numbers. Windows: the volume serial number
//! and the file index of an open handle (what `GetFileInformationByHandle`
//! reports; stable Rust has no safe access to them, so `winapi-util` reads
//! them). A path names its identity only while it is not replaced: a file
//! renamed over it, or deleted and created again, has another one.

use std::{
    fs::{self, File},
    io,
    path::Path,
};

use crate::entry::Entry;
use crate::property::{PropertyValue, keys};

/// What identifies a file while it exists (hard links to it share it).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileId {
    /// The device (Unix) or volume serial number (Windows).
    device: u64,
    /// The inode number (Unix) or file index (Windows).
    index: u64,
}

impl FileId {
    /// The device (Unix) or volume serial number (Windows) of the file: equal
    /// for files on the same file system.
    pub fn device(self) -> u64 {
        self.device
    }

    /// The inode number (Unix) or file index (Windows): one of a kind on the
    /// file system while the file exists.
    pub fn index(self) -> u64 {
        self.index
    }

    /// The identity a backend for local files told with `entry` (`unix.dev` and
    /// `unix.inode`): of the entry itself, not of what a link leads to.
    #[must_use]
    pub fn of_entry(entry: &Entry) -> Option<Self> {
        let number = |key| match entry.property(key)? {
            PropertyValue::UInt(number) => Some(number),
            _ => None,
        };
        Some(Self {
            device: number(keys::UNIX_DEV)?,
            index: number(keys::UNIX_INODE)?,
        })
    }

    /// The identity of the open file `file`: the one actually read or written.
    #[cfg(unix)]
    pub fn of_file(file: &File) -> io::Result<Self> {
        Ok(Self::of_unix_metadata(&file.metadata()?))
    }

    /// The identity of the open file `file`: the one actually read or written.
    #[cfg(windows)]
    pub fn of_file(file: &File) -> io::Result<Self> {
        Ok(Self::of_information(&winapi_util::file::information(file)?))
    }

    #[cfg(windows)]
    fn of_information(information: &winapi_util::file::Information) -> Self {
        Self {
            device: information.volume_serial_number(),
            index: information.file_index(),
        }
    }

    /// The identity of the file at `path` whose metadata (from
    /// [`fs::metadata`] or [`fs::symlink_metadata`]) is `metadata`. Unix
    /// takes it from `metadata`; Windows opens `path` (following a symbolic
    /// link unless `metadata` is one) without reading it. Compare it with
    /// [`FileId::of_file`] after opening the file to catch a file replaced
    /// in between.
    #[cfg(unix)]
    #[allow(clippy::unnecessary_wraps)]
    pub fn of(_path: &Path, metadata: &fs::Metadata) -> io::Result<Self> {
        Ok(Self::of_unix_metadata(metadata))
    }

    /// The identity of the file at `path` whose metadata (from
    /// [`fs::metadata`] or [`fs::symlink_metadata`]) is `metadata`. Unix
    /// takes it from `metadata`; Windows opens `path` (following a symbolic
    /// link unless `metadata` is one) without reading it. Compare it with
    /// [`FileId::of_file`] after opening the file to catch a file replaced
    /// in between.
    #[cfg(windows)]
    pub fn of(path: &Path, metadata: &fs::Metadata) -> io::Result<Self> {
        Self::of_file(&open_handle(path, !metadata.file_type().is_symlink())?)
    }

    /// The identity of the file at `path` whose [`fs::symlink_metadata`] is
    /// `metadata`, and its number of hard links. Unix takes both from
    /// `metadata`; Windows opens `path` without reading it and without
    /// following a symbolic link or junction (`fs::Metadata` has no link
    /// count there).
    #[cfg(unix)]
    #[allow(clippy::unnecessary_wraps)]
    pub fn with_link_count(_path: &Path, metadata: &fs::Metadata) -> io::Result<(Self, u64)> {
        use std::os::unix::fs::MetadataExt;
        Ok((Self::of_unix_metadata(metadata), metadata.nlink()))
    }

    /// The identity of the file at `path` whose [`fs::symlink_metadata`] is
    /// `metadata`, and its number of hard links. Unix takes both from
    /// `metadata`; Windows opens `path` without reading it and without
    /// following a symbolic link or junction (`fs::Metadata` has no link
    /// count there).
    #[cfg(windows)]
    pub fn with_link_count(path: &Path, _metadata: &fs::Metadata) -> io::Result<(Self, u64)> {
        let information = winapi_util::file::information(&open_handle(path, false)?)?;
        Ok((
            Self::of_information(&information),
            information.number_of_links(),
        ))
    }

    /// The identity of the file (or folder) at `path`, symbolic links
    /// followed.
    pub fn of_path(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        {
            Ok(Self::of_unix_metadata(&fs::metadata(path)?))
        }
        #[cfg(windows)]
        {
            Self::of_file(&open_handle(path, true)?)
        }
    }

    #[cfg(unix)]
    fn of_unix_metadata(metadata: &fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            device: metadata.dev(),
            index: metadata.ino(),
        }
    }
}

/// Opens `path` (a file or folder; following a symbolic link or junction
/// when `follow` is set) only to ask for its identity: without read or write
/// access and sharing it fully, as `fs::metadata` does.
#[cfg(windows)]
fn open_handle(path: &Path, follow: bool) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    };
    let mut flags = FILE_FLAG_BACKUP_SEMANTICS;
    if !follow {
        flags |= FILE_FLAG_OPEN_REPARSE_POINT;
    }
    fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(flags)
        .open(path)
}

#[cfg(test)]
mod tests {
    use super::FileId;
    use std::fs::{self, File};

    #[test]
    fn a_path_and_its_open_file_have_the_same_identity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a");
        fs::write(&path, b"one").unwrap();
        let metadata = fs::symlink_metadata(&path).unwrap();
        let id = FileId::of(&path, &metadata).unwrap();
        assert_eq!(id, FileId::of_path(&path).unwrap());
        assert_eq!(id, FileId::of_file(&File::open(&path).unwrap()).unwrap());
        // Writing to the file keeps its identity.
        fs::write(&path, b"other content").unwrap();
        assert_eq!(id, FileId::of_path(&path).unwrap());
    }

    #[test]
    fn a_file_renamed_over_a_path_has_another_identity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("part");
        let other = dir.path().join("other");
        fs::write(&path, b"same size").unwrap();
        fs::write(&other, b"same size").unwrap();
        let before = FileId::of_path(&path).unwrap();
        assert_ne!(before, FileId::of_path(&other).unwrap());
        fs::rename(&other, &path).unwrap();
        let after = FileId::of_path(&path).unwrap();
        assert_ne!(before, after);
        assert_eq!(after, FileId::of_file(&File::open(&path).unwrap()).unwrap());
    }

    #[test]
    fn hard_links_share_an_identity_and_folders_have_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a");
        let link = dir.path().join("b");
        fs::write(&path, b"x").unwrap();
        fs::hard_link(&path, &link).unwrap();
        assert_eq!(
            FileId::of_path(&path).unwrap(),
            FileId::of_path(&link).unwrap()
        );
        let metadata = fs::symlink_metadata(&path).unwrap();
        let (id, links) = FileId::with_link_count(&path, &metadata).unwrap();
        assert_eq!((id, links), (FileId::of_path(&link).unwrap(), 2));
        let other = dir.path().join("c");
        fs::write(&other, b"y").unwrap();
        let metadata = fs::symlink_metadata(&other).unwrap();
        assert_eq!(FileId::with_link_count(&other, &metadata).unwrap().1, 1);
        let folder = FileId::of_path(dir.path()).unwrap();
        assert_ne!(folder, FileId::of_path(&path).unwrap());
        assert_eq!(folder.device(), FileId::of_path(&path).unwrap().device());
        assert_eq!(folder, FileId::of_path(dir.path()).unwrap());
    }
}

//! Safe replacement of a local file's contents, used when the compare view
//! saves an edited side.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::Location;
use crate::fileops::fault::{self, Point};

/// What a file looked like when it was read; compared again before saving so
/// an outside change is never silently overwritten.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStamp {
    pub len: u64,
    pub modified: Option<SystemTime>,
}

/// The stamp of the file at `path` (following links).
pub fn file_stamp(path: &Path) -> io::Result<FileStamp> {
    let metadata = std::fs::metadata(path)?;
    Ok(FileStamp {
        len: metadata.len(),
        modified: metadata.modified().ok(),
    })
}

/// Replaces the contents of the file at `path` with `data`: the data goes to a
/// temporary file in the same directory (same file system), which gets the old
/// file's permissions and is flushed to disk, then renamed over the original.
/// A failure leaves the original untouched and removes the temporary file. A
/// symbolic link is resolved first, so the file it points to is replaced and
/// the link stays a link. With `expected`, the file must still look as it did
/// when it was read (`ErrorKind::Other`, "changed on disk" otherwise).
pub fn write_atomic(path: &Path, data: &[u8], expected: Option<FileStamp>) -> io::Result<()> {
    let target: PathBuf = std::fs::canonicalize(path)?;
    if let Some(expected) = expected
        && file_stamp(&target)? != expected
    {
        return Err(io::Error::other(crate::i18n::gettext(
            "the file changed on disk after it was loaded",
        )));
    }
    let permissions = std::fs::metadata(&target)?.permissions();
    let directory = target
        .parent()
        .ok_or_else(|| io::Error::other(crate::i18n::gettext("the file has no parent folder")))?;
    let mut temporary = tempfile::Builder::new()
        .prefix(".lcmd-save-")
        .tempfile_in(directory)?;
    temporary.write_all(data)?;
    temporary.as_file().set_permissions(permissions)?;
    temporary.as_file().sync_all()?;
    temporary.persist(&target).map_err(|error| error.error)?;
    Ok(())
}

/// Creates the new file `directory/name` with `data`, never replacing an
/// existing entry (`ErrorKind::AlreadyExists` instead). The data goes to a
/// temporary file in `directory` first and is linked into place only when
/// complete, so no half-written file is ever visible under `name`.
pub fn create_new_file(directory: &Path, name: &str, data: &[u8]) -> io::Result<PathBuf> {
    let separator = |c: char| c == '/' || (cfg!(windows) && c == '\\');
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains(separator)
        || name.contains('\0')
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            crate::i18n::gettext("not a valid file name"),
        ));
    }
    let target = directory.join(name);
    // Named and noted as every unfinished file, so that the next start removes
    // what a killed process left.
    let prefix = format!(".lcmd-new{}", lcmd_vfs::temp::part_prefix());
    let mut builder = tempfile::Builder::new();
    builder.prefix(&prefix);
    // Like a normally created file: the kernel applies the umask to 0666
    // (tempfile would otherwise use 0600).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o666));
    }
    fault::hit(Point::Create, &target)?;
    let mut temporary = builder.tempfile_in(directory)?;
    let _unfinished = crate::unfinished::part(&Location::local(temporary.path()));
    fault::hit(Point::Write, &target)?;
    temporary.write_all(data)?;
    fault::hit(Point::Sync, &target)?;
    temporary.as_file().sync_all()?;
    fault::hit(Point::Rename, &target)?;
    temporary
        .persist_noclobber(&target)
        .map_err(|error| error.error)?;
    Ok(target)
}

#[cfg(all(test, target_os = "linux"))]
#[path = "save_failure_tests.rs"]
mod failure_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(unix)]
    fn new_file_has_the_mode_of_a_normally_created_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = create_new_file(dir.path(), "new.txt", b"data").unwrap();
        let normal = dir.path().join("normal.txt");
        std::fs::File::create(&normal).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), mode(&normal));
    }

    #[test]
    fn refuses_names_that_are_not_a_single_file_name() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["", ".", "..", "a/b", "/abs", "../x", "nul\0"] {
            let error = create_new_file(dir.path(), name, b"x").unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{name:?}");
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn creates_a_new_file_but_never_replaces_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = create_new_file(dir.path(), "new.txt", b"data").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"data");
        let error = create_new_file(dir.path(), "new.txt", b"other").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&path).unwrap(), b"data");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    #[cfg(unix)]
    fn replaces_content_and_keeps_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file.txt");
        std::fs::write(&path, "old").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        write_atomic(&path, b"new content", None).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new content");
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o640
        );
        let leftovers = std::fs::read_dir(dir.path()).unwrap().count();
        assert_eq!(leftovers, 1, "no temporary file stays behind");
    }

    #[test]
    #[cfg(unix)]
    fn writes_through_a_symlink_and_keeps_the_link() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real.txt");
        let link = dir.path().join("link.txt");
        std::fs::write(&real, "old").unwrap();
        symlink("real.txt", &link).unwrap();
        write_atomic(&link, b"new", None).unwrap();
        assert_eq!(std::fs::read(&real).unwrap(), b"new");
        assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
    }

    #[test]
    fn refuses_when_the_file_changed_after_loading() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file.txt");
        std::fs::write(&path, "one").unwrap();
        let stamp = file_stamp(&path).unwrap();
        std::fs::write(&path, "changed by someone else").unwrap();
        let error = write_atomic(&path, b"mine", Some(stamp)).unwrap_err();
        assert!(error.to_string().contains("changed on disk"));
        assert_eq!(std::fs::read(&path).unwrap(), b"changed by someone else");
        let fresh = file_stamp(&path).unwrap();
        write_atomic(&path, b"mine", Some(fresh)).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"mine");
    }

    #[test]
    fn a_missing_file_is_an_error_and_creates_nothing() {
        let dir = tempfile::tempdir().unwrap();
        assert!(write_atomic(&dir.path().join("none"), b"x", None).is_err());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}

//! Helpers of "New file…": the name suggested to the user.

use std::path::Path;

/// How many characters of `name` come before its extension: the part the "New
/// file" dialog selects so typing replaces the name and keeps the extension.
/// A name without an extension (and a dotfile) is selected entirely.
#[must_use]
pub fn stem_chars(name: &str) -> usize {
    Path::new(name)
        .file_stem()
        .map_or(0, |stem| stem.to_string_lossy().chars().count())
}

#[cfg(test)]
mod tests {
    use super::stem_chars;

    #[test]
    #[cfg(unix)]
    fn creating_a_file_is_atomic_and_never_opens_an_existing_name() {
        use crate::{Location, Vfs, vfs::local::LocalVfs};

        let dir = tempfile::tempdir().unwrap();
        let vfs = LocalVfs;
        let path = dir.path().join("new file.txt");
        let location = Location::local(&path);
        vfs.create_file(&location).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);
        std::fs::write(&path, "content").unwrap();
        let error = vfs.create_file(&location).unwrap_err();
        assert!(error.is_already_exists(), "{error}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "content");
        // A dangling link counts as taken too.
        let link = dir.path().join("dangling");
        std::os::unix::fs::symlink("missing", &link).unwrap();
        let error = vfs.create_file(&Location::local(&link)).unwrap_err();
        assert!(error.is_already_exists(), "{error}");
        assert!(!dir.path().join("missing").exists());
        // The folder must exist: nothing is created on the way.
        let nested = Location::local(dir.path().join("none/file"));
        assert!(!vfs.create_file(&nested).unwrap_err().is_already_exists());
    }

    #[test]
    fn selects_the_name_without_its_extension() {
        assert_eq!(stem_chars("new file.txt"), 8);
        assert_eq!(stem_chars("archive.tar.gz"), 11);
        assert_eq!(stem_chars("notes"), 5);
        assert_eq!(stem_chars(".gitignore"), 10);
        assert_eq!(stem_chars("zażółć.md"), 6);
        assert_eq!(stem_chars(""), 0);
    }
}

//! Helpers shared by unit tests.

use std::io;
use std::path::Path;

/// Creates a symbolic link to a directory.
///
/// On Windows creating one needs administrator rights or Developer Mode, which
/// a test account usually has neither of: callers skip their link-dependent
/// assertions when this returns an error.
pub fn symlink_dir(target: &Path, link: &Path) -> io::Result<()> {
    #[cfg(unix)]
    return std::os::unix::fs::symlink(target, link);
    #[cfg(windows)]
    return std::os::windows::fs::symlink_dir(target, link);
}

/// Makes `path` hidden the way the platform does: nothing to do on Unix, where
/// a leading dot hides a name; the hidden attribute on Windows.
pub fn hide(path: &Path) {
    #[cfg(windows)]
    assert!(
        std::process::Command::new("attrib")
            .arg("+h")
            .arg(path)
            .status()
            .unwrap()
            .success(),
        "attrib +h {}",
        path.display()
    );
    #[cfg(not(windows))]
    let _ = path;
}

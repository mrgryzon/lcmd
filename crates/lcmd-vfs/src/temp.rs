//! Where lcmd puts its temporary files.
//!
//! By default that is the system's temporary folder. The program can name
//! another one (portable mode: a private folder in `lcmd-data`, see
//! `lcmd_core::portable`); it is used while it can be written, otherwise the
//! system's folder is used after all. Every temporary file or folder that is
//! not deliberately next to its target goes through this module.
//!
//! Files are private to the user (0600), folders too (0700), and both are
//! removed when their value is dropped. On a portable FAT or exFAT stick, which
//! has no permissions on Linux, others may be able to read them (the provider
//! decides whether such a folder is used). Such a stick also cannot hold every
//! file: what is unpacked or copied to keep its modes, links and names uses
//! [`staging`].

use std::any::Any;
use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use tempfile::{Builder, NamedTempFile, SpooledTempFile, TempDir};

/// Names the folder to use now (`None`: the system's), creating it if needed.
pub type Provider = fn() -> Option<PathBuf>;

static PROVIDER: OnceLock<Provider> = OnceLock::new();

/// Sets the folder provider of this process; the first call wins.
pub fn set_provider(provider: Provider) {
    let _ = PROVIDER.set(provider);
}

/// The provided folder, when a file can be created in it.
fn folder() -> Option<PathBuf> {
    let folder = PROVIDER.get()?()?;
    tempfile::tempfile_in(&folder).is_ok().then_some(folder)
}

/// A new file whose name starts with `prefix` and ends with `suffix`.
pub fn file(prefix: &str, suffix: &str) -> io::Result<NamedTempFile> {
    let mut builder = Builder::new();
    builder.prefix(prefix).suffix(suffix);
    match folder() {
        Some(folder) => builder.tempfile_in(folder),
        None => builder.tempfile(),
    }
}

/// A new folder whose name starts with `prefix`, for files of lcmd's own. For
/// the files of others see [`staging`].
pub fn dir(prefix: &str) -> io::Result<TempDir> {
    dir_at(prefix, folder())
}

/// How long the removal of a [`SharedDir`] is tried: longer than a program that
/// does not react is given before it is ended.
const REMOVAL: Duration = Duration::from_secs(20);

/// The start of the name of what a job has not finished, next to its target.
/// The process id follows ([`part_prefix`]), or it stands in the middle of the
/// name, after that of the target.
pub const PART: &str = ".lcmd-part-";

/// The start of the name of an unfinished file or folder of this process.
#[must_use]
pub fn part_prefix() -> String {
    format!("{PART}{}-", std::process::id())
}

/// Whether `name` is, or as a path lies in, a file or folder that a job of
/// this process has not finished: [`part_prefix`] at the start of a name, or
/// after the target's name. What another process left is not this one's.
/// Cheap enough to ask for every entry of a listing.
#[must_use]
pub fn is_unfinished_here(name: &OsStr) -> bool {
    static PREFIX: OnceLock<String> = OnceLock::new();
    let prefix = PREFIX.get_or_init(part_prefix).as_bytes();
    let bytes = name.as_encoded_bytes();
    bytes.windows(prefix.len()).enumerate().any(|(at, window)| {
        window == prefix && {
            let tail = bytes[at + prefix.len()..]
                .split(|&byte| std::path::is_separator(char::from(byte)))
                .next()
                .unwrap_or_default();
            !tail.is_empty()
                && tail
                    .iter()
                    .all(|&byte| byte.is_ascii_alphanumeric() || byte == b'-')
        }
    })
}

/// Told of a new folder next to a target; what it returns is dropped once the
/// folder is gone.
pub type Watcher = fn(&Path) -> Watched;
/// What a [`Watcher`] keeps for a folder.
pub type Watched = Box<dyn Any + Send + Sync>;

static WATCHER: OnceLock<Watcher> = OnceLock::new();

/// Sets the watcher of this process; the first call wins.
pub fn set_watcher(watcher: Watcher) {
    let _ = WATCHER.set(watcher);
}

/// A temporary folder whose files another program may have open. Windows does
/// not remove such a file, so where the folder stays when this is dropped, a
/// thread tries again until the program has let go or ended.
#[derive(Debug)]
pub struct SharedDir(Option<TempDir>, Option<Watched>);

/// A new folder whose name starts with `prefix`, for files another program gets
/// the path of.
pub fn shared_dir(prefix: &str) -> io::Result<SharedDir> {
    dir(prefix).map(|dir| SharedDir(Some(dir), None))
}

/// [`shared_dir`] in `folder`, for a file that then takes the place of one there.
pub fn shared_dir_in(folder: &Path) -> io::Result<SharedDir> {
    let dir = dir_at(&part_prefix(), Some(folder.to_path_buf()))?;
    let watched = WATCHER.get().map(|watch| watch(dir.path()));
    Ok(SharedDir(Some(dir), watched))
}

impl SharedDir {
    pub fn path(&self) -> &Path {
        // Only `drop` takes it.
        self.0.as_ref().map_or(Path::new(""), TempDir::path)
    }
}

impl Drop for SharedDir {
    fn drop(&mut self) {
        let Some(dir) = self.0.take() else { return };
        let watched = self.1.take();
        let path = dir.path().to_path_buf();
        if dir.close().is_ok() || !path.exists() {
            return;
        }
        // Without the thread the folder stays, as before.
        let _ = std::thread::Builder::new()
            .name("lcmd-remove".to_owned())
            .spawn(move || {
                remove_when_free(&path, Instant::now() + REMOVAL);
                drop(watched);
            });
    }
}

fn remove_when_free(path: &Path, until: Instant) {
    while std::fs::remove_dir_all(path).is_err() && path.exists() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A new folder whose name starts with `prefix`, for files that go on to
/// another place: they must come out with the modes, links and names they went
/// in with. Where the provided folder cannot keep those (a FAT or exFAT stick
/// on Linux) it is in the system's folder.
pub fn staging(prefix: &str) -> io::Result<TempDir> {
    #[cfg(unix)]
    {
        let provided = folder().and_then(|folder| dir_at(prefix, Some(folder)).ok());
        if let Some(dir) = provided.filter(|dir| keeps_modes_links_and_names(dir.path())) {
            return Ok(dir);
        }
        dir_at(prefix, None)
    }
    #[cfg(not(unix))]
    dir(prefix)
}

/// Whether the file system of `folder` keeps the mode of a folder, symbolic
/// links and names that FAT refuses or shortens, found by trying in `folder`
/// (what is made is removed).
#[cfg(unix)]
fn keeps_modes_links_and_names(folder: &Path) -> bool {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    const NAME: &str = "a:b.";
    let probe = folder.join("probe");
    // Not 0700: a stick mounted with umask 077 shows that for every folder.
    let mut builder = std::fs::DirBuilder::new();
    builder.mode(0o500);
    let modes = builder.create(&probe).is_ok()
        && std::fs::symlink_metadata(&probe)
            .is_ok_and(|metadata| metadata.permissions().mode() & 0o777 == 0o500);
    let _ = std::fs::remove_dir(&probe);
    let link = folder.join(NAME);
    let links = std::os::unix::fs::symlink("target", &link).is_ok()
        && std::fs::read_dir(folder)
            .is_ok_and(|entries| entries.flatten().any(|entry| entry.file_name() == NAME));
    let _ = std::fs::remove_file(&link);
    modes && links
}

fn dir_at(prefix: &str, folder: Option<PathBuf>) -> io::Result<TempDir> {
    let mut builder = Builder::new();
    builder.prefix(prefix);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    match folder {
        Some(folder) => builder.tempdir_in(folder),
        None => builder.tempdir(),
    }
}

/// A new file without a name, gone when it is closed.
pub fn unnamed() -> io::Result<File> {
    match folder() {
        Some(folder) => tempfile::tempfile_in(folder),
        None => tempfile::tempfile(),
    }
}

/// A buffer that stays in memory up to `max_size` bytes and moves to an
/// unnamed file beyond that.
pub fn spooled(max_size: usize) -> SpooledTempFile {
    match folder() {
        Some(folder) => tempfile::spooled_tempfile_in(max_size, folder),
        None => tempfile::spooled_tempfile(max_size),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shared_folder_is_gone_once_the_other_program_lets_go() {
        let dir = shared_dir("lcmd-shared-").unwrap();
        let path = dir.path().to_path_buf();
        let file = path.join("file");
        #[cfg(windows)]
        let hold = {
            use std::os::windows::fs::OpenOptionsExt as _;
            // As most programs open a file: without the right to delete it.
            File::options()
                .write(true)
                .create(true)
                .truncate(true)
                .share_mode(3)
                .open(&file)
                .unwrap()
        };
        #[cfg(unix)]
        let inner = {
            use std::os::unix::fs::PermissionsExt as _;
            // A folder whose files cannot be removed stands for the file in use.
            let inner = path.join("inner");
            std::fs::create_dir(&inner).unwrap();
            std::fs::write(inner.join("file"), "").unwrap();
            std::fs::set_permissions(&inner, std::fs::Permissions::from_mode(0o500)).unwrap();
            std::fs::write(&file, "").unwrap();
            inner
        };
        drop(dir);
        assert!(path.exists());
        #[cfg(windows)]
        drop(hold);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&inner, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let begin = Instant::now();
        while path.exists() {
            assert!(begin.elapsed() < REMOVAL, "the folder is still there");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn only_the_unfinished_names_of_this_process_are_recognised() {
        let pid = std::process::id();
        for name in [
            format!(".lcmd-part-{pid}-7"),
            format!(".lcmd-part-{pid}-aB3dE9"),
            format!("photo.jpg.lcmd-part-{pid}-7"),
            format!(".photo.jpg.lcmd-part-{pid}-7-0"),
            format!("sub/.lcmd-part-{pid}-x1/inside.txt"),
        ] {
            assert!(is_unfinished_here(OsStr::new(&name)), "{name}");
        }
        let other = pid.wrapping_add(1);
        for name in [
            format!(".lcmd-part-{other}-7"),
            format!(".lcmd-part-{pid}0-7"),
            format!("photo.jpg.lcmd-part-{other}-7"),
            format!("lcmd-part-{pid}-7"),
            format!(".lcmd-part-{pid}-"),
            format!("about .lcmd-part-{pid}-7.txt"),
            "notes.lcmd-part-.txt".to_owned(),
            "plain.txt".to_owned(),
            String::new(),
        ] {
            assert!(!is_unfinished_here(OsStr::new(&name)), "{name}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_keeps_everything_is_found_and_left_empty() {
        let folder = tempfile::tempdir().unwrap();
        assert!(keeps_modes_links_and_names(folder.path()));
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 0);
        // Nothing can be made there.
        assert!(!keeps_modes_links_and_names(&folder.path().join("missing")));
    }
}

//! The private folder for the files a plugin extracts.

use std::fs::{self, DirBuilder, File};
use std::hash::{BuildHasher as _, RandomState};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::text::Text;

const PREFIX: &str = "lcmd-totalcmd-";
const LOCK: &str = "lock";

/// A folder only the user can open, with a file that is locked as long as this process
/// lives. A process that was killed leaves its folder behind; the next one finds it by
/// the lock that is gone, and removes it.
pub struct Folder {
    path: PathBuf,
    /// How many files got a name.
    files: AtomicU64,
    _lock: File,
}

impl Folder {
    /// Makes a folder in `parent` and removes what earlier processes left there.
    pub fn new(parent: &Path) -> io::Result<Self> {
        for _ in 0..100 {
            // A random number without a crate for it.
            let number = RandomState::new().hash_one(std::process::id());
            let path = parent.join(format!("{PREFIX}{number:016x}"));
            match private().create(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
            // Another process may take the new folder for one left behind, before the
            // lock is there: then this one starts again.
            if let Ok(lock) = File::create_new(path.join(LOCK))
                && lock.try_lock().is_ok()
                && path.join(LOCK).exists()
            {
                let folder = Self {
                    path,
                    files: AtomicU64::new(0),
                    _lock: lock,
                };
                folder.remove_abandoned(parent);
                return Ok(folder);
            }
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }

    #[cfg(unix)]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Where the next file goes, which has this name in the archive. Each gets a folder
    /// of its own: while one file is sent to lcmd, the plugin may extract another, also
    /// one with the same name from another archive.
    ///
    /// Total Commander usually unpacks a file under its own name, and some plugins look
    /// for it by the name of the target (one for MSI files does). So the name is kept
    /// where it cannot do harm.
    pub fn new_file(&self, name: &Text) -> io::Result<Target> {
        self.new_target(harmless(name).unwrap_or("member"))
    }

    /// The path of a new file with this name, in a folder of its own.
    pub fn new_target(&self, name: &str) -> io::Result<Target> {
        let number = self.files.fetch_add(1, Ordering::Relaxed);
        let folder = self.path.join(number.to_string());
        private().create(&folder)?;
        let path = folder.join(name);
        Ok(Target { folder, path })
    }

    /// Removes the folder now, whoever still uses it. What fails is left to the next
    /// process.
    pub fn remove(&self) {
        let _ = fs::remove_dir_all(&self.path);
    }

    fn remove_abandoned(&self, parent: &Path) {
        for entry in fs::read_dir(parent).into_iter().flatten().flatten() {
            let path = entry.path();
            let is_ours = entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(PREFIX));
            if is_ours && path != self.path && self.has_same_owner(&path) {
                let lock = path.join(LOCK);
                if fs::symlink_metadata(&lock).is_ok_and(|lock| lock.is_file())
                    && let Ok(lock) = File::open(&lock)
                    && lock.try_lock().is_ok()
                {
                    let _ = fs::remove_dir_all(&path);
                }
            }
        }
    }

    /// Whether `other` is a folder of the same user: others may write to a common
    /// folder for temporary files.
    fn has_same_owner(&self, other: &Path) -> bool {
        let (Ok(own), Ok(other)) = (
            fs::symlink_metadata(&self.path),
            fs::symlink_metadata(other),
        ) else {
            return false;
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if own.uid() != other.uid() {
                return false;
            }
        }
        own.is_dir() && other.is_dir()
    }
}

/// Where one file goes. It is removed with its folder when dropped.
pub struct Target {
    folder: PathBuf,
    pub path: PathBuf,
}

impl Drop for Target {
    fn drop(&mut self) {
        // What fails is removed with the folder of the process.
        let _ = fs::remove_dir_all(&self.folder);
    }
}

/// The last part of a name from an archive, when it can only be the name of a file in the
/// folder it is put in, on any system: short, of plain characters, no device of Windows,
/// not `..`.
fn harmless(name: &Text) -> Option<&str> {
    let Text::Unicode(name) = name else {
        return None;
    };
    let name = name.rsplit(['/', '\\']).next()?;
    let is_plain = |c: char| c.is_ascii_alphanumeric() || " !#$%&'()+,-.;=@[]^_`{}~".contains(c);
    let is_harmless = (1..=100).contains(&name.len())
        && name.chars().all(is_plain)
        && !name.starts_with([' ', '-'])
        && !name.ends_with(['.', ' '])
        && !is_device(name);
    is_harmless.then_some(name)
}

/// Whether Windows takes this file name for a device, whatever its ending is.
pub fn is_device(name: &str) -> bool {
    let stem = name.split(['.', ':']).next().unwrap_or_default();
    let stem = stem.trim_end().to_ascii_uppercase();
    let numbered = |device: &str| {
        let number = stem.strip_prefix(device);
        number.is_some_and(|number| {
            let mut number = number.chars();
            number
                .next()
                .is_some_and(|c| c.is_ascii_digit() || "¹²³".contains(c))
                && number.next().is_none()
        })
    };
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) || numbered("COM")
        || numbered("LPT")
}

#[cfg_attr(not(unix), allow(unused_mut))]
fn private() -> DirBuilder {
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_left_behind_are_removed_and_those_in_use_are_not() {
        let parent = lcmd_vfs::temp::dir("lcmd-totalcmd-test").unwrap();
        let first = Folder::new(parent.path()).unwrap();
        let name = Text::Unicode("member".into());
        let target = first.new_file(&name).unwrap();
        assert_ne!(target.path, first.new_file(&name).unwrap().path);
        let member = target.path.clone();
        fs::write(&member, "x").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&first.path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        // Not made by this program, or not ready yet.
        let other = parent.path().join("lcmd-totalcmd-other");
        fs::create_dir(&other).unwrap();
        let second = Folder::new(parent.path()).unwrap();
        assert!(member.exists());

        let path = first.path.clone();
        drop(first);
        assert!(path.exists());
        let third = Folder::new(parent.path()).unwrap();
        assert!(!path.exists() && other.exists() && second.path.exists());
        third.remove();
        assert!(!third.path.exists());
    }

    #[test]
    fn a_file_keeps_its_name_only_when_that_is_harmless() {
        let find = |name: &str| harmless(&Text::Unicode(name.into())).map(str::to_owned);
        for (name, kept) in [
            ("cab1.cab", "cab1.cab"),
            ("a/b\\Icon.x.ico", "Icon.x.ico"),
            ("C:\\x\\y z", "y z"),
            (".hidden", ".hidden"),
            ("com10", "com10"),
        ] {
            assert_eq!(find(name).as_deref(), Some(kept));
        }
        for name in [
            "",
            ".",
            "..",
            "a/..",
            "a\\..",
            "a/",
            "a:b",
            "a.",
            "a ",
            " a",
            "-a",
            "nul",
            "Con.txt",
            "aux .x",
            "COM1",
            "lpt9.a.b",
            "conin$",
            "a*",
            "a?",
            "a\0b",
            "a\nb",
            "ż",
            "a|b",
            "a\"b",
            &"a".repeat(101),
        ] {
            assert_eq!(find(name), None, "{name:?}");
        }
        assert_eq!(harmless(&Text::Bytes(b"a".to_vec())), None);
    }
}

//! The local folders a copy or move writes into, to notice when one is gone or
//! another one is under its path: a stick that was unmounted while its mount
//! folder stays, a folder replaced by a link to somewhere else. The rest would
//! land where nobody looks for it.
//!
//! Each is known by its identity ([`FileId`]) from the start of the job, or from
//! when the job made it or came to it, and is looked at before something is
//! created or renamed in it. Paths are looked at, nothing is kept open: that
//! would keep a drive from being unmounted.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::locations::local_path;
use crate::error::Refused;
use crate::file_id::FileId;
use crate::i18n::{Fill, gettext};
use crate::jobs::JobCtx;
use crate::{Location, VfsError};

#[derive(Default)]
pub(crate) struct TargetFolders(Mutex<HashMap<PathBuf, Known>>);

#[derive(Clone)]
struct Known {
    id: FileId,
    /// The path with its links resolved.
    real: Option<PathBuf>,
}

impl Known {
    fn look(folder: &Path) -> io::Result<Self> {
        Ok(Self {
            id: FileId::of_path(folder)?,
            real: fs::canonicalize(folder).ok(),
        })
    }

    /// Whether `folder`, now with the identity `now`, is still this one.
    fn is(&self, folder: &Path, now: FileId, numbers_last: impl FnOnce(&Path) -> bool) -> bool {
        now == self.id
            || (now.device() == self.id.device()
                && !numbers_last(folder)
                && self.real.is_some()
                && fs::canonicalize(folder).ok() == self.real)
    }
}

/// Whether a folder on the file system of `folder` keeps its number while it
/// exists. FAT, exFAT and some network and FUSE file systems make numbers up and
/// may give another one after a while.
#[cfg(target_os = "linux")]
fn numbers_last(folder: &Path) -> bool {
    const FAT: u64 = 0x4d44;
    const EXFAT: u64 = 0x2011_BAB0;
    rustix::fs::statfs(folder).is_ok_and(|stat| {
        #[allow(clippy::cast_sign_loss, clippy::unnecessary_cast)]
        let magic = (stat.f_type as u64) & 0xFFFF_FFFF;
        !matches!(magic, FAT | EXFAT) && !super::transfer::is_network_fs_magic(magic)
    })
}

#[cfg(not(target_os = "linux"))]
fn numbers_last(_folder: &Path) -> bool {
    cfg!(unix)
}

impl TargetFolders {
    fn known(&self) -> MutexGuard<'_, HashMap<PathBuf, Known>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Forgets the folders of an operation before in the same job, and notes
    /// `target` and the folder it is or will be in.
    fn start(&self, target: &Path) {
        self.known().clear();
        let holder = target.ancestors().skip(1).find(|above| above.is_dir());
        for folder in holder.into_iter().chain(target.is_dir().then_some(target)) {
            self.learn(folder);
        }
    }

    /// Notes `folder` as it is now.
    fn learn(&self, folder: &Path) {
        if folder.as_os_str().is_empty() {
            return;
        }
        match Known::look(folder) {
            Ok(known) => self.known().insert(folder.to_path_buf(), known),
            Err(_) => self.known().remove(folder),
        };
    }

    /// Whether `folder` is there (`false`: it never was); an error when it is
    /// gone or another one. One that is not known yet is noted, when those it
    /// is in are what they were.
    pub(super) fn ready(&self, folder: &Path) -> Result<bool, VfsError> {
        let nearest = {
            let known = self.known();
            folder
                .ancestors()
                .find_map(|above| Some((above, known.get(above)?.clone())))
        };
        if let Some((above, known)) = nearest {
            match FileId::of_path(above) {
                Ok(now) if known.is(above, now, numbers_last) => {}
                Ok(_) => return Err(lost(above)),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) =>
                {
                    return Err(lost(above));
                }
                Err(error) => return Err(VfsError::from_io(&above.display(), error)),
            }
            if above == folder {
                return Ok(true);
            }
        }
        let there = folder.is_dir();
        if there {
            self.learn(folder);
        }
        Ok(there)
    }
}

fn lost(folder: &Path) -> VfsError {
    // Translators: a copy or move stops because the folder it writes into was
    // removed, unmounted or replaced meanwhile. {folder} is its path.
    let text = gettext(
        "The folder {folder} is gone or another one is in its place. Nothing more was written there.",
    )
    .fill(&[("folder", &folder.display())]);
    VfsError::from_io(&folder.display(), io::Error::other(Refused(text)))
}

impl JobCtx {
    /// At the start of a copy or move to `target`.
    pub(super) fn start_target(&self, target: &Location) {
        if let Some(path) = local_path(self, target) {
            self.target_folders.start(path);
        }
    }

    /// Whether `path` is a folder this job knows, there or not.
    pub(super) fn was_target_folder(&self, path: &Path) -> bool {
        self.target_folders.known().contains_key(path)
    }

    /// Before something is created or renamed in the folder of `path`: whether
    /// the folder is there. An error when it is not the one it was.
    pub(super) fn target_ready(&self, path: &Path) -> Result<bool, VfsError> {
        match path.parent() {
            Some(folder) if !folder.as_os_str().is_empty() => self.target_folders.ready(folder),
            _ => Ok(true),
        }
    }

    /// [`Self::target_ready`], making a folder that never was there.
    pub(super) fn make_target_ready(&self, path: &Path) -> Result<(), VfsError> {
        if !self.target_ready(path)?
            && let Some(folder) = path.parent()
        {
            fs::create_dir_all(folder)
                .map_err(|error| VfsError::from_io(&folder.display(), error))?;
            self.target_folders.learn(folder);
        }
        Ok(())
    }

    /// The job made or entered the folder `dst`.
    pub(super) fn entered_target(&self, dst: &Location) {
        if let Some(path) = local_path(self, dst) {
            self.target_folders.learn(path);
        }
    }

    /// Nothing more is written into the folder `dst`.
    pub(super) fn left_target(&self, dst: &Location) {
        if let Location::Local(path) = dst {
            self.target_folders.known().remove(path);
        }
    }

    /// Whether `target`, or the folder it is in, is gone or another one: what is
    /// left to do would fail the same way.
    pub(super) fn is_target_lost(&self, target: &Location) -> bool {
        let Some(path) = local_path(self, target) else {
            return false;
        };
        matches!(self.target_folders.ready(path), Err(VfsError::Io { source, .. })
            if source.get_ref().is_some_and(<dyn std::error::Error + Send + Sync>::is::<Refused>))
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// Where numbers are made up, the same path on the same device is enough;
    /// a link to another folder is not.
    #[test]
    fn a_folder_with_another_number_is_the_same_only_where_numbers_are_made_up() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("to");
        fs::create_dir(&folder).unwrap();
        fs::create_dir(root.path().join("other")).unwrap();
        let known = Known::look(&folder).unwrap();
        let now = |path: &Path| FileId::of_path(path).unwrap();
        assert!(known.is(&folder, now(&folder), |_| true));
        // Kept, so that the new folder cannot get its number.
        fs::rename(&folder, root.path().join("away")).unwrap();
        fs::create_dir(&folder).unwrap();
        assert!(!known.is(&folder, now(&folder), |_| true));
        assert!(known.is(&folder, now(&folder), |_| false));
        fs::remove_dir(&folder).unwrap();
        std::os::unix::fs::symlink("other", &folder).unwrap();
        assert!(!known.is(&folder, now(&folder), |_| false));
    }
}

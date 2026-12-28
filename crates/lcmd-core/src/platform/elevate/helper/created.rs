//! What the helper made since it started, so that it gives away nothing else.
//!
//! The helper runs as root, and the folders it writes into may belong to a user
//! who can put something else under a name at any time. So [`Created::give`]
//! never trusts a path: it opens the entry itself (never what a link leads to),
//! looks up in the list of what the helper made whether it is one of those (by
//! device, inode and birth time), and changes the owner and the permission bits
//! through that descriptor.

use std::fs::File;
use std::path::Path;

use super::place::Place;
use super::protocol::{Given, WireError, WireIoError};

pub(super) use imp::Created;

#[cfg(target_os = "linux")]
fn invalid(reason: &str) -> WireError {
    WireError::Invalid(reason.to_owned())
}

/// The bits of `mode` for a file with the owner `(uid, gid)`: the set-ID bits
/// make it run as them, so they stay only where the copied file `source` (its
/// owner and mode) had them for the same user or group.
///
/// The bits can only be set after the owner (a change of owner clears them), so
/// for a moment the file is the new owner's to write to. The set-group-ID bit
/// would then hand over the rights of a group that this user need not be in: it
/// stays only on files of the user `helper` itself (root).
#[cfg(unix)]
pub(super) fn without_foreign_ids(
    mode: u32,
    (uid, gid): (u32, u32),
    source: Option<(u32, u32, u32)>,
    helper: u32,
) -> u32 {
    let mut kept = 0o1777;
    if let Some((source_uid, source_gid, source_mode)) = source {
        if source_uid == uid {
            kept |= source_mode & 0o4000;
        }
        if source_gid == gid && uid == helper {
            kept |= source_mode & 0o2000;
        }
    }
    mode & kept
}

/// Whether an entry that belongs to `uid` and lies on the file system `device`
/// is this process's (`myself`). A server may store what root writes for
/// somebody else (NFS with `root_squash`: nobody); then `probe` tells the file
/// system and the owner of a file this process just made next to it.
#[cfg(target_os = "linux")]
pub(super) fn is_own(
    (device, uid): (u64, u32),
    myself: u32,
    probe: impl FnOnce() -> Option<(u64, u32)>,
) -> bool {
    uid == myself || probe() == Some((device, uid))
}

#[cfg(target_os = "linux")]
mod imp {
    use std::collections::{HashMap, VecDeque};
    use std::fs::{self, Metadata};
    use std::io;
    use std::os::fd::AsRawFd as _;
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Mutex, PoisonError};
    use std::time::SystemTime;

    use rustix::fs::{AtFlags, Gid, OFlags, Uid, chownat};

    use super::{File, Given, Path, Place, WireError, WireIoError, invalid, without_foreign_ids};
    use crate::VfsError;

    /// The most entries remembered; the oldest are forgotten first. Files and
    /// links are given away as soon as they are complete, and forgotten then.
    const MAX_KNOWN: usize = 500_000;

    #[derive(Clone, Copy)]
    struct Origin {
        /// An inode number is used again; with its birth time it is one of a kind.
        born: Option<SystemTime>,
        /// User, group and mode of the file it is a copy of.
        source: Option<(u32, u32, u32)>,
    }

    #[derive(Default)]
    struct Known {
        origins: HashMap<(u64, u64), Origin>,
        order: VecDeque<(u64, u64)>,
    }

    #[derive(Default)]
    pub(in super::super) struct Created {
        known: Mutex<Known>,
        next_probe: AtomicU64,
    }

    /// The entry `path` itself, with no right to read or write it.
    fn open_entry(path: &Path) -> io::Result<File> {
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(flags(OFlags::PATH | OFlags::NOFOLLOW))
            .open(path)
    }

    fn flags(flags: OFlags) -> i32 {
        flags.bits().cast_signed()
    }

    /// The entry open as `file` as a path that leads to it wherever it is.
    fn descriptor_path(file: &File) -> String {
        format!("/proc/self/fd/{}", file.as_raw_fd())
    }

    impl Created {
        fn note(&self, made: &Metadata, source: Option<(u32, u32, u32)>) {
            let key = (made.dev(), made.ino());
            let origin = Origin {
                born: made.created().ok(),
                source,
            };
            let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
            if known.origins.insert(key, origin).is_none() {
                known.order.push_back(key);
            }
            while known.order.len() > MAX_KNOWN {
                if let Some(oldest) = known.order.pop_front() {
                    known.origins.remove(&oldest);
                }
            }
        }

        fn forget(&self, key: (u64, u64)) {
            let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
            known.origins.remove(&key);
            // Its place in the order goes with the oldest ones: usually it is
            // among the newest.
            if known.order.back() == Some(&key) {
                known.order.pop_back();
            }
        }

        /// The new file `file`, the copy of a file with the metadata `source`.
        pub(in super::super) fn note_file(&self, file: &File, source: Option<&Metadata>) {
            if let Ok(made) = file.metadata() {
                let source = source.map(|source| (source.uid(), source.gid(), source.mode()));
                self.note(&made, source);
            }
        }

        /// Whether the entry `made`, found at `path`, is this process's.
        fn is_own(&self, path: &Path, made: &Metadata) -> bool {
            let myself = nix::unistd::geteuid().as_raw();
            super::is_own((made.dev(), made.uid()), myself, || {
                let probe = path.parent()?.join(format!(
                    ".lcmd-helper-{}-{}.owner",
                    std::process::id(),
                    self.next_probe.fetch_add(1, Ordering::Relaxed)
                ));
                let file = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&probe)
                    .ok()?;
                let found = file.metadata();
                let _ = fs::remove_file(&probe);
                found.ok().map(|found| (found.dev(), found.uid()))
            })
        }

        /// The folder `path` that was just made, unless something is in it
        /// already or it is not this process's: then it is another one.
        pub(in super::super) fn note_folder(&self, path: &Path) {
            let folder = fs::OpenOptions::new()
                .read(true)
                .custom_flags(flags(OFlags::DIRECTORY | OFlags::NOFOLLOW))
                .open(path);
            if let Ok(folder) = folder
                && let Ok(made) = folder.metadata()
                && self.is_own(path, &made)
                && fs::read_dir(descriptor_path(&folder))
                    .is_ok_and(|mut entries| entries.next().is_none())
            {
                self.note(&made, None);
            }
        }

        /// The symbolic link `path` that was just made.
        pub(in super::super) fn note_link(&self, path: &Path) {
            if let Ok(made) = open_entry(path).and_then(|link| link.metadata())
                && made.is_symlink()
                && self.is_own(path, &made)
            {
                self.note(&made, None);
            }
        }

        /// Gives the entry `path` to `owner` and sets the permission bits
        /// `mode`. The error returned as a value is that of the owner change:
        /// the bits are set all the same.
        pub(in super::super) fn give(
            &self,
            place: &Place,
            owner: Given,
            mode: Option<u32>,
        ) -> Result<Option<WireIoError>, WireError> {
            let failed =
                |error| WireError::new(&VfsError::from_io(&place.shown().display(), error));
            let entry = open_entry(place.path()).map_err(failed)?;
            let found = entry.metadata().map_err(failed)?;
            let key = (found.dev(), found.ino());
            let origin = {
                let known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
                known.origins.get(&key).copied()
            }
            .filter(|origin| origin.born == found.created().ok())
            .ok_or_else(|| invalid("this was not made by the helper"))?;
            let (uid, gid) = match owner {
                Given::Owner(owner) => (owner.uid, owner.gid),
                Given::Helper => (found.uid(), found.gid()),
                Given::OfSource => origin
                    .source
                    .map(|(uid, gid, _)| (uid, gid))
                    .ok_or_else(|| invalid("this is not a copy of a file"))?,
            };
            // -1 means "leave it".
            if uid == u32::MAX || gid == u32::MAX {
                return Err(invalid("the owner is not valid"));
            }
            let refused = if owner == Given::Helper {
                None
            } else {
                chownat(
                    &entry,
                    "",
                    Some(Uid::from_raw(uid)),
                    Some(Gid::from_raw(gid)),
                    AtFlags::EMPTY_PATH,
                )
                .err()
                .map(io::Error::from)
            };
            if let Some(mode) = mode.filter(|_| !found.is_symlink()) {
                let source = origin.source.filter(|_| owner != Given::Helper);
                let owner = if refused.is_some() {
                    (found.uid(), found.gid())
                } else {
                    (uid, gid)
                };
                let mode = if found.is_dir() {
                    mode & 0o7777
                } else {
                    let helper = nix::unistd::geteuid().as_raw();
                    without_foreign_ids(mode, owner, source, helper)
                };
                // A file system without permissions refuses the special bits.
                let mode = crate::fileops::ops::settable(place.shown(), mode);
                fs::set_permissions(descriptor_path(&entry), fs::Permissions::from_mode(mode))
                    .map_err(failed)?;
            }
            // A folder may be given twice: when it is copied again.
            if refused.is_none() && !found.is_dir() {
                self.forget(key);
            }
            Ok(refused.as_ref().map(WireIoError::new))
        }
    }
}

/// Owners are changed on Linux only, where the helper runs.
#[cfg(not(target_os = "linux"))]
mod imp {
    use std::fs::Metadata;

    use super::{File, Given, Path, Place, WireError, WireIoError};

    #[derive(Default)]
    pub(in super::super) struct Created {}

    #[allow(clippy::unused_self)]
    impl Created {
        pub(in super::super) fn note_file(&self, _: &File, _: Option<&Metadata>) {}

        pub(in super::super) fn note_folder(&self, _: &Path) {}

        pub(in super::super) fn note_link(&self, _: &Path) {}

        pub(in super::super) fn give(
            &self,
            _: &Place,
            _: Given,
            _: Option<u32>,
        ) -> Result<Option<WireIoError>, WireError> {
            Err(WireError::Unsupported)
        }
    }
}

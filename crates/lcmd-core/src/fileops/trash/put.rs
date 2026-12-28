//! Moving to a freedesktop.org trash directory (Linux), after the trash
//! specification 1.0. The `trash` crate still lists and restores what this
//! writes.
//!
//! The crate's own move copies an item to the home trash and removes the source
//! when the item's disk has no usable trash folder: a failure on the way left
//! the item half in both places and without a record. Here an item is moved by
//! one rename that replaces nothing, or nothing happens to it:
//!
//! - **Which trash.** The home trash for items on its mount; else, and when a
//!   rename into the home trash crosses file systems (btrfs subvolumes),
//!   `$topdir/.Trash/$uid` (only if `.Trash` is a folder with the sticky bit,
//!   not a link) or `$topdir/.Trash-$uid` of the item's mount, made with mode
//!   0700, never through a link and only used when it is the user's.
//! - **Order.** The record is created first (`O_EXCL` reserves the name), then
//!   the item is renamed. Any failure removes the record again.
//! - **No trash** ([`CannotRecycle`]): no folder can be made or used, the mount
//!   has `x-gvfs-notrash` or is read-only, the rename would cross file systems,
//!   or something is mounted inside the item. The caller then asks whether to
//!   delete it permanently.

use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::fs::DirBuilder;
use std::io::{self, Write as _};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};

use rustix::fs::{AtFlags, CWD, Mode, OFlags, fstat, mkdirat, openat, unlinkat};
use rustix::io::Errno;

use super::record::slot_name;
use super::restore_local::rename_new_at;
use crate::fileops::fault;
use crate::i18n::gettext;
use crate::platform::cannot_recycle::CannotRecycle;
use crate::vfs::local::read_only::{current_user, make_movable};

const SUFFIX: &str = ".trashinfo";

/// What decides where an item goes.
pub(crate) struct Places {
    /// The home trash directory.
    home: Option<PathBuf>,
    /// The mount points.
    mounts: Vec<PathBuf>,
    /// Mount points with the option `x-gvfs-notrash`.
    no_trash: Vec<PathBuf>,
    user: u32,
}

/// Why one trash directory did not take an item.
enum Failure {
    /// This directory cannot be used; nothing happened to the item.
    Unusable,
    /// An error of its own: no other directory is tried.
    Error(io::Error),
}

/// A trash directory, open.
struct Folder {
    files: OwnedFd,
    info: OwnedFd,
}

impl Places {
    /// The places of this process.
    pub(crate) fn current() -> io::Result<Self> {
        let mounts: Vec<PathBuf> = crate::platform::basic_unix::mounts()
            .map_err(io::Error::other)?
            .into_iter()
            .map(|mount| mount.mount_point)
            .collect();
        let mut no_trash = Vec::new();
        for (path, fstab) in [("/etc/fstab", true), ("/run/mount/utab", false)] {
            // Neither has to exist.
            if let Ok(text) = std::fs::read(path) {
                no_trash.extend(without_trash(&text, fstab));
            }
        }
        Ok(Self {
            home: super::record::home_trash(),
            mounts,
            no_trash,
            user: current_user(),
        })
    }

    /// Moves `path` (a link itself, not where it leads) to the trash.
    ///
    /// # Errors
    ///
    /// The system's error, or one that holds a [`CannotRecycle`] when the disk
    /// has no trash for the item. `path` is then as it was.
    pub(crate) fn put(&self, path: &Path) -> io::Result<()> {
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return Err(top_folder());
        };
        let parent = parent.canonicalize()?;
        let source = parent.join(name);
        let item = std::fs::symlink_metadata(&source)?;
        if self.mounts.contains(&source) {
            return Err(top_folder());
        }
        if item.is_dir()
            && self
                .mounts
                .iter()
                .any(|mount| mount.starts_with(&source) && *mount != source)
        {
            return Err(io::Error::other(CannotRecycle::Mounted));
        }
        let mount = self.mount_of(&parent);
        let device = std::fs::metadata(&parent)?.dev();
        // A read-only folder moves to another parent only while writable.
        let _movable = make_movable(&source, self.user);

        let mut other_device = false;
        if let Some(home) = &self.home {
            let real = resolved(home);
            if holds_trash(&source, &real) {
                return Err(io::Error::other(gettext("the folder holds the trash")));
            }
            other_device = device_of(&real) != Some(device);
            if self.mount_of(&real) == mount {
                match home_folder(home).and_then(|folder| enter(&folder, &source, None)) {
                    Ok(()) => return Ok(()),
                    Err(Failure::Error(error)) => return Err(error),
                    Err(Failure::Unusable) => {}
                }
            }
        }
        let home_mount = self
            .home
            .as_deref()
            .map(|home| self.mount_of(&resolved(home)));
        if let Some(top) = mount
            && (home_mount != Some(mount) || other_device)
            && !self.no_trash.iter().any(|other| other == top)
            // A rename cannot cross file systems (a subvolume itself can
            // move): no folder is made for nothing.
            && (device_of(top) == Some(device) || item.dev() != device)
        {
            let own = format!(".Trash-{}", self.user);
            for trash in [top.join(".Trash"), top.join(&own)] {
                if holds_trash(&source, &trash) {
                    return Err(io::Error::other(gettext("the folder holds the trash")));
                }
            }
            for folder in [self.shared_folder(top), self.own_folder(top, &own)] {
                match folder.and_then(|folder| enter(&folder, &source, Some(top))) {
                    Ok(()) => return Ok(()),
                    Err(Failure::Error(error)) => return Err(error),
                    Err(Failure::Unusable) => {}
                }
            }
        }
        Err(io::Error::other(CannotRecycle::NoBin))
    }

    /// The mount point `path` is on.
    fn mount_of(&self, path: &Path) -> Option<&Path> {
        self.mounts
            .iter()
            .filter(|mount| path.starts_with(mount))
            .max_by_key(|mount| mount.as_os_str().len())
            .map(PathBuf::as_path)
    }

    /// `$topdir/.Trash/$uid`, where an administrator made `.Trash`: a folder (no
    /// link) with the sticky bit.
    fn shared_folder(&self, top: &Path) -> Result<Folder, Failure> {
        let shared = open_folder(CWD, top.join(".Trash").as_os_str())?;
        let stat = fstat(&shared).map_err(|error| setup(error.into()))?;
        if stat.st_mode & 0o1000 == 0 {
            return Err(Failure::Unusable);
        }
        let own = self.private(shared.as_fd(), OsStr::new(&self.user.to_string()))?;
        self.folders(&own)
    }

    /// `$topdir/.Trash-$uid`.
    fn own_folder(&self, top: &Path, name: &str) -> Result<Folder, Failure> {
        let top = open_folder(CWD, top.as_os_str())?;
        let own = self.private(top.as_fd(), OsStr::new(name))?;
        self.folders(&own)
    }

    fn folders(&self, trash: &OwnedFd) -> Result<Folder, Failure> {
        Ok(Folder {
            files: self.private(trash.as_fd(), OsStr::new("files"))?,
            info: self.private(trash.as_fd(), OsStr::new("info"))?,
        })
    }

    /// The folder `name` of `parent`, made with mode 0700 when missing; used
    /// only when it is a folder of the user's and no link.
    fn private(&self, parent: BorrowedFd<'_>, name: &OsStr) -> Result<OwnedFd, Failure> {
        match mkdirat(parent, name, Mode::RWXU) {
            Ok(()) | Err(Errno::EXIST) => {}
            Err(error) => return Err(setup(error.into())),
        }
        let folder = open_folder(parent, name)?;
        let stat = fstat(&folder).map_err(|error| setup(error.into()))?;
        if stat.st_uid != self.user {
            return Err(Failure::Unusable);
        }
        Ok(folder)
    }
}

/// The home trash, made private (0700) when missing: other programs refuse
/// one that others can access. It may be a link to a folder.
fn home_folder(home: &Path) -> Result<Folder, Failure> {
    let open = |name: &str| -> Result<OwnedFd, Failure> {
        let path = home.join(name);
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&path)
            .map_err(setup)?;
        let flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC;
        openat(CWD, &path, flags, Mode::empty()).map_err(|error| setup(error.into()))
    };
    Ok(Folder {
        files: open("files")?,
        info: open("info")?,
    })
}

/// Opens a folder without following a link that stands for it.
fn open_folder(parent: impl AsFd, name: &OsStr) -> Result<OwnedFd, Failure> {
    let flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    openat(parent, name, flags, Mode::empty()).map_err(|error| setup(error.into()))
}

/// What an error making or opening a trash directory means: a full or failing
/// disk is an error to show, everything else makes the directory unusable.
fn setup(error: io::Error) -> Failure {
    match error.kind() {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => Failure::Error(error),
        _ if error.raw_os_error() == Some(Errno::IO.raw_os_error()) => Failure::Error(error),
        _ => Failure::Unusable,
    }
}

/// Writes the record of `source` in `folder` and renames it in. With `top`, the
/// record names the path relative to it.
fn enter(folder: &Folder, source: &Path, top: Option<&Path>) -> Result<(), Failure> {
    let Some(name) = source.file_name() else {
        return Err(Failure::Error(top_folder()));
    };
    let original = match top {
        Some(top) => source.strip_prefix(top).map_err(|_| Failure::Unusable)?,
        None => source,
    };
    let record = format!(
        "[Trash Info]\nPath={}\nDeletionDate={}\n",
        encoded(original),
        jiff::ZonedDateTime::now().strftime("%Y-%m-%dT%H:%M:%S")
    );
    for number in 1u64.. {
        let mut slot: OsString = slot_name(name);
        if number > 1 {
            slot.push(format!(".{number}"));
        }
        let mut info = slot.clone();
        info.push(SUFFIX);
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
        let mut file = match openat(&folder.info, &info, flags, Mode::from_raw_mode(0o666)) {
            Ok(file) => std::fs::File::from(file),
            Err(Errno::EXIST) => continue,
            Err(error @ (Errno::ACCESS | Errno::PERM | Errno::ROFS)) => {
                return Err(setup(error.into()));
            }
            Err(error) => return Err(Failure::Error(error.into())),
        };
        let moved = fault::hit(fault::Point::Write, source)
            .and_then(|()| file.write_all(record.as_bytes()))
            .and_then(|()| fault::hit(fault::Point::Rename, source))
            .and_then(|()| rename_new_at(CWD, source.as_os_str(), &folder.files, &slot));
        let Err(error) = moved else {
            return Ok(());
        };
        // The item did not move: the record must not stay.
        let _ = unlinkat(&folder.info, &info, AtFlags::empty());
        match error.kind() {
            // Data without a record has the name: the next one.
            io::ErrorKind::AlreadyExists => {}
            io::ErrorKind::CrossesDevices | io::ErrorKind::ReadOnlyFilesystem => {
                return Err(Failure::Unusable);
            }
            _ => return Err(Failure::Error(error)),
        }
    }
    Err(Failure::Unusable)
}

/// The value of `Path=`: every byte but the unreserved ones of a URI and `/`
/// percent-encoded.
fn encoded(path: &Path) -> String {
    let mut out = String::new();
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~/".contains(&byte) {
            out.push(char::from(byte));
        } else {
            // Writing to a string does not fail.
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// `path` with what exists of it resolved.
fn resolved(path: &Path) -> PathBuf {
    for existing in path.ancestors() {
        if let Ok(real) = existing.canonicalize() {
            return match path.strip_prefix(existing) {
                Ok(rest) if !rest.as_os_str().is_empty() => real.join(rest),
                _ => real,
            };
        }
    }
    path.to_owned()
}

/// The device of the nearest folder of `path` that exists.
fn device_of(path: &Path) -> Option<u64> {
    path.ancestors()
        .find_map(|path| std::fs::metadata(path).ok())
        .map(|metadata| metadata.dev())
}

/// Whether moving `source` into the trash directory `trash` would move it into
/// itself, or take the trash directory's parts with it.
fn holds_trash(source: &Path, trash: &Path) -> bool {
    trash.starts_with(source)
        || ["files", "info"]
            .iter()
            .any(|part| trash.join(part) == source)
}

fn top_folder() -> io::Error {
    io::Error::other(gettext(
        "the top folder of a file system cannot be moved to the trash",
    ))
}

/// The mount points with `x-gvfs-notrash` in `/etc/fstab` (`fstab`) or in the
/// options that `mount` keeps in `/run/mount/utab`.
fn without_trash(text: &[u8], fstab: bool) -> Vec<PathBuf> {
    text.split(|byte| *byte == b'\n')
        .filter_map(|line| {
            let mut fields = line
                .split(u8::is_ascii_whitespace)
                .filter(|field| !field.is_empty());
            let (target, options) = if fstab {
                if line.trim_ascii_start().starts_with(b"#") {
                    return None;
                }
                (fields.nth(1)?, fields.nth(1)?)
            } else {
                let (mut target, mut options) = (None, None);
                for field in fields {
                    target = target.or_else(|| field.strip_prefix(b"TARGET="));
                    options = options.or_else(|| field.strip_prefix(b"OPTS="));
                }
                (target?, options?)
            };
            options
                .split(|byte| *byte == b',')
                .any(|option| option == b"x-gvfs-notrash")
                .then(|| unescaped(target))
        })
        .collect()
}

/// A field of the mount tables: `\ooo` is the byte with that octal number.
fn unescaped(field: &[u8]) -> PathBuf {
    let mut out = Vec::with_capacity(field.len());
    let mut rest = field;
    while let Some((&byte, after)) = rest.split_first() {
        let code = after
            .get(..3)
            .filter(|_| byte == b'\\')
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .and_then(|digits| u8::from_str_radix(digits, 8).ok());
        if let Some(decoded) = code {
            out.push(decoded);
            rest = &after[3..];
        } else {
            out.push(byte);
            rest = after;
        }
    }
    OsString::from_vec(out).into()
}

#[cfg(test)]
#[path = "tests/failure_tests.rs"]
mod failure_tests;
#[cfg(test)]
#[path = "tests/put_tests.rs"]
mod tests;

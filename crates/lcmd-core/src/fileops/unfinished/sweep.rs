//! Tidying up what the notes of runs that are over name (see the parent
//! module).
//!
//! Files are removed here without a question, so everything has to fit: the
//! name is one lcmd gives with the process id of that run in it, it is a file
//! (or a folder with nothing but files in it) and no link, it is the very one
//! that was noted (device, index and time of birth), and no link leads to its
//! folder. Whatever does not fit stays and is named.

use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use super::{END, FileSystem, Identity, Kind, NOTES, Note, Place};
use crate::Location;
use crate::diagnostics::run::{NEW, RunInfo, remove_half_made};
use crate::file_id::FileId;
use crate::i18n::gettext;

/// The most of a file of notes that is read, and the most files.
const READ_LIMIT: u64 = 16 * 1024 * 1024;
const FILE_LIMIT: usize = 512;
/// How long what cannot be reached is tried again.
const KEPT_FOR: u64 = 30 * 24 * 60 * 60;

/// What became of the unfinished items of earlier runs.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Found {
    /// The files and folders that were removed.
    pub removed: Vec<PathBuf>,
    /// The old items that got their name back, by that name.
    pub restored: Vec<PathBuf>,
    /// What is still there, or may be.
    pub left: Vec<Left>,
    /// A run ended in the middle of the work. Else a job could not remove
    /// them, and said so when it ended.
    pub interrupted: bool,
}

/// Something that stays.
#[derive(Debug, PartialEq, Eq)]
pub struct Left {
    pub location: Location,
    pub reason: String,
}

impl Found {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.removed.is_empty() && self.restored.is_empty() && self.left.is_empty()
    }
}

/// Looks at the notes in `dir` of all runs that are over but `own`, and tidies
/// up. Can wait for a slow disk: not for the main thread.
#[must_use]
pub fn sweep(dir: &Path, own: &str) -> Found {
    sweep_at(dir, own, super::seconds_now())
}

pub(super) fn sweep_at(dir: &Path, own: &str, now: u64) -> Found {
    let mut found = Found::default();
    let Ok(entries) = fs::read_dir(dir) else {
        return found;
    };
    for entry in entries.filter_map(Result::ok).take(FILE_LIMIT) {
        if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let path = entry.path();
        let Some(name) = path.file_name().and_then(OsStr::to_str) else {
            continue;
        };
        match name.split_once('.') {
            Some((id, NOTES)) if id != own => {
                if let Some(file) = claim(&path) {
                    read_notes(&path, file, id, now, &mut found);
                }
            }
            Some((id, NEW)) if id != own => remove_half_made(&path),
            _ => {}
        }
    }
    found
}

/// The file of notes `path`, locked, if its run is over and nobody else is at
/// it.
fn claim(path: &Path) -> Option<File> {
    let file = OpenOptions::new().read(true).write(true).open(path).ok()?;
    file.try_lock().ok()?;
    // Another lcmd may have been done with it, and removed it, just before.
    let there = FileId::of_path(path).ok()?;
    (FileId::of_file(&file).ok()? == there).then_some(file)
}

fn read_notes(path: &Path, mut file: File, id: &str, now: u64, found: &mut Found) {
    let mut bytes = Vec::new();
    if (&file).take(READ_LIMIT).read_to_end(&mut bytes).is_err() {
        return;
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut kept = Vec::new();
    if let Some(run) = RunInfo::parse(id, &text) {
        for line in text.lines().take_while(|line| *line != END) {
            let Ok(note) = serde_json::from_str::<Note>(line) else {
                continue;
            };
            match look_at(&note, run.pid, now) {
                Verdict::Gone => continue,
                Verdict::Later => {
                    kept.push(line);
                    continue;
                }
                Verdict::Removed(path) => found.removed.push(path),
                Verdict::Restored(path) => found.restored.push(path),
                Verdict::Left(left) => found.left.push(left),
            }
            found.interrupted |= !note.told;
        }
        if !kept.is_empty() {
            let mut text = run.to_text();
            for line in kept {
                text.push_str(line);
                text.push('\n');
            }
            text.push_str(END);
            text.push('\n');
            let _ = super::overwrite(&mut file, &text);
            return;
        }
    }
    let _ = fs::remove_file(path);
}

enum Verdict {
    /// Nothing is there any more.
    Gone,
    /// Its disk is away.
    Later,
    Removed(PathBuf),
    Restored(PathBuf),
    Left(Left),
}

fn look_at(note: &Note, pid: u32, now: u64) -> Verdict {
    if now.saturating_sub(note.noted) > KEPT_FOR {
        return Verdict::Gone;
    }
    match &note.place {
        Place::Server { address } => Verdict::Left(Left {
            // A server that is mounted as a folder has a path.
            location: if address.contains("://") {
                Location::Remote {
                    uri: address.clone(),
                }
            } else {
                Location::local(address)
            },
            reason: match &note.kind {
                Kind::Aside { name } => was_named(name),
                Kind::Part | Kind::PartFolder => {
                    gettext("It is on a server. Delete it there if it still exists.")
                }
            },
        }),
        Place::Local {
            path,
            identity,
            file_system,
        } => {
            let path = Path::new(path);
            let noted = Noted {
                path,
                identity: identity.as_ref(),
                file_system: file_system.as_ref(),
            };
            match &note.kind {
                Kind::Aside { name } => noted.give_name_back(name, pid),
                Kind::Part => noted.remove(pid, false),
                Kind::PartFolder => noted.remove(pid, true),
            }
        }
    }
}

fn plain(error: &io::Error) -> String {
    crate::plain_error::path_sentence(error).unwrap_or_else(|| error.to_string())
}

fn was_named(name: &OsStr) -> String {
    use crate::i18n::Fill as _;
    // Translators: {name} is the name, or the address, that a file or folder had before lcmd renamed it out of the way.
    gettext("This is the old “{name}”.").fill(&[("name", &name.to_string_lossy())])
}

/// Whether `name` ends as lcmd's process `pid` ends the name of something
/// temporary: `start`, the process id, and numbers or letters after it.
fn is_ours(name: &OsStr, start: &str, pid: u32) -> bool {
    let name = name.to_string_lossy();
    name.rfind(start).is_some_and(|at| {
        name[at + start.len()..]
            .strip_prefix(&format!("{pid}-"))
            .is_some_and(|rest| {
                !rest.is_empty()
                    && rest
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            })
    })
}

/// Whether `name` is one that lcmd renames something to for a while.
fn is_aside(name: &OsStr, pid: u32) -> bool {
    is_ours(name, lcmd_vfs::temp::PART, pid)
        || is_ours(name, ".lcmd-rename-", pid)
        || name
            .to_string_lossy()
            .rsplit_once(".lcmd-old")
            .is_some_and(|(_, rest)| {
                rest.is_empty()
                    || rest
                        .strip_prefix('-')
                        .is_some_and(|number| number.parse::<u32>().is_ok())
            })
}

struct Noted<'a> {
    path: &'a Path,
    identity: Option<&'a Identity>,
    file_system: Option<&'a FileSystem>,
}

impl Noted<'_> {
    fn left(&self, reason: String) -> Verdict {
        Verdict::Left(Left {
            location: Location::local(self.shown()),
            reason,
        })
    }

    fn shown(&self) -> PathBuf {
        crate::platform::winpath::plain(self.path)
    }

    /// Whether the file system it was on is mounted where it was.
    fn disk_is_there(&self) -> bool {
        // Without knowing, what is not there is gone.
        self.file_system.is_none_or(|noted| {
            FileSystem::at(PathBuf::from(&noted.point)).is_some_and(|now| noted.is(&now))
        })
    }

    /// Its folder and the entry in it as they are now, or what that comes to.
    fn open(&self) -> Result<(imp::Folder, imp::Seen), Verdict> {
        let missing = |error: &io::Error| {
            matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            )
        };
        let failed = |error: &io::Error| {
            // Also reached another way than the noted one there is nothing.
            if missing(error) && fs::symlink_metadata(self.path).is_err_and(|error| missing(&error))
            {
                if self.disk_is_there() {
                    Verdict::Gone
                } else {
                    Verdict::Later
                }
            } else if missing(error) {
                self.left(gettext("A link leads to its folder now."))
            } else {
                self.left(plain(error))
            }
        };
        let folder = self
            .path
            .parent()
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))
            .and_then(imp::Folder::open)
            .map_err(|error| failed(&error))?;
        // Another disk at the same place may hold the same names.
        if !self.disk_is_there() {
            return Err(Verdict::Later);
        }
        let seen = folder.see(self.name()).map_err(|error| failed(&error))?;
        Ok((folder, seen))
    }

    fn name(&self) -> &OsStr {
        self.path.file_name().unwrap_or_default()
    }

    fn is_the_noted_one(&self, seen: &imp::Seen) -> bool {
        self.identity
            .zip(seen.identity.as_ref())
            .is_some_and(|(noted, now)| noted.is(now))
    }

    fn remove(&self, pid: u32, folder: bool) -> Verdict {
        let (place, seen) = match self.open() {
            Ok(opened) => opened,
            Err(verdict) => return verdict,
        };
        let right_kind = if folder { seen.is_folder } else { seen.is_file };
        if !is_ours(self.name(), lcmd_vfs::temp::PART, pid)
            || !right_kind
            || !self.is_the_noted_one(&seen)
        {
            return self.left(gettext("It may not be the file lcmd left there."));
        }
        let removed = if folder {
            place.remove_folder(self.name(), &seen)
        } else {
            place.remove_file(self.name())
        };
        match removed {
            Ok(()) => Verdict::Removed(self.shown()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Verdict::Gone,
            Err(error) => self.left(plain(&error)),
        }
    }

    fn give_name_back(&self, name: &OsStr, pid: u32) -> Verdict {
        let (place, _) = match self.open() {
            Ok(opened) => opened,
            Err(verdict) => return verdict,
        };
        if is_aside(self.name(), pid)
            && Path::new(name).file_name() == Some(name)
            && place.rename_new(self.name(), name).is_ok()
        {
            return Verdict::Restored(self.shown().with_file_name(name));
        }
        self.left(was_named(name))
    }
}

/// The folder is held open and everything is done in it, so that nobody can put
/// another one in its place.
#[cfg(target_os = "linux")]
mod imp {
    use super::{Identity, OsStr, Path, io};
    use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, open, openat, unlinkat};
    use std::fs::File;
    use std::os::fd::{AsFd as _, OwnedFd};
    use std::path::Component;

    pub(super) struct Folder(OwnedFd);

    pub(super) struct Seen {
        pub(super) is_file: bool,
        pub(super) is_folder: bool,
        pub(super) identity: Option<Identity>,
    }

    const WAY: OFlags = OFlags::PATH
        .union(OFlags::DIRECTORY)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC);

    impl Folder {
        /// Fails when a link is on the way.
        pub(super) fn open(path: &Path) -> io::Result<Self> {
            let mut folder = open("/", WAY, Mode::empty())?;
            let mut parts = path.components();
            if parts.next() != Some(Component::RootDir) {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            for part in parts {
                let Component::Normal(name) = part else {
                    return Err(io::ErrorKind::InvalidInput.into());
                };
                folder = openat(&folder, name, WAY, Mode::empty())?;
            }
            Ok(Self(folder))
        }

        pub(super) fn see(&self, name: &OsStr) -> io::Result<Seen> {
            // The entry itself, also a link.
            let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            let entry = File::from(openat(&self.0, name, flags, Mode::empty())?);
            let metadata = entry.metadata()?;
            let system = rustix::fs::fstatvfs(&self.0).map_or(0, |stat| stat.f_fsid);
            Ok(Seen {
                is_file: metadata.is_file(),
                is_folder: metadata.is_dir(),
                identity: Identity::of(Path::new(name), &metadata, system),
            })
        }

        pub(super) fn remove_file(&self, name: &OsStr) -> io::Result<()> {
            Ok(unlinkat(&self.0, name, AtFlags::empty())?)
        }

        /// Removes the folder `name`, which holds nothing but files.
        pub(super) fn remove_folder(&self, name: &OsStr, seen: &Seen) -> io::Result<()> {
            let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            let folder = File::from(openat(&self.0, name, flags, Mode::empty())?);
            let system = seen.identity.as_ref().map_or(0, |seen| seen.system);
            if Identity::of(Path::new(name), &folder.metadata()?, system) != seen.identity {
                return Err(super::unexpected());
            }
            let folder = Self(folder.into());
            let mut files = Vec::new();
            for entry in Dir::read_from(folder.0.as_fd())? {
                let entry = entry?;
                let name = entry.file_name();
                if name.to_bytes() == b"." || name.to_bytes() == b".." {
                    continue;
                }
                let stat = rustix::fs::statat(&folder.0, name, AtFlags::SYMLINK_NOFOLLOW)?;
                if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
                    return Err(super::unexpected());
                }
                files.push(name.to_owned());
            }
            for file in files {
                unlinkat(&folder.0, file, AtFlags::empty())?;
            }
            Ok(unlinkat(&self.0, name, AtFlags::REMOVEDIR)?)
        }

        /// Fails when `to` exists.
        pub(super) fn rename_new(&self, from: &OsStr, to: &OsStr) -> io::Result<()> {
            crate::trash::rename_new_at(&self.0, from, &self.0, to)
        }
    }
}

/// Without handle-relative calls (they need `unsafe` or a platform API the
/// workspace does not use) the folder is checked to be free of links just
/// before.
#[cfg(not(target_os = "linux"))]
mod imp {
    use super::{Identity, OsStr, Path, PathBuf, fs, io};

    pub(super) struct Folder(PathBuf);

    pub(super) struct Seen {
        pub(super) is_file: bool,
        pub(super) is_folder: bool,
        pub(super) identity: Option<Identity>,
    }

    impl Folder {
        /// Fails when a link is on the way.
        pub(super) fn open(path: &Path) -> io::Result<Self> {
            if fs::canonicalize(path)? != path {
                return Err(io::ErrorKind::NotADirectory.into());
            }
            Ok(Self(path.to_path_buf()))
        }

        pub(super) fn see(&self, name: &OsStr) -> io::Result<Seen> {
            let path = self.0.join(name);
            let metadata = fs::symlink_metadata(&path)?;
            Ok(Seen {
                is_file: metadata.is_file(),
                is_folder: metadata.is_dir(),
                identity: Identity::of(&path, &metadata, 0),
            })
        }

        pub(super) fn remove_file(&self, name: &OsStr) -> io::Result<()> {
            fs::remove_file(self.0.join(name))
        }

        /// Removes the folder `name`, which holds nothing but files.
        pub(super) fn remove_folder(&self, name: &OsStr, _seen: &Seen) -> io::Result<()> {
            let folder = self.0.join(name);
            let mut files = Vec::new();
            for entry in fs::read_dir(&folder)? {
                let entry = entry?;
                if !entry.file_type()?.is_file() {
                    return Err(super::unexpected());
                }
                files.push(entry.path());
            }
            for file in files {
                fs::remove_file(file)?;
            }
            fs::remove_dir(folder)
        }

        /// Fails when `to` exists.
        pub(super) fn rename_new(&self, from: &OsStr, to: &OsStr) -> io::Result<()> {
            let to = self.0.join(to);
            if fs::symlink_metadata(&to).is_ok() {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            fs::rename(self.0.join(from), to)
        }
    }
}

fn unexpected() -> io::Error {
    io::Error::other(gettext("There is something else in this folder."))
}

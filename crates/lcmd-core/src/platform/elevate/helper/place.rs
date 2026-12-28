//! Where the helper works: the folder of a path, opened step by step.
//!
//! The helper runs as root, and a folder it works in may belong to a user who
//! can put a link in the place of a folder at any time; what is written, changed
//! or read would then be wherever that link leads. So a [`Place`] opens the folder
//! once, following no link that another user may have put there, unless it leads
//! to something of that same user, and everything is done through this
//! descriptor. What takes the place of the folder afterwards makes no difference.
//!
//! A hard link leads elsewhere too, without being a link one could refuse to
//! follow. Linux lets users make one only to files that are their own or that
//! they may read and write anyway (`fs.protected_hardlinks`). Where that is
//! switched off, a file with several names is neither changed nor read in a
//! folder where somebody else could have put one of them.

use std::path::{Path, PathBuf};

use super::protocol::{WireError, WireName};

pub(super) use imp::Trust;

/// An entry (which need not exist) of a folder that is held open.
pub(super) struct Place {
    /// The path lcmd named.
    shown: PathBuf,
    /// The path that leads to it through the open folder.
    path: PathBuf,
    /// The open folder as a path, and the path lcmd knows it by.
    base: Option<(PathBuf, PathBuf)>,
    /// Kept open for `path`.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    folder: Option<imp::Folder>,
}

impl Place {
    /// The path to work with. The entry itself may be a link.
    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn shown(&self) -> &Path {
        &self.shown
    }

    /// `error` about [`Self::path`] as one about the path lcmd named.
    pub(super) fn named(&self, error: WireError) -> WireError {
        let Some((used, shown)) = &self.base else {
            return error;
        };
        let used_text = format!("{}/", used.display());
        let shown_text = format!("{}/", shown.display()).replace("//", "/");
        let text = |text: String| {
            if Path::new(&text) == used {
                return shown.display().to_string();
            }
            text.replace(&used_text, &shown_text)
        };
        let name = |name: WireName| match name.to_path() {
            Some(path) => match path.strip_prefix(used) {
                Ok(rest) => WireName::from(shown.join(rest).as_path()),
                Err(_) => name,
            },
            None => name,
        };
        match error {
            WireError::NotFound(location) => WireError::NotFound(text(location)),
            WireError::PermissionDenied(location) => WireError::PermissionDenied(text(location)),
            WireError::Io { location, error } => WireError::Io {
                location: text(location),
                error,
            },
            WireError::Other(message) => WireError::Other(text(message)),
            WireError::ReadOnlyFolders { location, folder } => WireError::ReadOnlyFolders {
                location: name(location),
                folder: name(folder),
            },
            WireError::Mounted(folder) => WireError::Mounted(name(folder)),
            other => other,
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::cell::{Cell, RefCell};
    use std::ffi::{OsStr, OsString};
    use std::fs::{File, Metadata};
    use std::io;
    use std::os::fd::{AsRawFd as _, BorrowedFd, OwnedFd};
    use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
    use std::os::unix::fs::MetadataExt as _;
    use std::path::{Component, Path, PathBuf};
    use std::rc::Rc;
    use std::time::SystemTime;

    use rustix::fs::{Mode, OFlags};
    use rustix::io::Errno;

    use super::{Place, WireError};
    use crate::jobs::PauseControl;
    use crate::perms::{self, AttributeFailure, AttributeStep, Guard, NativeChange, Recursion};
    use crate::{CancelToken, VfsError};

    pub(in super::super) type Folder = File;

    /// As many links as Linux follows in one path.
    const MAX_LINKS: u32 = 40;

    /// The users whose links are followed wherever they lead: root, the user the
    /// helper runs as and the one who started it.
    pub(in super::super) struct Trust {
        users: Vec<u32>,
        /// Whether Linux keeps users from making hard links to files that are
        /// closed to them; asked when it matters if `None`.
        protected_hard_links: Option<bool>,
    }

    /// Why a path could not be opened.
    enum Failure {
        Io(io::Error),
        /// The link at this path belongs to another user.
        Foreign(PathBuf),
        /// This may be another user's name for a file that is not theirs.
        ForeignName(PathBuf),
    }

    impl<E: Into<io::Error>> From<E> for Failure {
        fn from(error: E) -> Self {
            Self::Io(error.into())
        }
    }

    impl Failure {
        /// The failure of a request about `path`.
        fn about(self, path: &Path) -> WireError {
            match self {
                Self::Io(error) => WireError::new(&VfsError::from_io(&path.display(), error)),
                Self::Foreign(link) => WireError::ForeignLink(link.display().to_string()),
                Self::ForeignName(file) => WireError::ForeignHardLink(file.display().to_string()),
            }
        }

        /// The failure of one item of an attribute change.
        fn step(self) -> (AttributeStep, io::Error) {
            let named = |path: &Path| io::Error::other(path.display().to_string());
            match self {
                Self::Io(error) => (AttributeStep::Inspect, error),
                Self::Foreign(link) => (AttributeStep::ForeignLink, named(&link)),
                Self::ForeignName(file) => (AttributeStep::ForeignHardLink, named(&file)),
            }
        }
    }

    /// What a path is to lead to.
    #[derive(Clone, Copy, PartialEq)]
    enum Want {
        Folder {
            /// The folders that are missing are made.
            create: bool,
        },
        /// Anything; a link at the end is followed too.
        Entry,
    }

    struct Walk<'a> {
        trust: &'a Trust,
        links: Cell<u32>,
    }

    fn open_at(folder: &File, name: &OsStr, flags: OFlags) -> rustix::io::Result<File> {
        let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC | flags;
        rustix::fs::openat(folder, name, flags, Mode::empty()).map(File::from)
    }

    /// Opens `name`, which is to be walked into if it is a folder: only asking for
    /// a folder mounts what is mounted on demand there.
    fn open_step(folder: &File, name: &OsStr) -> rustix::io::Result<File> {
        match open_at(folder, name, OFlags::DIRECTORY) {
            Err(Errno::NOTDIR | Errno::LOOP) => open_at(folder, name, OFlags::empty()),
            opened => opened,
        }
    }

    fn root() -> io::Result<File> {
        let flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC;
        let root: OwnedFd = rustix::fs::open("/", flags, Mode::empty())?;
        Ok(File::from(root))
    }

    /// What is open as `file` as a path that leads to it wherever it is.
    fn descriptor_path(file: &File) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
    }

    /// Whether `path` ends in `/` or `/.`, which [`Path`] drops.
    fn names_folder(path: &Path) -> bool {
        let bytes = path.as_os_str().as_bytes();
        bytes.ends_with(b"/") || bytes.ends_with(b"/.")
    }

    impl Walk<'_> {
        /// Opens `path` as seen from `from`; `shown` is its path so far.
        fn enter(
            &self,
            from: File,
            path: &Path,
            shown: &mut PathBuf,
            want: Want,
        ) -> Result<File, Failure> {
            let mut folder = from;
            let mut components = path.components().peekable();
            while let Some(component) = components.next() {
                let name = match component {
                    Component::Normal(name) => name,
                    Component::RootDir => {
                        folder = root()?;
                        *shown = PathBuf::from("/");
                        continue;
                    }
                    Component::ParentDir => {
                        folder = open_at(&folder, "..".as_ref(), OFlags::DIRECTORY)?;
                        shown.pop();
                        continue;
                    }
                    Component::CurDir | Component::Prefix(_) => continue,
                };
                let is_entry = want == Want::Entry && components.peek().is_none();
                let opened = if is_entry {
                    open_at(&folder, name, OFlags::empty())
                } else {
                    open_step(&folder, name)
                };
                let found = match opened {
                    Err(Errno::NOENT) if want == (Want::Folder { create: true }) => {
                        match rustix::fs::mkdirat(&folder, name, Mode::from_raw_mode(0o777)) {
                            Ok(()) | Err(Errno::EXIST) => {}
                            Err(error) => return Err(error.into()),
                        }
                        open_step(&folder, name)?
                    }
                    found => found?,
                };
                shown.push(name);
                let metadata = found.metadata()?;
                folder = if metadata.is_symlink() {
                    // Nothing is made where a link leads before it is known whose
                    // that is.
                    let want = if is_entry {
                        Want::Entry
                    } else {
                        Want::Folder { create: false }
                    };
                    self.follow(folder, &found, &metadata, shown, want)?
                } else if metadata.is_dir() {
                    found
                } else if is_entry {
                    let owner = (metadata.uid(), metadata.nlink());
                    if self.trust.is_foreign_name(owner, || folder.metadata())? {
                        return Err(Failure::ForeignName(shown.clone()));
                    }
                    return Ok(found);
                } else {
                    return Err(Errno::NOTDIR.into());
                };
            }
            Ok(folder)
        }

        /// What the link `link` in `folder` leads to.
        fn follow(
            &self,
            folder: File,
            link: &File,
            metadata: &Metadata,
            shown: &mut PathBuf,
            want: Want,
        ) -> Result<File, Failure> {
            self.links.set(self.links.get() + 1);
            if self.links.get() > MAX_LINKS {
                return Err(Errno::LOOP.into());
            }
            // Whoever owns the folder can put any link there, also one of root's.
            let foreign = [folder.metadata()?.uid(), metadata.uid()]
                .into_iter()
                .find(|uid| !self.trust.users.contains(uid));
            let text = rustix::fs::readlinkat(link, "", Vec::new())?;
            let text = PathBuf::from(OsString::from_vec(text.into_bytes()));
            let place = shown.clone();
            shown.pop();
            let target = self.enter(folder, &text, shown, want)?;
            if let Some(user) = foreign
                && target.metadata()?.uid() != user
            {
                return Err(Failure::Foreign(place));
            }
            *shown = place;
            Ok(target)
        }
    }

    impl Trust {
        pub(in super::super) fn new() -> Self {
            // Set by pkexec: the user who authenticated.
            let started_by = std::env::var("PKEXEC_UID")
                .ok()
                .and_then(|uid| uid.parse::<u32>().ok());
            let mut trusted = vec![0, nix::unistd::geteuid().as_raw()];
            trusted.extend(started_by);
            Self {
                users: trusted,
                protected_hard_links: None,
            }
        }

        #[cfg(test)]
        pub(in super::super) fn nobody() -> Self {
            Self {
                users: Vec::new(),
                protected_hard_links: None,
            }
        }

        /// As if Linux let users make hard links to any file (or not).
        #[cfg(test)]
        pub(in super::super) fn with_protected_hard_links(mut self, protected: bool) -> Self {
            self.protected_hard_links = Some(protected);
            self
        }

        fn enter(&self, path: &Path, want: Want) -> Result<File, Failure> {
            let walk = Walk {
                trust: self,
                links: Cell::new(0),
            };
            walk.enter(root()?, path, &mut PathBuf::from("/"), want)
        }

        /// Whether a file of the user `uid` with `names` names may have got the
        /// one in `folder` from somebody who has no right to the file.
        fn is_foreign_name(
            &self,
            (uid, names): (u32, u64),
            folder: impl FnOnce() -> io::Result<Metadata>,
        ) -> io::Result<bool> {
            if names < 2 {
                return Ok(false);
            }
            let folder = folder()?;
            let could_be = if self.users.contains(&folder.uid()) {
                folder.mode() & 0o002 != 0
            } else {
                folder.uid() != uid
            };
            Ok(could_be
                && !self.protected_hard_links.unwrap_or_else(|| {
                    std::fs::read("/proc/sys/fs/protected_hardlinks")
                        .is_ok_and(|value| value.trim_ascii() == b"1")
                }))
        }

        /// Opens the folder of `path`; with `create`, those that are missing
        /// are made.
        pub(in super::super) fn place(
            &self,
            path: &Path,
            create: bool,
        ) -> Result<Place, WireError> {
            let Some(parent) = path.parent() else {
                // The root folder itself.
                return Ok(Place {
                    shown: path.to_owned(),
                    path: path.to_owned(),
                    base: None,
                    folder: None,
                });
            };
            let Some(name) = path.file_name() else {
                // It ends in `..`: the folder is not the one before that.
                return self.inside(path, create);
            };
            let folder = self
                .enter(parent, Want::Folder { create })
                .map_err(|failure| failure.about(path))?;
            let used = descriptor_path(&folder);
            Ok(Place {
                shown: path.to_owned(),
                path: used.join(name),
                base: Some((used, parent.to_owned())),
                folder: Some(folder),
            })
        }

        /// The folder `path` as its own `.`, which is no link.
        fn inside(&self, path: &Path, create: bool) -> Result<Place, WireError> {
            let folder = self
                .enter(path, Want::Folder { create })
                .map_err(|failure| failure.about(path))?;
            let used = descriptor_path(&folder).join(".");
            Ok(Place {
                shown: path.to_owned(),
                path: used.clone(),
                base: Some((used, path.to_owned())),
                folder: Some(folder),
            })
        }

        /// [`Self::place`] to look at the entry: as for Linux, a path that ends in
        /// a slash names a folder, also one that a link leads to.
        pub(in super::super) fn entry(&self, path: &Path) -> Result<Place, WireError> {
            if names_folder(path) {
                self.inside(path, false)
            } else {
                self.place(path, false)
            }
        }

        /// The folder `path` itself, to list it; a link at the end is followed by
        /// the same rule as those on the way.
        pub(in super::super) fn folder(&self, path: &Path) -> Result<Place, WireError> {
            self.whole(path, Want::Folder { create: false })
        }

        /// What `path` leads to, whatever it is, to ask about its file system.
        pub(in super::super) fn target(&self, path: &Path) -> Result<Place, WireError> {
            self.whole(path, Want::Entry)
        }

        fn whole(&self, path: &Path, want: Want) -> Result<Place, WireError> {
            let entry = self
                .enter(path, want)
                .map_err(|failure| failure.about(path))?;
            let used = descriptor_path(&entry);
            Ok(Place {
                shown: path.to_owned(),
                path: used.clone(),
                base: Some((used, path.to_owned())),
                folder: Some(entry),
            })
        }

        /// [`Self::place`] for a file that is written through a link: what the
        /// link leads to, unless another user could have put the link there.
        pub(in super::super) fn file(&self, path: &Path) -> Result<Place, WireError> {
            let mut path = path.to_owned();
            for _ in 0..=MAX_LINKS {
                let place = self.place(&path, false)?;
                let Ok(text) = std::fs::read_link(place.path()) else {
                    return Ok(place);
                };
                let owners = [
                    place.folder.as_ref().and_then(|at| at.metadata().ok()),
                    std::fs::symlink_metadata(place.path()).ok(),
                ];
                let trusted = |found: &Option<Metadata>| {
                    found
                        .as_ref()
                        .is_some_and(|found| self.users.contains(&found.uid()))
                };
                if !owners.iter().all(trusted) {
                    return Err(WireError::ForeignLink(path.display().to_string()));
                }
                path = path.parent().unwrap_or(Path::new("/")).join(text);
            }
            let error = VfsError::from_io(&path.display(), Errno::LOOP.into());
            Err(WireError::new(&error))
        }

        /// Opens the file `path` to read it. As for folders, a link that another
        /// user could have put there leads only to what is that user's.
        pub(in super::super) fn source(&self, path: &Path) -> Result<File, WireError> {
            let failed = |error| WireError::new(&VfsError::from_io(&path.display(), error));
            let want = if names_folder(path) {
                Want::Folder { create: false }
            } else {
                Want::Entry
            };
            let file = self
                .enter(path, want)
                .map_err(|failure| failure.about(path))?;
            // Known before it is opened for reading, which a pipe waits in.
            crate::vfs::refuse_endless(&file.metadata().map_err(failed)?).map_err(failed)?;
            File::open(descriptor_path(&file)).map_err(failed)
        }

        /// Sets the permission bits and the modification time (each when given)
        /// of the entry of `place` itself, which must not be a link.
        pub(in super::super) fn set_attributes(
            &self,
            place: &Place,
            mode: Option<u32>,
            modified: Option<SystemTime>,
        ) -> Result<(), WireError> {
            use std::os::unix::fs::OpenOptionsExt as _;
            let open = || -> io::Result<_> {
                let entry = std::fs::OpenOptions::new()
                    .read(true)
                    .custom_flags((OFlags::PATH | OFlags::NOFOLLOW).bits().cast_signed())
                    .open(place.path())?;
                let found = entry.metadata()?;
                Ok((entry, found))
            };
            let failed = |error| Failure::Io(error).about(&place.shown);
            let (entry, found) = open().map_err(failed)?;
            if found.is_symlink() {
                return Err(WireError::Unsupported);
            }
            if let Some(folder) = place.folder.as_ref().filter(|_| !found.is_dir())
                && self
                    .is_foreign_name((found.uid(), found.nlink()), || folder.metadata())
                    .map_err(failed)?
            {
                return Err(Failure::ForeignName(place.shown.clone()).about(&place.shown));
            }
            perms::set_open_entry(&entry, mode, modified).map_err(failed)
        }

        /// [`perms::apply_native`] by the rule of this module.
        pub(in super::super) fn change(
            &self,
            paths: &[PathBuf],
            change: &NativeChange<'_>,
            cancel: &CancelToken,
            progress: &mut dyn FnMut(&Path),
        ) -> Vec<AttributeFailure> {
            let pause = PauseControl::default();
            perms::apply_guarded(paths, change, cancel, &pause, progress, &Guarded::new(self))
        }

        /// [`perms::count_native`] by the rule of this module.
        pub(in super::super) fn count(
            &self,
            paths: &[PathBuf],
            recursion: Recursion,
            cancel: &CancelToken,
        ) -> Result<u64, VfsError> {
            perms::count_guarded(paths, recursion, cancel, &Guarded::new(self))
        }

        /// The places of `from` and `to`, with the same folder where it is one.
        pub(in super::super) fn places(
            &self,
            from: &Path,
            to: &Path,
        ) -> Result<(Place, Place), WireError> {
            let from = self.place(from, false)?;
            let mut to = self.place(to, false)?;
            let id = |place: &Place| {
                let found = place.folder.as_ref()?.metadata().ok()?;
                Some((found.dev(), found.ino()))
            };
            if id(&from).is_some()
                && id(&from) == id(&to)
                && let (Some(folder), Some(name)) = (from.path.parent(), to.shown.file_name())
            {
                to.path = folder.join(name);
                to.base = to
                    .shown
                    .parent()
                    .map(|shown| (folder.to_owned(), shown.to_owned()));
            }
            Ok((from, to))
        }
    }

    /// The rule for an attribute change, which walks into folders by itself.
    struct Guarded<'a> {
        trust: &'a Trust,
        /// The folder opened last: selected items are usually in the same one.
        last: RefCell<Option<(PathBuf, Rc<File>)>>,
    }

    impl<'a> Guarded<'a> {
        fn new(trust: &'a Trust) -> Self {
            Self {
                trust,
                last: RefCell::default(),
            }
        }
    }

    impl Guard for Guarded<'_> {
        fn start(&self, path: &Path) -> Result<(Rc<File>, OsString), (AttributeStep, io::Error)> {
            let (folder, name) = match (path.parent(), path.file_name()) {
                (Some(parent), Some(name)) => (parent, name),
                // `/`, or a path ending in `..`: the folder itself.
                _ => (path, ".".as_ref()),
            };
            let mut last = self.last.borrow_mut();
            if let Some((_, opened)) = last.as_ref().filter(|(path, _)| path == folder) {
                return Ok((Rc::clone(opened), name.to_owned()));
            }
            let opened = self
                .trust
                .enter(folder, Want::Folder { create: false })
                .map_err(Failure::step)?;
            let opened = Rc::new(opened);
            *last = Some((folder.to_owned(), Rc::clone(&opened)));
            Ok((opened, name.to_owned()))
        }

        fn refuses(&self, folder: BorrowedFd<'_>, uid: u32, names: u64) -> io::Result<bool> {
            self.trust.is_foreign_name((uid, names), || {
                File::from(folder.try_clone_to_owned()?).metadata()
            })
        }
    }
}

/// The helper runs on Linux only; elsewhere paths are used as they are.
#[cfg(not(target_os = "linux"))]
mod imp {
    use std::path::{Path, PathBuf};
    use std::time::SystemTime;

    use super::{Place, WireError};
    use crate::jobs::PauseControl;
    use crate::perms::{self, AttributeFailure, NativeChange, Recursion};
    use crate::vfs::Vfs as _;
    use crate::{CancelToken, LocalVfs, Location, VfsError};

    pub(in super::super) type Folder = ();

    pub(in super::super) struct Trust;

    #[allow(clippy::unused_self, clippy::unnecessary_wraps)]
    impl Trust {
        pub(in super::super) fn new() -> Self {
            Self
        }

        pub(in super::super) fn place(&self, path: &Path, _: bool) -> Result<Place, WireError> {
            Ok(Place {
                shown: path.to_owned(),
                path: path.to_owned(),
                base: None,
                folder: None,
            })
        }

        pub(in super::super) fn file(&self, path: &Path) -> Result<Place, WireError> {
            self.place(path, false)
        }

        pub(in super::super) fn source(&self, path: &Path) -> Result<std::fs::File, WireError> {
            let failed = |error| WireError::new(&VfsError::from_io(&path.display(), error));
            crate::vfs::refuse_endless(&std::fs::metadata(path).map_err(failed)?)
                .map_err(failed)?;
            std::fs::File::open(path).map_err(failed)
        }

        pub(in super::super) fn entry(&self, path: &Path) -> Result<Place, WireError> {
            self.place(path, false)
        }

        pub(in super::super) fn folder(&self, path: &Path) -> Result<Place, WireError> {
            self.place(path, false)
        }

        pub(in super::super) fn target(&self, path: &Path) -> Result<Place, WireError> {
            self.place(path, false)
        }

        pub(in super::super) fn set_attributes(
            &self,
            place: &Place,
            mode: Option<u32>,
            modified: Option<SystemTime>,
        ) -> Result<(), WireError> {
            LocalVfs
                .set_entry_attributes(&Location::Local(place.path.clone()), mode, modified)
                .map_err(|error| WireError::new(&error))
        }

        pub(in super::super) fn change(
            &self,
            paths: &[PathBuf],
            change: &NativeChange<'_>,
            cancel: &CancelToken,
            progress: &mut dyn FnMut(&Path),
        ) -> Vec<AttributeFailure> {
            perms::apply_native(paths, change, cancel, &PauseControl::default(), progress)
        }

        pub(in super::super) fn count(
            &self,
            paths: &[PathBuf],
            recursion: Recursion,
            cancel: &CancelToken,
        ) -> Result<u64, VfsError> {
            perms::count_native(paths, recursion, cancel)
        }

        pub(in super::super) fn places(
            &self,
            from: &Path,
            to: &Path,
        ) -> Result<(Place, Place), WireError> {
            Ok((self.place(from, false)?, self.place(to, false)?))
        }
    }
}

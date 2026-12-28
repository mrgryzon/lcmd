//! Reading and changing a folder's `descript.ion` through a [`Vfs`].

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

use crate::code_page::CodePage;
use crate::i18n::gettext;
use crate::jobs::FailureText;
use crate::vfs::{CancelToken, VfsCaps, WriteOpts};
use crate::{Location, Vfs, VfsError};

use super::FolderComments;
use super::descript::{self, DescriptIon, FILE_NAME, MAX_FILE_BYTES, NameError};

/// Why comments could not be read or changed.
#[derive(Debug, thiserror::Error)]
pub enum CommentError {
    #[error(transparent)]
    Vfs(#[from] VfsError),
    /// The location cannot hold comments: an archive, a virtual folder, a
    /// read-only file system.
    #[error("{}", gettext("Comments cannot be changed here"))]
    ReadOnly,
    /// The `descript.ion` file is bigger than [`MAX_FILE_BYTES`].
    #[error("{}", gettext("The descript.ion file is too large"))]
    TooLarge,
    /// A file name the format cannot hold.
    #[error("{}", gettext("This file name cannot be kept in a descript.ion file"))]
    Name,
}

impl From<&CommentError> for FailureText {
    fn from(error: &CommentError) -> Self {
        match error {
            CommentError::Vfs(error) => Self::of(error),
            error => error.to_string().into(),
        }
    }
}

impl From<NameError> for CommentError {
    fn from(_: NameError) -> Self {
        Self::Name
    }
}

/// One change: set (`Some`) or clear (`None`) the comment of a name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommentChange {
    pub name: OsString,
    pub comment: Option<String>,
}

impl CommentChange {
    pub fn set(name: impl Into<OsString>, comment: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            comment: Some(comment.into()),
        }
    }

    pub fn clear(name: impl Into<OsString>) -> Self {
        Self {
            name: name.into(),
            comment: None,
        }
    }
}

/// Where a comment goes when its file is copied, moved or renamed: the
/// comment of `from_name` in the folder `from_dir` goes to `to_name` in
/// `to_dir`; with `remove_source` (a move or rename) it leaves the source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommentMove {
    pub from_dir: Location,
    pub from_name: OsString,
    pub to_dir: Location,
    pub to_name: OsString,
    pub remove_source: bool,
    /// The target name held another file that was replaced: its comment goes
    /// when the source has none. False for a new file, a merged folder and a
    /// file that was skipped or renamed on a conflict.
    pub replaces: bool,
}

/// The folders whose `descript.ion` is being changed, one lock each: two
/// changes of the same folder (a dialog save and a copy job, two jobs) run
/// one after the other, so neither loses the other's update.
static FOLDER_LOCKS: Mutex<Vec<(Location, Arc<Mutex<()>>)>> = Mutex::new(Vec::new());

/// Runs `work` while holding the lock of `folder`.
fn with_folder_lock<T>(folder: &Location, work: impl FnOnce() -> T) -> T {
    let lock = {
        let mut table = FOLDER_LOCKS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((_, lock)) = table.iter().find(|(known, _)| known == folder) {
            Arc::clone(lock)
        } else {
            let lock = Arc::new(Mutex::new(()));
            table.push((folder.clone(), Arc::clone(&lock)));
            lock
        }
    };
    let result = {
        let _held = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        work()
    };
    // Forget folders nobody waits for: only the table and `lock` hold them.
    drop(lock);
    FOLDER_LOCKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .retain(|(_, lock)| Arc::strong_count(lock) > 1);
    result
}

/// The `descript.ion` files of folders on one file system.
pub struct DescriptStore<'a> {
    vfs: &'a dyn Vfs,
    legacy: CodePage,
    /// Called with the file after every write; by default it gives a local
    /// file the Hidden attribute on Windows, as Total Commander does.
    after_write: &'a dyn Fn(&Location),
}

impl<'a> DescriptStore<'a> {
    /// A store on `vfs`; `legacy` decodes files that are not UTF-8.
    #[must_use]
    pub fn new(vfs: &'a dyn Vfs, legacy: CodePage) -> Self {
        Self {
            vfs,
            legacy,
            after_write: &hide_on_windows,
        }
    }

    /// Calls `hook` with the file after each write instead of the default
    /// ([`hide_on_windows`]).
    #[must_use]
    pub fn after_write(mut self, hook: &'a dyn Fn(&Location)) -> Self {
        self.after_write = hook;
        self
    }

    /// Whether comments of `dir` can be written: a writable folder that is
    /// not inside an archive and not virtual.
    #[must_use]
    pub fn can_write(&self, dir: &Location) -> bool {
        if matches!(dir, Location::Archive { .. } | Location::Virtual { .. }) {
            return false;
        }
        let info = self.vfs.info(dir);
        info.caps.contains(VfsCaps::WRITE) && info.read_only.is_none()
    }

    /// The `descript.ion` of `dir`: `descript.ion` itself or the same name in
    /// other case; `None` when the folder has none.
    ///
    /// # Errors
    ///
    /// The folder cannot be read.
    pub fn locate(
        &self,
        dir: &Location,
        cancel: &CancelToken,
    ) -> Result<Option<Location>, CommentError> {
        self.locate_as(dir, false, cancel)
    }

    /// [`DescriptStore::locate`]; with `real_name` the file's name as the
    /// folder lists it even when a stat of `descript.ion` answers (a
    /// case-insensitive file system), so that a rewrite keeps that name.
    /// Reading needs no listing when the stat finds the file.
    fn locate_as(
        &self,
        dir: &Location,
        real_name: bool,
        cancel: &CancelToken,
    ) -> Result<Option<Location>, CommentError> {
        let plain = crate::checksum::child_location(dir, OsStr::new(FILE_NAME));
        let plain_exists = match &plain {
            Some(plain) => match self.vfs.stat(plain) {
                Ok(entry) => !entry.is_dir(),
                Err(missing) if missing.is_not_found() => false,
                Err(error) => return Err(error.into()),
            },
            None => false,
        };
        if plain_exists && !real_name {
            return Ok(plain);
        }
        // The name the folder lists: a case-insensitive file system answers a
        // stat for any case, but a write must keep the real name.
        let mut found: Option<(bool, Location)> = None;
        self.vfs.read_dir(dir, cancel, &mut |entries| {
            for entry in entries {
                if entry.is_dir() {
                    continue;
                }
                let Some(name) = entry.name.to_str() else {
                    continue;
                };
                if !descript::is_file_name(name) {
                    continue;
                }
                let exact = name == FILE_NAME;
                if found
                    .as_ref()
                    .is_none_or(|(was_exact, _)| exact && !was_exact)
                {
                    found = Some((exact, entry.location));
                }
            }
        })?;
        let found = found.map(|(_, location)| location);
        // A listing can miss a file replaced at that moment; the stat saw it.
        let found = found.or(plain.filter(|_| plain_exists));
        Ok(found)
    }

    /// The file at `file`, parsed.
    ///
    /// # Errors
    ///
    /// The file cannot be read, or is larger than [`MAX_FILE_BYTES`].
    pub fn read_file(
        &self,
        file: &Location,
        cancel: &CancelToken,
    ) -> Result<DescriptIon, CommentError> {
        let reader = self.vfs.open_read_with_cancel(file, cancel)?;
        let mut bytes = Vec::new();
        reader
            .take(MAX_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| VfsError::from_io(file, error))?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(CommentError::TooLarge);
        }
        Ok(DescriptIon::parse(&bytes, self.legacy))
    }

    /// The comments of `dir`: empty when it has no `descript.ion`.
    ///
    /// # Errors
    ///
    /// As [`DescriptStore::locate`] and [`DescriptStore::read_file`].
    pub fn read(
        &self,
        dir: &Location,
        cancel: &CancelToken,
    ) -> Result<FolderComments, CommentError> {
        match self.locate(dir, cancel)? {
            Some(file) => Ok(self.read_file(&file, cancel)?.to_folder_comments()),
            None => Ok(FolderComments::default()),
        }
    }

    /// Applies `changes` to the `descript.ion` of `dir` in one read, modify
    /// and write. Lines of other programs and comments of other names stay
    /// as they are; the file is written under a temporary name and renamed,
    /// created when it is missing and removed when nothing is left in it.
    ///
    /// Clearing a name the format cannot hold does nothing. Nothing is
    /// written when a change is an error.
    ///
    /// # Errors
    ///
    /// [`CommentError::ReadOnly`] where the folder cannot be written,
    /// [`CommentError::Name`] for a name to set that the format cannot hold,
    /// else the errors of reading and writing the file.
    pub fn update(
        &self,
        dir: &Location,
        changes: &[CommentChange],
        cancel: &CancelToken,
    ) -> Result<(), CommentError> {
        if changes.is_empty() {
            return Ok(());
        }
        if !self.can_write(dir) {
            return Err(CommentError::ReadOnly);
        }
        with_folder_lock(dir, || self.update_locked(dir, changes, cancel))
    }

    fn update_locked(
        &self,
        dir: &Location,
        changes: &[CommentChange],
        cancel: &CancelToken,
    ) -> Result<(), CommentError> {
        let existing = self.locate_as(dir, true, cancel)?;
        let mut document = match &existing {
            Some(file) => self.read_file(file, cancel)?,
            None => DescriptIon::default(),
        };
        let original = document.clone();
        // The files of the folder, read only when a name has an entry of
        // other case and it matters whether that is another file's entry.
        let mut siblings: Option<HashSet<String>> = None;
        for change in changes {
            let Some(name) = change.name.to_str() else {
                if change.comment.is_some() {
                    return Err(CommentError::Name);
                }
                continue;
            };
            if change.comment.is_none() && !descript::name_supported(name) {
                continue;
            }
            if document.needs_siblings(name) && siblings.is_none() {
                siblings = Some(self.file_names(dir, cancel));
            }
            let names = siblings.as_ref();
            document.set_among(name, change.comment.as_deref(), &|entry| {
                names.is_some_and(|names| names.contains(entry))
            })?;
        }
        if document == original {
            return Ok(());
        }
        self.write(dir, existing, &document)
    }

    /// The names of the entries of `dir`; empty when it cannot be listed.
    #[must_use]
    pub fn file_names(&self, dir: &Location, cancel: &CancelToken) -> HashSet<String> {
        let mut names = HashSet::new();
        let _ = self.vfs.read_dir(dir, cancel, &mut |entries| {
            names.extend(
                entries
                    .iter()
                    .filter_map(|entry| entry.name.to_str().map(str::to_owned)),
            );
        });
        names
    }

    fn write(
        &self,
        dir: &Location,
        existing: Option<Location>,
        document: &DescriptIon,
    ) -> Result<(), CommentError> {
        if document.is_empty() {
            if let Some(file) = existing {
                self.vfs.remove(&file, false)?;
            }
            return Ok(());
        }
        let target = match existing {
            Some(file) => file,
            None => crate::checksum::child_location(dir, OsStr::new(FILE_NAME))
                .ok_or(CommentError::ReadOnly)?,
        };
        let bytes = document.to_bytes();
        if self.vfs.info(dir).caps.contains(VfsCaps::ATOMIC_REPLACE) {
            self.write_bytes(&target, &bytes)?;
        } else {
            let temporary = self.temporary_sibling(dir)?;
            let result = self
                .write_bytes(&temporary, &bytes)
                .and_then(|()| self.replace(&temporary, &target));
            if let Err(error) = result {
                let _ = self.vfs.remove(&temporary, false);
                return Err(error);
            }
        }
        (self.after_write)(&target);
        Ok(())
    }

    fn write_bytes(&self, location: &Location, bytes: &[u8]) -> Result<(), CommentError> {
        let mut writer = self.vfs.open_write(location, WriteOpts)?;
        writer
            .write_all(bytes)
            .and_then(|()| writer.flush())
            .map_err(|error| VfsError::from_io(location, error))?;
        drop(writer);
        Ok(())
    }

    /// Renames `temporary` over `target`. File systems whose rename does not
    /// replace (`GVfs`) get the target removed first.
    fn replace(&self, temporary: &Location, target: &Location) -> Result<(), CommentError> {
        match self.vfs.rename(temporary, target) {
            Ok(()) => Ok(()),
            Err(first) => match self.vfs.stat(target) {
                Ok(_) => {
                    self.vfs.remove(target, false)?;
                    self.vfs.rename(temporary, target)?;
                    Ok(())
                }
                Err(_) => Err(first.into()),
            },
        }
    }

    fn temporary_sibling(&self, dir: &Location) -> Result<Location, CommentError> {
        for index in 0..100_u32 {
            let name = format!(".{FILE_NAME}.lcmd-part-{}-{index}", std::process::id());
            let location = crate::checksum::child_location(dir, OsStr::new(&name))
                .ok_or(CommentError::ReadOnly)?;
            match self.vfs.stat(&location) {
                Err(missing) if missing.is_not_found() => return Ok(location),
                Ok(_) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Err(VfsError::already_exists(&dir).into())
    }
}

/// Moves or copies comments between names and folders: one read-modify-write
/// per folder involved, however many names. A name without a comment moves
/// nothing; a name the format cannot hold is skipped.
///
/// Returns the first error after trying every folder.
///
/// # Errors
///
/// As [`DescriptStore::update`] for the first folder that failed.
pub fn transfer(
    store: &DescriptStore<'_>,
    moves: &[CommentMove],
    cancel: &CancelToken,
) -> Result<(), CommentError> {
    transfer_between(store, store, moves, cancel)
}

fn push(list: &mut Vec<(Location, Vec<CommentChange>)>, dir: &Location, change: CommentChange) {
    match list.iter_mut().find(|(known, _)| known == dir) {
        Some((_, changes)) => changes.push(change),
        None => list.push((dir.clone(), vec![change])),
    }
}

/// [`transfer`] for folders on two file systems: comments are read and
/// removed through `from`, written through `to` (a copy from a local folder
/// to a network place).
///
/// # Errors
///
/// As [`transfer`].
pub fn transfer_between(
    from: &DescriptStore<'_>,
    to: &DescriptStore<'_>,
    moves: &[CommentMove],
    cancel: &CancelToken,
) -> Result<(), CommentError> {
    let mut sources: HashMap<Location, FolderComments> = HashMap::new();
    for item in moves {
        if !sources.contains_key(&item.from_dir) {
            let comments = from.read(&item.from_dir, cancel).unwrap_or_default();
            sources.insert(item.from_dir.clone(), comments);
        }
    }
    // Clears of names that move away are of the source folders, those of
    // replaced files of the destination folders.
    let mut clears: Vec<(Location, Vec<CommentChange>)> = Vec::new();
    let mut replaced: Vec<(Location, Vec<CommentChange>)> = Vec::new();
    let mut sets: Vec<(Location, Vec<CommentChange>)> = Vec::new();
    for item in moves {
        if item.from_dir == item.to_dir && item.from_name == item.to_name {
            continue;
        }
        let comment = sources
            .get(&item.from_dir)
            .and_then(|comments| comments.get_os(&item.from_name))
            .map(str::to_owned);
        let target_ok = item.to_name.to_str().is_some_and(descript::name_supported);
        match comment {
            Some(comment) => {
                if item.remove_source {
                    push(
                        &mut clears,
                        &item.from_dir,
                        CommentChange::clear(&item.from_name),
                    );
                }
                if target_ok {
                    push(
                        &mut sets,
                        &item.to_dir,
                        CommentChange::set(&item.to_name, comment),
                    );
                }
            }
            None if item.replaces && target_ok => {
                push(
                    &mut replaced,
                    &item.to_dir,
                    CommentChange::clear(&item.to_name),
                );
            }
            None => {}
        }
    }
    let mut first_error = None;
    let mut note = |result: Result<(), CommentError>| {
        if let Err(error) = result
            && first_error.is_none()
        {
            first_error = Some(error);
        }
    };
    // Clears come first, so a name that is both cleared and set (a rename
    // over a name that moves away) ends up with its new comment. A folder in
    // two lists is one file system: one write, through `to`.
    for (dir, changes) in &mut replaced {
        if let Some(at) = clears.iter().position(|(known, _)| known == dir) {
            changes.splice(0..0, clears.remove(at).1);
        }
    }
    let from_clears = clears
        .into_iter()
        .map(|(dir, changes)| (from, dir, changes));
    let to_clears = replaced
        .into_iter()
        .map(|(dir, changes)| (to, dir, changes));
    for (store, dir, mut changes) in from_clears.chain(to_clears) {
        if let Some(at) = sets.iter().position(|(known, _)| *known == dir) {
            changes.extend(sets.remove(at).1);
            note(to.update(&dir, &changes, cancel));
        } else {
            note(store.update(&dir, &changes, cancel));
        }
    }
    for (dir, changes) in sets {
        note(to.update(&dir, &changes, cancel));
    }
    first_error.map_or(Ok(()), Err)
}

/// Gives a local `descript.ion` the Hidden attribute on Windows, keeping its
/// other attributes, as Total Commander does. Does nothing elsewhere; a
/// failure is ignored (the comments work either way).
#[cfg_attr(not(windows), allow(clippy::missing_const_for_fn))]
pub fn hide_on_windows(location: &Location) {
    #[cfg(windows)]
    if let Location::Local(path) = location {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
        if let Ok(metadata) = std::fs::metadata(path) {
            let attributes = metadata.file_attributes();
            if attributes & FILE_ATTRIBUTE_HIDDEN == 0 {
                let _ = crate::platform::set_windows_attributes(
                    path,
                    attributes | FILE_ATTRIBUTE_HIDDEN,
                );
            }
        }
    }
    #[cfg(not(windows))]
    let _ = location;
}

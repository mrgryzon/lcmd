//! Archives written anew as a whole: the types of plugins that can write
//! (`archive.write` in `docs/PLUGIN_PROTOCOL.md`).
//!
//! A format opts in with [`ArchiveFormat::rewriter`]. [`ArchiveVfs::rewrite`]
//! changes an archive with a batch of [`Changes`], [`ArchiveVfs::create`] makes
//! a new one; the changes of single members through [`crate::vfs::Vfs`] are
//! batches of one. What the format writes is not trusted:
//!
//! - It gets the path of a new file in a private folder next to the archive
//!   (on the same volume), never the right to replace the archive.
//! - The file is then listed like any archive (names, ratios, caps) and
//!   compared with what was asked for ([`Plan::compare`]): members to add are
//!   there with their sizes, members that went are not, all others are as
//!   before, and what had to be encrypted is.
//! - Only then the file replaces the archive, in one step, unless another
//!   program changed that meanwhile. Whatever fails before that leaves the
//!   archive as it was, and the folder is removed.
//!
//! Changes to one archive wait for each other with the lock of
//! [`super::writable`]. The lock belongs to the file, and each change makes a
//! new one: who waited looks again which file has the name.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Seek as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, TryLockError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub use lcmd_plugin_host::protocol::archive_write::{Ability, Levels, Writing};
use lcmd_plugin_host::protocol::archive_write::{Addition, Change, Renaming, Target};
use lcmd_vfs::denial::{self as policy};

use super::index::{Index, IndexBuilder, Node, location_path, lookup_path};
use super::writable::{file_key, file_state};
use super::{
    ArchiveFormat, ArchiveInput, ArchiveVfs, CACHE_SIZE, Cached, cancellation_error, container_name,
};
use crate::i18n::{Fill as _, gettext};
use crate::vfs::info::FsKind;
use crate::vfs::{CancelToken, Vfs as _};
use crate::{Location, Password, PasswordError, VfsError};

/// How often a change looks whether the one before it is done.
const LOCK_POLL: Duration = Duration::from_millis(20);

/// What to change. Paths are inside the archive.
#[derive(Clone, Debug, Default)]
pub struct Changes {
    /// Files, links, and folders with everything in them.
    pub delete: Vec<PathBuf>,
    /// Old and new path; the new one must be free.
    pub rename: Vec<(PathBuf, PathBuf)>,
    /// Folders that exist are left as they are.
    pub add: Vec<NewMember>,
}

/// A member to add.
#[derive(Clone, Debug)]
pub struct NewMember {
    pub path: PathBuf,
    pub data: NewData,
    pub modified: Option<SystemTime>,
    pub mode: Option<u32>,
    /// Replace a file or link of this name; without it that is an error.
    pub replace: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NewData {
    Folder,
    /// The target.
    Link(String),
    File {
        source: PathBuf,
        size: u64,
    },
}

/// How a new archive is written.
#[derive(Clone, Debug, Default)]
pub struct CreateOptions {
    pub level: Option<u32>,
    /// Encrypt with it.
    pub password: Option<Password>,
}

/// What a format writes at once.
pub struct RewriteJob<'a> {
    /// The name of the archive.
    pub name: &'a str,
    /// The archive to change; `None`: a new one.
    pub original: Option<&'a Path>,
    /// The file to make.
    pub output: &'a Path,
    pub changes: &'a [Change],
    /// The bytes to add.
    pub size: u64,
    pub level: Option<u32>,
    /// Whether what is added must be encrypted.
    pub encrypt: bool,
    pub password: Option<&'a Password>,
    pub cancel: &'a CancelToken,
    /// Gets how many of `size` bytes are done.
    pub progress: &'a dyn Fn(u64),
}

/// A format whose archives are written anew to change them.
pub trait ArchiveRewriter: Send + Sync {
    fn writing(&self) -> &Writing;

    /// Writes [`RewriteJob::output`]. When it returns, nothing writes to that any
    /// more. A missing or wrong password is a [`NeedsPassword`].
    fn rewrite(&self, job: &RewriteJob<'_>) -> io::Result<()>;

    /// The free bytes of the volume that holds a folder, when known.
    fn free_space(&self, folder: &Path) -> Option<u64> {
        let _ = folder;
        None
    }
}

/// A change could not be made for want of a password, or of the right one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("a password is needed")]
pub struct NeedsPassword {
    /// The format had one.
    pub wrong: bool,
}

impl NeedsPassword {
    pub fn of(error: &io::Error) -> Option<Self> {
        error.get_ref()?.downcast_ref().copied()
    }
}

/// A path as archives and plugins write it; `None` when it is not Unicode.
fn slashed(path: &Path) -> Option<String> {
    let parts: Option<Vec<&str>> = path
        .components()
        .map(|component| component.as_os_str().to_str())
        .collect();
    parts.map(|parts| parts.join("/"))
}

fn seconds(time: SystemTime) -> f64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => after.as_secs_f64(),
        Err(before) => -before.duration().as_secs_f64(),
    }
}

/// What a member is, for the comparison.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Expected {
    Folder,
    Link,
    File(u64),
}

impl Expected {
    fn of(node: &Node) -> Self {
        if node.member.is_dir {
            Self::Folder
        } else if node.member.link_target.is_some() {
            Self::Link
        } else {
            Self::File(node.member.size)
        }
    }
}

/// The changes, checked against the archive.
#[derive(Debug, Default)]
struct Plan {
    changes: Vec<Change>,
    /// The files with the data of these changes, whose `path` is not set yet.
    sources: Vec<(usize, PathBuf)>,
    size: u64,
    /// Old paths whose members go: deleted, renamed or replaced.
    gone: HashSet<PathBuf>,
    /// What is there afterwards besides the members that stay; `true`: added.
    new: HashMap<PathBuf, (Expected, bool)>,
}

/// Why a batch cannot be made.
fn refused(container: &Location, path: &Path, kind: io::ErrorKind) -> VfsError {
    let location = super::member_location(container, path);
    VfsError::from_io(&location, kind.into())
}

impl Plan {
    fn new(
        container: &Location,
        index: Option<&Index>,
        changes: &Changes,
        writing: &Writing,
    ) -> Result<Self, VfsError> {
        let needed = [
            (Ability::Delete, !changes.delete.is_empty()),
            (Ability::Rename, !changes.rename.is_empty()),
            (Ability::Add, !changes.add.is_empty() && index.is_some()),
            (Ability::Create, index.is_none()),
        ];
        if needed
            .iter()
            .any(|(ability, needed)| *needed && !writing.can(*ability))
        {
            return Err(VfsError::Unsupported);
        }
        let mut plan = Self::default();
        if let Some(index) = index {
            for path in &changes.delete {
                plan.delete(container, index, path)?;
            }
            for (from, to) in &changes.rename {
                plan.rename(container, index, from, to)?;
            }
        }
        for member in &changes.add {
            plan.add(container, index, member, writing)?;
        }
        Ok(plan)
    }

    /// The member at `path` as the format is told about it.
    fn target(container: &Location, path: &Path, node: &Node) -> Result<Target, VfsError> {
        let id = node
            .member
            .raw_name
            .as_deref()
            .and_then(|id| std::str::from_utf8(id).ok())
            .map(str::to_owned);
        // Shown under another name: only an id says which one is meant.
        let name = match slashed(path) {
            Some(name) if id.is_some() || node.member.stored_name.is_none() => name,
            None if id.is_some() => path.to_string_lossy().into_owned(),
            _ => {
                let location = super::member_location(container, path);
                return Err(VfsError::from_io(
                    &location,
                    io::Error::other(gettext(
                        // Translators: why a member of an archive cannot be deleted or renamed.
                        "the archive stores it under another name than the one shown",
                    )),
                ));
            }
        };
        Ok(Target {
            name,
            id,
            folder: node.member.is_dir,
        })
    }

    /// `path` and everything in it, folders before their contents; without the
    /// folders only the names of others imply.
    fn tree<'a>(index: &'a Index, path: &Path) -> Vec<(PathBuf, &'a Node)> {
        let mut all = Vec::new();
        let mut pending = vec![path.to_path_buf()];
        while let Some(path) = pending.pop() {
            if let Some(node) = index.nodes.get(&path) {
                pending.extend(node.children.iter().rev().cloned());
                if node.explicit {
                    all.push((path, node));
                }
            }
        }
        all
    }

    fn delete(&mut self, container: &Location, index: &Index, path: &Path) -> Result<(), VfsError> {
        if path.as_os_str().is_empty() || !index.nodes.contains_key(path) {
            return Err(refused(container, path, io::ErrorKind::NotFound));
        }
        for (path, node) in Self::tree(index, path).into_iter().rev() {
            if self.gone.contains(&path) {
                continue;
            }
            self.changes
                .push(Change::Delete(Self::target(container, &path, node)?));
            self.gone.insert(path);
        }
        // Also those only implied: their names are free now.
        self.gone.insert(path.to_path_buf());
        Ok(())
    }

    /// What is at `path` after the changes so far; `Some(None)`: a folder that
    /// names imply.
    fn at(&self, index: Option<&Index>, path: &Path) -> Option<Expected> {
        if let Some((new, _)) = self.new.get(path) {
            return Some(new.clone());
        }
        let node = index?.nodes.get(path)?;
        let goes = path
            .ancestors()
            .any(|folder| !folder.as_os_str().is_empty() && self.gone.contains(folder));
        (!goes).then(|| Expected::of(node))
    }

    fn rename(
        &mut self,
        container: &Location,
        index: &Index,
        from: &Path,
        to: &Path,
    ) -> Result<(), VfsError> {
        let refuse = |path: &Path, kind| Err(refused(container, path, kind));
        if from.as_os_str().is_empty() || self.at(Some(index), from).is_none() {
            return refuse(from, io::ErrorKind::NotFound);
        }
        if to.starts_with(from) || slashed(to).is_none() {
            return refuse(to, io::ErrorKind::InvalidInput);
        }
        if self.at(Some(index), to).is_some() {
            return refuse(to, io::ErrorKind::AlreadyExists);
        }
        let parent = to.parent().unwrap_or(Path::new(""));
        if !parent.as_os_str().is_empty() && self.at(Some(index), parent) != Some(Expected::Folder)
        {
            return refuse(parent, io::ErrorKind::NotFound);
        }
        for (path, node) in Self::tree(index, from) {
            let inside = path.strip_prefix(from).unwrap_or(Path::new(""));
            let new = if inside.as_os_str().is_empty() {
                to.to_path_buf()
            } else {
                to.join(inside)
            };
            let Some(name) = slashed(&new) else {
                return refuse(&path, io::ErrorKind::InvalidInput);
            };
            self.changes.push(Change::Rename(Renaming {
                target: Self::target(container, &path, node)?,
                to: name,
            }));
            self.new.insert(new, (Expected::of(node), false));
            self.gone.insert(path);
        }
        self.gone.insert(from.to_path_buf());
        Ok(())
    }

    fn add(
        &mut self,
        container: &Location,
        index: Option<&Index>,
        member: &NewMember,
        writing: &Writing,
    ) -> Result<(), VfsError> {
        let refuse = |path: &Path, kind| Err(refused(container, path, kind));
        let location = super::member_location(container, &member.path);
        let path = location_path(&member.path, &location)?;
        let Some(name) = slashed(&path).filter(|name| !name.is_empty()) else {
            return refuse(&path, io::ErrorKind::InvalidInput);
        };
        for folder in path.ancestors().skip(1) {
            if folder.as_os_str().is_empty() {
                break;
            }
            if self
                .at(index, folder)
                .is_some_and(|found| found != Expected::Folder)
            {
                return refuse(folder, io::ErrorKind::NotADirectory);
            }
        }
        let old = self.at(index, &path);
        let expected = match &member.data {
            NewData::Folder => Expected::Folder,
            NewData::Link(_) if !writing.can(Ability::Links) => return Err(VfsError::Unsupported),
            NewData::Link(_) => Expected::Link,
            NewData::File { size, .. } => Expected::File(*size),
        };
        match &old {
            Some(Expected::Folder) if expected == Expected::Folder => return Ok(()),
            Some(Expected::Folder) => return refuse(&path, io::ErrorKind::IsADirectory),
            Some(_) if !member.replace || expected == Expected::Folder => {
                return refuse(&path, io::ErrorKind::AlreadyExists);
            }
            _ => {}
        }
        if self.new.contains_key(&path) {
            // Twice in one batch.
            return refuse(&path, io::ErrorKind::AlreadyExists);
        }
        let replaced = match index.and_then(|index| index.nodes.get(&path)) {
            Some(node) if old.is_some() => Some(Self::target(container, &path, node)?),
            _ => None,
        };
        let (size, link) = match &member.data {
            NewData::Folder => (None, None),
            NewData::Link(target) => (None, Some(target.clone())),
            NewData::File { source, size } => {
                self.sources.push((self.changes.len(), source.clone()));
                self.size = self.size.saturating_add(*size);
                (Some(*size), None)
            }
        };
        self.changes.push(Change::Add(Addition {
            name,
            folder: expected == Expected::Folder,
            link,
            path: None,
            size,
            modified: member.modified.map(seconds),
            mode: member.mode.map(|mode| mode & 0o7777),
            replace: replaced.is_some(),
            id: replaced.and_then(|target| target.id),
        }));
        if old.is_some() {
            self.gone.insert(path.clone());
        }
        self.new.insert(path, (expected, true));
        Ok(())
    }

    /// Why `new` is not the archive `old` with these changes.
    fn compare(&self, old: Option<&Index>, new: &Index, encrypt: bool) -> Result<(), String> {
        // Members shown under another name than theirs get it again only while
        // nothing else changes: they are counted.
        let stored: HashMap<&str, &Node> = new
            .nodes
            .values()
            .filter_map(|node| Some((node.member.stored_name.as_deref()?, node)))
            .collect();
        for (path, (expected, added)) in &self.new {
            let shown = path.to_string_lossy();
            let node = new.nodes.get(path).or_else(|| {
                let name = slashed(path)?;
                stored.get(name.as_str()).copied()
            });
            if node.map(Expected::of).as_ref() != Some(expected) {
                // Translators: {name} is a file or folder. Follows "Plugin “…”: ".
                return Err(
                    gettext("“{name}” is missing or incomplete in the new archive")
                        .fill(&[("name", &shown)]),
                );
            }
            if encrypt
                && *added
                && matches!(expected, Expected::File(size) if *size > 0)
                && !new.needs_password
                && node.is_none_or(|node| node.member.encrypted != Some(true))
            {
                // Translators: {name} is a file. Follows "Plugin “…”: ".
                return Err(gettext("“{name}” is not encrypted in the new archive")
                    .fill(&[("name", &shown)]));
            }
        }
        let files = |index: &Index| {
            index
                .nodes
                .values()
                .filter(|node| !node.member.is_dir)
                .count()
        };
        let mut expected = self
            .new
            .values()
            .filter(|(kind, _)| *kind != Expected::Folder)
            .count();
        if let Some(old) = old {
            for (path, node) in &old.nodes {
                let stays = !self.gone.contains(path);
                if stays && !node.member.is_dir {
                    expected += 1;
                }
                if !stays || !node.explicit || node.member.stored_name.is_some() {
                    continue;
                }
                let same = new.nodes.get(path).is_some_and(|found| {
                    Expected::of(found) == Expected::of(node)
                        && found.member.link_target == node.member.link_target
                        && match (found.member.crc32, node.member.crc32) {
                            (Some(new), Some(old)) => new == old,
                            _ => true,
                        }
                });
                if !same {
                    // Translators: {name} is a file or folder. Follows "Plugin “…”: ".
                    return Err(gettext("“{name}” is missing or changed in the new archive")
                        .fill(&[("name", &path.to_string_lossy())]));
                }
            }
            let free = old
                .nodes
                .values()
                .all(|node| node.member.stored_name.is_none());
            if let Some(path) = self.gone.iter().filter(|_| free).find(|path| {
                new.nodes.contains_key(*path) && !self.new.keys().any(|new| new.starts_with(path))
            }) {
                // Translators: {name} is a file or folder. Follows "Plugin “…”: ".
                return Err(gettext("“{name}” is still in the new archive")
                    .fill(&[("name", &path.to_string_lossy())]));
            }
        }
        if files(new) != expected {
            // Translators: Follows "Plugin “…”: ".
            return Err(gettext("the new archive has too many or too few files"));
        }
        Ok(())
    }
}

/// `path` for a program that takes only Unicode: itself, or a link to it.
struct UnicodePaths {
    links: Option<lcmd_vfs::temp::SharedDir>,
}

impl UnicodePaths {
    /// `name`: what the link is called.
    fn of(&mut self, path: &Path, name: &str) -> io::Result<PathBuf> {
        if path.to_str().is_some() {
            return Ok(path.to_path_buf());
        }
        #[cfg(unix)]
        {
            let links = match &mut self.links {
                Some(links) => links,
                none => none.insert(lcmd_vfs::temp::shared_dir("lcmd-links-")?),
            };
            let link = links.path().join(name);
            std::os::unix::fs::symlink(path, &link)?;
            if link.to_str().is_some() {
                return Ok(link);
            }
        }
        let _ = (name, &self.links);
        Err(io::ErrorKind::InvalidFilename.into())
    }
}

/// How a batch is written.
struct Written<'a> {
    format: &'a Arc<dyn ArchiveFormat>,
    rewriter: &'a dyn ArchiveRewriter,
    container: &'a Location,
    /// The real path of the archive.
    target: &'a Path,
    old: Option<&'a Index>,
    level: Option<u32>,
    encrypt: bool,
    password: Option<&'a Password>,
}

impl ArchiveVfs {
    /// What the format of `container` can write when it is one that writes
    /// archives anew. Reads the archive when it is not indexed yet.
    ///
    /// # Errors
    ///
    /// The archive cannot be listed.
    pub fn writing(
        &self,
        container: &Location,
        cancel: &CancelToken,
    ) -> Result<Option<Writing>, VfsError> {
        let index = self.index(container, cancel)?;
        Ok(index
            .format
            .rewriter()
            .map(|rewriter| rewriter.writing().clone()))
    }

    /// The formats that can make new archives in this way.
    pub fn creators(&self) -> impl Iterator<Item = (&Arc<dyn ArchiveFormat>, &Writing)> {
        self.formats.iter().filter_map(|format| {
            let writing = format.rewriter()?.writing();
            writing.can(Ability::Create).then_some((format, writing))
        })
    }

    /// The members of `container` with their paths, size and time, and whether
    /// each is a folder; for asking about conflicts before [`ArchiveVfs::rewrite`].
    ///
    /// # Errors
    ///
    /// The archive cannot be listed.
    pub fn members(
        &self,
        container: &Location,
        cancel: &CancelToken,
    ) -> Result<Vec<(PathBuf, super::Member)>, VfsError> {
        let index = self.index(container, cancel)?;
        Ok(index
            .nodes
            .iter()
            .filter(|(path, _)| !path.as_os_str().is_empty())
            .map(|(path, node)| (path.clone(), node.member.clone()))
            .collect())
    }

    /// Changes the archive `container`, of a format with a [`ArchiveRewriter`].
    /// All of `changes` are made, or none. `progress` gets the bytes added.
    ///
    /// # Errors
    ///
    /// The archive cannot be changed, a member is missing or in the way, the format
    /// failed, or what it wrote is wrong. [`VfsError::Password`]: ask and try again.
    pub fn rewrite(
        &self,
        container: &Location,
        changes: &Changes,
        cancel: &CancelToken,
        progress: &dyn Fn(u64),
    ) -> Result<(), VfsError> {
        let index = self.index(container, cancel)?;
        let format = index.format.clone();
        let rewriter = format.rewriter().ok_or(VfsError::Unsupported)?;
        if let Err(reason) =
            self.write_status(container, format.as_ref(), Some(&index), Path::new(""))
        {
            let info = self.info(&super::member_location(container, Path::new("")));
            return Err(VfsError::Denied(policy::read_only(reason, &info)));
        }
        drop(index);
        let Location::Local(shown) = container else {
            return Err(VfsError::Unsupported);
        };
        let failed = |error| VfsError::from_io(container, error);
        // A link to the archive stays one. Others keep their path: on Windows the
        // other form is not for every program.
        let target = if fs::symlink_metadata(shown).is_ok_and(|found| found.is_symlink()) {
            fs::canonicalize(shown)
        } else {
            std::path::absolute(shown)
        }
        .map_err(failed)?;
        loop {
            let key = file_key(&target, &fs::metadata(&target).map_err(failed)?);
            #[allow(clippy::clone_on_copy)] // a path on Windows
            let state = file_state(key.clone())?;
            let mut slot = loop {
                match state.lock.try_lock() {
                    Ok(slot) => break slot,
                    Err(TryLockError::WouldBlock) => std::thread::sleep(LOCK_POLL),
                    Err(TryLockError::Poisoned(_)) => {
                        return Err(VfsError::LockPoisoned("archive write lock"));
                    }
                }
                if cancel.is_cancelled() {
                    return Err(VfsError::Cancelled);
                }
            };
            if file_key(&target, &fs::metadata(&target).map_err(failed)?) != key {
                // Replaced by the change before this one.
                continue;
            }
            *slot = None;
            let before = self.fingerprint(container)?;
            let index = self.index(container, cancel)?;
            let plan = Plan::new(container, Some(&index), changes, rewriter.writing())?;
            if plan.changes.is_empty() {
                return Ok(());
            }
            let encrypted = index.needs_password
                || index
                    .nodes
                    .values()
                    .any(|node| node.member.encrypted == Some(true));
            let adds = !changes.add.is_empty();
            if encrypted && adds && !rewriter.writing().encrypts {
                return Err(failed(io::Error::other(format.blamed(gettext(
                    // Translators: Follows "Plugin “…”: ".
                    "the archive is encrypted, and files cannot be encrypted for it",
                )))));
            }
            let password = self.password_for(container);
            if encrypted && adds {
                let Some(password) = &password else {
                    return Err(VfsError::Password(PasswordError::required(container)));
                };
                // Never two passwords in one archive.
                self.check_password(container, password, cancel)?;
            }
            let written = Written {
                format: &format,
                rewriter,
                container,
                target: &target,
                old: Some(&index),
                level: None,
                encrypt: encrypted && adds,
                password: password.as_ref(),
            };
            let unchanged = || {
                if self.fingerprint(container)? == before {
                    return Ok(());
                }
                Err(failed(io::Error::other(gettext(
                    // Translators: why a change of an archive was not made.
                    "the archive was changed by another program meanwhile; nothing was done",
                ))))
            };
            let new = self.write(&written, &plan, cancel, progress, &unchanged)?;
            state.generation.fetch_add(1, Ordering::AcqRel);
            self.replaced(container, new, password);
            return Ok(());
        }
    }

    /// Makes the archive `output` of the format `kind` with `add` (folders before
    /// what is in them). It must not exist yet.
    ///
    /// # Errors
    ///
    /// As for [`ArchiveVfs::rewrite`].
    pub fn create(
        &self,
        kind: &FsKind,
        output: &Path,
        add: Vec<NewMember>,
        options: &CreateOptions,
        cancel: &CancelToken,
        progress: &dyn Fn(u64),
    ) -> Result<(), VfsError> {
        let format = self
            .formats
            .iter()
            .find(|format| format.kind() == *kind)
            .ok_or(VfsError::Unsupported)?;
        let rewriter = format.rewriter().ok_or(VfsError::Unsupported)?;
        let writing = rewriter.writing();
        if options.password.is_some() && !writing.encrypts {
            return Err(VfsError::Unsupported);
        }
        let container = Location::local(output);
        if fs::symlink_metadata(output).is_ok() {
            return Err(VfsError::from_io(
                &container,
                io::ErrorKind::AlreadyExists.into(),
            ));
        }
        let changes = Changes {
            add,
            ..Changes::default()
        };
        let plan = Plan::new(&container, None, &changes, writing)?;
        let written = Written {
            format,
            rewriter,
            container: &container,
            target: output,
            old: None,
            level: options.level.and_then(|level| {
                let levels = writing.levels?;
                Some(level.clamp(levels.min, levels.max))
            }),
            encrypt: options.password.is_some(),
            password: options.password.as_ref(),
        };
        let new = self.write(&written, &plan, cancel, progress, &|| Ok(()))?;
        self.replaced(&container, new, options.password.clone());
        Ok(())
    }

    /// Has the format write the archive, checks it and puts it in place if `ready`
    /// still agrees.
    fn write(
        &self,
        written: &Written<'_>,
        plan: &Plan,
        cancel: &CancelToken,
        progress: &dyn Fn(u64),
        ready: &dyn Fn() -> Result<(), VfsError>,
    ) -> Result<Index, VfsError> {
        let Written {
            format, container, ..
        } = *written;
        let failed = |error| cancellation_error(container, cancel, error);
        let blamed =
            |reason: String| VfsError::from_io(container, io::Error::other(format.blamed(reason)));
        let parent = written
            .target
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        // Paths are for another program, whose folder is another one.
        let parent = std::path::absolute(parent).map_err(failed)?;
        let metadata = match written.old {
            Some(_) => Some(fs::metadata(written.target).map_err(failed)?),
            None => None,
        };
        // When nothing goes, the new archive is hardly smaller.
        if let Some(metadata) = metadata.as_ref().filter(|_| plan.gone.is_empty())
            && written
                .rewriter
                .free_space(&parent)
                .is_some_and(|free| free < metadata.len())
        {
            return Err(failed(io::Error::new(
                io::ErrorKind::StorageFull,
                gettext("there is no room for the new archive next to the old one"),
            )));
        }
        // Dropped last: removes what a failure leaves.
        let folder = lcmd_vfs::temp::shared_dir_in(&parent).map_err(failed)?;
        let shown = container_name(container);
        let name = if super::plugin::is_plain(&shown) {
            shown.clone()
        } else {
            let suffix = format.suffixes().iter().next().unwrap_or_default();
            format!("archive{suffix}")
        };
        let output = folder.path().join(&name);
        let mut changes = plan.changes.clone();
        let mut paths = UnicodePaths { links: None };
        let original = match written.old {
            Some(_) => Some(paths.of(written.target, &name).map_err(failed)?),
            None => None,
        };
        for (index, source) in &plan.sources {
            if let Some(Change::Add(addition)) = changes.get_mut(*index) {
                let path = paths
                    .of(source, &index.to_string())
                    .map_err(|error| VfsError::from_io(&source.display(), error))?;
                addition.path = path.to_str().map(str::to_owned);
            }
        }
        let job = RewriteJob {
            name: &shown,
            original: original.as_deref(),
            output: &paths
                .of(folder.path(), "output")
                .map_err(failed)?
                .join(&name),
            changes: &changes,
            size: plan.size,
            level: written.level,
            encrypt: written.encrypt,
            password: written.password,
            cancel,
            progress,
        };
        written.rewriter.rewrite(&job).map_err(|error| {
            match NeedsPassword::of(&error) {
                _ if cancel.is_cancelled() => VfsError::Cancelled,
                Some(NeedsPassword { wrong }) if written.old.is_some() => {
                    VfsError::Password(PasswordError {
                        archive: container.clone(),
                        wrong,
                    })
                }
                // Translators: Follows "Plugin “…”: ".
                Some(_) => blamed(gettext("the password was not accepted")),
                None => VfsError::from_io(container, error),
            }
        })?;
        // Not a link to something else, nor a pipe.
        let size = fs::symlink_metadata(&output)
            .ok()
            .filter(fs::Metadata::is_file)
            .map(|metadata| metadata.len())
            // Translators: Follows "Plugin “…”: ".
            .ok_or_else(|| blamed(gettext("no archive was written")))?;
        let new =
            self.index_output(written, &output, size, cancel)
                .map_err(|error| match error {
                    VfsError::Cancelled => VfsError::Cancelled,
                    VfsError::InvalidArchive { reason, .. } => {
                        // Translators: {reason} says what is wrong with an archive. Follows "Plugin “…”: ".
                        blamed(
                            gettext("the new archive is damaged: {reason}")
                                .fill(&[("reason", &reason)]),
                        )
                    }
                    error => blamed(
                        gettext("the new archive is damaged: {reason}").fill(&[("reason", &error)]),
                    ),
                })?;
        plan.compare(written.old, &new, written.encrypt)
            .map_err(blamed)?;
        if let Some(metadata) = &metadata {
            fs::set_permissions(&output, metadata.permissions()).map_err(failed)?;
        }
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&output)
            .and_then(|file| file.sync_all())
            .map_err(failed)?;
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        ready()?;
        put_in_place(&output, written.target, written.old.is_some()).map_err(failed)?;
        if let Ok(parent) = fs::File::open(&parent) {
            // Not possible everywhere.
            let _ = parent.sync_all();
        }
        Ok(new)
    }

    /// `container` is a new file now, with the index `new`.
    fn replaced(&self, container: &Location, new: Index, password: Option<Password>) {
        self.invalidate(container);
        if let Ok(fingerprint) = self.fingerprint(container)
            && fingerprint.size == new.archive_size
            && let Ok(mut cache) = self.cache.lock()
        {
            cache.push_front(Cached {
                location: container.clone(),
                fingerprint,
                index: Arc::new(new),
            });
            cache.truncate(CACHE_SIZE);
        }
        if let Some(password) = password {
            self.remember_password(container, password);
        }
    }

    /// Lists what the format wrote.
    fn index_output(
        &self,
        written: &Written<'_>,
        output: &Path,
        size: u64,
        cancel: &CancelToken,
    ) -> Result<Index, VfsError> {
        let mut file =
            fs::File::open(output).map_err(|error| VfsError::from_io(written.container, error))?;
        file.rewind()
            .map_err(|error| VfsError::from_io(written.container, error))?;
        let mut builder = IndexBuilder::new(
            written.container,
            &self.config,
            size,
            cancel,
            written.password,
        );
        let input = ArchiveInput::ReaderAndPath(Box::new(file), Some(output));
        written.format.index(input, &mut builder)?;
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        Ok(builder.finish(written.format.clone()))
    }

    /// The one change `change` makes of the path of `location`, when its archive is
    /// one that is written anew; `None` for other archives.
    pub(super) fn rewrite_one(
        &self,
        location: &Location,
        change: impl FnOnce(PathBuf, &Index) -> Result<Changes, VfsError>,
    ) -> Option<Result<(), VfsError>> {
        let Location::Archive { container, inner } = location else {
            return None;
        };
        let cancel = CancelToken::default();
        let index = match self.index(container, &cancel) {
            Ok(index) => index,
            Err(error) => return Some(Err(error)),
        };
        index.format.rewriter()?;
        let changes = lookup_path(&inner.0, location).and_then(|path| change(path, &index));
        drop(index);
        Some(changes.and_then(|changes| self.rewrite(container, &changes, &cancel, &|_| {})))
    }

    /// Adds the one member `data` at `location` ([`ArchiveVfs::rewrite_one`]).
    pub(super) fn add_one(
        &self,
        location: &Location,
        data: NewData,
        replace: bool,
    ) -> Option<Result<(), VfsError>> {
        self.rewrite_one(location, move |path, index| {
            let exists = |path: &Path| index.nodes.get(path).map(|node| node.member.is_dir);
            if data == NewData::Folder && exists(&path).is_some() {
                return Err(VfsError::from_io(
                    location,
                    io::ErrorKind::AlreadyExists.into(),
                ));
            }
            if exists(path.parent().unwrap_or(Path::new(""))) != Some(true) {
                return Err(VfsError::NotFound(location.to_string()));
            }
            Ok(Changes {
                add: vec![NewMember {
                    path,
                    data,
                    modified: Some(SystemTime::now()),
                    mode: None,
                    replace,
                }],
                ..Changes::default()
            })
        })
    }
}

/// Moves `output` to `target`, in place of what is there with `replace`.
fn put_in_place(output: &Path, target: &Path, replace: bool) -> io::Result<()> {
    let place = || {
        let file = tempfile::TempPath::try_from_path(output)?;
        let placed = if replace {
            file.persist(target)
        } else {
            file.persist_noclobber(target)
        };
        placed.map_err(|error| {
            // Kept for another try; its folder is removed anyway.
            let _ = error.path.keep();
            error.error
        })
    };
    #[cfg(windows)]
    {
        // The program that wrote it may not have let go of the files yet.
        for _ in 0..100 {
            match place() {
                Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                    std::thread::sleep(LOCK_POLL);
                }
                result => return result,
            }
        }
    }
    place()
}

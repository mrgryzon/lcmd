//! New names with folder separators: validation when a plan is built and the checks
//! execution repeats right before every change.
//!
//! A new name such as `2024/photos/[N]` moves the item into folders below the folder
//! it is in (its *base*), creating the ones that are missing. The rules
//! (`docs/MULTI_RENAME.md`, "Moving into subfolders"):
//!
//! - the name is relative: no root, no drive, no empty, `.` or `..` component, so the
//!   target is lexically below the base;
//! - an existing folder on the way must be a real folder, not a symbolic link (links
//!   are never followed, so the target cannot leave the base through one) and not a
//!   file;
//! - every component is a valid name on the base's file system
//!   ([`policy::check_name`]);
//! - the file system allows renaming (and creating folders when some are missing):
//!   [`FsOperation::Rename`], [`FsOperation::CreateDir`];
//! - across items: no two items get the same target (case-insensitively where the file
//!   system is), a target does not exist unless another item moves it away, no folder
//!   on the way of a target is itself renamed by another item or is another item's new
//!   name, no item lies inside a folder that is renamed, and a folder is not moved into
//!   itself.
//!
//! Execution works on native paths with `std::fs` and checks the folder chain of the
//! source and target again with `symlink_metadata` right before each staging rename,
//! each `create_dir` and each final rename, so a folder replaced by a link after the
//! plan was built is refused. Without `openat`-style calls a race between such a check
//! and the call right after it remains possible; the window is a few system calls.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use super::pipeline::NameError;
use super::{RenameError, RenameItem};
use crate::i18n::{Fill, gettext};
use crate::policy::{self, FsOperation, OpContext};
use crate::vfs::{CaseSensitivity, FsInfo, PathStyle};
use crate::{Entry, Location};

/// The components of a new name, split at `/` (and `\` on file systems with Windows
/// paths). `Err` is the message for the item.
pub(super) fn split_new_name<'a>(name: &'a str, info: &FsInfo) -> Result<Vec<&'a str>, String> {
    let windows = info.traits.path_style == PathStyle::Windows;
    let is_separator = |ch: char| ch == '/' || windows && ch == '\\';
    let drive = windows && {
        let mut chars = name.chars();
        chars.next().is_some_and(|ch| ch.is_ascii_alphabetic()) && chars.next() == Some(':')
    };
    if name.starts_with(is_separator) || drive {
        return Err(
            "The new name is an absolute path; folders in a new name are \
                    relative to the item's folder"
                .into(),
        );
    }
    let components = name.split(is_separator).collect::<Vec<_>>();
    if components.len() == 1 {
        // A plain name: the name rules decide (empty, “.”, “..”, characters, length).
        policy::check_name(name, info).map_err(|denial| denial.reason)?;
        return Ok(components);
    }
    for component in &components {
        match *component {
            "" => {
                return Err(gettext(
                    "The new name contains an empty folder name (“//” or a trailing “/”)",
                ));
            }
            "." | ".." => {
                return Err(gettext("“.” and “..” cannot be used in a new name"));
            }
            _ => policy::check_name(component, info).map_err(|denial| denial.reason)?,
        }
    }
    Ok(components)
}

/// The folders between `base` and the final component of `components`, and whether
/// some of them are missing (the first missing one and all below it). An existing
/// one must be a real folder, not a symbolic link or a file.
fn inspect_folders(base: &Path, components: &[&str]) -> Result<(Vec<PathBuf>, bool), String> {
    let mut folders = Vec::new();
    let mut path = base.to_path_buf();
    let mut missing = false;
    for component in &components[..components.len().saturating_sub(1)] {
        path.push(component);
        folders.push(path.clone());
        if missing {
            continue;
        }
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                // Translators: {name} is a folder name.
                return Err(gettext(
                    "“{name}” is a symbolic link; items are not moved through links",
                )
                .fill(&[("name", component)]));
            }
            Ok(metadata) if !metadata.is_dir() => {
                // Translators: {name} is a name.
                return Err(
                    gettext("“{name}” exists and is not a folder").fill(&[("name", component)])
                );
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => missing = true,
            Err(error) => {
                return Err(
                    super::in_use_message(&path, &error, cfg!(windows)).unwrap_or_else(|| {
                        // Translators: {name} is a folder name, {error} the system's explanation.
                        gettext("Cannot check “{name}”: {error}")
                            .fill(&[("name", component), ("error", &error)])
                    }),
                );
            }
        }
    }
    Ok((folders, missing))
}

/// The path to compare `path` with others on its file system: lowercased where names
/// are case-insensitive (as [`CaseSensitivity::same_name`] and
/// [`policy::same_name`] compare them).
fn key(path: &Path, fold: bool) -> PathBuf {
    if fold {
        PathBuf::from(path.to_string_lossy().to_lowercase())
    } else {
        path.to_path_buf()
    }
}

fn path_exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

/// What the cross-item checks need to know about a valid, changing item.
struct Change {
    index: usize,
    fold: bool,
    folders: Vec<PathBuf>,
}

/// The plan items for `entries` with the new names the pipeline produced (index
/// aligned; `Err` is a pipeline error for the item). `info_of` describes the file
/// system of a folder; it is asked once per distinct folder.
pub(super) fn plan_items(
    entries: &[Entry],
    names: Vec<Result<String, NameError>>,
    info_of: &dyn Fn(&Location) -> FsInfo,
) -> Vec<RenameItem> {
    let mut infos: HashMap<Location, FsInfo> = HashMap::new();
    let mut info = |location: Location| {
        infos
            .entry(location)
            .or_insert_with_key(|location| info_of(location))
            .clone()
    };
    let mut items = Vec::with_capacity(entries.len());
    let mut changes = Vec::new();
    for (index, (entry, name)) in entries.iter().zip(names).enumerate() {
        let Location::Local(from) = &entry.location else {
            let reason = crate::parent_location(&entry.location)
                .and_then(|parent| {
                    let info = info(parent);
                    policy::check(FsOperation::Rename, &OpContext::new().source(&info)).err()
                })
                .map_or_else(
                    || gettext("Multi-rename works only in local folders"),
                    |denial| denial.reason,
                );
            items.push(RenameItem {
                from: PathBuf::new(),
                to: PathBuf::new(),
                error: Some(reason),
                skipped: None,
            });
            continue;
        };
        let mut item = RenameItem {
            from: from.clone(),
            to: from.clone(),
            error: None,
            skipped: None,
        };
        let name = match name {
            Ok(name) => Ok(name),
            Err(NameError::Failed(message)) => Err(message),
            Err(NameError::Skipped(reason)) => {
                item.skipped = Some(reason);
                items.push(item);
                continue;
            }
        };
        match plan_item(from, name, &mut info) {
            Ok(None) => {}
            Ok(Some((to, fold, folders))) => {
                item.to = to;
                changes.push(Change {
                    index,
                    fold,
                    folders,
                });
            }
            Err(message) => item.error = Some(message),
        }
        items.push(item);
    }
    mark_conflicts(&mut items, &changes);
    items
}

type Planned = Option<(PathBuf, bool, Vec<PathBuf>)>;

/// One item on its own: `None` when the name does not change, else the target,
/// whether its file system folds case and the folders on the way to the target.
fn plan_item(
    from: &Path,
    name: Result<String, String>,
    info: &mut impl FnMut(Location) -> FsInfo,
) -> Result<Planned, String> {
    let name = name?;
    let base = from
        .parent()
        .filter(|base| !base.as_os_str().is_empty())
        .ok_or_else(|| gettext("The item has no parent folder"))?;
    let info = info(Location::Local(base.to_path_buf()));
    let components = split_new_name(&name, &info)?;
    let to = components
        .iter()
        .fold(base.to_path_buf(), |path, component| path.join(component));
    if to == from {
        return Ok(None);
    }
    policy::check(FsOperation::Rename, &OpContext::new().source(&info))
        .map_err(|denial| denial.reason)?;
    let fold = info.traits.case != CaseSensitivity::Sensitive;
    if components.len() > 1 && is_real_dir(from) && key(&to, fold).starts_with(key(from, fold)) {
        return Err(gettext("A folder cannot be moved into itself"));
    }
    let (folders, missing) = inspect_folders(base, &components)?;
    if missing {
        policy::check(FsOperation::CreateDir, &OpContext::new().target(&info))
            .map_err(|denial| denial.reason)?;
    }
    Ok(Some((to, fold, folders)))
}

fn quoted_name(path: &Path) -> String {
    format!(
        "“{}”",
        path.file_name().unwrap_or_default().to_string_lossy()
    )
}

/// Conflicts between the valid, changing items (see the module documentation).
fn mark_conflicts(items: &mut [RenameItem], changes: &[Change]) {
    let changes = changes
        .iter()
        .filter(|change| items[change.index].error.is_none())
        .collect::<Vec<_>>();
    let mut targets: HashMap<PathBuf, Vec<usize>> = HashMap::new();
    let mut sources: HashMap<PathBuf, usize> = HashMap::new();
    for change in &changes {
        let item = &items[change.index];
        targets
            .entry(key(&item.to, change.fold))
            .or_default()
            .push(change.index);
        sources.insert(key(&item.from, change.fold), change.index);
    }
    let mut errors: Vec<(usize, String)> = Vec::new();
    for indices in targets.values().filter(|indices| indices.len() > 1) {
        for index in indices {
            errors.push((*index, gettext("Several items would get the same new name")));
        }
    }
    for change in &changes {
        let item = &items[change.index];
        let to = key(&item.to, change.fold);
        let from = key(&item.from, change.fold);
        if !sources.contains_key(&to) && path_exists(&item.to) {
            errors.push((
                change.index,
                gettext("A file or folder with the new name already exists"),
            ));
        }
        // A source inside a folder that another item renames.
        if let Some(ancestor) = from
            .ancestors()
            .skip(1)
            .find_map(|ancestor| sources.get(ancestor))
        {
            errors.push((
                change.index,
                // Translators: {folder} is a quoted folder name.
                gettext("The item is inside the folder {folder}, which is also renamed")
                    .fill(&[("folder", &quoted_name(&items[*ancestor].from))]),
            ));
        }
        for folder in &change.folders {
            let folder_key = key(folder, change.fold);
            if sources.contains_key(&folder_key) {
                errors.push((
                    change.index,
                    // Translators: {folder} is a quoted folder name.
                    gettext(
                        "The folder {folder} is renamed by another item; rename folders and move items into them in separate batches",
                    )
                    .fill(&[("folder", &quoted_name(folder))]),
                ));
            } else if let Some(others) = targets.get(&folder_key) {
                // Translators: {name} is a quoted name.
                let message = gettext(
                    "{name} is the new name of one item and a folder in the new name of another",
                )
                .fill(&[("name", &quoted_name(folder))]);
                errors.push((change.index, message.clone()));
                errors.extend(others.iter().map(|other| (*other, message.clone())));
            }
        }
    }
    for (index, message) in errors {
        items[index].error.get_or_insert(message);
    }
}

/// The components of `path` below `base`; an error unless `path` is strictly below
/// `base` with only normal components (no root, `.` or `..`).
fn components_below<'a>(base: &Path, path: &'a Path) -> Result<Vec<&'a OsStr>, RenameError> {
    let outside = || {
        // Translators: {path} and {base} are file system paths.
        RenameError::Invalid(
            gettext("{path} is not inside {base}")
                .fill(&[("path", &path.display()), ("base", &base.display())]),
        )
    };
    let relative = path.strip_prefix(base).map_err(|_| outside())?;
    let components = relative
        .components()
        .map(|component| match component {
            Component::Normal(name) => Ok(name),
            _ => Err(outside()),
        })
        .collect::<Result<Vec<_>, _>>()?;
    if components.is_empty() {
        return Err(outside());
    }
    Ok(components)
}

fn link_refused(path: &Path) -> RenameError {
    // Translators: {path} is a file system path.
    RenameError::Invalid(
        gettext("{path} is a symbolic link; items are not moved through links")
            .fill(&[("path", &path.display())]),
    )
}

/// What a path is, as [`RenameFs::lstat`] sees it (links not followed).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Link,
    Dir,
    Other,
}

/// How a rename batch changes the file system: `std::fs` for [`crate::LocalVfs`]
/// (native paths), else through the backend of the local files (the elevation
/// helper in an elevated session).
#[derive(Clone, Copy)]
pub(super) struct RenameFs<'a>(pub &'a dyn crate::Vfs);

impl RenameFs<'_> {
    pub(super) const NATIVE: RenameFs<'static> = RenameFs(&crate::LocalVfs);

    fn native(self) -> bool {
        self.0.native_paths()
    }

    pub(super) fn lstat(self, path: &Path) -> io::Result<Kind> {
        if self.native() {
            let metadata = fs::symlink_metadata(path)?;
            return Ok(if metadata.file_type().is_symlink() {
                Kind::Link
            } else if metadata.is_dir() {
                Kind::Dir
            } else {
                Kind::Other
            });
        }
        let entry = self.0.stat(&Location::local(path)).map_err(to_io)?;
        Ok(if entry.is_link() {
            Kind::Link
        } else if entry.is_dir() {
            Kind::Dir
        } else {
            Kind::Other
        })
    }

    pub(super) fn exists(self, path: &Path) -> bool {
        self.lstat(path).is_ok()
    }

    /// Renames, and says when the item is in use (Windows), after giving a
    /// watcher or a scanner a moment to close it.
    pub(super) fn rename(self, from: &Path, to: &Path) -> io::Result<()> {
        const ATTEMPTS: u32 = 10;
        let mut tried = 0;
        loop {
            let Err(error) = self.rename_once(from, to) else {
                return Ok(());
            };
            let held = cfg!(windows)
                && match error.raw_os_error() {
                    Some(32 | 33) => true,
                    // "Access denied" for a folder with something open below.
                    Some(5) => from.is_dir(),
                    _ => false,
                };
            if !held {
                return Err(error);
            }
            tried += 1;
            if tried == ATTEMPTS {
                return Err(io::Error::new(
                    io::ErrorKind::ResourceBusy,
                    gettext("The file or folder is in use or locked."),
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
    }

    fn rename_once(self, from: &Path, to: &Path) -> io::Result<()> {
        // Every name a batch gives was free when it was looked at.
        if self.native() {
            crate::fileops::fault::hit(crate::fileops::fault::Point::Rename, from)?;
            return crate::fileops::ops::in_place::rename_new(from, to);
        }
        self.0
            .rename_new(&Location::local(from), &Location::local(to))
            .map_err(to_io)
    }

    /// Creates one folder; fails when anything (also a link) is at `path`.
    fn create_dir(self, path: &Path) -> io::Result<()> {
        if self.native() {
            return fs::create_dir(path);
        }
        if self.exists(path) {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        self.0.create_dir(&Location::local(path)).map_err(to_io)
    }

    fn remove_dir(self, path: &Path) -> io::Result<()> {
        if self.native() {
            return fs::remove_dir(path);
        }
        self.0.remove(&Location::local(path), false).map_err(to_io)
    }
}

fn to_io(error: crate::VfsError) -> io::Error {
    match error {
        crate::VfsError::Io { source, .. } => source,
        crate::VfsError::NotFound(_) => io::ErrorKind::NotFound.into(),
        crate::VfsError::PermissionDenied(_) => io::ErrorKind::PermissionDenied.into(),
        other => io::Error::other(other.to_string()),
    }
}

/// Checks the folders between `base` and the final component of `path` right before
/// a change: each existing one must be a real folder (not a link). Returns the
/// missing ones, outermost first.
pub(super) fn verify_chain(
    fs: RenameFs<'_>,
    base: &Path,
    path: &Path,
) -> Result<Vec<PathBuf>, RenameError> {
    let components = components_below(base, path)?;
    let mut current = base.to_path_buf();
    let mut missing = Vec::new();
    for component in &components[..components.len() - 1] {
        current.push(component);
        if !missing.is_empty() {
            missing.push(current.clone());
            continue;
        }
        match fs.lstat(&current) {
            Ok(Kind::Link) => {
                return Err(link_refused(&current));
            }
            Ok(Kind::Other) => {
                // Translators: {path} is a file system path.
                return Err(RenameError::Invalid(
                    gettext("{path} exists and is not a folder")
                        .fill(&[("path", &current.display())]),
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                missing.push(current.clone());
            }
            Err(source) => {
                return Err(RenameError::Io {
                    path: current,
                    source,
                });
            }
        }
    }
    Ok(missing)
}

/// Creates the missing folders between `base` and `path` one by one, re-checking the
/// chain before each, and records the created ones in `created`.
pub(super) fn create_missing(
    fs: RenameFs<'_>,
    base: &Path,
    path: &Path,
    created: &mut Vec<PathBuf>,
) -> Result<(), RenameError> {
    loop {
        let missing = verify_chain(fs, base, path)?;
        let Some(next) = missing.into_iter().next() else {
            return Ok(());
        };
        // `create_dir` fails when anything (also a link) appeared at `next`.
        fs.create_dir(&next).map_err(|source| RenameError::Io {
            path: next.clone(),
            source,
        })?;
        created.push(next);
    }
}

/// Removes `dir` if it is still an empty real folder; `false` when it is kept.
pub(super) fn remove_created_dir(fs: RenameFs<'_>, dir: &Path) -> bool {
    match fs.lstat(dir) {
        Ok(Kind::Dir) => fs.remove_dir(dir).is_ok(),
        // Already gone: nothing to keep.
        Err(error) if error.kind() == io::ErrorKind::NotFound => true,
        _ => false,
    }
}

/// `to` relative to the folder of `from` (the new name as the user wrote it), or the
/// file name when `to` is elsewhere.
pub(super) fn relative_name(from: &Path, to: &Path) -> String {
    from.parent()
        .filter(|base| !base.as_os_str().is_empty())
        .and_then(|base| to.strip_prefix(base).ok())
        .filter(|relative| !relative.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new(to.file_name().unwrap_or_default()))
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests;

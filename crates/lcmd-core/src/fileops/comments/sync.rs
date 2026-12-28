//! Keeping comments with their files while jobs copy, move, rename and delete
//! them (`comments.keep_in_sync`).
//!
//! A job makes a [`CommentBatch`], tells it about every item that succeeded
//! and calls [`CommentBatch::finish`] at the end: the comments of all items
//! change in one read-modify-write per folder. A failure to write a comment
//! never fails the job; it comes back as one warning ([`with_warning`]).

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::code_page::CodePage;
use crate::config::{CommentStorage, CommentsConfig};
use crate::i18n::{Fill, gettext};
use crate::jobs::FailureText;
use crate::jobs::{JobError, LeftOutLinks, Outcome};
use crate::vfs::CancelToken;
use crate::{Location, Vfs, VfsRegistry};

use super::store::{CommentChange, CommentMove, DescriptStore, transfer_between};
use super::xattr;

/// The most entries of a folder tree whose attribute is read to follow a copy.
const MAX_TREE_ENTRIES: usize = 100_000;

/// How comments follow their files: where they are kept and how old files
/// are decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommentSync {
    storage: CommentStorage,
    legacy: CodePage,
}

impl CommentSync {
    #[must_use]
    pub const fn new(storage: CommentStorage, legacy: CodePage) -> Self {
        Self { storage, legacy }
    }

    /// The sync the settings ask for; `None` when `comments.keep_in_sync` is
    /// off. Extended attributes only where the platform has them.
    #[must_use]
    pub fn from_config(config: &CommentsConfig) -> Option<Self> {
        config.keep_in_sync.then(|| {
            let storage = if config.storage == CommentStorage::Xattr && xattr::supported() {
                CommentStorage::Xattr
            } else {
                CommentStorage::DescriptIon
            };
            Self::new(storage, config.legacy_code_page())
        })
    }

    #[must_use]
    pub const fn storage(&self) -> CommentStorage {
        self.storage
    }
}

/// Whether the comments of the files in `location` can be kept at all.
fn supported(location: &Location) -> bool {
    matches!(location, Location::Local(_) | Location::Remote { .. })
        && !crate::trash::is_trash(location)
}

#[derive(Clone, Debug)]
enum Item {
    Carry {
        from: Location,
        to: Location,
        remove_source: bool,
        replaces: bool,
    },
    Drop(Location),
}

/// What a job did to the files that have comments, collected until the job
/// ends.
#[derive(Debug, Default)]
pub struct CommentBatch {
    sync: Option<CommentSync>,
    items: Vec<Item>,
    /// Extended-attribute comments read before the item was copied or moved
    /// (a move to another file system deletes the source): relative path
    /// (empty for the item itself) and comment.
    captured: HashMap<Location, Vec<(PathBuf, String)>>,
    /// How many items were moved, recorded or not.
    moved: u64,
}

impl CommentBatch {
    /// A batch for a job; without `sync` every call does nothing.
    #[must_use]
    pub fn new(sync: Option<CommentSync>) -> Self {
        Self {
            sync,
            ..Self::default()
        }
    }

    /// How many items [`Self::moved`] was told of.
    #[must_use]
    pub fn moved_count(&self) -> u64 {
        self.moved
    }

    /// Whether the batch records anything.
    #[must_use]
    pub const fn enabled(&self) -> bool {
        self.sync.is_some()
    }

    /// Before `src` is copied or moved (extended attributes only): reads the
    /// comment of it, and with `tree` of everything inside a folder.
    pub fn capture(&mut self, src: &Location, tree: bool) {
        let Some(sync) = self.sync else {
            return;
        };
        let Location::Local(path) = src else {
            return;
        };
        if sync.storage != CommentStorage::Xattr {
            return;
        }
        let mut found = Vec::new();
        collect_attributes(path, Path::new(""), tree, &mut found);
        if !found.is_empty() {
            self.captured.insert(src.clone(), found);
        }
    }

    /// Whether comments are stored in a comment file of each folder, which a
    /// copy of a folder carries as a file like any other.
    #[must_use]
    pub fn in_comment_files(&self) -> bool {
        self.sync
            .is_some_and(|sync| sync.storage == CommentStorage::DescriptIon)
    }

    /// Forgets what was read of the entries of the folder `src` that are not
    /// copied, so that their comments are not put on what stays in their
    /// place.
    pub fn leave_out(&mut self, src: &Location, kept: &[Location]) {
        let Location::Local(root) = src else {
            return;
        };
        if let Some(found) = self.captured.get_mut(src) {
            found.retain(|(relative, _)| {
                let path = root.join(relative);
                !kept
                    .iter()
                    .any(|kept| matches!(kept, Location::Local(kept) if path.starts_with(kept)))
            });
        }
    }

    /// `src` was copied to `dst`; `replaces` when `dst` was an existing file
    /// that was overwritten.
    pub fn copied(&mut self, src: &Location, dst: &Location, replaces: bool) {
        self.carry(src, dst, false, replaces);
    }

    /// `src` was moved or renamed to `dst`.
    pub fn moved(&mut self, src: &Location, dst: &Location, replaces: bool) {
        self.moved += 1;
        self.carry(src, dst, true, replaces);
    }

    fn carry(&mut self, from: &Location, to: &Location, remove_source: bool, replaces: bool) {
        if self.sync.is_some() && supported(from) && supported(to) {
            self.items.push(Item::Carry {
                from: from.clone(),
                to: to.clone(),
                remove_source,
                replaces,
            });
        }
    }

    /// `location` was deleted (or moved to the trash).
    pub fn deleted(&mut self, location: &Location) {
        if self.sync.is_some() && supported(location) {
            self.items.push(Item::Drop(location.clone()));
        }
    }

    /// Applies what was recorded. Returns a warning for the job's report when
    /// a comment could not be written.
    #[must_use]
    pub fn finish(mut self, registry: &VfsRegistry, cancel: &CancelToken) -> Option<JobError> {
        let sync = self.sync?;
        if self.items.is_empty() {
            return None;
        }
        let items = std::mem::take(&mut self.items);
        // A cancelled job has moved and deleted files all the same: their
        // comments follow. A token not yet cancelled still stops the writing.
        let own = CancelToken::default();
        let cancel = if cancel.is_cancelled() { &own } else { cancel };
        let result = match sync.storage {
            CommentStorage::DescriptIon => finish_descript(sync, &items, registry, cancel),
            CommentStorage::Xattr => self.finish_attributes(&items, registry),
        };
        result.err().map(|(location, error)| JobError {
            location,
            message: error.map(|error| {
                // Translators: {error} says why the comments could not be updated.
                gettext("The comments of the files could not be updated: {error}")
                    .fill(&[("error", &error)])
            }),
        })
    }

    fn finish_attributes(
        &mut self,
        items: &[Item],
        registry: &VfsRegistry,
    ) -> Result<(), (Location, FailureText)> {
        let mut first_error = None;
        for item in items {
            let Item::Carry {
                from, to, replaces, ..
            } = item
            else {
                continue;
            };
            let (Some(_), Some(target)) = (registry.native_path(from), registry.native_path(to))
            else {
                continue;
            };
            let found = self.captured.remove(from).unwrap_or_default();
            let carried_root = found
                .iter()
                .any(|(relative, _)| relative.as_os_str().is_empty());
            let mut write = |path: &Path, comment: Option<&str>| {
                if let Err(error) = xattr::write(path, comment)
                    && first_error.is_none()
                {
                    first_error = Some((to.clone(), FailureText::of_io(&error)));
                }
            };
            if !carried_root && *replaces {
                write(target, None);
            }
            for (relative, comment) in &found {
                if relative.as_os_str().is_empty() {
                    write(target, Some(comment));
                } else {
                    write(&target.join(relative), Some(comment));
                }
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}

/// Reads the attribute of `path` and, for a folder and `tree`, of everything
/// below it. `relative` is the path below the item.
fn collect_attributes(
    path: &Path,
    relative: &Path,
    tree: bool,
    found: &mut Vec<(PathBuf, String)>,
) {
    if found.len() >= MAX_TREE_ENTRIES {
        return;
    }
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return;
    };
    if metadata.file_type().is_symlink() {
        return;
    }
    if let Ok(Some(comment)) = xattr::read(path) {
        found.push((relative.to_path_buf(), comment));
    }
    if tree && metadata.is_dir() {
        let Ok(entries) = std::fs::read_dir(path) else {
            return;
        };
        for entry in entries.flatten() {
            collect_attributes(
                &entry.path(),
                &relative.join(entry.file_name()),
                true,
                found,
            );
        }
    }
}

fn name_of(location: &Location) -> OsString {
    crate::ops::source_name(location)
}

/// The `descript.ion` side: one transfer per pair of file systems, one clear
/// per folder of deleted files.
fn finish_descript(
    sync: CommentSync,
    items: &[Item],
    registry: &VfsRegistry,
    cancel: &CancelToken,
) -> Result<(), (Location, FailureText)> {
    type Group = (Arc<dyn Vfs>, Arc<dyn Vfs>, Vec<CommentMove>);
    let mut groups: Vec<Group> = Vec::new();
    let mut drops: Vec<(Arc<dyn Vfs>, Location, Vec<CommentChange>)> = Vec::new();
    for item in items {
        match item {
            Item::Carry {
                from,
                to,
                remove_source,
                replaces,
            } => {
                let (Some(from_dir), Some(to_dir)) =
                    (crate::parent_location(from), crate::parent_location(to))
                else {
                    continue;
                };
                let (from_vfs, to_vfs) = (registry.resolve(&from_dir), registry.resolve(&to_dir));
                let item = CommentMove {
                    from_dir,
                    from_name: name_of(from),
                    to_dir,
                    to_name: name_of(to),
                    remove_source: *remove_source,
                    replaces: *replaces,
                };
                match groups
                    .iter_mut()
                    .find(|(a, b, _)| Arc::ptr_eq(a, &from_vfs) && Arc::ptr_eq(b, &to_vfs))
                {
                    Some((_, _, moves)) => moves.push(item),
                    None => groups.push((from_vfs, to_vfs, vec![item])),
                }
            }
            Item::Drop(location) => {
                let Some(dir) = crate::parent_location(location) else {
                    continue;
                };
                let change = CommentChange::clear(name_of(location));
                match drops.iter_mut().find(|(_, known, _)| *known == dir) {
                    Some((_, _, changes)) => changes.push(change),
                    None => drops.push((registry.resolve(&dir), dir, vec![change])),
                }
            }
        }
    }
    let mut first_error = None;
    let mut note = |location: Option<&Location>, error: FailureText| {
        if first_error.is_none() {
            first_error = location.map(|location| (location.clone(), error));
        }
    };
    for (from_vfs, to_vfs, moves) in &groups {
        let from = DescriptStore::new(from_vfs.as_ref(), sync.legacy);
        let to = DescriptStore::new(to_vfs.as_ref(), sync.legacy);
        if let Err(error) = transfer_between(&from, &to, moves, cancel) {
            note(moves.first().map(|item| &item.to_dir), (&error).into());
        }
    }
    for (vfs, dir, changes) in &drops {
        let store = DescriptStore::new(vfs.as_ref(), sync.legacy);
        if let Err(error) = store.update(dir, changes, cancel) {
            note(Some(dir), (&error).into());
        }
    }
    first_error.map_or(Ok(()), Err)
}

/// The outcome of a job with the comment warning added: a successful job
/// becomes partial (its files are done), a failed or cancelled one stays as
/// it is.
#[must_use]
pub fn with_warning(outcome: Outcome, warning: Option<JobError>) -> Outcome {
    let Some(warning) = warning else {
        return outcome;
    };
    match outcome {
        Outcome::Ok => Outcome::Partial {
            errors: vec![warning],
            skipped: Vec::new(),
            links: LeftOutLinks::default(),
        },
        Outcome::Partial {
            mut errors,
            skipped,
            links,
        } => {
            errors.push(warning);
            Outcome::Partial {
                errors,
                skipped,
                links,
            }
        }
        other => other,
    }
}

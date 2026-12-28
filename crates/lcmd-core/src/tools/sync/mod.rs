use crate::file_id::FileId;
use crate::i18n::Fill;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::vfs::info::same_below_fat_floor;
use crate::vfs::{CancelToken, Vfs, VfsRegistry};
use crate::{Entry, EntryKind, Location, Mask, Side, VfsError};
mod apply;
mod case;
mod check;
mod folders;
mod plan;
mod run;
#[cfg(test)]
mod tests;
pub use apply::{ApplyOutcome, apply_action};
use apply::{check_cancelled, hash_file};
pub use case::CaseClash;
pub(crate) use plan::remote_child_location;
pub use plan::{check_actions, plan_sync, plan_sync_with};
pub use run::{SyncRun, SyncStep};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CompareBy {
    Name,
    Size,
    /// The modification times, and the sizes where both are known: two files
    /// changed at the same time are not the same when one is longer. On a FAT
    /// side the lowest date it stores (1980-01-01) is the same as any earlier
    /// one on the other side.
    #[default]
    Date,
    Content,
}

#[derive(Clone, Debug)]
pub struct SyncOptions {
    pub recursive: bool,
    pub by: CompareBy,
    pub ignore_dst_diff_seconds: u64,
    pub ignore_hidden: bool,
    pub masks: Option<Mask>,
    /// Use the kernel copy path (reflink / `copy_file_range`) for local files.
    pub native_copy: bool,
    /// Verify each copied file after writing (`file_ops.verify_after_copy`).
    pub verify: bool,
    /// Copy buffer in bytes (`file_ops.buffer_size_kib`).
    pub buffer_size: usize,
    /// Resolve symbolic links and treat them as their targets (files are compared
    /// by content/size/time, directories are recursed into). Off (the default)
    /// compares and copies links as links and never descends into them.
    /// Only local trees can resolve links; other locations always compare links
    /// as links.
    pub follow_links: bool,
}

impl Default for SyncOptions {
    fn default() -> Self {
        Self {
            recursive: true,
            by: CompareBy::Date,
            ignore_dst_diff_seconds: 2,
            ignore_hidden: false,
            masks: None,
            native_copy: true,
            verify: false,
            buffer_size: crate::ops::DEFAULT_BUFFER_SIZE,
            follow_links: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffStatus {
    OnlyLeft,
    OnlyRight,
    Newer,
    Older,
    Same,
    Different,
    TypeMismatch,
    /// A folder that cannot be listed, or a file that cannot be read for a
    /// comparison by content, on either side. What is in it is not listed, and
    /// nothing may be done with it: it is neither empty nor missing.
    Unreadable,
    /// A name that differs only in case from others, on one side only, where
    /// a side takes them for one: see [`DiffItem::clash`].
    CaseClash,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncAction {
    CopyToRight,
    CopyToLeft,
    DeleteLeft,
    DeleteRight,
    Skip,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffItem {
    /// The path below the roots, as the left side spells it (for what is only
    /// on the right: its name, in the folders as the left side spells them).
    pub rel_path: PathBuf,
    /// The path below the right root, where it is spelled otherwise (a side
    /// ignores case). See [`DiffItem::path_on`].
    pub right_path: Option<PathBuf>,
    /// Set for [`DiffStatus::CaseClash`], and kept for such a row that is not
    /// readable.
    pub clash: Option<CaseClash>,
    pub left: Option<Entry>,
    pub right: Option<Entry>,
    pub status: DiffStatus,
    pub action: SyncAction,
    /// The left entry is a symlink that was resolved because links are followed.
    /// Links that are compared as links are recognisable by their entry kind.
    pub left_via_link: bool,
    /// Same as `left_via_link` for the right entry.
    pub right_via_link: bool,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SyncPlanError {
    #[error("{}", crate::i18n::gettext("unsafe relative path in sync item: {path}").fill(&[("path", &.0.display())]))]
    UnsafeRelativePath(PathBuf),
    #[error("{}", crate::i18n::gettext("cannot copy over an entry of another type unless the row is a type mismatch: {path}").fill(&[("path", &.0.display())]))]
    TypeMismatch(PathBuf),
    #[error("{}", crate::i18n::gettext("cannot replace {path} with a folder while comparison filters are active or links are followed: its contents were not compared").fill(&[("path", &.0.display())]))]
    FilteredDirectoryReplace(PathBuf),
    #[error("{}", crate::i18n::gettext("cannot replace folder {path} while the row below it, {child}, has an action").fill(&[("path", &.path.display()), ("child", &.child.display())]))]
    ReplaceConflict { path: PathBuf, child: PathBuf },
    #[error("{}", crate::i18n::gettext("source and destination resolve to the same location: {path}").fill(&[("path", &.0.display())]))]
    SelfCopy(PathBuf),
    #[error("{}", crate::i18n::gettext("cannot recursively delete a folder while comparison filters are active: {path}").fill(&[("path", &.0.display())]))]
    FilteredDirectoryDelete(PathBuf),
    #[error("{}", crate::i18n::gettext("folder delete has descendant rows with different actions: {path}").fill(&[("path", &.0.display())]))]
    DirectoryDeleteConflict(PathBuf),
    #[error("{}", crate::i18n::gettext("cannot delete folder {path}: {child} in it cannot be read").fill(&[("path", &.path.display()), ("child", &.child.display())]))]
    UnreadableInside { path: PathBuf, child: PathBuf },
    #[error("{}", crate::i18n::gettext("local sync roots overlap: {first} and {second}").fill(&[("first", &.0.display()), ("second", &.1.display())]))]
    OverlappingLocalRoots(PathBuf, PathBuf),
    #[error("{}", crate::i18n::gettext("cannot resolve local sync root: {path}").fill(&[("path", &.0.display())]))]
    CannotResolveLocalRoot(PathBuf),
    #[error("{}", crate::i18n::gettext("cannot inspect sync target {path}: {message}").fill(&[("path", &.path.display()), ("message", .message)]))]
    CannotInspectTarget { path: PathBuf, message: String },
    #[error("{}", crate::i18n::gettext("cannot safely copy {path} because a destination parent is missing").fill(&[("path", &.0.display())]))]
    MissingParentForCopy(PathBuf),
    #[error("{}", crate::i18n::gettext("cannot delete {path} while following links: the path goes through a symbolic link").fill(&[("path", &.0.display())]))]
    DeleteThroughLink(PathBuf),
}

/// Collects all comparison rows. Use [`compare_stream`] when results should be
/// consumed incrementally rather than retained in memory.
pub fn compare(
    registry: &VfsRegistry,
    left: &Location,
    right: &Location,
    options: &SyncOptions,
    cancel: &CancelToken,
) -> Result<Vec<DiffItem>, VfsError> {
    let mut items = Vec::new();
    compare_stream(registry, left, right, options, cancel, |item| {
        items.push(item);
    })?;
    Ok(items)
}

/// Compares directory trees and emits each row as soon as its containing
/// directory has been read from both sides.
pub fn compare_stream(
    registry: &VfsRegistry,
    left: &Location,
    right: &Location,
    options: &SyncOptions,
    cancel: &CancelToken,
    mut emit: impl FnMut(DiffItem),
) -> Result<(), VfsError> {
    check_cancelled(cancel)?;
    let left_vfs = registry.resolve(left);
    let right_vfs = registry.resolve(right);
    let left_root = left_vfs.stat_with_cancel(left, cancel)?;
    let right_root = right_vfs.stat_with_cancel(right, cancel)?;
    // A root the user picked may itself be a link to a directory.
    if !left_root.is_dir_like() || !right_root.is_dir_like() {
        return Err(VfsError::Unsupported);
    }
    let mut left_chain = Vec::new();
    let mut right_chain = Vec::new();
    // Following links needs the native file system (the identity of folders);
    // through the elevation helper links stay links.
    if options.follow_links && left_vfs.native_paths() {
        left_chain.extend(dir_id(left));
    }
    if options.follow_links && right_vfs.native_paths() {
        right_chain.extend(dir_id(right));
    }
    let mut traversal = CompareTraversal {
        ignores_case: [left, right].map(|root| case::ignores_case(registry, root)),
        fat_dates: fat_dates(registry, left, right),
        left_vfs: left_vfs.as_ref(),
        right_vfs: right_vfs.as_ref(),
        options,
        cancel,
        emit: &mut emit,
    };
    // A root that cannot be listed fails the comparison.
    let listed_left = read_directory(traversal.left_vfs, left, options, cancel, &left_chain)?;
    let listed_right = read_directory(traversal.right_vfs, right, options, cancel, &right_chain)?;
    traversal.walk(
        listed_left,
        listed_right,
        &[PathBuf::new(), PathBuf::new()],
        None,
        &mut left_chain,
        &mut right_chain,
    )
}

/// Which of the two places are FAT file systems.
fn fat_dates(registry: &VfsRegistry, left: &Location, right: &Location) -> [bool; 2] {
    [left, right].map(|location| registry.info(location).has_fat_dates())
}

/// Deepest directory level entered while following links, so a link farm
/// cannot send the walk into an unexpectedly huge or endless tree.
const MAX_FOLLOW_DEPTH: usize = 64;

/// Identity of a directory (see [`FileId`]).
type DirId = FileId;

fn dir_id(location: &Location) -> Option<DirId> {
    let Location::Local(path) = location else {
        return None;
    };
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_dir() {
        return None;
    }
    FileId::of(path, &metadata).ok()
}

/// Resolves a local symlink entry to its target's kind, keeping the link's own
/// name and location. Returns `None` (keep it as a link) for dangling links,
/// non-local entries, special files and links to a directory that is already
/// being walked.
fn resolve_link(entry: &Entry, chain: &[DirId]) -> Option<Entry> {
    let (EntryKind::Symlink { broken: false, .. }, Location::Local(path)) =
        (&entry.kind, &entry.location)
    else {
        return None;
    };
    let metadata = std::fs::metadata(path).ok()?;
    let mut resolved = entry.clone();
    if metadata.is_dir() {
        let id = dir_id(&entry.location)?;
        if chain.contains(&id) {
            return None;
        }
        resolved.kind = EntryKind::Dir;
        resolved.size = None;
    } else if metadata.is_file() {
        resolved.kind = EntryKind::File;
        resolved.size = Some(metadata.len());
    } else {
        return None;
    }
    resolved.modified = metadata.modified().ok();
    resolved.created = metadata.created().ok();
    Some(resolved)
}

struct CompareTraversal<'a, F> {
    left_vfs: &'a dyn Vfs,
    right_vfs: &'a dyn Vfs,
    options: &'a SyncOptions,
    cancel: &'a CancelToken,
    emit: &'a mut F,
    /// Whether the left and the right side take names that differ only in
    /// case for one.
    ignores_case: [bool; 2],
    /// Whether the left and the right side are FAT file systems, whose dates
    /// start in 1980.
    fat_dates: [bool; 2],
}

impl<F: FnMut(DiffItem)> CompareTraversal<'_, F> {
    fn walk(
        &mut self,
        mut left: Listing,
        mut right: Listing,
        // The folder as the left and as the right side spell it.
        dirs: &[PathBuf; 2],
        // The clash of a folder above, which holds for all in it.
        inherited: Option<&CaseClash>,
        left_chain: &mut Vec<DirId>,
        right_chain: &mut Vec<DirId>,
    ) -> Result<(), VfsError> {
        check_cancelled(self.cancel)?;
        let filtered_targets = restore_targets(&mut left, &mut right, self.ignores_case);
        let rows = case::match_names(left.entries.keys(), right.entries.keys(), self.ignores_case);

        for row in rows {
            check_cancelled(self.cancel)?;
            let left_entry = row.left.as_ref().and_then(|name| left.entries.remove(name));
            let right_entry = row
                .right
                .as_ref()
                .and_then(|name| right.entries.remove(name));
            let Some((left_name, right_name)) = row
                .left
                .as_ref()
                .or(row.right.as_ref())
                .zip(row.right.as_ref().or(row.left.as_ref()))
            else {
                continue;
            };
            let paths = [dirs[0].join(left_name), dirs[1].join(right_name)];
            let rel_path = paths[0].clone();
            let clash = match (inherited, &row.clash) {
                (Some(above), own) => Some(CaseClash {
                    other: above.other.clone(),
                    copy: above.copy && own.as_ref().is_none_or(|own| own.1),
                    delete: above.delete && own.as_ref().is_none_or(|own| own.2),
                }),
                (None, Some((other, copy, delete))) => {
                    // A sibling on the same side, or the pair's other side.
                    let on_left = row.left.is_some() == *copy;
                    Some(CaseClash {
                        other: dirs[usize::from(!on_left)].join(other),
                        copy: *copy,
                        delete: *delete,
                    })
                }
                (None, None) => None,
            };
            let mut status = match (&left_entry, &right_entry) {
                (Some(left), Some(right)) => match compare_entries(
                    self.left_vfs,
                    left,
                    self.right_vfs,
                    right,
                    self.options,
                    self.fat_dates,
                    self.cancel,
                ) {
                    Ok(status) => status,
                    Err(error)
                        if own_trouble(&error, left, self.left_vfs)
                            || own_trouble(&error, right, self.right_vfs) =>
                    {
                        DiffStatus::Unreadable
                    }
                    Err(error) => return Err(error),
                },
                (Some(_), None) => DiffStatus::OnlyLeft,
                (None, Some(_)) => DiffStatus::OnlyRight,
                (None, None) => continue,
            };

            let too_deep =
                self.options.follow_links && dirs[0].components().count() >= MAX_FOLLOW_DEPTH;
            let can_descend = match (&left_entry, &right_entry) {
                (Some(left), Some(right)) => left.is_dir() && right.is_dir(),
                (Some(left), None) => left.is_dir(),
                (None, Some(right)) => right.is_dir(),
                (None, None) => false,
            };
            // The folders are listed before their row is made: one that
            // cannot be listed makes the row say so.
            let mut below = None;
            let mut pushed = (false, false);
            if self.options.recursive && !too_deep && can_descend {
                let left_child = left_entry.as_ref().filter(|entry| entry.is_dir());
                let right_child = right_entry.as_ref().filter(|entry| entry.is_dir());
                pushed = (
                    push_chain(
                        self.options,
                        left_child
                            .map(|entry| &entry.location)
                            .filter(|_| self.left_vfs.native_paths()),
                        left_chain,
                    ),
                    push_chain(
                        self.options,
                        right_child
                            .map(|entry| &entry.location)
                            .filter(|_| self.right_vfs.native_paths()),
                        right_chain,
                    ),
                );
                let left_listing = self.list_child(self.left_vfs, left_child, left_chain)?;
                let right_listing = self.list_child(self.right_vfs, right_child, right_chain)?;
                match left_listing.zip(right_listing) {
                    Some(listings) => below = Some(listings),
                    None => status = DiffStatus::Unreadable,
                }
            }
            if clash.is_some() && status != DiffStatus::Unreadable {
                status = DiffStatus::CaseClash;
            }
            (self.emit)(DiffItem {
                right_path: (paths[1] != rel_path).then(|| paths[1].clone()),
                rel_path,
                left: left_entry,
                right: right_entry,
                status,
                // What a filter leaves out is not written over unasked.
                action: if [&row.left, &row.right]
                    .into_iter()
                    .flatten()
                    .any(|name| filtered_targets.contains(name))
                {
                    SyncAction::Skip
                } else {
                    default_action(status)
                },
                left_via_link: left.links.contains(left_name),
                right_via_link: right.links.contains(right_name),
                clash: clash.clone(),
            });
            let result = check_cancelled(self.cancel).and_then(|()| match below {
                Some((left, right)) => {
                    self.walk(left, right, &paths, clash.as_ref(), left_chain, right_chain)
                }
                None => Ok(()),
            });
            if pushed.0 {
                left_chain.pop();
            }
            if pushed.1 {
                right_chain.pop();
            }
            result?;
        }
        Ok(())
    }

    /// The contents of the folder `entry` (nothing when there is none);
    /// `None` when it cannot be listed, which is that folder's own trouble.
    fn list_child(
        &self,
        vfs: &dyn Vfs,
        entry: Option<&Entry>,
        chain: &[DirId],
    ) -> Result<Option<Listing>, VfsError> {
        let Some(entry) = entry else {
            return Ok(Some(Listing::default()));
        };
        match read_directory(vfs, &entry.location, self.options, self.cancel, chain) {
            Ok(listing) => Ok(Some(listing)),
            Err(error) if own_trouble(&error, entry, vfs) => Ok(None),
            Err(error) => Err(error),
        }
    }
}

/// Whether `error` is about `entry` alone, not about the file system it is on
/// (a lost connection ends the comparison).
fn own_trouble(error: &VfsError, entry: &Entry, vfs: &dyn Vfs) -> bool {
    crate::parent_location(&entry.location).is_some_and(|parent| {
        crate::ops::concerns_entry_only(error, &entry.location, &parent, true, vfs)
    })
}

fn push_chain(options: &SyncOptions, child: Option<&Location>, chain: &mut Vec<DirId>) -> bool {
    if !options.follow_links {
        return false;
    }
    match child.and_then(dir_id) {
        Some(id) => {
            chain.push(id);
            true
        }
        None => false,
    }
}

/// The contents of one directory.
#[derive(Default)]
struct Listing {
    entries: BTreeMap<OsString, Entry>,
    /// The names of symlinks that were resolved (follow mode only).
    links: BTreeSet<OsString>,
    /// What the mask or "Ignore hidden" left out.
    left_out: BTreeMap<OsString, Entry>,
}

/// Lists again what a filter left out on one side under a name the other side
/// is compared with (a file with the hidden attribute on Windows, say): copying
/// that one writes over it. A side that ignores case (`ignores`) has it under
/// any spelling. Returns those names.
fn restore_targets(
    left: &mut Listing,
    right: &mut Listing,
    ignores: [bool; 2],
) -> BTreeSet<OsString> {
    let mut restored = BTreeSet::new();
    let found = |from: &Listing, to: &Listing, ignores: bool| {
        if to.left_out.is_empty() {
            return Vec::new();
        }
        let folded: HashSet<_> = if ignores {
            from.entries
                .keys()
                .map(|name| case::case_key(Path::new(name)))
                .collect()
        } else {
            HashSet::new()
        };
        to.left_out
            .keys()
            .filter(|name| {
                from.entries.contains_key(*name)
                    || (ignores && folded.contains(&case::case_key(Path::new(name))))
            })
            .cloned()
            .collect::<Vec<_>>()
    };
    let (to_left, to_right) = (
        found(right, left, ignores[0]),
        found(left, right, ignores[1]),
    );
    for (listing, names) in [(left, to_left), (right, to_right)] {
        for name in names {
            if let Some(entry) = listing.left_out.remove(&name) {
                listing.entries.insert(name.clone(), entry);
                restored.insert(name);
            }
        }
    }
    restored
}

/// Reads one directory; `chain` holds the directories being walked.
fn read_directory(
    vfs: &dyn Vfs,
    location: &Location,
    options: &SyncOptions,
    cancel: &CancelToken,
    chain: &[DirId],
) -> Result<Listing, VfsError> {
    let mut listing = Listing::default();
    let mut duplicate_name = false;
    vfs.read_dir(location, cancel, &mut |batch| {
        for mut entry in batch {
            if cancel.is_cancelled() {
                break;
            }
            if options.follow_links
                && vfs.native_paths()
                && let Some(resolved) = resolve_link(&entry, chain)
            {
                listing.links.insert(entry.name.clone());
                entry = resolved;
            }
            if options.ignore_hidden
                && (entry.attrs.hidden
                    // A leading dot hides only where that is the convention.
                    || (cfg!(not(windows)) && entry.name.to_string_lossy().starts_with('.'))
                    || entry.attrs.windows_flags & 0x2 != 0)
            {
                listing.left_out.insert(entry.name.clone(), entry);
                continue;
            }
            if !entry.is_dir()
                && options
                    .masks
                    .as_ref()
                    .is_some_and(|mask| !mask.matches(&entry.name.to_string_lossy()))
            {
                listing.left_out.insert(entry.name.clone(), entry);
                continue;
            }
            if listing.entries.insert(entry.name.clone(), entry).is_some() {
                duplicate_name = true;
            }
        }
    })?;
    check_cancelled(cancel)?;
    if duplicate_name {
        return Err(VfsError::Io {
            location: location.to_string(),
            source: std::io::Error::other(crate::i18n::gettext(
                "folder contains duplicate entry names",
            )),
        });
    }
    Ok(listing)
}

fn compare_entries(
    left_vfs: &dyn Vfs,
    left: &Entry,
    right_vfs: &dyn Vfs,
    right: &Entry,
    options: &SyncOptions,
    fat: [bool; 2],
    cancel: &CancelToken,
) -> Result<DiffStatus, VfsError> {
    if !same_kind(&left.kind, &right.kind) {
        return Ok(DiffStatus::TypeMismatch);
    }
    match (&left.kind, &right.kind) {
        (EntryKind::Dir, EntryKind::Dir) | (EntryKind::Special, EntryKind::Special) => {
            Ok(DiffStatus::Same)
        }
        (
            EntryKind::Symlink {
                target: left_target,
                broken: left_broken,
                ..
            },
            EntryKind::Symlink {
                target: right_target,
                broken: right_broken,
                ..
            },
        ) => {
            if left_target == right_target && left_broken == right_broken {
                Ok(DiffStatus::Same)
            } else {
                Ok(DiffStatus::Different)
            }
        }
        (EntryKind::File, EntryKind::File) => {
            let below_floor = same_below_fat_floor(
                left.modified,
                right.modified,
                fat,
                Duration::from_secs(options.ignore_dst_diff_seconds),
            );
            let matches = match options.by {
                CompareBy::Name => true,
                CompareBy::Size => left
                    .size
                    .zip(right.size)
                    .is_some_and(|(left, right)| left == right),
                CompareBy::Date => {
                    (below_floor
                        || dates_match(
                            left.modified,
                            right.modified,
                            options.ignore_dst_diff_seconds,
                        ))
                        && !sizes_differ(left.size, right.size)
                }
                CompareBy::Content => {
                    hash_file(left_vfs, &left.location, cancel)?
                        == hash_file(right_vfs, &right.location, cancel)?
                }
            };
            if matches {
                return Ok(DiffStatus::Same);
            }
            if below_floor {
                return Ok(DiffStatus::Different);
            }
            Ok(date_order(
                left.modified,
                right.modified,
                options.ignore_dst_diff_seconds,
            )
            .unwrap_or(DiffStatus::Different))
        }
        _ => Ok(DiffStatus::TypeMismatch),
    }
}

fn same_kind(left: &EntryKind, right: &EntryKind) -> bool {
    matches!(
        (left, right),
        (EntryKind::File, EntryKind::File)
            | (EntryKind::Dir, EntryKind::Dir)
            | (EntryKind::Symlink { .. }, EntryKind::Symlink { .. })
            | (EntryKind::Special, EntryKind::Special)
    )
}

/// Whether the sizes are known to differ: one that is unknown says nothing.
fn sizes_differ(left: Option<u64>, right: Option<u64>) -> bool {
    left.zip(right).is_some_and(|(left, right)| left != right)
}

fn dates_match(left: Option<SystemTime>, right: Option<SystemTime>, tolerance: u64) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => time_delta(left, right) <= Duration::from_secs(tolerance),
        _ => false,
    }
}

fn date_order(
    left: Option<SystemTime>,
    right: Option<SystemTime>,
    tolerance: u64,
) -> Option<DiffStatus> {
    let (Some(left), Some(right)) = (left, right) else {
        return None;
    };
    if time_delta(left, right) <= Duration::from_secs(tolerance) {
        None
    } else if left > right {
        Some(DiffStatus::Newer)
    } else {
        Some(DiffStatus::Older)
    }
}

fn time_delta(left: SystemTime, right: SystemTime) -> Duration {
    left.duration_since(right)
        .unwrap_or_else(|error| error.duration())
}

/// Compares one row again after its files changed (for example after the
/// compare view saved an edit): both sides are re-read and the status and
/// planned action are recomputed with the same rules and options as the full
/// comparison. Rows that exist on one side only are returned unchanged.
pub fn recompare(
    registry: &VfsRegistry,
    item: &DiffItem,
    options: &SyncOptions,
    cancel: &CancelToken,
) -> Result<DiffItem, VfsError> {
    let (Some(left), Some(right), false) = (
        &item.left,
        &item.right,
        item.status == DiffStatus::Unreadable,
    ) else {
        return Ok(item.clone());
    };
    let left_vfs = registry.resolve(&left.location);
    let right_vfs = registry.resolve(&right.location);
    let fresh = |vfs: &dyn Vfs, entry: &Entry, via_link: bool| -> Result<Entry, VfsError> {
        let stat = vfs.stat_with_cancel(&entry.location, cancel)?;
        if via_link
            && vfs.native_paths()
            && let Some(resolved) = resolve_link(&stat, &[])
        {
            return Ok(resolved);
        }
        Ok(stat)
    };
    let left = fresh(left_vfs.as_ref(), left, item.left_via_link)?;
    let right = fresh(right_vfs.as_ref(), right, item.right_via_link)?;
    let status = compare_entries(
        left_vfs.as_ref(),
        &left,
        right_vfs.as_ref(),
        &right,
        options,
        fat_dates(registry, &left.location, &right.location),
        cancel,
    )?;
    Ok(DiffItem {
        rel_path: item.rel_path.clone(),
        right_path: item.right_path.clone(),
        clash: item.clash.clone(),
        left: Some(left),
        right: Some(right),
        status,
        action: default_action(status),
        left_via_link: item.left_via_link,
        right_via_link: item.right_via_link,
    })
}

/// The action the engine suggests for a status.
#[must_use]
pub fn default_action(status: DiffStatus) -> SyncAction {
    match status {
        DiffStatus::OnlyLeft | DiffStatus::Newer => SyncAction::CopyToRight,
        DiffStatus::OnlyRight | DiffStatus::Older => SyncAction::CopyToLeft,
        DiffStatus::Same
        | DiffStatus::Different
        | DiffStatus::TypeMismatch
        | DiffStatus::Unreadable
        | DiffStatus::CaseClash => SyncAction::Skip,
    }
}

impl DiffItem {
    /// The action after the planned one when stepping through those that delete
    /// and replace nothing: copy to the right, copy to the left, skip. `None`
    /// when there is nothing harmless to step to (a type mismatch already at
    /// skip: each copy there would replace).
    #[must_use]
    pub fn next_action(&self) -> Option<SyncAction> {
        const CYCLE: [SyncAction; 3] = [
            SyncAction::CopyToRight,
            SyncAction::CopyToLeft,
            SyncAction::Skip,
        ];
        let start = CYCLE
            .iter()
            .position(|&action| action == self.action)
            .map_or(0, |position| position + 1);
        (0..CYCLE.len())
            .map(|offset| CYCLE[(start + offset) % CYCLE.len()])
            .find(|&action| {
                self.allows(action)
                    && action != self.action
                    && (action == SyncAction::Skip || self.status != DiffStatus::TypeMismatch)
            })
    }

    /// Whether `action` may be planned for this row. Mirrors what the results
    /// list offers: copying needs a source (on a type mismatch it means
    /// "replace": the other side is deleted first), deleting needs something on
    /// that side, and skipping is always valid.
    #[must_use]
    pub fn allows(&self, action: SyncAction) -> bool {
        if self.status == DiffStatus::Unreadable {
            return action == SyncAction::Skip;
        }
        let (copy, delete) = self
            .clash
            .as_ref()
            .map_or((true, true), |clash| (clash.copy, clash.delete));
        match action {
            SyncAction::CopyToRight => copy && self.left.is_some(),
            SyncAction::CopyToLeft => copy && self.right.is_some(),
            SyncAction::DeleteLeft => delete && self.left.is_some(),
            SyncAction::DeleteRight => delete && self.right.is_some(),
            SyncAction::Skip => true,
        }
    }

    /// The path below the root of `side`, as that side spells it (where it has
    /// no item, where a copy would put it).
    #[must_use]
    pub fn path_on(&self, side: Side) -> &Path {
        match (side, &self.right_path) {
            (Side::Right, Some(path)) => path,
            _ => &self.rel_path,
        }
    }

    /// The path of the item as it is: of the left one, else of the right one.
    #[must_use]
    pub fn shown_path(&self) -> &Path {
        self.path_on(if self.left.is_some() {
            Side::Left
        } else {
            Side::Right
        })
    }

    /// The name a copy gives the destination: the source's, where the pair
    /// spells the two differently. `None` for every other row and action.
    #[must_use]
    pub fn new_name(&self) -> Option<&OsStr> {
        let (from, to) = match self.action {
            SyncAction::CopyToRight => (Side::Left, Side::Right),
            SyncAction::CopyToLeft => (Side::Right, Side::Left),
            _ => return None,
        };
        self.spellings()?;
        let name = self.path_on(from).file_name()?;
        (self.path_on(to).file_name() != Some(name)).then_some(name)
    }

    /// The planned copy changes only the spelling of the destination: the two
    /// are the same otherwise.
    #[must_use]
    pub fn only_renames(&self) -> bool {
        self.status == DiffStatus::Same && self.new_name().is_some()
    }

    /// The two paths of a pair that the sides spell differently.
    #[must_use]
    pub fn spellings(&self) -> Option<(&Path, &Path)> {
        match (&self.left, &self.right, &self.right_path) {
            (Some(_), Some(_), Some(right)) => Some((&self.rel_path, right)),
            _ => None,
        }
    }
}

impl DiffItem {
    /// The row is a type mismatch whose planned action copies one side over the
    /// other: the target entry is deleted and the source copied in its place.
    #[must_use]
    pub fn is_replace(&self) -> bool {
        self.status == DiffStatus::TypeMismatch
            && matches!(
                self.action,
                SyncAction::CopyToRight | SyncAction::CopyToLeft
            )
    }

    /// The side entry that a replace removes (the target of the copy).
    fn replace_target(&self) -> Option<&Entry> {
        match self.action {
            SyncAction::CopyToRight => self.right.as_ref(),
            SyncAction::CopyToLeft => self.left.as_ref(),
            _ => None,
        }
    }
}

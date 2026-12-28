//! Disk usage: where has the space gone?
//!
//! The core of the "disk usage" tool, free of any UI. Four parts:
//!
//! - [`scan`] / [`start_scan`] walk a directory through a [`Vfs`](crate::Vfs) (local,
//!   archive or remote) on a worker thread, cancellable, with throttled progress, and
//!   build a compact, immutable [`UsageTree`] of totals.
//! - [`UsageTree::top`] answers "the biggest `n` things" in two modes: the direct
//!   children of a directory ([`UsageMode::Children`]) or the biggest items (files and
//!   folders) anywhere below it ([`UsageMode::AnyLevel`]), each with an aggregate
//!   "Others" row and a share of the total. Entering Others lists the next `n`
//!   ([`UsageTree::top_page`], [`OTHERS_SEGMENT`]); changing the count or the mode
//!   keeps the page number, clamped to the last page.
//! - [`UsageCache`] keeps finished trees, answers sub-directory browsing without a
//!   rescan and keeps totals right after delete/move operations
//!   ([`UsageCache::apply_removed`], [`UsageCache::apply_moved`]).
//! - [`UsageVfs`] is a read-only virtual listing for a panel. Its entries keep their
//!   real locations (so copy, move and delete in the panel act on the real files, as
//!   with search results) and carry the `app.usage.*` properties.
//!
//! # Semantics
//!
//! - **Measure.** Every node stores both the apparent size (`size`) and the allocated
//!   size (`unix.allocated`, `st_blocks * 512`); [`SizeMeasure`] only selects which one
//!   is reported, so switching it never needs a rescan. Where the allocated size is
//!   unknown (archives, remote, Windows for now) the apparent size stands in for
//!   files. A directory's own allocated size counts (like `du`); its apparent size is
//!   never counted.
//! - **Links.** [`LinkPolicy::DontFollow`] counts a symbolic link as itself (its own
//!   few bytes) and never enters it. [`LinkPolicy::Follow`] resolves links of local
//!   locations (other back ends cannot resolve them and are never followed): a link to
//!   a file counts the target's size, a link to a directory is entered. Directories are
//!   remembered by `(unix.dev, unix.inode)`, so a directory reachable twice (a link
//!   loop, a bind mount) is entered once; its second appearance is a node flagged
//!   [`UsageTree::is_duplicate`] with no size. Without device and inode (Windows,
//!   archives) directories are not deduplicated, which is safe because such trees
//!   cannot contain loops unless links are followed, and following is local-only.
//! - **Hard links.** A file with `unix.nlink > 1` is counted once per `(dev, inode)`;
//!   the other names are listed with size 0 and flagged duplicate. Which name carries
//!   the size is the first one the scan meets (unspecified).
//! - **Mounts.** [`MountPolicy::StayOnFileSystem`] enters only directories on the
//!   root's device (`unix.dev`); a mount point below is kept as an empty node flagged
//!   [`UsageTree::is_mount_point`] so the user can see it exists. `Skip` omits mount
//!   points entirely, `Cross` enters them. Back ends without `unix.dev` never see a
//!   mount boundary.
//! - **Errors.** A directory that cannot be listed is counted (flag
//!   [`UsageTree::is_unreadable`], total [`UsageTree::errors`]) and the scan goes on;
//!   only the root failing or cancellation fail the scan.
//!
//! # Memory and limits
//!
//! A node is 48 bytes plus one interned name per distinct file name (an `Arc<OsStr>`,
//! about 40 bytes for short names); one million entries take roughly 100 MB. The scan
//! stops adding nodes at [`UsageOptions::entry_limit`] (default 4 million) and marks
//! the tree [`UsageSummary::truncated`]. Node ids are `u32`, and per-node counters
//! saturate. While scanning, only the entries of one directory at a time are held
//! beyond the tree itself, plus the stack of pending directories and the sets of
//! visited directories and multi-linked files.
//!
//! # Shares
//!
//! The share of an item is `size / total of the whole folder` (all its items, on every
//! page, so bars stay comparable across pages; Others is the rest),
//! reported in per-mille (0..=1000) and rounded with the largest-remainder rule so the
//! shares of all items add up to exactly 1000 (all 0 when the total is 0). In the
//! any-level mode items overlap and each share is `size / size of the folder`.

mod cache;
mod config;
mod scan;
mod tree;
mod vfs;

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::Location;

pub use cache::{
    OTHERS_SEGMENT, Resolved, UsageCache, UsageId, UsagePath, parent_usage_location,
    parse_usage_location, usage_location,
};
pub use config::{DiskUsageConfig, MAX_TOP, MIN_TOP};
pub use scan::{UsageEvent, UsageProgress, UsageScan, scan, start_scan};
pub use tree::{NodeId, UsageItem, UsageOthers, UsageTop, UsageTree};
pub use vfs::{
    APP_USAGE_COUNT, APP_USAGE_FILES, APP_USAGE_OTHERS, APP_USAGE_PATH, APP_USAGE_SHARE,
    APP_USAGE_SIZE, NAMESPACE, Resolver, UsageVfs, usage_descriptors,
};

/// Orders the entries of a usage listing: the biggest first, ties by name, the "Others"
/// row last. Entries without usage properties count as size 0.
pub fn sort_entries(entries: &mut [std::sync::Arc<crate::Entry>]) {
    use crate::property::PropertyValue;
    let key = |entry: &crate::Entry| {
        let others = matches!(
            entry.extra.get(APP_USAGE_OTHERS),
            Some(PropertyValue::Bool(true))
        );
        let size = match entry.extra.get(APP_USAGE_SIZE) {
            Some(PropertyValue::Size(size)) => *size,
            _ => 0,
        };
        (others, std::cmp::Reverse(size))
    };
    let names = crate::name_order::NameOrder::current();
    entries.sort_by(|left, right| {
        key(left)
            .cmp(&key(right))
            .then_with(|| names.compare_names(&left.name, &right.name, true))
            .then_with(|| left.location.to_string().cmp(&right.location.to_string()))
    });
}

/// What the listing shows for a directory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageMode {
    /// The biggest items (files and folders) anywhere below the directory, regardless of
    /// depth. A folder and items inside it can both be listed, so their sizes overlap:
    /// shares are relative to the directory's total and "Others" only counts what no
    /// listed item contains. The value is `any_level` in the config.
    AnyLevel,
    /// The direct children of the directory, each with the total of everything below
    /// it.
    #[default]
    #[serde(other)]
    Children,
}

/// How symbolic links are treated; see the module documentation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkPolicy {
    /// Links of local locations are resolved, with loop protection.
    Follow,
    /// A link counts as itself and is never entered.
    #[default]
    #[serde(other)]
    DontFollow,
}

/// How mount points (directories on another device) are treated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MountPolicy {
    /// Enter every file system below the root.
    Cross,
    /// Leave mount points out of the tree altogether.
    Skip,
    /// Do not enter other file systems; a mount point stays in the tree as an empty
    /// node flagged [`UsageTree::is_mount_point`].
    #[default]
    #[serde(other)]
    StayOnFileSystem,
}

/// Which size is reported.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SizeMeasure {
    /// The disk space occupied (`unix.allocated`); falls back to the apparent size per
    /// file where unknown.
    Allocated,
    /// The length of the files (`size`). The default, also for unknown values.
    #[default]
    #[serde(other)]
    Apparent,
}

/// Everything the dialog asks for.
///
/// Only `root`, `links`, `mounts` and `entry_limit` change what a scan finds; `top`,
/// `mode` and `measure` are view options. The cache is keyed by the first group, so
/// changing a view option never rescans.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageOptions {
    pub root: Location,
    /// How many items to list before the "Others" row.
    pub top: usize,
    pub mode: UsageMode,
    pub links: LinkPolicy,
    pub mounts: MountPolicy,
    pub measure: SizeMeasure,
    /// The scan stops adding nodes after this many entries.
    pub entry_limit: usize,
}

/// The default number of listed items.
pub const DEFAULT_TOP: usize = 20;
/// The default [`UsageOptions::entry_limit`].
pub const DEFAULT_ENTRY_LIMIT: usize = 4_000_000;
/// The shortest time between two progress events of a scan.
pub const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

impl UsageOptions {
    /// The defaults for `root`: top 20 children, links not followed, stay on the file
    /// system, allocated size.
    pub fn new(root: Location) -> Self {
        Self {
            root,
            top: DEFAULT_TOP,
            mode: UsageMode::default(),
            links: LinkPolicy::default(),
            mounts: MountPolicy::default(),
            measure: SizeMeasure::default(),
            entry_limit: DEFAULT_ENTRY_LIMIT,
        }
    }

    /// The part of the options that determines what a scan finds (the cache key).
    pub fn scan_key(&self) -> ScanKey {
        ScanKey {
            root: self.root.clone(),
            links: self.links,
            mounts: self.mounts,
        }
    }

    pub fn view(&self) -> UsageView {
        UsageView {
            top: self.top,
            mode: self.mode,
            measure: self.measure,
        }
    }
}

/// The scan-affecting options plus the root: what identifies a cached tree.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ScanKey {
    pub root: Location,
    pub links: LinkPolicy,
    pub mounts: MountPolicy,
}

/// How a tree is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct UsageView {
    pub top: usize,
    pub mode: UsageMode,
    pub measure: SizeMeasure,
}

impl Default for UsageView {
    fn default() -> Self {
        Self {
            top: DEFAULT_TOP,
            mode: UsageMode::default(),
            measure: SizeMeasure::default(),
        }
    }
}

/// What a finished scan found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UsageSummary {
    /// Nodes in the tree, the root included.
    pub entries: u64,
    pub files: u64,
    pub directories: u64,
    /// Total apparent size.
    pub apparent: u64,
    /// Total allocated size.
    pub allocated: u64,
    /// Directories that could not be listed.
    pub unreadable_directories: u64,
    /// Mount points not entered (or skipped).
    pub other_file_systems: u64,
    /// Hard-link names and directories reached twice that were not counted again.
    pub duplicates: u64,
    /// The entry limit was reached, so the totals are a lower bound.
    pub truncated: bool,
    pub elapsed: Duration,
}

#[cfg(test)]
mod tests;

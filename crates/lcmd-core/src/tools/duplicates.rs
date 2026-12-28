//! Finding duplicate files.
//!
//! [`find`] walks folders through the VFS, groups the regular files by size and
//! then, for [`Criteria::SameContent`], narrows every group of two or more files
//! down in two steps: a hash of the first [`PARTIAL_BYTES`] of each file, and the
//! hash of the whole file only for the files that still share a partial hash with
//! another one. Files of a size nothing else has are never opened. The hash is
//! BLAKE3 from [`crate::checksum`]. [`Criteria::NameAndSize`] compares names and
//! sizes only and reads nothing.
//!
//! What counts as one file:
//!
//! - symbolic links and special files are skipped, so a file and a link to it
//!   are never reported as duplicates (nothing is followed);
//! - on Unix, names of one inode (hard links) count once;
//! - empty files are skipped unless [`DuplicateOptions::min_size`] is 0, because
//!   every empty file equals every other one;
//! - hidden files are skipped unless [`DuplicateOptions::include_hidden`] is set;
//! - a file reachable from two of the given roots is listed once.
//!
//! Unreadable folders and files are skipped and listed in
//! [`DuplicateReport::unreadable`]. Memory grows with the number of files found,
//! never with their sizes: only a file's entry and the partial hashes of files
//! that share a size are kept.
//!
//! [`FindDuplicates`] runs the search as a job. Its result is a
//! [`DuplicateReport`] the UI turns into a virtual folder: [`DuplicateReport::entries`]
//! returns one entry per file, tagged with the [`keys::GROUP`] number and the
//! [`keys::PATH`] to show, in the order [`sort_entries`] keeps. [`marks`] picks
//! the rows to mark for "all but the first / newest of each group".

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::io::Read;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::checksum::{Algorithm, hash_reader};
use crate::entry::{Entry, EntryKey, EntryKind};
use crate::i18n::gettext;
use crate::jobs::FailureText;
use crate::jobs::{JobCtx, JobError, JobKind, JobPhase, JobProgress, Operation, Outcome, Plan};
use crate::name_order::NameOrder;
use crate::policy::FsOperation;
use crate::property::{PropertyKey, PropertyValue, keys as property_keys};
use crate::vfs::CancelToken;
use crate::{Location, VfsError, VfsRegistry};

/// Prefix of the ids of the virtual folders that show results.
pub const NAMESPACE: &str = "duplicates-";

/// How much of the start of a file the first comparison reads.
pub const PARTIAL_BYTES: u64 = 64 * 1024;

/// The smallest file a search looks at unless told otherwise: empty files are
/// never duplicates of each other.
pub const DEFAULT_MIN_SIZE: u64 = 1;

/// How often progress is reported while working through many small files.
const REPORT_INTERVAL: Duration = Duration::from_millis(80);

/// The id of the Group column a panel adds to the view mode while it shows results.
pub const GROUP_COLUMN: &str = "duplicate-group";

/// Extra properties of the rows of a result folder.
pub mod keys {
    /// The group number (1-based, text of the Group column); `UInt`.
    pub const GROUP: &str = "duplicates.group";
    /// The full path (address) of the file, shown as the row's name; text.
    pub const PATH: &str = "duplicates.path";
}

/// Whether `location` is a result folder of a duplicate search.
#[must_use]
pub fn is_results_location(location: &Location) -> bool {
    matches!(location, Location::Virtual { id } if id.starts_with(NAMESPACE))
}

/// What makes two files duplicates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Criteria {
    /// The same bytes, whatever the names (the default).
    #[default]
    SameContent,
    /// The same name and size; reads no file, so it is fast but can be wrong.
    NameAndSize,
}

/// What to search.
#[derive(Clone, Debug)]
pub struct DuplicateOptions {
    /// The folders to search recursively; a file is looked at as it is.
    pub roots: Vec<Location>,
    pub criteria: Criteria,
    /// Files smaller than this many bytes are ignored. [`DEFAULT_MIN_SIZE`]
    /// leaves out empty files; 0 includes them (all empty files then form one group).
    pub min_size: u64,
    pub include_hidden: bool,
}

impl DuplicateOptions {
    #[must_use]
    pub fn new(roots: Vec<Location>) -> Self {
        Self {
            roots,
            criteria: Criteria::default(),
            min_size: DEFAULT_MIN_SIZE,
            include_hidden: false,
        }
    }
}

/// The two stages a search reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Walking the folders; only the number of files found is known.
    Listing,
    /// Hashing candidates; totals are known (and grow when the full hashes are
    /// added after the partial ones).
    Hashing,
}

/// Progress of [`find`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Progress {
    pub phase: Phase,
    pub files_done: u64,
    pub files_total: u64,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub current: Option<Location>,
}

/// Files that are the same.
#[derive(Clone, Debug)]
pub struct DuplicateGroup {
    /// The size of each file.
    pub size: u64,
    /// Two or more files, by path.
    pub files: Vec<Entry>,
}

impl DuplicateGroup {
    /// Space that deleting all but one file frees.
    #[must_use]
    pub fn wasted(&self) -> u64 {
        self.size * (self.files.len() as u64).saturating_sub(1)
    }
}

/// Counts for the summary of a result.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub groups: usize,
    pub files: usize,
    /// Space that deleting all but one file of each group frees.
    pub wasted: u64,
}

/// The outcome of a search.
#[derive(Clone, Debug, Default)]
pub struct DuplicateReport {
    /// By wasted space, the largest first.
    pub groups: Vec<DuplicateGroup>,
    /// Folders and files that could not be read, and were skipped.
    pub unreadable: Vec<JobError>,
    /// Files that were looked at (after the size, hidden and link rules).
    pub files_seen: u64,
    /// Names of an inode that was already counted (Unix hard links).
    pub hard_links: u64,
}

impl DuplicateReport {
    #[must_use]
    pub fn summary(&self) -> Summary {
        Summary {
            groups: self.groups.len(),
            files: self.groups.iter().map(|group| group.files.len()).sum(),
            wasted: self.groups.iter().map(DuplicateGroup::wasted).sum(),
        }
    }

    /// One entry per file for a result folder, group after group. Each carries
    /// the properties of its file plus [`keys::GROUP`] and [`keys::PATH`].
    #[must_use]
    pub fn entries(&self) -> Vec<Entry> {
        self.groups
            .iter()
            .enumerate()
            .flat_map(|(index, group)| {
                let number = index as u64 + 1;
                group.files.iter().map(move |file| tagged(file, number))
            })
            .collect()
    }
}

fn tagged(entry: &Entry, group: u64) -> Entry {
    let mut pairs: Vec<(PropertyKey, PropertyValue)> = entry
        .extra
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    pairs.push((
        PropertyKey::from_static(keys::GROUP),
        PropertyValue::UInt(group),
    ));
    pairs.push((
        PropertyKey::from_static(keys::PATH),
        PropertyValue::text(entry.location.to_string()),
    ));
    Entry {
        extra: pairs.into_iter().collect(),
        ..entry.clone()
    }
}

/// The group number of a result row.
#[must_use]
pub fn group_of(entry: &Entry) -> Option<u64> {
    match entry.extra.get(keys::GROUP) {
        Some(PropertyValue::UInt(group)) => Some(*group),
        _ => None,
    }
}

/// The address a result row shows as its name.
#[must_use]
pub fn path_of(entry: &Entry) -> Option<String> {
    match entry.extra.get(keys::PATH) {
        Some(PropertyValue::Text(path)) => Some(path.to_string()),
        _ => None,
    }
}

/// Orders result rows by group, then path: the order a result folder keeps
/// whatever the panel's sort is, so a group stays together.
pub fn sort_entries(entries: &mut [Arc<Entry>]) {
    let names = NameOrder::current();
    entries.sort_by(|left, right| {
        let group = |entry: &Entry| group_of(entry).unwrap_or(u64::MAX);
        group(left)
            .cmp(&group(right))
            .then_with(|| by_path(&names, left, right))
    });
}

/// The order of the paths of two result rows, as names are read.
fn by_path(names: &NameOrder, left: &Entry, right: &Entry) -> std::cmp::Ordering {
    let path = |entry: &Entry| path_of(entry).unwrap_or_else(|| entry.location.to_string());
    names.compare_paths(Path::new(&path(left)), Path::new(&path(right)))
}

/// Which file of each group stays unmarked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keep {
    /// The first by path.
    First,
    /// The one modified last (the first by path when dates are equal or unknown).
    Newest,
}

/// The rows to mark so that one file of each group stays unmarked.
#[must_use]
pub fn marks(entries: &[Arc<Entry>], keep: Keep) -> Vec<EntryKey> {
    let mut groups: BTreeMap<u64, Vec<&Arc<Entry>>> = BTreeMap::new();
    for entry in entries {
        if let Some(group) = group_of(entry) {
            groups.entry(group).or_default().push(entry);
        }
    }
    let mut picked = Vec::new();
    let names = NameOrder::current();
    for rows in groups.values_mut() {
        rows.sort_by(|left, right| by_path(&names, left, right));
        let kept = match keep {
            Keep::First => 0,
            // `max_by_key` returns the last maximum: search from the end so the
            // first of equally new files wins.
            Keep::Newest => rows
                .iter()
                .enumerate()
                .rev()
                .max_by_key(|(_, entry)| entry.modified)
                .map_or(0, |(index, _)| index),
        };
        picked.extend(
            rows.iter()
                .enumerate()
                .filter(|(index, _)| *index != kept)
                .map(|(_, entry)| entry.key()),
        );
    }
    picked
}

/// The groups of a result that have every copy marked, as a delete finds them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FullyMarked {
    /// One file of each such group, the first by path as [`Keep::First`] takes
    /// it: unmarking these leaves a copy of every file.
    pub keepers: Vec<EntryKey>,
    /// Groups of which no copy would be left.
    pub lost: usize,
    /// Groups of which only copies survive that are marked but not acted on
    /// (a filter hides them).
    pub hidden: usize,
}

/// The groups of the result `rows` (all of them, shown or not) that a delete
/// takes a file of and leaves no unmarked file: each of their rows is among the
/// `deleted` ones or is `marked_hidden`.
#[must_use]
pub fn fully_marked(
    rows: &[Arc<Entry>],
    deleted: impl Fn(&EntryKey) -> bool,
    marked_hidden: impl Fn(&EntryKey) -> bool,
) -> FullyMarked {
    let mut groups: BTreeMap<u64, Vec<&Arc<Entry>>> = BTreeMap::new();
    for entry in rows {
        if let Some(group) = group_of(entry) {
            groups.entry(group).or_default().push(entry);
        }
    }
    let mut found = FullyMarked::default();
    for rows in groups.values() {
        let (mut taken, mut hidden) = (0, 0);
        for entry in rows {
            let key = entry.key();
            if deleted(&key) {
                taken += 1;
            } else if marked_hidden(&key) {
                hidden += 1;
            }
        }
        if taken == 0 || taken + hidden < rows.len() {
            continue;
        }
        if hidden == 0 {
            found.lost += 1;
        } else {
            found.hidden += 1;
        }
        let first = rows
            .iter()
            .min_by_key(|entry| path_of(entry).unwrap_or_else(|| entry.location.to_string()));
        found.keepers.extend(first.map(|entry| entry.key()));
    }
    found
}

// ----------------------------------------------------------------------------
// Searching

/// Reports progress at most every [`REPORT_INTERVAL`], and always when asked to.
struct Reporter<'a> {
    sink: &'a mut dyn FnMut(&Progress),
    last: Option<Instant>,
    progress: Progress,
}

impl<'a> Reporter<'a> {
    fn new(sink: &'a mut dyn FnMut(&Progress)) -> Self {
        Self {
            sink,
            last: None,
            progress: Progress {
                phase: Phase::Listing,
                files_done: 0,
                files_total: 0,
                bytes_done: 0,
                bytes_total: 0,
                current: None,
            },
        }
    }

    fn emit(&mut self) {
        self.last = Some(Instant::now());
        (self.sink)(&self.progress);
    }

    fn tick(&mut self) {
        if self
            .last
            .is_none_or(|last| last.elapsed() >= REPORT_INTERVAL)
        {
            self.emit();
        }
    }
}

/// A file kept for comparing: the entry of the listing and its size.
struct Candidate {
    entry: Entry,
    size: u64,
}

struct Listed {
    /// Groups of two or more files of one size, the smallest size first.
    same_size: Vec<(u64, Vec<Candidate>)>,
    unreadable: Vec<JobError>,
    files_seen: u64,
    hard_links: u64,
}

/// Drops duplicate roots and roots below another root, so no file is listed twice.
fn distinct_roots(roots: &[Location]) -> Vec<Location> {
    let below = |inner: &Location, outer: &Location| match (inner, outer) {
        (Location::Local(inner), Location::Local(outer)) => inner.starts_with(outer),
        _ => inner == outer,
    };
    roots
        .iter()
        .enumerate()
        .filter(|(index, root)| {
            !roots.iter().enumerate().any(|(other_index, other)| {
                other_index != *index
                    && below(root, other)
                    && (!below(other, root) || other_index < *index)
            })
        })
        .map(|(_, root)| root.clone())
        .collect()
}

fn job_error(location: &Location, error: &VfsError) -> JobError {
    JobError {
        location: location.clone(),
        message: FailureText::of(error),
    }
}

fn inode_of(entry: &Entry) -> Option<(u64, u64)> {
    let linked = matches!(
        entry.property(property_keys::UNIX_NLINK),
        Some(PropertyValue::UInt(count)) if count > 1
    );
    if !linked {
        return None;
    }
    match (
        entry.property(property_keys::UNIX_DEV),
        entry.property(property_keys::UNIX_INODE),
    ) {
        (Some(PropertyValue::UInt(device)), Some(PropertyValue::UInt(inode))) => {
            Some((device, inode))
        }
        _ => None,
    }
}

fn list(
    options: &DuplicateOptions,
    registry: &VfsRegistry,
    cancel: &CancelToken,
    reporter: &mut Reporter<'_>,
) -> Result<Listed, VfsError> {
    let mut by_size: HashMap<u64, Vec<Candidate>> = HashMap::new();
    let mut unreadable = Vec::new();
    let mut files_seen = 0_u64;
    let mut hard_links = 0_u64;
    let mut inodes: HashSet<(u64, u64)> = HashSet::new();
    let mut pending: Vec<Location> = Vec::new();

    let mut consider =
        |entry: Entry, by_size: &mut HashMap<u64, Vec<Candidate>>, reporter: &mut Reporter<'_>| {
            let size = entry.size.unwrap_or(0);
            if size < options.min_size {
                return;
            }
            if let Some(inode) = inode_of(&entry)
                && !inodes.insert(inode)
            {
                hard_links += 1;
                return;
            }
            files_seen += 1;
            reporter.progress.files_done = files_seen;
            by_size
                .entry(size)
                .or_default()
                .push(Candidate { entry, size });
        };

    reporter.emit();
    for root in distinct_roots(&options.roots) {
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        match registry.resolve(&root).stat_with_cancel(&root, cancel) {
            Ok(entry) if entry.is_dir_like() => pending.push(root),
            Ok(entry) if matches!(entry.kind, EntryKind::File) => {
                if options.include_hidden || !entry.attrs.hidden {
                    consider(entry, &mut by_size, reporter);
                }
            }
            Ok(_) => {}
            Err(VfsError::Cancelled) => return Err(VfsError::Cancelled),
            Err(error) => unreadable.push(job_error(&root, &error)),
        }
    }
    while let Some(folder) = pending.pop() {
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        reporter.progress.current = Some(folder.clone());
        reporter.tick();
        let mut children: Vec<Entry> = Vec::new();
        let result = registry
            .resolve(&folder)
            .read_dir(&folder, cancel, &mut |batch| children.extend(batch));
        match result {
            Ok(()) => {}
            Err(VfsError::Cancelled) => return Err(VfsError::Cancelled),
            Err(error) => {
                // What was listed before the error is still worth comparing.
                unreadable.push(job_error(&folder, &error));
            }
        }
        for entry in children {
            if !options.include_hidden && entry.attrs.hidden {
                continue;
            }
            match entry.kind {
                EntryKind::Dir => pending.push(entry.location),
                EntryKind::File => consider(entry, &mut by_size, reporter),
                // Links are never followed and special files have no content.
                EntryKind::Symlink { .. } | EntryKind::Special => {}
            }
        }
    }
    let mut same_size: Vec<(u64, Vec<Candidate>)> = by_size
        .into_iter()
        .filter(|(_, files)| files.len() >= 2)
        .collect();
    same_size.sort_by_key(|(size, _)| *size);
    Ok(Listed {
        same_size,
        unreadable,
        files_seen,
        hard_links,
    })
}

/// Hashes the first `limit` bytes of the file (all of it without a limit) and
/// checks that as many bytes as expected were there.
fn hash_file(
    registry: &VfsRegistry,
    candidate: &Candidate,
    limit: u64,
    cancel: &CancelToken,
    reporter: &mut Reporter<'_>,
) -> Result<String, VfsError> {
    let location = &candidate.entry.location;
    let vfs = registry.resolve(location);
    let mut input = vfs.open_read_with_cancel(location, cancel)?;
    let expected = candidate.size.min(limit);
    let mut read = 0_u64;
    let mut reader = (&mut input).take(limit);
    let digest = hash_reader(&mut reader, Algorithm::Blake3, cancel, &mut |count| {
        read += count;
        reporter.progress.bytes_done += count;
        reporter.tick();
    })
    .map_err(|error| match error {
        VfsError::Io { source, .. } => VfsError::from_io(&location.to_string(), source),
        VfsError::NotFound(_) => VfsError::NotFound(location.to_string()),
        VfsError::PermissionDenied(_) => VfsError::PermissionDenied(location.to_string()),
        other => other,
    })?;
    if read != expected {
        return Err(VfsError::Io {
            location: location.to_string(),
            source: std::io::Error::other(gettext("the file changed while it was read")),
        });
    }
    Ok(digest)
}

/// Hashes every candidate (`limit` bytes each) and keeps the buckets of two or
/// more files with one digest. Unreadable files are dropped and noted.
fn bucket_by_hash(
    registry: &VfsRegistry,
    files: Vec<Candidate>,
    limit: u64,
    cancel: &CancelToken,
    reporter: &mut Reporter<'_>,
    unreadable: &mut Vec<JobError>,
) -> Result<Vec<Vec<Candidate>>, VfsError> {
    let mut buckets: HashMap<String, Vec<Candidate>> = HashMap::new();
    for candidate in files {
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        reporter.progress.current = Some(candidate.entry.location.clone());
        reporter.tick();
        match hash_file(registry, &candidate, limit, cancel, reporter) {
            Ok(digest) => buckets.entry(digest).or_default().push(candidate),
            Err(VfsError::Cancelled) => return Err(VfsError::Cancelled),
            Err(error) => unreadable.push(job_error(&candidate.entry.location, &error)),
        }
        reporter.progress.files_done += 1;
    }
    Ok(buckets
        .into_values()
        .filter(|bucket| bucket.len() >= 2)
        .collect())
}

fn into_group(size: u64, files: Vec<Candidate>) -> DuplicateGroup {
    let mut files: Vec<Entry> = files.into_iter().map(|candidate| candidate.entry).collect();
    files.sort_by_cached_key(|entry| entry.location.to_string());
    DuplicateGroup { size, files }
}

/// By wasted space, the largest first; ties by size, then by the first path.
fn sort_groups(groups: &mut [DuplicateGroup]) {
    groups.sort_by(|left, right| {
        right
            .wasted()
            .cmp(&left.wasted())
            .then(right.size.cmp(&left.size))
            .then_with(|| {
                left.files[0]
                    .location
                    .to_string()
                    .cmp(&right.files[0].location.to_string())
            })
    });
}

/// The groups of result rows (entries tagged with [`keys::GROUP`]), in group
/// order. Rows without a group number are ignored.
#[must_use]
pub fn groups_of(entries: &[Arc<Entry>]) -> Vec<DuplicateGroup> {
    let mut by_group: BTreeMap<u64, Vec<Entry>> = BTreeMap::new();
    for entry in entries {
        if let Some(group) = group_of(entry) {
            by_group.entry(group).or_default().push((**entry).clone());
        }
    }
    by_group
        .into_values()
        .map(|mut files| {
            files.sort_by_cached_key(|entry| entry.location.to_string());
            DuplicateGroup {
                size: files[0].size.unwrap_or(0),
                files,
            }
        })
        .collect()
}

/// Whether the file now differs from what the result recorded.
fn changed(old: &Entry, now: &Entry) -> bool {
    old.size != now.size || old.modified != now.modified
}

/// Checks the files of `group` again: gone files and files that are no longer
/// regular files leave; files whose size or modification time changed are
/// compared again and regrouped; the rest keep their group, nothing is re-read
/// for them but one reference file when a changed file has to be compared.
fn refresh_group(
    registry: &VfsRegistry,
    group: DuplicateGroup,
    criteria: Criteria,
    cancel: &CancelToken,
    reporter: &mut Reporter<'_>,
    unreadable: &mut Vec<JobError>,
    out: &mut Vec<DuplicateGroup>,
) -> Result<(), VfsError> {
    let mut unchanged: Vec<Candidate> = Vec::new();
    let mut modified: Vec<Candidate> = Vec::new();
    for old in group.files {
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        match registry
            .resolve(&old.location)
            .stat_with_cancel(&old.location, cancel)
        {
            Ok(now) if matches!(now.kind, EntryKind::File) => {
                let candidate = Candidate {
                    size: now.size.unwrap_or(0),
                    entry: now.clone(),
                };
                if changed(&old, &now) {
                    modified.push(candidate);
                } else {
                    unchanged.push(candidate);
                }
            }
            // Gone, or a folder or link now: no longer a duplicate.
            Ok(_) => {}
            Err(missing) if missing.is_not_found() => {}
            Err(VfsError::Cancelled) => return Err(VfsError::Cancelled),
            Err(error) => unreadable.push(job_error(&old.location, &error)),
        }
    }
    if modified.is_empty() {
        if unchanged.len() >= 2 {
            out.push(into_group(group.size, unchanged));
        }
        return Ok(());
    }
    match criteria {
        Criteria::NameAndSize => {
            let mut by_key: HashMap<(u64, OsString), Vec<Candidate>> = HashMap::new();
            for candidate in unchanged.into_iter().chain(modified) {
                by_key
                    .entry((candidate.size, candidate.entry.name.clone()))
                    .or_default()
                    .push(candidate);
            }
            out.extend(
                by_key
                    .into_iter()
                    .filter(|(_, files)| files.len() >= 2)
                    .map(|((size, _), files)| into_group(size, files)),
            );
        }
        Criteria::SameContent => {
            let mut buckets: HashMap<String, Vec<Candidate>> = HashMap::new();
            // One unchanged file stands for all of them.
            while !unchanged.is_empty() {
                match hash_file(registry, &unchanged[0], u64::MAX, cancel, reporter) {
                    Ok(digest) => {
                        buckets.insert(digest, std::mem::take(&mut unchanged));
                    }
                    Err(VfsError::Cancelled) => return Err(VfsError::Cancelled),
                    Err(error) => {
                        let gone = unchanged.remove(0);
                        unreadable.push(job_error(&gone.entry.location, &error));
                    }
                }
            }
            for candidate in modified {
                match hash_file(registry, &candidate, u64::MAX, cancel, reporter) {
                    Ok(digest) => buckets.entry(digest).or_default().push(candidate),
                    Err(VfsError::Cancelled) => return Err(VfsError::Cancelled),
                    Err(error) => unreadable.push(job_error(&candidate.entry.location, &error)),
                }
            }
            out.extend(
                buckets
                    .into_values()
                    .filter(|files| files.len() >= 2)
                    .map(|files| into_group(files[0].size, files)),
            );
        }
    }
    Ok(())
}

/// Checks a finished result again without searching: `groups` (see
/// [`groups_of`]) are the files the result lists, `criteria` what the search
/// compared by. Files that are gone leave; files whose size or modification
/// time changed are hashed again (the other files of their group are not read,
/// except one as the reference) and regrouped within their group; groups left
/// with fewer than two files disappear. The report's `files_seen` and
/// `hard_links` are 0; `unreadable` lists files that could not be checked (they
/// leave the result).
///
/// # Errors
/// [`VfsError::Cancelled`] when `cancel` is set.
pub fn refresh(
    groups: Vec<DuplicateGroup>,
    criteria: Criteria,
    registry: &VfsRegistry,
    cancel: &CancelToken,
) -> Result<DuplicateReport, VfsError> {
    let mut sink = |_: &Progress| {};
    let mut reporter = Reporter::new(&mut sink);
    let mut unreadable = Vec::new();
    let mut out = Vec::new();
    for group in groups {
        refresh_group(
            registry,
            group,
            criteria,
            cancel,
            &mut reporter,
            &mut unreadable,
            &mut out,
        )?;
    }
    sort_groups(&mut out);
    Ok(DuplicateReport {
        groups: out,
        unreadable,
        files_seen: 0,
        hard_links: 0,
    })
}

/// Searches for duplicates. `progress` is called as the search advances (at least
/// at the start of each phase); it may block to pause the search. Returns
/// [`VfsError::Cancelled`] when `cancel` is set.
pub fn find(
    options: &DuplicateOptions,
    registry: &VfsRegistry,
    cancel: &CancelToken,
    progress: &mut dyn FnMut(&Progress),
) -> Result<DuplicateReport, VfsError> {
    let mut reporter = Reporter::new(progress);
    let listed = list(options, registry, cancel, &mut reporter)?;
    let mut unreadable = listed.unreadable;
    let mut groups: Vec<DuplicateGroup> = Vec::new();

    match options.criteria {
        Criteria::NameAndSize => {
            for (size, files) in listed.same_size {
                let mut by_name: HashMap<OsString, Vec<Candidate>> = HashMap::new();
                for candidate in files {
                    by_name
                        .entry(candidate.entry.name.clone())
                        .or_default()
                        .push(candidate);
                }
                groups.extend(
                    by_name
                        .into_values()
                        .filter(|files| files.len() >= 2)
                        .map(|files| into_group(size, files)),
                );
            }
        }
        Criteria::SameContent => {
            // Step 1: the start of every file whose size another file shares.
            reporter.progress.phase = Phase::Hashing;
            reporter.progress.files_done = 0;
            reporter.progress.files_total = listed
                .same_size
                .iter()
                .map(|(_, files)| files.len() as u64)
                .sum();
            reporter.progress.bytes_total = listed
                .same_size
                .iter()
                .map(|(size, files)| size.min(&PARTIAL_BYTES) * files.len() as u64)
                .sum();
            reporter.progress.bytes_done = 0;
            reporter.emit();
            let mut remaining: Vec<(u64, Vec<Candidate>)> = Vec::new();
            for (size, files) in listed.same_size {
                for bucket in bucket_by_hash(
                    registry,
                    files,
                    PARTIAL_BYTES,
                    cancel,
                    &mut reporter,
                    &mut unreadable,
                )? {
                    if size <= PARTIAL_BYTES {
                        // The start was the whole file.
                        groups.push(into_group(size, bucket));
                    } else {
                        remaining.push((size, bucket));
                    }
                }
            }
            // Step 2: whole files, only where the start matched.
            reporter.progress.files_total += remaining
                .iter()
                .map(|(_, files)| files.len() as u64)
                .sum::<u64>();
            reporter.progress.bytes_total += remaining
                .iter()
                .map(|(size, files)| size * files.len() as u64)
                .sum::<u64>();
            reporter.emit();
            for (size, files) in remaining {
                for bucket in bucket_by_hash(
                    registry,
                    files,
                    u64::MAX,
                    cancel,
                    &mut reporter,
                    &mut unreadable,
                )? {
                    groups.push(into_group(size, bucket));
                }
            }
        }
    }
    reporter.emit();

    sort_groups(&mut groups);
    Ok(DuplicateReport {
        groups,
        unreadable,
        files_seen: listed.files_seen,
        hard_links: listed.hard_links,
    })
}

// ----------------------------------------------------------------------------
// The job

/// A report the job fills and the UI reads when the job has finished.
pub type SharedReport = Arc<Mutex<DuplicateReport>>;

/// Looks for duplicate files (a job). The report is available through the
/// [`SharedReport`] returned by [`FindDuplicates::new`] once the job has finished;
/// the outcome is [`Outcome::NoMatches`] when there are no duplicates.
pub struct FindDuplicates {
    pub options: DuplicateOptions,
    report: SharedReport,
}

impl FindDuplicates {
    /// Returns the operation and the report it fills.
    #[must_use]
    pub fn new(options: DuplicateOptions) -> (Self, SharedReport) {
        let report = SharedReport::default();
        (
            Self {
                options,
                report: report.clone(),
            },
            report,
        )
    }
}

impl Operation for FindDuplicates {
    fn kind(&self) -> JobKind {
        JobKind::Duplicates
    }

    fn route(&self) -> Option<crate::jobs::Route> {
        crate::jobs::Route::of(&self.options.roots, None)
    }

    fn locations(&self) -> Option<Vec<Location>> {
        Some(self.options.roots.clone())
    }

    fn plan(&mut self, ctx: &JobCtx) -> Result<Plan, VfsError> {
        ctx.registry
            .check(FsOperation::View, &self.options.roots, None)
            .map_err(VfsError::Denied)?;
        // The totals are not known before the folders are walked.
        Ok(Plan::default())
    }

    fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
        let ctx: &JobCtx = ctx;
        let result = find(&self.options, &ctx.registry, &ctx.cancel, &mut |progress| {
            ctx.wait_if_paused();
            ctx.set_progress(JobProgress {
                phase: match progress.phase {
                    Phase::Listing => JobPhase::Listing,
                    Phase::Hashing => JobPhase::Transferring,
                },
                files_done: progress.files_done,
                files_total: progress.files_total,
                bytes_done: progress.bytes_done,
                bytes_total: progress.bytes_total,
                current: progress.current.clone(),
                ..JobProgress::default()
            });
        });
        match result {
            Ok(report) => {
                let empty = report.groups.is_empty();
                *self
                    .report
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = report;
                if empty {
                    Outcome::NoMatches
                } else {
                    Outcome::Ok
                }
            }
            Err(VfsError::Cancelled) => Outcome::Cancelled,
            Err(error) => Outcome::Failed(FailureText::of(&error)),
        }
    }
}

#[cfg(test)]
mod tests;

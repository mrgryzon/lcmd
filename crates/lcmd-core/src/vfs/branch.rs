//! Recursive, bounded "branch view" listings.
//!
//! A branch view flattens every entry below a directory into one listing. The walk is
//! breadth-first, streams entries in growing chunks, and never aborts because of a
//! descendant: unreadable or vanished subdirectories are counted and skipped. It does
//! not follow symlinks, stays on the root's file system for local trees, and stops at
//! an entry cap and a depth limit.

use std::borrow::Cow;
use std::collections::{HashSet, VecDeque};
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::VfsError;
use crate::entry::{Attrs, Entry, EntryKind};
use crate::file_id::FileId;
use crate::i18n::gettext;
use crate::location::Location;
use crate::n_;
use crate::plural::plural_len;
use crate::vfs::{CancelToken, FsInfo, FsKind, ReadOnlyReason, ReadSeek, Vfs, VfsCaps, WriteOpts};

/// The most entries a branch view lists before it stops and reports truncation.
pub const BRANCH_ENTRY_LIMIT: usize = 50_000;
/// The deepest directory level (the root is level 0) whose contents are listed.
pub const BRANCH_DEPTH_LIMIT: usize = 64;

/// The id prefix of the virtual locations that hold branch views.
pub const BRANCH_ID_PREFIX: &str = "branch-";

/// Whether `location` is a branch view (a virtual location created for one).
pub fn is_branch_location(location: &Location) -> bool {
    matches!(location, Location::Virtual { id } if id.starts_with(BRANCH_ID_PREFIX))
}

const FIRST_CHUNK: usize = 256;
const FLUSH_INTERVAL: Duration = Duration::from_millis(200);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BranchLimits {
    pub max_entries: usize,
    pub max_depth: usize,
}

impl Default for BranchLimits {
    fn default() -> Self {
        Self {
            max_entries: BRANCH_ENTRY_LIMIT,
            max_depth: BRANCH_DEPTH_LIMIT,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BranchSummary {
    /// Entries delivered so far.
    pub entries: usize,
    /// Subdirectories that could not be read (permissions, vanished, I/O errors).
    pub skipped_directories: usize,
    /// Local subdirectories on another file system (mount points) that were not entered.
    pub other_filesystems: usize,
    /// The entry cap was reached; the listing is incomplete.
    pub truncated: bool,
    /// Directories below the depth limit were not entered.
    pub depth_limited: bool,
    /// The walk finished (possibly truncated).
    pub complete: bool,
}

impl BranchSummary {
    /// A short, non-intrusive status note, or `None` when there is nothing to report.
    pub fn note(&self) -> Option<String> {
        let mut parts = Vec::new();
        if self.truncated {
            parts.push(plural_len(
                self.entries,
                "truncated at 1 item",
                "truncated at {n} items",
            ));
        }
        if self.skipped_directories > 0 {
            parts.push(plural_len(
                self.skipped_directories,
                "1 folder skipped",
                "{n} folders skipped",
            ));
        }
        if self.other_filesystems > 0 {
            parts.push(plural_len(
                self.other_filesystems,
                "1 mount not scanned",
                "{n} mounts not scanned",
            ));
        }
        if self.depth_limited {
            parts.push(gettext("depth limit reached"));
        }
        (!parts.is_empty()).then(|| parts.join(", "))
    }
}

/// `LocalVfs` reports entries it could not stat (typically vanished ones) as metadata-less
/// special files; they are not useful in a branch listing.
fn is_unstatable(entry: &Entry) -> bool {
    matches!(entry.kind, EntryKind::Special)
        && entry.size.is_none()
        && entry.modified.is_none()
        && entry.attrs.unix_mode.is_none()
}

struct Chunker<'a> {
    sink: &'a mut dyn FnMut(Vec<Entry>, &BranchSummary),
    buffer: Vec<Entry>,
    emitted: usize,
    last_flush: Instant,
}

impl Chunker<'_> {
    fn maybe_flush(&mut self, summary: &BranchSummary) {
        if self.buffer.len() >= FIRST_CHUNK.max(self.emitted)
            || (!self.buffer.is_empty() && self.last_flush.elapsed() >= FLUSH_INTERVAL)
        {
            self.flush(summary);
        }
    }

    fn flush(&mut self, summary: &BranchSummary) {
        if self.buffer.is_empty() {
            return;
        }
        let batch = std::mem::take(&mut self.buffer);
        self.emitted += batch.len();
        self.last_flush = Instant::now();
        (self.sink)(batch, summary);
    }
}

/// Recursively lists `root` breadth-first into `sink`.
///
/// Only a failure to read `root` itself (or cancellation) is an error. Each `sink` call
/// receives the next chunk and the summary so far.
///
/// # Errors
/// Returns the error reading `root`, [`VfsError::Cancelled`] when `cancel` fires, or
/// [`VfsError::Unsupported`] for virtual roots.
#[allow(clippy::too_many_lines)]
pub fn walk_branch(
    vfs: &dyn Vfs,
    root: &Location,
    limits: BranchLimits,
    cancel: &CancelToken,
    sink: &mut dyn FnMut(Vec<Entry>, &BranchSummary),
) -> Result<BranchSummary, VfsError> {
    if matches!(root, Location::Virtual { .. }) {
        return Err(VfsError::Unsupported);
    }
    let root_entry = vfs.stat_with_cancel(root, cancel)?;
    if matches!(root_entry.kind, EntryKind::File | EntryKind::Special) {
        return Err(VfsError::Io {
            location: root.to_string(),
            source: std::io::Error::new(
                std::io::ErrorKind::NotADirectory,
                crate::i18n::gettext("not a folder"),
            ),
        });
    }
    // Local trees stay on the root's file system and remember visited directories by
    // device and inode, which also guards against bind-mount cycles.
    // Through the elevation helper (not native paths) the walk remembers locations
    // instead; `read_dir` reports links as links, so it does not loop either.
    let root_id = match root {
        Location::Local(path) if vfs.native_paths() => Some(
            std::fs::metadata(path)
                .and_then(|metadata| FileId::of(path, &metadata))
                .map_err(|error| VfsError::from_io(&root.to_string(), error))?,
        ),
        _ => None,
    };
    let mut visited_ids: HashSet<FileId> = root_id.into_iter().collect();
    let mut visited_locations: HashSet<Location> = HashSet::from([root.clone()]);

    let mut summary = BranchSummary::default();
    let mut chunker = Chunker {
        sink,
        buffer: Vec::new(),
        emitted: 0,
        last_flush: Instant::now(),
    };
    // (directory, depth, inside a hidden directory)
    let mut queue = VecDeque::from([(root.clone(), 0_usize, false)]);
    let mut subdirectories = Vec::new();

    while let Some((directory, depth, hidden)) = queue.pop_front() {
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        // A child token lets the cap stop a large directory without cancelling the caller.
        let stop = cancel.child();
        let mut capped = false;
        let result = vfs.read_dir(&directory, &stop, &mut |batch| {
            for mut entry in batch {
                if capped {
                    break;
                }
                if is_unstatable(&entry) {
                    continue;
                }
                // Entries inside hidden directories follow the panel's hidden-files setting.
                entry.attrs.hidden |= hidden;
                if entry.is_dir() {
                    subdirectories.push((entry.location.clone(), entry.attrs.hidden));
                }
                chunker.buffer.push(entry);
                summary.entries += 1;
                if summary.entries >= limits.max_entries {
                    capped = true;
                    summary.truncated = true;
                    stop.cancel();
                }
            }
            chunker.maybe_flush(&summary);
        });
        match result {
            Ok(()) => {}
            Err(_) if cancel.is_cancelled() => return Err(VfsError::Cancelled),
            Err(VfsError::Cancelled) if capped => {}
            Err(error) if depth == 0 => return Err(error),
            Err(_) => summary.skipped_directories += 1,
        }
        if capped {
            subdirectories.clear();
            break;
        }
        for (location, hidden) in subdirectories.drain(..) {
            if depth + 1 > limits.max_depth {
                summary.depth_limited = true;
                continue;
            }
            if let (Some(root_id), Location::Local(path)) = (root_id, &location) {
                // `read_dir` reports symlinks as such, so `location` is a real directory;
                // `symlink_metadata` keeps it that way if it was replaced meanwhile.
                let Some(id) = std::fs::symlink_metadata(path)
                    .ok()
                    .filter(std::fs::Metadata::is_dir)
                    .and_then(|metadata| FileId::of(path, &metadata).ok())
                else {
                    summary.skipped_directories += 1;
                    continue;
                };
                if id.device() != root_id.device() {
                    summary.other_filesystems += 1;
                    continue;
                }
                if !visited_ids.insert(id) {
                    continue;
                }
            } else if !visited_locations.insert(location.clone()) {
                continue;
            }
            queue.push_back((location, depth + 1, hidden));
        }
        chunker.maybe_flush(&summary);
    }
    summary.complete = true;
    chunker.flush(&summary);
    Ok(summary)
}

/// The path of `entry` relative to the branch `root`, with `/` separators, for display.
///
/// Falls back to the entry's own name when the entry does not lie below `root`.
pub fn relative_path(root: &Location, entry: &Entry) -> String {
    relative_to(root, &entry.location)
        .filter(|path| !path.is_empty())
        .unwrap_or_else(|| entry.name.to_string_lossy().into_owned())
}

/// What a row of search results shows as its name: where the entry is, so that
/// items of one name can be told apart. With one searched folder the path below
/// it; with several, or outside it, the whole address.
pub fn result_path(roots: &[Location], entry: &Entry) -> String {
    let below = match roots {
        [root] => relative_to(root, &entry.location).or_else(|| {
            // A member of an archive that lies below the searched folder.
            let Location::Archive { container, inner } = &entry.location else {
                return None;
            };
            let archive = relative_to(root, container)?;
            Some(format!("{archive}/{}", inner.0.to_string_lossy()))
        }),
        _ => None,
    };
    below
        .filter(|path| !path.is_empty())
        .unwrap_or_else(|| entry.location.to_string())
}

fn relative_to(root: &Location, location: &Location) -> Option<String> {
    match (root, location) {
        (Location::Local(root), Location::Local(path)) => {
            let relative = path.strip_prefix(root).ok()?;
            Some(
                relative
                    .components()
                    .map(|part| part.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/"),
            )
        }
        (
            Location::Archive {
                container: root_container,
                inner: root_inner,
            },
            Location::Archive { container, inner },
        ) if root_container == container => {
            let relative = inner.0.strip_prefix(&root_inner.0).ok()?;
            Some(
                relative
                    .components()
                    .map(|part| part.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/"),
            )
        }
        (Location::Remote { uri: root }, Location::Remote { uri }) => {
            let rest = uri.strip_prefix(root.trim_end_matches('/'))?;
            if !rest.is_empty() && !rest.starts_with('/') {
                return None;
            }
            Some(
                rest.split('/')
                    .filter(|part| !part.is_empty())
                    .map(percent_decode)
                    .collect::<Vec<_>>()
                    .join("/"),
            )
        }
        _ => None,
    }
}

pub(crate) use lcmd_vfs::location::percent_decode;

/// A virtual listing that runs a branch walk over another VFS each time it is read.
pub struct BranchVfs {
    inner: Arc<dyn Vfs>,
    root: Location,
    limits: BranchLimits,
    scans: AtomicU64,
    summary: Mutex<(u64, BranchSummary)>,
}

impl std::fmt::Debug for BranchVfs {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BranchVfs")
            .field("root", &self.root)
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

impl BranchVfs {
    pub fn new(inner: Arc<dyn Vfs>, root: Location, limits: BranchLimits) -> Self {
        Self {
            inner,
            root,
            limits,
            scans: AtomicU64::new(0),
            summary: Mutex::new((0, BranchSummary::default())),
        }
    }

    pub fn root(&self) -> &Location {
        &self.root
    }

    /// The summary of the most recent scan, updated as it progresses.
    pub fn summary(&self) -> BranchSummary {
        self.summary
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .1
            .clone()
    }

    fn publish(&self, scan: u64, summary: &BranchSummary) {
        let mut current = self.summary.lock().unwrap_or_else(PoisonError::into_inner);
        if current.0 <= scan {
            *current = (scan, summary.clone());
        }
    }
}

impl Vfs for BranchVfs {
    fn capabilities(&self) -> VfsCaps {
        VfsCaps::READ
    }

    /// The wrapped file system's traits and declared properties (the entries are its
    /// entries, at their own locations), but kind `branch` and read-only: the view
    /// itself cannot be modified; operations on its entries go to their own backend.
    fn info(&self, _location: &Location) -> FsInfo {
        let inner = self.inner.info(&self.root);
        FsInfo {
            kind: FsKind::BRANCH,
            label: Cow::Borrowed(n_!("Branch view")),
            caps: self.capabilities(),
            read_only: Some(ReadOnlyReason::Backend),
            ..inner
        }
    }

    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        if !matches!(location, Location::Virtual { .. }) {
            return Err(VfsError::Unsupported);
        }
        let scan = self.scans.fetch_add(1, Ordering::Relaxed) + 1;
        self.publish(scan, &BranchSummary::default());
        let summary = walk_branch(
            self.inner.as_ref(),
            &self.root,
            self.limits,
            cancel,
            &mut |batch, summary| {
                self.publish(scan, summary);
                sink(batch);
            },
        )?;
        self.publish(scan, &summary);
        Ok(())
    }

    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        let Location::Virtual { id } = location else {
            return Err(VfsError::Unsupported);
        };
        Ok(Entry {
            name: id.into(),
            location: location.clone(),
            kind: EntryKind::Dir,
            size: None,
            modified: None,
            created: None,
            attrs: Attrs {
                readonly: true,
                ..Attrs::default()
            },
            content_type: None,
            extra: crate::Properties::default(),
        })
    }

    fn open_read(&self, _location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        Err(VfsError::Unsupported)
    }

    fn open_write(
        &self,
        _location: &Location,
        _opts: WriteOpts,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        Err(VfsError::Unsupported)
    }

    fn create_dir(&self, _location: &Location) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }

    fn remove(&self, _location: &Location, _recursive: bool) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }

    fn rename(&self, _from: &Location, _to: &Location) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vfs::LocalVfs;
    use std::path::{Path, PathBuf};

    fn entry_at(location: Location, name: &str) -> Entry {
        Entry {
            name: name.into(),
            location,
            kind: EntryKind::File,
            size: Some(0),
            modified: None,
            created: None,
            attrs: Attrs::default(),
            content_type: None,
            extra: crate::Properties::default(),
        }
    }

    #[test]
    fn result_paths_tell_items_of_one_name_apart() {
        let entry = |location: Location| entry_at(location, "x.txt");
        let root = Location::local("/home/u/project");
        let one = [root.clone()];
        let local = |path: &str| entry(Location::local(path));
        assert_eq!(
            result_path(&one, &local("/home/u/project/a/x.txt")),
            "a/x.txt"
        );
        assert_eq!(result_path(&one, &local("/home/u/project/x.txt")), "x.txt");
        assert_eq!(result_path(&one, &local("/etc/x.txt")), "/etc/x.txt");
        let member = entry(Location::Archive {
            container: Box::new(Location::local("/home/u/project/b/c.zip")),
            inner: crate::location::ArchivePath("d/x.txt".into()),
        });
        assert_eq!(result_path(&one, &member), "b/c.zip/d/x.txt");
        // Two searched folders can hold the same relative path.
        let two = [root, Location::local("/srv")];
        assert_eq!(result_path(&two, &local("/srv/a/x.txt")), "/srv/a/x.txt");
    }

    #[test]
    fn relative_path_of_local_entries() {
        let root = Location::local("/data/project");
        let entry = entry_at(Location::local("/data/project/src/panel/mod.rs"), "mod.rs");
        assert_eq!(relative_path(&root, &entry), "src/panel/mod.rs");
        let direct = entry_at(Location::local("/data/project/mod.rs"), "mod.rs");
        assert_eq!(relative_path(&root, &direct), "mod.rs");
        // Not below the root, or the root itself: fall back to the name.
        let outside = entry_at(Location::local("/data/project-b/mod.rs"), "mod.rs");
        assert_eq!(relative_path(&root, &outside), "mod.rs");
        let itself = entry_at(root.clone(), "project");
        assert_eq!(relative_path(&root, &itself), "project");
    }

    #[test]
    fn relative_path_of_remote_and_archive_entries() {
        let root = Location::Remote {
            uri: "sftp://host/home/me/".into(),
        };
        let entry = entry_at(
            Location::Remote {
                uri: "sftp://host/home/me/my%20dir/a%2Bb.txt".into(),
            },
            "a+b.txt",
        );
        assert_eq!(relative_path(&root, &entry), "my dir/a+b.txt");
        let sibling = entry_at(
            Location::Remote {
                uri: "sftp://host/home/meow/x".into(),
            },
            "x",
        );
        assert_eq!(relative_path(&root, &sibling), "x");

        let container = Box::new(Location::local("/a.zip"));
        let archive_root = Location::Archive {
            container: container.clone(),
            inner: crate::location::ArchivePath("dir".into()),
        };
        let member = entry_at(
            Location::Archive {
                container,
                inner: crate::location::ArchivePath("dir/sub/f.txt".into()),
            },
            "f.txt",
        );
        assert_eq!(relative_path(&archive_root, &member), "sub/f.txt");
    }

    #[test]
    fn relative_paths_distinguish_duplicate_names_in_a_walk() {
        let base = std::env::temp_dir().join(format!("lcmd-branch-rel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("a/b")).unwrap();
        std::fs::create_dir_all(base.join("c")).unwrap();
        for file in ["mod.rs", "a/mod.rs", "a/b/mod.rs", "c/mod.rs"] {
            std::fs::write(base.join(file), b"").unwrap();
        }
        let (result, entries) = walk(&base, BranchLimits::default());
        result.unwrap();
        let root = Location::local(&base);
        let mut shown: Vec<_> = entries
            .iter()
            .filter(|entry| entry.name == "mod.rs")
            .map(|entry| relative_path(&root, entry))
            .collect();
        shown.sort();
        assert_eq!(shown, ["a/b/mod.rs", "a/mod.rs", "c/mod.rs", "mod.rs"]);
        std::fs::remove_dir_all(base).unwrap();
    }

    fn walk(root: &Path, limits: BranchLimits) -> (Result<BranchSummary, VfsError>, Vec<Entry>) {
        let mut entries = Vec::new();
        let result = walk_branch(
            &LocalVfs,
            &Location::local(root),
            limits,
            &CancelToken::default(),
            &mut |batch, _| entries.extend(batch),
        );
        (result, entries)
    }

    fn paths(entries: &[Entry]) -> Vec<PathBuf> {
        entries
            .iter()
            .map(|entry| match &entry.location {
                Location::Local(path) => path.clone(),
                other => panic!("unexpected location {other}"),
            })
            .collect()
    }

    /// Permission checks do not apply to root (or `CAP_DAC_OVERRIDE`).
    #[cfg(unix)]
    fn permissions_enforced(locked: &Path) -> bool {
        std::fs::read_dir(locked).is_err()
    }

    #[cfg(unix)]
    struct Fixture {
        _temp: tempfile::TempDir,
        root: PathBuf,
        outside: PathBuf,
    }

    #[cfg(unix)]
    impl Drop for Fixture {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt;
            for name in ["locked", "noexec"] {
                let _ = std::fs::set_permissions(
                    self.root.join(name),
                    std::fs::Permissions::from_mode(0o755),
                );
            }
        }
    }

    #[cfg(unix)]
    fn fixture() -> Fixture {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("tree");
        let outside = temp.path().join("outside");
        std::fs::create_dir_all(root.join("readable/deep/deeper")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("outside.txt"), b"x").unwrap();
        std::fs::write(root.join("top.txt"), b"a").unwrap();
        std::fs::write(root.join("readable/file1.txt"), b"b").unwrap();
        std::fs::write(root.join("readable/deep/deeper/file3.txt"), b"c").unwrap();
        for name in ["locked", "noexec"] {
            std::fs::create_dir(root.join(name)).unwrap();
            std::fs::write(root.join(name).join("inside.txt"), b"s").unwrap();
        }
        std::fs::set_permissions(root.join("locked"), std::fs::Permissions::from_mode(0o000))
            .unwrap();
        std::fs::set_permissions(root.join("noexec"), std::fs::Permissions::from_mode(0o644))
            .unwrap();
        symlink("/nonexistent/target", root.join("broken")).unwrap();
        symlink("loop_b", root.join("loop_a")).unwrap();
        symlink("loop_a", root.join("loop_b")).unwrap();
        symlink("..", root.join("readable/parent_loop")).unwrap();
        symlink(&outside, root.join("outside_link")).unwrap();
        let status = std::process::Command::new("mkfifo")
            .arg(root.join("pipe.fifo"))
            .status();
        assert!(status.is_ok_and(|status| status.success()), "mkfifo failed");
        Fixture {
            _temp: temp,
            root,
            outside,
        }
    }

    #[cfg(unix)]
    #[test]
    fn skips_unreadable_directories_and_never_follows_symlinks() {
        let fixture = fixture();
        let (result, entries) = walk(&fixture.root, BranchLimits::default());
        let summary = result.expect("descendant errors must not fail the walk");
        let paths = paths(&entries);
        let root = &fixture.root;
        for expected in [
            "top.txt",
            "readable",
            "readable/file1.txt",
            "readable/deep/deeper/file3.txt",
            "locked",
            "noexec",
            "broken",
            "loop_a",
            "loop_b",
            "outside_link",
            "pipe.fifo",
            "readable/parent_loop",
        ] {
            assert!(paths.contains(&root.join(expected)), "missing {expected}");
        }
        assert!(paths.iter().all(|path| path.starts_with(root)));
        assert!(!paths.iter().any(|path| path.starts_with(&fixture.outside)));
        for link in ["outside_link", "readable/parent_loop", "loop_a"] {
            let link = root.join(link);
            assert!(
                !paths
                    .iter()
                    .any(|path| path != &link && path.starts_with(&link)),
                "followed {}",
                link.display()
            );
        }
        assert_eq!(summary.entries, entries.len());
        assert!(summary.complete);
        assert!(!summary.truncated);
        if permissions_enforced(&root.join("locked")) {
            assert!(!paths.contains(&root.join("locked/inside.txt")));
            assert!(!paths.contains(&root.join("noexec/inside.txt")));
            assert_eq!(summary.skipped_directories, 2);
            assert_eq!(
                summary.note().as_deref(),
                Some("2 folders skipped"),
                "{summary:?}"
            );
            // Every readable entry exactly once: no duplicates through symlink cycles.
            assert_eq!(entries.len(), 14);
        }
    }

    #[cfg(unix)]
    #[test]
    fn fails_only_when_the_root_is_unreadable() {
        let fixture = fixture();
        let locked = fixture.root.join("locked");
        if !permissions_enforced(&locked) {
            return;
        }
        let (result, entries) = walk(&locked, BranchLimits::default());
        assert!(matches!(result, Err(VfsError::PermissionDenied(_))));
        assert_eq!(entries.len(), 0);

        let (result, _) = walk(&fixture.root.join("top.txt"), BranchLimits::default());
        assert!(result.is_err());
        let result = walk_branch(
            &LocalVfs,
            &Location::Virtual { id: "x".into() },
            BranchLimits::default(),
            &CancelToken::default(),
            &mut |_, _| {},
        );
        assert!(matches!(result, Err(VfsError::Unsupported)));
    }

    #[test]
    fn stops_at_the_entry_cap_and_reports_truncation() {
        let temp = tempfile::tempdir().unwrap();
        for directory in 0..5 {
            let path = temp.path().join(format!("d{directory}"));
            std::fs::create_dir(&path).unwrap();
            for file in 0..20 {
                std::fs::write(path.join(format!("f{file}")), b"").unwrap();
            }
        }
        let limits = BranchLimits {
            max_entries: 30,
            ..BranchLimits::default()
        };
        let (result, entries) = walk(temp.path(), limits);
        let summary = result.unwrap();
        assert_eq!(entries.len(), 30);
        assert_eq!(summary.entries, 30);
        assert!(summary.truncated);
        assert!(summary.complete);
        assert_eq!(summary.note().as_deref(), Some("truncated at 30 items"));

        let (result, entries) = walk(temp.path(), BranchLimits::default());
        assert_eq!(entries.len(), 105);
        assert!(!result.unwrap().truncated);
    }

    #[test]
    fn breadth_first_and_depth_limited() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(temp.path().join("a/b/c")).unwrap();
        std::fs::write(temp.path().join("a/b/c/deep.txt"), b"").unwrap();
        std::fs::write(temp.path().join("z.txt"), b"").unwrap();
        let limits = BranchLimits {
            max_depth: 1,
            ..BranchLimits::default()
        };
        let (result, entries) = walk(temp.path(), limits);
        let summary = result.unwrap();
        let paths = paths(&entries);
        assert_eq!(paths.len(), 3, "{paths:?}");
        assert!(paths.contains(&temp.path().join("a/b")));
        assert!(summary.depth_limited);

        let (_, entries) = walk(temp.path(), BranchLimits::default());
        let paths = super::tests::paths(&entries);
        let position = |name: &str| paths.iter().position(|path| path.ends_with(name)).unwrap();
        assert!(position("z.txt") < position("a/b"));
        assert!(position("a/b") < position("a/b/c/deep.txt"));
    }

    #[test]
    fn entries_inside_hidden_directories_are_hidden() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(temp.path().join(".cache/sub")).unwrap();
        std::fs::write(temp.path().join(".cache/sub/blob"), b"").unwrap();
        std::fs::write(temp.path().join("visible"), b"").unwrap();
        crate::test_util::hide(&temp.path().join(".cache"));
        let (_, entries) = walk(temp.path(), BranchLimits::default());
        for entry in entries {
            let hidden = entry.location.to_string().contains(".cache");
            assert_eq!(entry.attrs.hidden, hidden, "{}", entry.location);
        }
    }

    #[test]
    fn cancellation_stops_the_walk_promptly() {
        let temp = tempfile::tempdir().unwrap();
        for directory in 0..20 {
            let path = temp.path().join(format!("d{directory}"));
            std::fs::create_dir(&path).unwrap();
            for file in 0..100 {
                std::fs::write(path.join(format!("f{file}")), b"").unwrap();
            }
        }
        let cancel = CancelToken::default();
        cancel.cancel();
        let result = walk_branch(
            &LocalVfs,
            &Location::local(temp.path()),
            BranchLimits::default(),
            &cancel,
            &mut |_, _| panic!("no entries after cancellation"),
        );
        assert!(matches!(result, Err(VfsError::Cancelled)));

        let cancel = CancelToken::default();
        let mut received = 0;
        let result = walk_branch(
            &LocalVfs,
            &Location::local(temp.path()),
            BranchLimits::default(),
            &cancel,
            &mut |batch, _| {
                received += batch.len();
                cancel.cancel();
            },
        );
        assert!(matches!(result, Err(VfsError::Cancelled)));
        assert!(received > 0 && received < 2020, "{received}");
    }

    #[test]
    fn child_tokens_follow_their_parent() {
        let parent = CancelToken::default();
        let child = parent.child();
        let grandchild = child.child();
        child.cancel();
        assert!(!parent.is_cancelled());
        assert!(grandchild.is_cancelled());
        let other = parent.child();
        parent.cancel();
        assert!(other.is_cancelled());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn stays_on_the_root_file_system() {
        use std::os::unix::fs::MetadataExt;
        // `/proc` is a separate mount on Linux; skip in unusual sandboxes.
        let (Ok(root), Ok(proc)) = (std::fs::metadata("/"), std::fs::metadata("/proc")) else {
            return;
        };
        if root.dev() == proc.dev() {
            return;
        }
        let limits = BranchLimits {
            max_entries: 1_000_000,
            max_depth: 1,
        };
        let (result, entries) = walk(Path::new("/"), limits);
        let summary = result.unwrap();
        assert!(summary.other_filesystems >= 1, "{summary:?}");
        let paths = paths(&entries);
        assert!(paths.contains(&PathBuf::from("/proc")));
        assert!(
            !paths
                .iter()
                .any(|path| path != Path::new("/proc") && path.starts_with("/proc"))
        );
    }

    #[test]
    fn branch_vfs_streams_and_publishes_its_summary() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp.path().join("sub")).unwrap();
        std::fs::write(temp.path().join("sub/file"), b"").unwrap();
        let vfs = BranchVfs::new(
            Arc::new(LocalVfs),
            Location::local(temp.path()),
            BranchLimits::default(),
        );
        let location = Location::Virtual {
            id: "branch-test".into(),
        };
        assert!(vfs.stat(&location).unwrap().is_dir());
        let mut entries = Vec::new();
        vfs.read_dir(&location, &CancelToken::default(), &mut |batch| {
            entries.extend(batch);
        })
        .unwrap();
        assert_eq!(entries.len(), 2);
        let summary = vfs.summary();
        assert!(summary.complete);
        assert_eq!(summary.entries, 2);
        assert_eq!(summary.note(), None);
        assert!(matches!(
            vfs.read_dir(
                &Location::local(temp.path()),
                &CancelToken::default(),
                &mut |_| {}
            ),
            Err(VfsError::Unsupported)
        ));
    }

    #[test]
    fn branch_vfs_info_is_read_only_with_the_inner_traits() {
        let root = Location::local("/");
        let vfs = BranchVfs::new(Arc::new(LocalVfs), root.clone(), BranchLimits::default());
        let info = vfs.info(&Location::Virtual {
            id: "branch-test".into(),
        });
        let inner = LocalVfs.info(&root);
        assert_eq!(info.kind, FsKind::BRANCH);
        assert_eq!(info.caps, VfsCaps::READ);
        assert_eq!(info.read_only, Some(ReadOnlyReason::Backend));
        assert_eq!(info.traits, inner.traits);
        assert_eq!(info.properties, inner.properties);
    }
}

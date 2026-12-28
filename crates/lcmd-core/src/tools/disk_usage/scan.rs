//! The scanner.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Instant;

use super::tree::{DIR, DUPLICATE, LINK, MOUNT, NewNode, NodeId, TreeBuilder, UsageTree};
use super::{LinkPolicy, MountPolicy, PROGRESS_INTERVAL, UsageOptions, UsageSummary};
use crate::entry::{Entry, EntryKind};
use crate::property::keys;
use crate::vfs::{CancelToken, Vfs};
use crate::{Location, VfsError};

/// A snapshot of a running scan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageProgress {
    /// Entries seen so far.
    pub entries: u64,
    /// Apparent bytes seen so far.
    pub bytes: u64,
    /// Directories that could not be listed so far.
    pub unreadable_directories: u64,
    /// The directory being read.
    pub directory: Location,
}

/// What a background scan reports.
#[derive(Debug)]
pub enum UsageEvent {
    Progress(UsageProgress),
    /// The last event: the tree, or why there is none ([`VfsError::Cancelled`] after a
    /// cancellation).
    Finished(Box<Result<UsageTree, VfsError>>),
}

/// A scan running on its own thread. Dropping it cancels the scan.
pub struct UsageScan {
    cancel: CancelToken,
    pub events: Receiver<UsageEvent>,
}

impl UsageScan {
    pub fn cancel(&self) {
        self.cancel.cancel();
    }
}

impl Drop for UsageScan {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Starts [`scan`] on a worker thread. Progress events are throttled to one per
/// [`PROGRESS_INTERVAL`]; the final [`UsageEvent::Finished`] always arrives.
///
/// # Panics
/// Panics if the thread cannot be spawned.
pub fn start_scan(vfs: std::sync::Arc<dyn Vfs>, options: UsageOptions) -> UsageScan {
    let cancel = CancelToken::default();
    let (sender, events) = mpsc::channel();
    let token = cancel.clone();
    thread::Builder::new()
        .name("disk-usage".into())
        .spawn(move || {
            let progress_sender = sender.clone();
            let result = scan(vfs.as_ref(), &options, &token, &mut |progress| {
                let _ = progress_sender.send(UsageEvent::Progress(progress.clone()));
            });
            let _ = sender.send(UsageEvent::Finished(Box::new(result)));
        })
        .expect("spawn disk-usage worker");
    UsageScan { cancel, events }
}

/// What the scanner needs to know about an entry beyond its kind.
#[derive(Default)]
struct Identity {
    dev: Option<u64>,
    inode: Option<u64>,
    nlink: u64,
    apparent: u64,
    allocated: Option<u64>,
}

impl Identity {
    fn of(entry: &Entry) -> Self {
        let number = |key: &str| {
            entry
                .property(key)
                .and_then(|value| value.as_number())
                .and_then(|value| u64::try_from(value).ok())
        };
        Self {
            dev: number(keys::UNIX_DEV),
            inode: number(keys::UNIX_INODE),
            nlink: number(keys::UNIX_NLINK).unwrap_or(1),
            apparent: entry.size.unwrap_or(0),
            allocated: number(keys::UNIX_ALLOCATED),
        }
    }

    #[cfg(unix)]
    fn of_metadata(metadata: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            dev: Some(metadata.dev()),
            inode: Some(metadata.ino()),
            nlink: metadata.nlink(),
            apparent: metadata.len(),
            allocated: Some(metadata.blocks().saturating_mul(512)),
        }
    }

    #[cfg(not(unix))]
    fn of_metadata(metadata: &std::fs::Metadata) -> Self {
        Self {
            apparent: metadata.len(),
            nlink: 1,
            ..Self::default()
        }
    }

    fn id(&self) -> Option<(u64, u64)> {
        Some((self.dev?, self.inode?))
    }
}

/// `LocalVfs` reports entries it could not stat (vanished ones) as metadata-less
/// special files.
fn is_unstatable(entry: &Entry) -> bool {
    matches!(entry.kind, EntryKind::Special)
        && entry.size.is_none()
        && entry.modified.is_none()
        && entry.attrs.unix_mode.is_none()
}

struct Scanner<'a> {
    vfs: &'a dyn Vfs,
    options: &'a UsageOptions,
    cancel: &'a CancelToken,
    builder: TreeBuilder,
    visited_dirs: HashSet<(u64, u64)>,
    linked_files: HashSet<(u64, u64)>,
    root_dev: Option<u64>,
    summary: UsageSummary,
    last_progress: Instant,
    bytes: u64,
}

/// What to do with a classified entry.
struct Classified {
    node: NewNode,
    /// Enter this directory.
    enter: Option<Location>,
}

/// Walks `options.root` through `vfs` and returns the tree. Only a failure to read the
/// root, an entry that is not a directory, or cancellation is an error; unreadable
/// subdirectories are counted in the tree. `progress` is called at most once per
/// [`PROGRESS_INTERVAL`].
///
/// # Errors
/// The error reading the root, or [`VfsError::Cancelled`].
pub fn scan(
    vfs: &dyn Vfs,
    options: &UsageOptions,
    cancel: &CancelToken,
    progress: &mut dyn FnMut(&UsageProgress),
) -> Result<UsageTree, VfsError> {
    if matches!(options.root, Location::Virtual { .. }) {
        return Err(VfsError::Unsupported);
    }
    let started = Instant::now();
    let root_entry = vfs.stat_with_cancel(&options.root, cancel)?;
    if !root_entry.is_dir() {
        return Err(VfsError::Io {
            location: options.root.to_string(),
            source: std::io::Error::new(
                std::io::ErrorKind::NotADirectory,
                crate::i18n::gettext("not a folder"),
            ),
        });
    }
    let identity = Identity::of(&root_entry);
    let root_name = match &options.root {
        Location::Local(path) => path.file_name().map(OsStr::to_owned),
        _ => None,
    }
    .unwrap_or_else(|| options.root.to_string().into());
    let mut scanner = Scanner {
        vfs,
        options,
        cancel,
        builder: TreeBuilder::new(&root_name, identity.allocated.unwrap_or(0), 0),
        visited_dirs: identity.id().into_iter().collect(),
        linked_files: HashSet::new(),
        root_dev: identity.dev,
        summary: UsageSummary::default(),
        last_progress: Instant::now(),
        bytes: 0,
    };
    scanner.run(progress)?;
    let mut summary = scanner.summary;
    summary.entries = scanner.builder.len() as u64;
    summary.elapsed = started.elapsed();
    // Totals are computed by `finish`; `UsageTree::summary` reads them from the root.
    Ok(scanner.builder.finish(options.scan_key(), summary))
}

impl Scanner<'_> {
    fn run(&mut self, progress: &mut dyn FnMut(&UsageProgress)) -> Result<(), VfsError> {
        let mut pending = vec![(NodeId(0), self.options.root.clone())];
        let mut first = true;
        while let Some((node, directory)) = pending.pop() {
            if self.cancel.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            let mut collected: Vec<Entry> = Vec::new();
            let seen_before = self.builder.len() as u64;
            let result = self.vfs.read_dir(&directory, self.cancel, &mut |batch| {
                collected.extend(batch);
                if self.last_progress.elapsed() >= PROGRESS_INTERVAL {
                    self.last_progress = Instant::now();
                    progress(&UsageProgress {
                        entries: seen_before + collected.len() as u64,
                        bytes: self.bytes,
                        unreadable_directories: self.summary.unreadable_directories,
                        directory: directory.clone(),
                    });
                }
            });
            match result {
                Ok(()) => {}
                Err(VfsError::Cancelled) => return Err(VfsError::Cancelled),
                Err(error) if first => return Err(error),
                Err(_) => {
                    self.builder.mark_unreadable(node);
                    self.summary.unreadable_directories += 1;
                }
            }
            first = false;
            if self.builder.len() >= self.options.entry_limit {
                self.summary.truncated = true;
                continue;
            }
            self.add_entries(node, collected, &mut pending);
        }
        Ok(())
    }

    fn add_entries(
        &mut self,
        parent: NodeId,
        mut entries: Vec<Entry>,
        pending: &mut Vec<(NodeId, Location)>,
    ) {
        entries.retain(|entry| !is_unstatable(entry));
        entries.sort_by(|left, right| left.name.cmp(&right.name));
        let room = self.options.entry_limit.saturating_sub(self.builder.len());
        if entries.len() > room {
            entries.truncate(room);
            self.summary.truncated = true;
        }
        let mut nodes = Vec::with_capacity(entries.len());
        let mut enter = Vec::new();
        for entry in &entries {
            let Some(classified) = self.classify(entry) else {
                continue;
            };
            self.bytes = self.bytes.saturating_add(classified.node.apparent);
            if let Some(location) = classified.enter {
                enter.push((nodes.len(), location));
            }
            nodes.push(classified.node);
        }
        let first = self.builder.add_children(parent, &nodes);
        for (offset, location) in enter {
            pending.push((NodeId(first + u32::try_from(offset).unwrap_or(0)), location));
        }
    }

    fn classify(&mut self, entry: &Entry) -> Option<Classified> {
        let mut flags = 0;
        let identity;
        let is_dir;
        match &entry.kind {
            EntryKind::Dir => {
                identity = Identity::of(entry);
                is_dir = true;
            }
            EntryKind::Symlink { broken, .. } if self.follows(entry) && !*broken => {
                flags |= LINK;
                if let Some(metadata) = entry_target(entry) {
                    is_dir = metadata.is_dir();
                    identity = Identity::of_metadata(&metadata);
                } else {
                    is_dir = false;
                    identity = Identity::of(entry);
                }
            }
            EntryKind::Symlink { .. } => {
                flags |= LINK;
                identity = Identity::of(entry);
                is_dir = false;
            }
            EntryKind::File | EntryKind::Special => {
                identity = Identity::of(entry);
                is_dir = false;
            }
        }
        let classified = if is_dir {
            self.classify_dir(entry, flags, &identity)
        } else {
            self.classify_file(entry.name.clone(), flags, &identity)
        };
        // `MountPolicy::Skip` drops mount points entirely.
        let dropped =
            classified.node.flags & MOUNT != 0 && self.options.mounts == MountPolicy::Skip;
        (!dropped).then_some(classified)
    }

    fn follows(&self, entry: &Entry) -> bool {
        // Following needs the native file system: through the elevation helper
        // links are counted as links.
        self.options.links == LinkPolicy::Follow
            && matches!(entry.location, Location::Local(_))
            && self.vfs.native_paths()
    }

    fn classify_dir(&mut self, entry: &Entry, mut flags: u8, identity: &Identity) -> Classified {
        flags |= DIR;
        let allocated = identity.allocated.unwrap_or(0);
        let node = |flags, allocated| NewNode {
            name: entry.name.clone(),
            flags,
            apparent: 0,
            allocated,
        };
        if let (Some(root), Some(dev)) = (self.root_dev, identity.dev)
            && root != dev
            && self.options.mounts != MountPolicy::Cross
        {
            self.summary.other_file_systems += 1;
            return Classified {
                node: node(flags | MOUNT, 0),
                enter: None,
            };
        }
        if let Some(id) = identity.id()
            && !self.visited_dirs.insert(id)
        {
            self.summary.duplicates += 1;
            return Classified {
                node: node(flags | DUPLICATE, 0),
                enter: None,
            };
        }
        Classified {
            node: node(flags, allocated),
            enter: Some(entry.location.clone()),
        }
    }

    fn classify_file(
        &mut self,
        name: std::ffi::OsString,
        flags: u8,
        identity: &Identity,
    ) -> Classified {
        let mut flags = flags;
        let (mut apparent, mut allocated) = (
            identity.apparent,
            identity.allocated.unwrap_or(identity.apparent),
        );
        if identity.nlink > 1
            && let Some(id) = identity.id()
            && !self.linked_files.insert(id)
        {
            flags |= DUPLICATE;
            apparent = 0;
            allocated = 0;
            self.summary.duplicates += 1;
        }
        Classified {
            node: NewNode {
                name,
                flags,
                apparent,
                allocated,
            },
            enter: None,
        }
    }
}

/// The metadata of what a local symbolic link points to.
fn entry_target(entry: &Entry) -> Option<std::fs::Metadata> {
    match &entry.location {
        Location::Local(path) => std::fs::metadata(path).ok(),
        _ => None,
    }
}

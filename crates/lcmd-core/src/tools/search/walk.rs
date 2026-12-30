use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use regex::Regex;
use walkdir::WalkDir;

use super::content::emit_io_diagnostic;
use super::{
    SearchDiagnostic, SearchDiagnosticKind, SearchError, SearchEvent, SearchHit, SearchKind,
    SearchQuery, SearchStats, WALK_OPEN_FRAMES, WALK_QUEUE_CAPACITY,
};
use crate::vfs::archive::{
    ArchiveVfs, is_archive_name, is_mailbox_file, is_outlook_name, is_unmarked_message,
    may_be_mailbox, needs_content_probe,
};
use crate::{CancelToken, Entry, EntryKind, Location, Vfs, VfsError, VfsRegistry};

pub(super) enum ArchiveBackend<'a> {
    Default(Arc<ArchiveVfs>),
    Registry(&'a VfsRegistry),
}

impl ArchiveBackend<'_> {
    /// Whether a file named `name` is an archive, of a plugin too.
    fn is_archive_name(&self, name: &str) -> bool {
        is_archive_name(name)
            || match self {
                Self::Default(archive) => archive.is_plugin_name(name),
                Self::Registry(registry) => registry.archives().is_plugin_name(name),
            }
    }

    /// Whether the file at `location` is an e-mail message by its content.
    fn is_message(&self, location: &Location, cancel: &CancelToken) -> Result<bool, VfsError> {
        match self {
            Self::Default(archive) => archive.is_message(location, cancel),
            Self::Registry(registry) => registry.archives().is_message(location, cancel),
        }
    }

    /// Whether the file at `location` is a mailbox by its content.
    fn is_mailbox(&self, location: &Location, cancel: &CancelToken) -> Result<bool, VfsError> {
        match self {
            Self::Default(archive) => archive.is_mailbox(location, cancel),
            Self::Registry(registry) => registry.archives().is_mailbox(location, cancel),
        }
    }

    pub(super) fn resolve(&self, location: &Location) -> Arc<dyn Vfs> {
        match self {
            Self::Default(archive) => archive.clone(),
            Self::Registry(registry) => registry.resolve(location),
        }
    }

    /// Whether local files go through the elevation helper: local trees are then
    /// walked and read through the registry like archives, not with `std::fs`.
    pub(super) fn elevated(&self) -> bool {
        match self {
            Self::Default(_) => false,
            Self::Registry(registry) => registry.is_elevated(),
        }
    }
}

pub(super) fn worker_result<T>(
    result: std::thread::Result<Result<T, SearchError>>,
    work: &WalkWork,
    visited: &Mutex<HashSet<PathBuf>>,
) -> Result<T, SearchError> {
    match result {
        Ok(result) => result,
        Err(panic) => {
            if work.state.is_poisoned() {
                Err(SearchError::PoisonedWorkerState("queue"))
            } else if visited.is_poisoned() {
                Err(SearchError::PoisonedWorkerState("visited folders"))
            } else {
                std::panic::resume_unwind(panic)
            }
        }
    }
}

pub(super) enum WalkTask {
    Roots,
    Directory(PathBuf, usize, Option<u64>),
}

pub(super) struct WalkState {
    queue: VecDeque<WalkTask>,
    active: usize,
}

pub(super) struct WalkWork {
    pub(super) state: Mutex<WalkState>,
    ready: Condvar,
    stopped: AtomicBool,
    started: std::time::Instant,
    /// Milliseconds after `started` of the last progress report (+ 1).
    progress_at: std::sync::atomic::AtomicU64,
}

/// The least time between two progress reports.
const PROGRESS_INTERVAL_MS: u64 = 100;

impl WalkWork {
    pub(super) fn new() -> Self {
        Self {
            state: Mutex::new(WalkState {
                queue: VecDeque::from([WalkTask::Roots]),
                active: 0,
            }),
            ready: Condvar::new(),
            stopped: AtomicBool::new(false),
            started: std::time::Instant::now(),
            progress_at: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Whether a progress report is due now (at most one worker gets true per
    /// interval).
    fn progress_due(&self) -> bool {
        let now = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX - 1) + 1;
        let last = self.progress_at.load(Ordering::Relaxed);
        (last == 0 || now >= last + PROGRESS_INTERVAL_MS)
            && self
                .progress_at
                .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
    }

    pub(super) fn take(&self) -> Result<Option<WalkTask>, SearchError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| SearchError::PoisonedWorkerState("queue"))?;
        loop {
            if self.stopped.load(Ordering::Acquire) {
                return Ok(None);
            }
            if let Some(task) = state.queue.pop_front() {
                state.active += 1;
                return Ok(Some(task));
            }
            if state.active == 0 {
                return Ok(None);
            }
            state = self
                .ready
                .wait(state)
                .map_err(|_| SearchError::PoisonedWorkerState("queue"))?;
        }
    }

    pub(super) fn enqueue(
        &self,
        path: &Path,
        depth: usize,
        root_fs: Option<u64>,
    ) -> Result<bool, SearchError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| SearchError::PoisonedWorkerState("queue"))?;
        if state.queue.len() == WALK_QUEUE_CAPACITY {
            return Ok(false);
        }
        state
            .queue
            .push_back(WalkTask::Directory(path.to_path_buf(), depth, root_fs));
        self.ready.notify_one();
        Ok(true)
    }

    pub(super) fn finish(&self) -> Result<(), SearchError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| SearchError::PoisonedWorkerState("queue"))?;
        state.active -= 1;
        self.ready.notify_all();
        Ok(())
    }

    fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        // Hold the lock through notification, including when it is poisoned,
        // so a waiter cannot miss the shutdown between checking and waiting.
        let _state = self.state.lock();
        self.ready.notify_all();
    }
}

pub(super) struct WalkWorker<'a> {
    work: &'a WalkWork,
    pub(super) completed: bool,
}

impl<'a> WalkWorker<'a> {
    pub(super) fn new(work: &'a WalkWork) -> Self {
        Self {
            work,
            completed: false,
        }
    }
}

impl Drop for WalkWorker<'_> {
    fn drop(&mut self) {
        if !self.completed {
            self.work.stop();
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn walk_tree(
    root: &Path,
    depth: usize,
    root_fs: Option<u64>,
    include_root: bool,
    query: &SearchQuery,
    name_regex: Option<&Regex>,
    cancel: &CancelToken,
    visited: &Mutex<HashSet<PathBuf>>,
    work: &WalkWork,
    stats: &mut SearchStats,
    sink: &mut impl FnMut(SearchEvent),
    visit: &(impl Fn(&Path) + Sync),
    archives: &ArchiveBackend<'_>,
) -> Result<(), SearchError> {
    let root_fs = if include_root {
        query.fs_id(root)
    } else {
        root_fs
    };
    if include_root {
        check_cancel(cancel)?;
        visit(root);
        if !walk_path(
            root, depth, root_fs, query, name_regex, cancel, visited, stats, sink, archives,
        )? {
            return Ok(());
        }
    }

    let mut stack = vec![WalkFrame::new(root, depth)];
    while let Some(frame) = stack.last_mut() {
        check_cancel(cancel)?;
        if work.stopped.load(Ordering::Acquire) {
            return Ok(());
        }
        let exhausted = {
            if frame.walker.is_none() {
                if frame.consumed == 0 && query.report_progress && work.progress_due() {
                    sink(SearchEvent::Progress(Location::local(&frame.path)));
                }
                let mut walker = frame.open();
                let mut exhausted = false;
                for _ in 0..frame.consumed {
                    check_cancel(cancel)?;
                    match next_child(&mut walker) {
                        Some(Ok(_)) => {}
                        Some(Err(error)) => {
                            emit_walk_error(&error, &frame.path, sink);
                            exhausted = true;
                            break;
                        }
                        None => {
                            exhausted = true;
                            break;
                        }
                    }
                }
                if !exhausted {
                    frame.walker = Some(walker);
                }
                exhausted
            } else {
                false
            }
        };
        if exhausted {
            stack.pop();
            continue;
        }
        let walker = frame
            .walker
            .as_mut()
            .ok_or(SearchError::InvalidWalkerState)?;
        let Some(entry) = next_child(walker) else {
            stack.pop();
            continue;
        };
        frame.consumed += 1;
        let entry_depth = frame.depth.saturating_add(1);
        match entry {
            Ok(entry) => {
                // The folder again while it takes long: the report on entering
                // it may have fallen inside the interval of an earlier one.
                if query.report_progress && work.progress_due() {
                    sink(SearchEvent::Progress(Location::local(&frame.path)));
                }
                visit(entry.path());
                let descend = walk_path(
                    entry.path(),
                    entry_depth,
                    root_fs,
                    query,
                    name_regex,
                    cancel,
                    visited,
                    stats,
                    sink,
                    archives,
                )?;
                if descend && !work.enqueue(entry.path(), entry_depth, root_fs)? {
                    // Reopen and replay a suspended directory instead of
                    // buffering its remaining entries when the stack is deep.
                    if stack.iter().filter(|frame| frame.walker.is_some()).count()
                        == WALK_OPEN_FRAMES
                        && let Some(oldest) = stack.iter_mut().find(|frame| frame.walker.is_some())
                    {
                        oldest.walker = None;
                    }
                    stack.push(WalkFrame::new(entry.path(), entry_depth));
                }
            }
            Err(error) => emit_walk_error(&error, &frame.path, sink),
        }
    }
    Ok(())
}

pub(super) struct WalkFrame {
    path: PathBuf,
    depth: usize,
    consumed: usize,
    walker: Option<walkdir::IntoIter>,
}

impl WalkFrame {
    fn new(path: &Path, depth: usize) -> Self {
        Self {
            path: crate::platform::winpath::exact(path.to_path_buf()),
            depth,
            consumed: 0,
            walker: None,
        }
    }

    fn open(&self) -> walkdir::IntoIter {
        WalkDir::new(&self.path)
            .follow_root_links(true)
            .min_depth(1)
            .max_depth(1)
            .into_iter()
    }
}

pub(super) fn next_child(
    walker: &mut walkdir::IntoIter,
) -> Option<Result<walkdir::DirEntry, walkdir::Error>> {
    let entry = walker.next()?;
    if entry.as_ref().is_ok_and(|entry| entry.file_type().is_dir()) {
        walker.skip_current_dir();
    }
    Some(entry)
}

pub(super) fn emit_walk_error(
    error: &walkdir::Error,
    parent: &Path,
    sink: &mut impl FnMut(SearchEvent),
) {
    sink(SearchEvent::Diagnostic(SearchDiagnostic {
        location: Location::local(error.path().unwrap_or(parent)),
        kind: SearchDiagnosticKind::Io,
        // The text of walkdir's error names the path again and drops the
        // reason.
        message: error.io_error().map_or_else(|| error.to_string(), reason),
    }));
}

/// Why something could not be read, to stand behind its path.
pub(super) fn reason(error: &std::io::Error) -> String {
    if error.kind() == std::io::ErrorKind::PermissionDenied {
        crate::i18n::gettext("Permission denied")
    } else {
        error.to_string()
    }
}

pub(super) fn check_cancel(cancel: &CancelToken) -> Result<(), SearchError> {
    if cancel.is_cancelled() {
        Err(SearchError::Cancelled)
    } else {
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn walk_path(
    path: &Path,
    depth: usize,
    root_fs: Option<u64>,
    query: &SearchQuery,
    name_regex: Option<&Regex>,
    cancel: &CancelToken,
    visited_directories: &Mutex<HashSet<PathBuf>>,
    stats: &mut SearchStats,
    sink: &mut impl FnMut(SearchEvent),
    archives: &ArchiveBackend<'_>,
) -> Result<bool, SearchError> {
    if cancel.is_cancelled() {
        return Err(SearchError::Cancelled);
    }

    // Else Windows reads `name` for `name.` and finds no folder `dir.`.
    let path = crate::platform::winpath::exact(path.to_path_buf());
    let path = path.as_path();
    let symlink_metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) => {
            emit_io_diagnostic(path, &error, sink);
            return Ok(false);
        }
    };
    let is_symlink = symlink_metadata.file_type().is_symlink();
    let metadata = if is_symlink && query.follow_symlinks {
        match fs::metadata(path) {
            Ok(metadata) => metadata,
            Err(error) => {
                emit_io_diagnostic(path, &error, sink);
                return Ok(false);
            }
        }
    } else {
        symlink_metadata
    };
    let is_directory = metadata.is_dir() && (!is_symlink || query.follow_symlinks);
    let name = path.file_name().unwrap_or(path.as_os_str()).to_os_string();
    let display_name = name.to_string_lossy();
    let location = Location::local(path);
    stats.entries_scanned = stats.entries_scanned.saturating_add(1);
    if query.exclude.iter().any(|mask| mask.matches(&display_name)) {
        return Ok(false);
    }

    if metadata.is_file()
        && query.search_in_archives
        && (archives.is_archive_name(&display_name)
            || is_unmarked_message(path)
            || is_mailbox_file(path))
        && (!is_symlink || query.follow_symlinks)
        && query.max_depth.is_none_or(|max_depth| depth < max_depth)
    {
        let root = archive_root(location.clone());
        walk_archive(
            &root, depth, false, query, name_regex, cancel, archives, stats, sink,
        )?;
    }

    let kind = if is_directory {
        EntryKind::Dir
    } else if is_symlink {
        let target = match fs::read_link(path) {
            Ok(target) => target.into_os_string(),
            Err(error) => {
                emit_io_diagnostic(path, &error, sink);
                return Ok(false);
            }
        };
        EntryKind::Symlink {
            target,
            // With following disabled, even probing the target is forbidden.
            broken: false,
            to_dir: false,
        }
    } else if metadata.is_file() {
        EntryKind::File
    } else {
        EntryKind::Special
    };

    let hidden =
        crate::vfs::LocalVfs::is_hidden(&name, crate::vfs::LocalVfs::windows_flags(&metadata));
    let readonly = metadata.permissions().readonly();
    let kind_matches = match query.attrs.kind {
        SearchKind::Any => true,
        SearchKind::Files => metadata.is_file() || is_symlink && !is_directory,
        SearchKind::Directories => is_directory,
    };
    let basic_match = query.name_mask.matches(&display_name)
        && name_regex.is_none_or(|regex| regex.is_match(&display_name))
        && query.attrs.hidden.is_none_or(|value| value == hidden)
        && query.attrs.readonly.is_none_or(|value| value == readonly)
        && kind_matches
        && query.size.contains(&metadata.len())
        && query
            .comment
            .as_ref()
            .is_none_or(|filter| filter.matches(path))
        && (query.modified.min.is_none() && query.modified.max.is_none()
            || metadata
                .modified()
                .is_ok_and(|modified| query.modified.contains(&modified)));
    if basic_match
        && (query.content.is_none() || metadata.is_file() && (!is_symlink || query.follow_symlinks))
    {
        sink(SearchEvent::Hit(SearchHit {
            location: location.clone(),
            name,
            kind,
            size: metadata.len(),
            modified: metadata.modified().ok(),
            matched_content: query.content.is_some(),
            snippet: None,
        }));
        if cancel.is_cancelled() {
            return Err(SearchError::Cancelled);
        }
    }

    if !is_directory || query.max_depth.is_some_and(|max_depth| depth >= max_depth) {
        return Ok(false);
    }
    if depth > 0
        && let Some(root_fs) = root_fs
        && query.fs_id(path).is_some_and(|id| id != root_fs)
    {
        return Ok(false);
    }
    let canonical = match if query.follow_symlinks {
        fs::canonicalize(path)
    } else {
        Ok(path.to_path_buf())
    } {
        Ok(canonical) => canonical,
        Err(error) => {
            emit_io_diagnostic(path, &error, sink);
            return Ok(false);
        }
    };
    Ok(visited_directories
        .lock()
        .map_err(|_| SearchError::PoisonedWorkerState("visited folders"))?
        .insert(canonical))
}

pub(super) fn archive_root(container: Location) -> Location {
    Location::Archive {
        container: Box::new(container),
        inner: crate::location::ArchivePath(PathBuf::new()),
    }
}

/// Whether `entry` is looked into: an archive by its name, or a file whose name messages
/// saved by Outlook or mailboxes share with others ([`is_other_file`] then looks at its
/// content).
fn may_be_archive(archives: &ArchiveBackend<'_>, entry: &Entry) -> bool {
    let name = entry.name.to_string_lossy();
    archives.is_archive_name(&name)
        || is_outlook_name(&name)
        || is_mailbox_name(&name, &entry.location)
}

/// Whether the file `location` called `name` may be a mailbox. In archives and on servers,
/// where a look at each file without an ending takes long, only `.mbox` and `.mbx` count.
fn is_mailbox_name(name: &str, location: &Location) -> bool {
    let folder = match location {
        Location::Local(path) => path.parent().and_then(Path::file_name),
        _ => None,
    };
    let folder = folder.map(|folder| folder.to_string_lossy());
    may_be_mailbox(name, folder.as_deref())
        && (matches!(location, Location::Local(_)) || needs_content_probe(name))
}

/// Whether `directory` is the root of a file that is only named like a message saved by
/// Outlook or a mailbox: nothing to look into, and no error.
fn is_other_file(
    archives: &ArchiveBackend<'_>,
    directory: &Location,
    cancel: &CancelToken,
) -> Result<bool, VfsError> {
    let Location::Archive { container, inner } = directory else {
        return Ok(false);
    };
    let Some(name) = crate::location_name(container).filter(|_| inner.0.as_os_str().is_empty())
    else {
        return Ok(false);
    };
    let name = name.to_string_lossy();
    if archives.is_archive_name(&name) {
        return Ok(false);
    }
    if is_outlook_name(&name) {
        return Ok(!archives.is_message(container, cancel)?);
    }
    Ok(is_mailbox_name(&name, container) && !archives.is_mailbox(container, cancel)?)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn walk_archive(
    root: &Location,
    depth: usize,
    include_root: bool,
    query: &SearchQuery,
    name_regex: Option<&Regex>,
    cancel: &CancelToken,
    archives: &ArchiveBackend<'_>,
    stats: &mut SearchStats,
    sink: &mut impl FnMut(SearchEvent),
) -> Result<(), SearchError> {
    check_cancel(cancel)?;
    let mut pending = Vec::new();
    if include_root {
        let entry = match archives.resolve(root).stat_with_cancel(root, cancel) {
            Ok(entry) => entry,
            Err(error) => return archive_diagnostic(root, &error, cancel, sink),
        };
        check_cancel(cancel)?;
        if !archive_entry_matches(&entry, query, name_regex, stats, sink) {
            return check_cancel(cancel);
        }
        if entry.is_dir() {
            pending.push((root.clone(), depth));
        } else if query.search_in_archives
            && matches!(entry.kind, EntryKind::File)
            && may_be_archive(archives, &entry)
        {
            pending.push((archive_root(root.clone()), depth));
        }
    } else {
        pending.push((root.clone(), depth));
    }
    while let Some((directory, depth)) = pending.pop() {
        check_cancel(cancel)?;
        if query.max_depth.is_some_and(|max_depth| depth >= max_depth) {
            continue;
        }
        match is_other_file(archives, &directory, cancel) {
            Ok(false) => {}
            Ok(true) => continue,
            Err(error) => {
                archive_diagnostic(&directory, &error, cancel, sink)?;
                continue;
            }
        }
        let child_depth = depth.saturating_add(1);
        let result = archives
            .resolve(&directory)
            .read_dir(&directory, cancel, &mut |entries| {
                for entry in entries {
                    if cancel.is_cancelled() {
                        break;
                    }
                    if !archive_entry_matches(&entry, query, name_regex, stats, sink) {
                        continue;
                    }
                    if entry.is_dir() {
                        pending.push((entry.location, child_depth));
                    } else if query.search_in_archives
                        && matches!(entry.kind, EntryKind::File)
                        && may_be_archive(archives, &entry)
                    {
                        pending.push((archive_root(entry.location), child_depth));
                    }
                }
            });
        check_cancel(cancel)?;
        if let Err(error) = result {
            archive_diagnostic(&directory, &error, cancel, sink)?;
        }
    }
    check_cancel(cancel)
}

/// Return false only for excluded entries, which also prune subtrees.
pub(super) fn archive_entry_matches(
    entry: &Entry,
    query: &SearchQuery,
    name_regex: Option<&Regex>,
    stats: &mut SearchStats,
    sink: &mut impl FnMut(SearchEvent),
) -> bool {
    stats.entries_scanned = stats.entries_scanned.saturating_add(1);
    let name = entry.name.to_string_lossy();
    if query.exclude.iter().any(|mask| mask.matches(&name)) {
        return false;
    }
    let kind_matches = match query.attrs.kind {
        SearchKind::Any => true,
        SearchKind::Files => matches!(entry.kind, EntryKind::File | EntryKind::Symlink { .. }),
        SearchKind::Directories => entry.is_dir(),
    };
    if query.name_mask.matches(&name)
        && name_regex.is_none_or(|regex| regex.is_match(&name))
        && query
            .attrs
            .hidden
            .is_none_or(|value| value == entry.attrs.hidden)
        && query
            .attrs
            .readonly
            .is_none_or(|value| value == entry.attrs.readonly)
        && kind_matches
        && query.size.contains(&entry.size.unwrap_or_default())
        && (query.modified.min.is_none() && query.modified.max.is_none()
            || entry
                .modified
                .is_some_and(|modified| query.modified.contains(&modified)))
        && (query.content.is_none() || matches!(entry.kind, EntryKind::File))
        // Archives keep no comments.
        && query.comment.is_none()
    {
        sink(SearchEvent::Hit(SearchHit {
            location: entry.location.clone(),
            name: entry.name.clone(),
            kind: entry.kind.clone(),
            size: entry.size.unwrap_or_default(),
            modified: entry.modified,
            matched_content: query.content.is_some(),
            snippet: None,
        }));
    }
    true
}

pub(super) fn archive_diagnostic(
    location: &Location,
    error: &VfsError,
    cancel: &CancelToken,
    sink: &mut impl FnMut(SearchEvent),
) -> Result<(), SearchError> {
    check_cancel(cancel)?;
    if matches!(error, VfsError::Cancelled) {
        return Err(SearchError::Cancelled);
    }
    sink(SearchEvent::Diagnostic(SearchDiagnostic {
        location: location.clone(),
        kind: if matches!(error, VfsError::Unsupported) {
            SearchDiagnosticKind::UnsupportedArchive
        } else {
            SearchDiagnosticKind::Io
        },
        // Both of these name the path, which is shown in front of them.
        message: match error {
            VfsError::Io { source, .. } => reason(source),
            VfsError::PermissionDenied(_) => reason(&std::io::ErrorKind::PermissionDenied.into()),
            other => other.to_string(),
        },
    }));
    check_cancel(cancel)
}

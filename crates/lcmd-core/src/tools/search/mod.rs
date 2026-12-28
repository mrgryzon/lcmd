use crate::file_id::FileId;
use crate::i18n::Fill;
use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex, mpsc::sync_channel};
use std::time::SystemTime;

use regex::Regex;

use crate::i18n::gettext;
use crate::vfs::archive::ArchiveVfs;
use crate::{CancelToken, EntryKind, Location, Mask, VfsRegistry};

mod results;
pub use results::ResultQueue;
mod content;
#[cfg(test)]
mod tests;
mod walk;
use content::{ContentMatcher, location_content_matches};
use walk::{
    ArchiveBackend, WalkTask, WalkWork, WalkWorker, check_cancel, walk_archive, walk_tree,
    worker_result,
};

const READ_CHUNK: usize = 16 * 1024;
// Arbitrary regexes require the complete input. Bound both memory and the
// work of an individual non-interruptible regex call.
const MAX_TEXT_BYTES: usize = 256 * 1024;
const REGEX_SIZE_LIMIT: usize = 1024 * 1024;
const WALK_QUEUE_CAPACITY: usize = 64;
const WALK_OPEN_FRAMES: usize = 4;
const WALK_MAX_WORKERS: usize = 8;

/// A file-size or modification-time bound. Bounds are inclusive.
#[derive(Clone, Debug)]
pub struct SearchRange<T> {
    pub min: Option<T>,
    pub max: Option<T>,
}

impl<T> Default for SearchRange<T> {
    fn default() -> Self {
        Self {
            min: None,
            max: None,
        }
    }
}

impl<T: PartialOrd> SearchRange<T> {
    /// Whether `value` is within the bounds.
    pub fn contains(&self, value: &T) -> bool {
        self.min.as_ref().is_none_or(|min| value >= min)
            && self.max.as_ref().is_none_or(|max| value <= max)
    }
}

/// Content matching mode. Hex patterns are whitespace-separated byte pairs,
/// for example `"CA FE 00"`.
#[derive(Clone, Debug)]
pub enum ContentQuery {
    Text {
        needle: String,
        case_sensitive: bool,
        whole_word: bool,
        encoding: SearchEncoding,
    },
    Regex {
        pattern: String,
        case_sensitive: bool,
        whole_word: bool,
        encoding: SearchEncoding,
    },
    Hex {
        pattern: String,
    },
}

/// Encoding policy for text content searches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SearchEncoding {
    /// Detect UTF-8/UTF-16 byte-order marks, then use chardetng.
    #[default]
    Auto,
    Utf8,
    Utf16Le,
    Utf16Be,
}

/// Search attributes supported by the filesystem walker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SearchKind {
    #[default]
    Any,
    Files,
    Directories,
}

/// Optional entry-attribute filters. `None` means don't filter on that field.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchAttrs {
    pub hidden: Option<bool>,
    pub readonly: Option<bool>,
    pub kind: SearchKind,
}

/// Search criteria for [`Searcher`].
///
/// Roots support local filesystems and archive locations. Set
/// `search_in_archives` to descend into supported archive files encountered
/// during traversal. Archive entries use the same filters and content budgets
/// as local entries; archive symlinks are never followed.
#[derive(Clone, Debug, Default)]
pub struct SearchQuery {
    pub roots: Vec<Location>,
    pub name_mask: Mask,
    pub name_regex: Option<String>,
    /// Matching names are excluded; these use the same syntax as `name_mask`.
    pub exclude: Vec<Mask>,
    pub content: Option<ContentQuery>,
    pub size: SearchRange<u64>,
    pub modified: SearchRange<SystemTime>,
    pub attrs: SearchAttrs,
    /// Only entries whose comment contains the text (local entries).
    pub comment: Option<crate::comments::CommentFilter>,
    /// Root entries have depth 0; their children have depth 1.
    pub max_depth: Option<usize>,
    pub follow_symlinks: bool,
    pub search_in_archives: bool,
    /// Do not descend into directories on another file system than the root
    /// they were reached from (like `find -xdev`). A mount point itself is
    /// still listed when it matches; only its content is skipped. Each root
    /// counts its own file system. Archive roots are unaffected.
    pub one_file_system: bool,
    /// Replaces the platform's file-system identity lookup (tests); `None`
    /// uses [`file_system_id`].
    pub fs_probe: Option<FsProbe>,
    /// Also report the folder being searched ([`SearchEvent::Progress`], at
    /// most a few times a second). Off by default.
    pub report_progress: bool,
}

/// Returns an identifier of the file system holding a path (`None`: unknown).
#[derive(Clone)]
pub struct FsProbe(pub Arc<ProbeFn>);

type ProbeFn = dyn Fn(&Path) -> Option<u64> + Send + Sync;

impl std::fmt::Debug for FsProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FsProbe")
    }
}

/// The identity of the file system holding `path` (links followed): the
/// device number on Unix, the volume serial number on Windows (see
/// [`FileId::device`]). `None` when the path cannot be read.
#[must_use]
pub fn file_system_id(path: &Path) -> Option<u64> {
    FileId::of_path(path).ok().map(FileId::device)
}

impl SearchQuery {
    /// The file system of `path`, or `None` when staying on one is off.
    fn fs_id(&self, path: &Path) -> Option<u64> {
        if !self.one_file_system {
            return None;
        }
        match &self.fs_probe {
            Some(probe) => (probe.0)(path),
            None => file_system_id(path),
        }
    }
}

/// A matching filesystem entry, optionally including the matching content.
#[derive(Clone, Debug)]
pub struct SearchHit {
    pub location: Location,
    pub name: std::ffi::OsString,
    pub kind: EntryKind,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub matched_content: bool,
    /// The first match of a content search: the line with the match.
    pub snippet: Option<MatchSnippet>,
}

/// The line of a file holding the first match of a content search, cut to a
/// readable length around the match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatchSnippet {
    pub text: String,
    /// The matched part of `text` (byte offsets on character boundaries);
    /// `None` when the match is not text (a hex pattern).
    pub range: Option<std::ops::Range<usize>>,
}

/// Non-fatal issues encountered while scanning.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchDiagnosticKind {
    UnsupportedLocation,
    UnsupportedArchive,
    /// Exact text/regex matching would exceed the bounded scan budget.
    ContentLimit,
    Io,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchDiagnostic {
    pub location: Location,
    pub kind: SearchDiagnosticKind,
    pub message: String,
}

/// Stream items emitted by [`Searcher::search`].
#[derive(Clone, Debug)]
pub enum SearchEvent {
    Hit(SearchHit),
    Diagnostic(SearchDiagnostic),
    /// The folder being searched now; only sent when
    /// [`SearchQuery::report_progress`] is set, and not for every folder.
    Progress(Location),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchStats {
    pub entries_scanned: u64,
    pub hits: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum SearchError {
    #[error("{}", crate::i18n::gettext("invalid name regular expression: {error}").fill(&[("error", .0)]))]
    InvalidNameRegex(#[source] regex::Error),
    #[error("{}", crate::i18n::gettext("invalid content regular expression: {error}").fill(&[("error", .0)]))]
    InvalidContentRegex(#[source] regex::Error),
    #[error("{}", crate::i18n::gettext("invalid hexadecimal content pattern"))]
    InvalidHexPattern,
    #[error("{}", crate::i18n::gettext("search cancelled"))]
    Cancelled,
    #[error("search worker state is poisoned: {0}")]
    PoisonedWorkerState(&'static str),
    #[error("search walker has no open folder iterator")]
    InvalidWalkerState,
}

/// Checks a content query without searching: a short, user-presentable message
/// for an invalid regular expression or hexadecimal pattern.
///
/// # Errors
/// Returns the one-line reason the query cannot be compiled.
pub fn validate_content(query: &ContentQuery) -> Result<(), String> {
    match ContentMatcher::new(Some(query)) {
        Ok(_) => Ok(()),
        Err(SearchError::InvalidContentRegex(error)) => {
            Err(crate::pattern::short_regex_error(&error))
        }
        Err(SearchError::InvalidHexPattern) => Err(gettext(
            "Hex pattern must be pairs of hex digits, for example CA FE 00",
        )),
        Err(error) => Err(error.to_string()),
    }
}

/// Synchronous file searcher with a bounded walker/content pipeline.
///
/// Hits and diagnostics are delivered as soon as they are found. Run `search`
/// on a worker thread when using it from a UI; cancelling the supplied token
/// stops traversal and content reads promptly between backend operations.
/// Archive `stat` and `open_read` calls cannot be interrupted by this token
/// because the [`Vfs`] interface does not currently accept one for those calls.
///
/// Literal and hex searches stream; auto-detected literal searches make two
/// passes. Regex searches preserve full-input semantics up to 256 KiB and
/// report [`SearchDiagnosticKind::ContentLimit`] for larger inputs.
#[derive(Clone, Copy, Debug, Default)]
pub struct Searcher;

impl Searcher {
    /// Search all roots and stream each hit or diagnostic through `sink`.
    ///
    /// Cancellation returns [`SearchError::Cancelled`]. Invalid query patterns
    /// are rejected before traversal begins. Filesystem failures are emitted
    /// as diagnostics and scanning continues where possible. Poisoned worker
    /// state is reported as [`SearchError::PoisonedWorkerState`].
    pub fn search(
        &self,
        query: &SearchQuery,
        cancel: &CancelToken,
        mut sink: impl FnMut(SearchEvent),
    ) -> Result<SearchStats, SearchError> {
        Self::search_with_hook(query, cancel, &mut sink, &|_| {})
    }

    /// Search using the registry's configured, shared archive backend.
    ///
    /// All other behavior is identical to [`Self::search`].
    pub fn search_with_registry(
        &self,
        query: &SearchQuery,
        cancel: &CancelToken,
        registry: &VfsRegistry,
        sink: impl FnMut(SearchEvent),
    ) -> Result<SearchStats, SearchError> {
        Self::search_impl(
            query,
            cancel,
            sink,
            &|_| {},
            &ArchiveBackend::Registry(registry),
        )
    }

    fn search_with_hook(
        query: &SearchQuery,
        cancel: &CancelToken,
        mut sink: impl FnMut(SearchEvent),
        visit: &(impl Fn(&Path) + Sync),
    ) -> Result<SearchStats, SearchError> {
        let archives = ArchiveBackend::Default(Arc::new(ArchiveVfs::default()));
        Self::search_impl(query, cancel, &mut sink, visit, &archives)
    }

    fn search_impl(
        query: &SearchQuery,
        cancel: &CancelToken,
        mut sink: impl FnMut(SearchEvent),
        visit: &(impl Fn(&Path) + Sync),
        archives: &ArchiveBackend<'_>,
    ) -> Result<SearchStats, SearchError> {
        check_cancel(cancel)?;
        let name_regex = query
            .name_regex
            .as_deref()
            .map(Regex::new)
            .transpose()
            .map_err(SearchError::InvalidNameRegex)?;
        let content_matcher = ContentMatcher::new(query.content.as_ref())?;
        std::thread::scope(|scope| {
            let (sender, receiver) = sync_channel(32);
            let walker = scope.spawn(|| {
                let work = WalkWork::new();
                let visited = Mutex::new(HashSet::new());
                let workers = std::thread::available_parallelism()
                    .map_or(2, usize::from)
                    .clamp(2, WALK_MAX_WORKERS);
                std::thread::scope(|scope| {
                    let mut handles = Vec::with_capacity(workers);
                    for _ in 0..workers {
                        let sender = sender.clone();
                        let work = &work;
                        let visited = &visited;
                        let name_regex = name_regex.as_ref();
                        handles.push(scope.spawn(move || {
                            let mut worker = WalkWorker::new(work);
                            let mut stats = SearchStats::default();
                            let mut emit = |event| {
                                if sender.send(event).is_err() {
                                    cancel.cancel();
                                }
                            };
                            while let Some(task) = work.take()? {
                                let result = match task {
                                    WalkTask::Roots => query.roots.iter().try_for_each(|root| {
                                        check_cancel(cancel)?;
                                        if let Location::Local(path) = root
                                            && !archives.elevated()
                                        {
                                            walk_tree(
                                                path, 0, None, true, query, name_regex, cancel,
                                                visited, work, &mut stats, &mut emit, visit,
                                                archives,
                                            )
                                        } else if matches!(
                                            root,
                                            Location::Archive { .. } | Location::Local(_)
                                        ) {
                                            // Archives, and local folders of an
                                            // elevated session (through the helper).
                                            walk_archive(
                                                root, 0, true, query, name_regex, cancel, archives,
                                                &mut stats, &mut emit,
                                            )
                                        } else {
                                            emit(SearchEvent::Diagnostic(SearchDiagnostic {
                                                location: root.clone(),
                                                kind: SearchDiagnosticKind::UnsupportedLocation,
                                                message:
                                                    "search supports local and archive roots only"
                                                        .to_owned(),
                                            }));
                                            Ok(())
                                        }
                                    }),
                                    WalkTask::Directory(path, depth, root_fs) => walk_tree(
                                        &path, depth, root_fs, false, query, name_regex, cancel,
                                        visited, work, &mut stats, &mut emit, visit, archives,
                                    ),
                                };
                                work.finish()?;
                                result?;
                            }
                            worker.completed = true;
                            Ok::<_, SearchError>(stats)
                        }));
                    }
                    drop(sender);
                    let mut stats = SearchStats::default();
                    let mut result = Ok(());
                    for handle in handles {
                        match worker_result(handle.join(), &work, &visited) {
                            Ok(worker_stats) => {
                                stats.entries_scanned = stats
                                    .entries_scanned
                                    .saturating_add(worker_stats.entries_scanned);
                            }
                            Err(error) => {
                                if result.is_ok()
                                    || matches!(error, SearchError::PoisonedWorkerState(_))
                                    || matches!(&result, Err(SearchError::Cancelled))
                                {
                                    result = Err(error);
                                }
                            }
                        }
                    }
                    result.map(|()| stats)
                })
            });
            let result = (|| {
                let mut hits = 0_u64;
                for event in &receiver {
                    check_cancel(cancel)?;
                    let mut event = event;
                    if let (SearchEvent::Hit(hit), Some(matcher)) = (&mut event, &content_matcher) {
                        let mut snippet = None;
                        if !location_content_matches(
                            &hit.location,
                            matcher,
                            query.follow_symlinks,
                            cancel,
                            archives,
                            &mut snippet,
                            &mut sink,
                        )? {
                            continue;
                        }
                        hit.snippet = snippet;
                    }
                    check_cancel(cancel)?;
                    if matches!(event, SearchEvent::Hit(_)) {
                        hits = hits.saturating_add(1);
                    }
                    sink(event);
                    check_cancel(cancel)?;
                }
                check_cancel(cancel)?;
                Ok(hits)
            })();
            // Disconnect before joining so a cancelled consumer cannot leave
            // the walker blocked on a full queue.
            drop(receiver);
            let traversal = walker
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
            match (result, traversal) {
                (Err(SearchError::Cancelled), Err(error))
                    if !matches!(error, SearchError::Cancelled) =>
                {
                    Err(error)
                }
                (Err(error), _) | (_, Err(error)) => Err(error),
                (Ok(hits), Ok(mut stats)) => {
                    stats.hits = hits;
                    Ok(stats)
                }
            }
        })
    }
}

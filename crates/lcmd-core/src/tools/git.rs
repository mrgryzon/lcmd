//! Git awareness: the status of the entries of a folder inside a Git working tree.
//!
//! The status comes from the `git` command line (no libgit2): [`service`] runs
//! `git status --porcelain=v2 --branch -z --ignored=matching` off the calling
//! thread, with a timeout, and [`parse_status`] turns its output into a
//! [`GitStatus`]. Everything in this file is pure: the parser, the lookup of one
//! entry ([`GitView::cell`]) and the texts of the branch.
//!
//! Untracked and ignored folders are reported by Git as one record (`? dir/`), so
//! entries inside them inherit the mark ([`CellKind::Inherited`]); a folder that
//! contains changes shows an aggregate ([`CellKind::Contains`]).

use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub mod service;
#[cfg(test)]
mod tests;
pub mod watch;

pub use service::{GitError, GitOutcome, GitService, find_repository_dir};
pub use watch::GitWatchPlan;

/// Id of the Git column in a view mode's `columns`.
pub const COLUMN_ID: &str = "git";

/// What a status record says about a path, most important first: the order is the
/// sort order of the Git column and the priority when a folder contains several.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum GitMark {
    /// An unresolved merge conflict.
    Conflicted,
    /// Content (or type, or mode) changed, in the index or the working tree.
    Modified,
    /// A new file in the index (or intended to be added).
    Added,
    /// Removed from the index or the working tree.
    Deleted,
    /// Renamed in the index (the old path is in [`FileStatus::original`]).
    Renamed,
    /// Not tracked and not ignored.
    Untracked,
    /// Ignored through `.gitignore` and friends.
    Ignored,
}

impl GitMark {
    /// A single character for narrow cells, the letters `git status --short` uses.
    pub fn symbol(self) -> &'static str {
        match self {
            Self::Conflicted => "U",
            Self::Modified => "M",
            Self::Added => "A",
            Self::Deleted => "D",
            Self::Renamed => "R",
            Self::Untracked => "?",
            Self::Ignored => "!",
        }
    }
}

/// Where a change is: in the index (staged), in the working tree, or both.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Staging {
    /// Not applicable (untracked, ignored, conflicts).
    #[default]
    None,
    Staged,
    Unstaged,
    /// Staged, and changed again after staging.
    Both,
}

/// The status of one path of the working tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileStatus {
    pub mark: GitMark,
    pub staging: Staging,
    /// The record stands for a whole folder (`? dir/`, `! dir/`): everything below
    /// it has the same mark.
    pub whole_dir: bool,
    /// A renamed or copied path: where it came from.
    pub original: Option<PathBuf>,
    /// The path is a submodule: the mark is the submodule's own status.
    pub submodule: bool,
}

/// What `HEAD` points at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Head {
    /// On a branch with at least one commit.
    Branch(String),
    /// Detached: the abbreviated commit (seven characters).
    Detached(String),
    /// A branch without commits yet.
    Unborn(String),
}

impl Head {
    /// The branch name or the short commit.
    pub fn name(&self) -> &str {
        match self {
            Self::Branch(name) | Self::Detached(name) | Self::Unborn(name) => name,
        }
    }
}

/// The branch headers of `git status --branch`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BranchInfo {
    pub head: Option<Head>,
    pub upstream: Option<String>,
    /// Commits ahead of and behind the upstream, when there is one.
    pub ahead_behind: Option<(u32, u32)>,
}

/// The result of one `git status`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitStatus {
    /// The top level of the working tree.
    pub root: PathBuf,
    pub branch: BranchInfo,
    /// Everything that is not clean, by path relative to `root`.
    files: HashMap<PathBuf, FileStatus>,
    /// Folders that contain something changed (not ignored): the strongest mark below.
    contains: HashMap<PathBuf, GitMark>,
    /// Anything changed, untracked included (ignored files do not count).
    dirty: bool,
}

/// Why a cell has its mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellKind {
    /// Git has a record for this very path.
    Own,
    /// A folder above the path is untracked or ignored as a whole.
    Inherited,
    /// A folder with changes below it.
    Contains,
}

/// The Git cell of one entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitCell {
    pub mark: GitMark,
    pub kind: CellKind,
    pub staging: Staging,
    /// The old path of a renamed entry.
    pub original: Option<PathBuf>,
    pub submodule: bool,
}

impl GitStatus {
    /// The status of the path `relative` to the root. A folder (`is_dir`) with no
    /// record of its own gets the aggregate of what is below it.
    pub fn lookup(&self, relative: &Path, is_dir: bool) -> Option<GitCell> {
        if let Some(file) = self.files.get(relative) {
            return Some(GitCell {
                mark: file.mark,
                kind: CellKind::Own,
                staging: file.staging,
                original: file.original.clone(),
                submodule: file.submodule,
            });
        }
        for ancestor in relative.ancestors().skip(1) {
            if ancestor.as_os_str().is_empty() {
                break;
            }
            if let Some(file) = self.files.get(ancestor)
                && file.whole_dir
            {
                return Some(GitCell {
                    mark: file.mark,
                    kind: CellKind::Inherited,
                    staging: Staging::None,
                    original: None,
                    submodule: false,
                });
            }
        }
        if is_dir && let Some(mark) = self.contains.get(relative) {
            return Some(GitCell {
                mark: *mark,
                kind: CellKind::Contains,
                staging: Staging::None,
                original: None,
                submodule: false,
            });
        }
        None
    }

    /// Whether anything is changed, staged or untracked (ignored files do not count).
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// The number of paths Git reported.
    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// The record of `relative`, if Git has one.
    pub fn file(&self, relative: &Path) -> Option<&FileStatus> {
        self.files.get(relative)
    }
}

/// A [`GitStatus`] seen from one folder: `prefix` is the folder's path inside the
/// working tree (empty at the root).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitView {
    pub status: Arc<GitStatus>,
    pub prefix: PathBuf,
}

impl GitView {
    /// The cell of the entry `name` of the folder.
    pub fn cell(&self, name: &OsStr, is_dir: bool) -> Option<GitCell> {
        self.status.lookup(&self.prefix.join(name), is_dir)
    }

    /// The sort key of a cell: the mark's rank, entries without a mark last.
    pub fn rank(&self, name: &OsStr, is_dir: bool) -> u8 {
        self.cell(name, is_dir)
            .map_or(u8::MAX, |cell| cell.mark as u8)
    }

    /// What the status bar of a panel says about the branch, or `None` without
    /// branch information.
    pub fn branch_summary(&self) -> Option<BranchSummary<'_>> {
        let head = self.status.branch.head.as_ref()?;
        let ahead_behind = self
            .status
            .branch
            .ahead_behind
            .filter(|(ahead, behind)| *ahead > 0 || *behind > 0);
        Some(BranchSummary {
            head,
            ahead_behind,
            dirty: self.status.is_dirty(),
        })
    }
}

/// The branch facts a status bar shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BranchSummary<'a> {
    pub head: &'a Head,
    /// Commits ahead of and behind the upstream; `None` without an upstream or
    /// when both are zero.
    pub ahead_behind: Option<(u32, u32)>,
    /// The working tree has uncommitted changes (untracked files included).
    pub dirty: bool,
}

/// Parses the output of `git status --porcelain=v2 --branch -z --ignored=matching`
/// run in the working tree `root`.
///
/// Unknown records and malformed lines are skipped; a status never fails to
/// parse, so a newer Git that adds a record kind does not break the column.
pub fn parse_status(root: PathBuf, output: &[u8]) -> GitStatus {
    let mut status = GitStatus {
        root,
        ..GitStatus::default()
    };
    let mut oid: Option<String> = None;
    let mut head: Option<String> = None;
    let mut records = output.split(|byte| *byte == 0);
    while let Some(record) = records.next() {
        if record.is_empty() {
            continue;
        }
        match record[0] {
            b'#' => parse_header(record, &mut status.branch, &mut oid, &mut head),
            b'1' => {
                let fields = split_fields(record, 9);
                if let [_, xy, sub, .., path] = fields.as_slice() {
                    insert(&mut status, ordinary(xy, sub, path, None));
                }
            }
            b'2' => {
                let fields = split_fields(record, 10);
                // With -z the original path is a record of its own.
                let original = records.next().filter(|path| !path.is_empty());
                if let [_, xy, sub, .., score, path] = fields.as_slice() {
                    let mut entry = ordinary(xy, sub, path, original);
                    if score.first() == Some(&b'C') && entry.1.mark == GitMark::Renamed {
                        entry.1.mark = GitMark::Added;
                    }
                    insert(&mut status, entry);
                }
            }
            b'u' => {
                let fields = split_fields(record, 11);
                if let Some(path) = fields.last().filter(|_| fields.len() == 11) {
                    let (path, whole_dir) = split_path(path);
                    insert(
                        &mut status,
                        (
                            path,
                            FileStatus {
                                mark: GitMark::Conflicted,
                                staging: Staging::None,
                                whole_dir,
                                original: None,
                                submodule: fields[2].first() == Some(&b'S'),
                            },
                        ),
                    );
                }
            }
            b'?' | b'!' => {
                if let Some(path) = record.get(2..).filter(|path| !path.is_empty()) {
                    let (path, whole_dir) = split_path(path);
                    insert(
                        &mut status,
                        (
                            path,
                            FileStatus {
                                mark: if record[0] == b'?' {
                                    GitMark::Untracked
                                } else {
                                    GitMark::Ignored
                                },
                                staging: Staging::None,
                                whole_dir,
                                original: None,
                                submodule: false,
                            },
                        ),
                    );
                }
            }
            _ => {}
        }
    }
    status.branch.head = match (head.as_deref(), oid.as_deref()) {
        (Some("(detached)"), Some(oid)) => Some(Head::Detached(oid.chars().take(7).collect())),
        (Some("(detached)"), None) | (None, _) => None,
        (Some(name), Some("(initial)")) => Some(Head::Unborn(name.to_owned())),
        (Some(name), _) => Some(Head::Branch(name.to_owned())),
    };
    status
}

fn parse_header(
    record: &[u8],
    branch: &mut BranchInfo,
    oid: &mut Option<String>,
    head: &mut Option<String>,
) {
    let text = String::from_utf8_lossy(record);
    let Some(rest) = text.strip_prefix("# ") else {
        return;
    };
    let Some((key, value)) = rest.split_once(' ') else {
        return;
    };
    match key {
        "branch.oid" => *oid = Some(value.to_owned()),
        "branch.head" => *head = Some(value.to_owned()),
        "branch.upstream" => branch.upstream = Some(value.to_owned()),
        "branch.ab" => {
            let mut parts = value.split(' ');
            let ahead = parts.next().and_then(|n| n.strip_prefix('+'));
            let behind = parts.next().and_then(|n| n.strip_prefix('-'));
            if let (Some(ahead), Some(behind)) = (ahead, behind)
                && let (Ok(ahead), Ok(behind)) = (ahead.parse(), behind.parse())
            {
                branch.ahead_behind = Some((ahead, behind));
            }
        }
        _ => {}
    }
}

/// Splits at the first `count - 1` spaces; the last field keeps the rest (a path
/// may contain spaces).
fn split_fields(record: &[u8], count: usize) -> Vec<&[u8]> {
    let mut fields = Vec::with_capacity(count);
    let mut rest = record;
    while fields.len() + 1 < count {
        match rest.iter().position(|byte| *byte == b' ') {
            Some(at) => {
                fields.push(&rest[..at]);
                rest = &rest[at + 1..];
            }
            None => return fields,
        }
    }
    fields.push(rest);
    fields
}

fn ordinary(xy: &[u8], sub: &[u8], path: &[u8], original: Option<&[u8]>) -> (PathBuf, FileStatus) {
    let (x, y) = match xy {
        [x, y] => (*x, *y),
        _ => (b'.', b'M'),
    };
    let staged = x != b'.';
    let unstaged = y != b'.';
    let (path, whole_dir) = split_path(path);
    (
        path,
        FileStatus {
            mark: classify(x, y),
            staging: match (staged, unstaged) {
                (true, true) => Staging::Both,
                (true, false) => Staging::Staged,
                (false, true) => Staging::Unstaged,
                (false, false) => Staging::None,
            },
            whole_dir,
            original: original.map(|path| split_path(path).0),
            submodule: sub.first() == Some(&b'S'),
        },
    )
}

/// The mark of the index (`x`) and working tree (`y`) letters of an `XY` code.
fn classify(x: u8, y: u8) -> GitMark {
    if x == b'U' || y == b'U' || (x == b'A' && y == b'A') || (x == b'D' && y == b'D') {
        GitMark::Conflicted
    } else if x == b'D' || y == b'D' {
        GitMark::Deleted
    } else if x == b'R' || y == b'R' {
        GitMark::Renamed
    } else if matches!(x, b'A' | b'C') || matches!(y, b'A' | b'C') {
        GitMark::Added
    } else {
        GitMark::Modified
    }
}

/// A path as the OS has it, without the trailing slash Git adds to folders.
fn split_path(bytes: &[u8]) -> (PathBuf, bool) {
    let (bytes, whole_dir) = match bytes.strip_suffix(b"/") {
        Some(stripped) => (stripped, true),
        None => (bytes, false),
    };
    (path_from_bytes(bytes), whole_dir)
}

#[cfg(unix)]
fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    PathBuf::from(OsStr::from_bytes(bytes))
}

#[cfg(not(unix))]
fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
}

fn insert(status: &mut GitStatus, (path, file): (PathBuf, FileStatus)) {
    if file.mark != GitMark::Ignored {
        status.dirty = true;
        let aggregate = if file.mark == GitMark::Conflicted {
            GitMark::Conflicted
        } else {
            GitMark::Modified
        };
        for ancestor in path.ancestors().skip(1) {
            if ancestor.as_os_str().is_empty() {
                break;
            }
            status
                .contains
                .entry(ancestor.to_owned())
                .and_modify(|mark| *mark = (*mark).min(aggregate))
                .or_insert(aggregate);
        }
    }
    status.files.insert(path, file);
}

/// The text of the branch for a status bar: `branch main`, `detached at abc1234`.
/// Ahead/behind and the dirty hint are the caller's, because they are translated
/// separately.
pub fn arrows(ahead: u32, behind: u32) -> String {
    let mut parts = Vec::new();
    if ahead > 0 {
        parts.push(format!("\u{2191}{ahead}"));
    }
    if behind > 0 {
        parts.push(format!("\u{2193}{behind}"));
    }
    parts.join(" ")
}

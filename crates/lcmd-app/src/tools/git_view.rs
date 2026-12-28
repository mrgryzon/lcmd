//! Git awareness in the panels: the texts of the Git column and of the branch in
//! the status bar, the on/off switch (`panels.git_status`) and the shared
//! [`GitService`] that runs `git` off the main thread.
//!
//! The status itself is found by `lcmd_core::git`; a tab keeps it in
//! `TabState::git` (set by `Msg::SetGitView`), and the panel renders from there.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use lcmd_core::git::{CellKind, GitCell, GitMark, GitService, GitView, Head, Staging, arrows};

use crate::i18n::{Fill, gettext, pgettext};

static ENABLED: AtomicBool = AtomicBool::new(true);

/// Whether `panels.git_status` is on.
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

pub fn set_enabled(enabled: bool) {
    ENABLED.store(enabled, Ordering::Relaxed);
}

static SERVICE: Mutex<Option<GitService>> = Mutex::new(None);

/// The service all windows share (it caches per repository).
pub fn service() -> GitService {
    SERVICE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_with(GitService::new)
        .clone()
}

/// Replaces the service (tests run a fake `git`).
#[cfg(test)]
pub fn set_service(service: GitService) {
    *SERVICE.lock().unwrap_or_else(PoisonError::into_inner) = Some(service);
}

/// What a cell of the Git column shows.
pub struct CellText {
    /// A letter of `git status --short`.
    pub symbol: String,
    pub tooltip: String,
    /// CSS class of the label: an Adwaita colour (`git-success`, `git-warning`,
    /// `git-error`, `git-dim`).
    pub class: &'static str,
}

fn mark_name(mark: GitMark) -> String {
    match mark {
        GitMark::Conflicted => gettext("Merge conflict"),
        GitMark::Modified => gettext("Modified"),
        GitMark::Added => gettext("Added"),
        GitMark::Deleted => gettext("Deleted"),
        GitMark::Renamed => gettext("Renamed"),
        GitMark::Untracked => gettext("Untracked"),
        GitMark::Ignored => gettext("Ignored"),
    }
}

fn mark_class(mark: GitMark) -> &'static str {
    match mark {
        GitMark::Conflicted | GitMark::Deleted => "git-error",
        GitMark::Modified => "git-warning",
        GitMark::Added | GitMark::Renamed | GitMark::Untracked => "git-success",
        GitMark::Ignored => "git-dim",
    }
}

/// The symbol, tooltip and colour of `cell`.
pub fn cell_text(cell: &GitCell) -> CellText {
    let tooltip = match cell.kind {
        CellKind::Contains => {
            if cell.mark == GitMark::Conflicted {
                gettext("Contains files with merge conflicts")
            } else {
                gettext("Contains modified, added or untracked files")
            }
        }
        CellKind::Inherited => {
            if cell.mark == GitMark::Ignored {
                gettext("Inside an ignored folder")
            } else {
                gettext("Inside an untracked folder")
            }
        }
        CellKind::Own => own_tooltip(cell),
    };
    CellText {
        symbol: cell.mark.symbol().to_owned(),
        tooltip,
        class: mark_class(cell.mark),
    }
}

fn own_tooltip(cell: &GitCell) -> String {
    let mut text = mark_name(cell.mark);
    if cell.submodule {
        // Translators: {status} is a Git status such as "Modified"; the entry is a submodule.
        text = gettext("{status} (submodule)").fill(&[("status", &text)]);
    }
    let staging = match cell.staging {
        Staging::None => None,
        Staging::Staged => Some(gettext("staged")),
        Staging::Unstaged => Some(gettext("not staged")),
        Staging::Both => Some(gettext("staged, then changed again")),
    };
    if let Some(staging) = staging {
        // Translators: {status} is a Git status such as "Modified", {staging} says
        // whether the change is in the index, e.g. "staged".
        text = gettext("{status} ({staging})").fill(&[("status", &text), ("staging", &staging)]);
    }
    if let Some(original) = &cell.original {
        // Translators: {status} is a Git status such as "Renamed", {name} the old path.
        text = gettext("{status} from {name}")
            .fill(&[("status", &text), ("name", &original.display().to_string())]);
    }
    text
}

/// The parts of the status bar text about the branch: `branch main ↑2 ↓1`, then
/// `changes` while the working tree is dirty.
pub fn status_parts(view: &GitView) -> Vec<String> {
    let Some(summary) = view.branch_summary() else {
        return Vec::new();
    };
    let mut branch = match summary.head {
        // Translators: status bar of a panel inside a Git working tree; {name} is
        // the checked out branch, e.g. "branch main".
        Head::Branch(name) => gettext("branch {name}").fill(&[("name", name)]),
        // Translators: {name} is the branch of a repository without commits.
        Head::Unborn(name) => gettext("branch {name} (no commits)").fill(&[("name", name)]),
        // Translators: HEAD is detached; {commit} is the abbreviated commit id.
        Head::Detached(commit) => gettext("detached at {commit}").fill(&[("commit", commit)]),
    };
    if let Some((ahead, behind)) = summary.ahead_behind {
        branch.push(' ');
        branch.push_str(&arrows(ahead, behind));
    }
    let mut parts = vec![branch];
    if summary.dirty {
        // Translators: short hint in the status bar: the Git working tree has
        // uncommitted changes.
        parts.push(pgettext("git status bar", "changes"));
    }
    parts
}

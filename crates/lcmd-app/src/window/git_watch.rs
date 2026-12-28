//! Watching the Git folders of the repositories the panels show, so that a
//! commit, a checkout or staging done elsewhere reaches the Git column and the
//! status bar. What to watch is decided by
//! [`lcmd_core::git::GitWatchPlan`].
//!
//! One watcher and one thread per repository, both only while a tab shows it.
//! The thread sleeps until a watched folder reports something, waits for Git to
//! finish and compares the files a status depends on: only a change of those
//! asks for the status again. `git status` of the application writes nothing
//! (`--no-optional-locks`), so it cannot set itself off.

use std::collections::{BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use lcmd_core::git::GitWatchPlan;
use lcmd_core::{Location, Side};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use super::LcmdWindow;

/// How long nothing must happen before the files are compared.
const QUIET: Duration = Duration::from_millis(300);
/// A repository that never comes to rest (a long rebase) is compared this often.
const LONGEST: Duration = Duration::from_secs(2);
/// A file changed this short before the watch began may have changed after the
/// status shown was read.
const RECENT: Duration = Duration::from_secs(10);

/// The watch of one repository.
pub(super) struct GitWatch {
    upstreams: BTreeSet<String>,
    /// Tells the messages of this watch from those of an earlier one.
    serial: u64,
    /// `None` until the thread has read the repository, and for one that is not
    /// watched (on a network file system).
    watcher: Option<Box<dyn std::any::Any + Send>>,
}

#[derive(Default)]
pub(super) struct GitWatches {
    repositories: HashMap<PathBuf, GitWatch>,
    last_serial: u64,
}

struct ShownTab {
    side: Side,
    tab_id: u64,
    location: Location,
    path: PathBuf,
    /// The root and the upstream of the status the tab has.
    status: Option<(PathBuf, Option<String>)>,
}

impl ShownTab {
    /// Whether the tab shows the repository `root`: by its status, or (none
    /// yet, after moving within it) by its folder.
    fn shows(&self, root: &Path) -> bool {
        match &self.status {
            Some((own, _)) => own == root,
            None => self.path.starts_with(root),
        }
    }
}

impl LcmdWindow {
    fn local_tabs(&self) -> Vec<ShownTab> {
        self.with_state(|state| {
            [Side::Left, Side::Right]
                .into_iter()
                .flat_map(|side| state.panel(side).tabs.iter().map(move |tab| (side, tab)))
                .filter_map(|(side, tab)| {
                    let Location::Local(path) = &tab.location else {
                        return None;
                    };
                    Some(ShownTab {
                        side,
                        tab_id: tab.id,
                        location: tab.location.clone(),
                        path: path.clone(),
                        status: tab.git.as_ref().map(|view| {
                            (
                                view.status.root.clone(),
                                view.status.branch.upstream.clone(),
                            )
                        }),
                    })
                })
                .collect()
        })
    }

    /// Starts and ends watches so that exactly the repositories some tab shows
    /// are watched.
    pub(super) fn sync_git_watches(&self) {
        let enabled = crate::tools::git_view::enabled();
        let tabs = if enabled {
            self.local_tabs()
        } else {
            Vec::new()
        };
        let mut wanted: HashMap<&Path, BTreeSet<String>> = HashMap::new();
        for (root, upstream) in tabs.iter().filter_map(|tab| tab.status.as_ref()) {
            wanted.entry(root).or_default().extend(upstream.clone());
        }
        let controller = self.controller();
        let mut watches = controller.git_watches.borrow_mut();
        watches
            .repositories
            .retain(|root, watch| match wanted.get(root.as_path()) {
                Some(upstreams) => *upstreams == watch.upstreams,
                None => tabs.iter().any(|tab| tab.shows(root)),
            });
        for (root, upstreams) in wanted {
            if watches.repositories.contains_key(root) {
                continue;
            }
            watches.last_serial += 1;
            let serial = watches.last_serial;
            watches.repositories.insert(
                root.to_path_buf(),
                GitWatch {
                    upstreams: upstreams.clone(),
                    serial,
                    watcher: None,
                },
            );
            let window: glib::SendWeakRef<Self> = self.downgrade().into();
            let root = root.to_path_buf();
            let upstreams: Vec<String> = upstreams.into_iter().collect();
            let started = std::thread::Builder::new()
                .name("lcmd-git-watch".to_owned())
                .spawn(move || watch_repository(&window, &root, &upstreams, serial));
            if let Err(error) = started {
                eprintln!("lcmd: could not watch a Git repository: {error}");
            }
        }
    }

    fn install_git_watch(&self, root: &Path, serial: u64, watcher: Box<dyn std::any::Any + Send>) {
        if let Some(watch) = self
            .controller()
            .git_watches
            .borrow_mut()
            .repositories
            .get_mut(root)
            .filter(|watch| watch.serial == serial)
        {
            watch.watcher = Some(watcher);
        }
    }

    /// The files of the repository `root` changed; `moved`: other folders have
    /// to be watched now.
    fn git_changed(&self, root: &Path, serial: u64, moved: bool) {
        {
            let controller = self.controller();
            let mut watches = controller.git_watches.borrow_mut();
            if watches
                .repositories
                .get(root)
                .is_none_or(|watch| watch.serial != serial)
            {
                return;
            }
            if moved {
                watches.repositories.remove(root);
            }
        }
        if moved {
            self.sync_git_watches();
        }
        for tab in self.local_tabs() {
            if tab.shows(root) {
                self.request_git_status(tab.side, tab.tab_id, &tab.location);
            }
        }
    }

    /// The watched repositories that have their watcher.
    #[cfg(test)]
    pub(crate) fn watched_repositories(&self) -> Vec<PathBuf> {
        self.controller()
            .git_watches
            .borrow()
            .repositories
            .iter()
            .filter(|(_, watch)| watch.watcher.is_some())
            .map(|(root, _)| root.clone())
            .collect()
    }
}

/// The body of the thread of one watch: it ends when the watcher is dropped.
fn watch_repository(
    window: &glib::SendWeakRef<LcmdWindow>,
    root: &Path,
    upstreams: &[String],
    serial: u64,
) {
    if on_network(root) {
        return;
    }
    let Some(mut plan) = GitWatchPlan::read(root, upstreams) else {
        return;
    };
    let (event_sender, changes) = mpsc::channel();
    let folders: Vec<PathBuf> = plan.folders().iter().map(|path| plain(path)).collect();
    let concerned = folders.clone();
    let watcher = RecommendedWatcher::new(
        move |event: notify::Result<notify::Event>| {
            if concerns(event, &concerned) {
                let _ = event_sender.send(());
            }
        },
        super::watcher_config(),
    );
    let mut watcher = match watcher {
        Ok(watcher) => watcher,
        Err(error) => {
            eprintln!("lcmd: could not watch a Git repository: {error}");
            return;
        }
    };
    for (folder, mode) in watched_folders(root, &folders) {
        if !on_network(&folder)
            && let Err(error) = watcher.watch(&folder, mode)
        {
            eprintln!("lcmd: could not watch {}: {error}", folder.display());
        }
    }
    let restore = {
        let (window, root) = (window.clone(), root.to_path_buf());
        move || {
            let (window, root) = (window.clone(), root.clone());
            glib::idle_add_once(move || {
                if let Some(window) = window.upgrade() {
                    window.git_changed(&root, serial, true);
                }
            });
        }
    };
    let watcher = super::slow_loads::releasable(root, Box::new(watcher), restore);
    let target = window.clone();
    let installed = root.to_path_buf();
    glib::idle_add_once(move || {
        if let Some(window) = target.upgrade() {
            window.install_git_watch(&installed, serial, watcher);
        }
    });
    // What happened while the watch was being set up.
    let mut missed = true;
    loop {
        if !missed {
            if changes.recv().is_err() {
                return;
            }
            let first = Instant::now();
            while first.elapsed() < LONGEST && changes.recv_timeout(QUIET).is_ok() {}
        }
        let now = GitWatchPlan::read(root, upstreams).unwrap_or_default();
        if now != plan || (missed && now.changed_within(RECENT)) {
            let moved = now.folders() != plan.folders();
            let target = window.clone();
            let repository = root.to_path_buf();
            glib::idle_add_once(move || {
                if let Some(window) = target.upgrade() {
                    window.git_changed(&repository, serial, moved);
                }
            });
            if moved {
                return;
            }
            plan = now;
        }
        missed = false;
    }
}

/// Whether an event is about something in one of the watched folders.
fn concerns(event: notify::Result<notify::Event>, folders: &[PathBuf]) -> bool {
    // An error (events lost, a folder gone) is a reason to look.
    let Ok(event) = event else {
        return true;
    };
    if matches!(event.kind, EventKind::Access(kind)
        if kind != notify::event::AccessKind::Close(notify::event::AccessMode::Write))
    {
        return false;
    }
    event.need_rescan()
        || event.paths.iter().any(|path| {
            folders
                .iter()
                .any(|folder| path == folder || path.parent() == Some(folder))
        })
}

#[cfg(not(windows))]
fn watched_folders(_root: &Path, folders: &[PathBuf]) -> Vec<(PathBuf, RecursiveMode)> {
    folders
        .iter()
        .map(|folder| (folder.clone(), RecursiveMode::NonRecursive))
        .collect()
}

/// Windows cannot rename a folder while one below it is open, so the Git folder
/// inside a working tree is watched from the tree's root (which can still be
/// renamed), and only what is outside it (a worktree, a submodule) on its own.
#[cfg(windows)]
fn watched_folders(root: &Path, folders: &[PathBuf]) -> Vec<(PathBuf, RecursiveMode)> {
    let root = plain(root);
    let mut watched: Vec<_> = folders
        .iter()
        .filter(|folder| !folder.starts_with(&root))
        .map(|folder| (folder.clone(), RecursiveMode::NonRecursive))
        .collect();
    if watched.len() < folders.len() {
        watched.push((root, RecursiveMode::Recursive));
    }
    watched
}

/// `path` without its `.` and `..` parts, as `gitdir:` pointers have them.
fn plain(path: &Path) -> PathBuf {
    let mut plain = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                plain.pop();
            }
            other => plain.push(other),
        }
    }
    plain
}

/// Nothing is watched on a network file system.
#[cfg(not(windows))]
fn on_network(path: &Path) -> bool {
    super::needs_polling(path)
}

#[cfg(windows)]
fn on_network(path: &Path) -> bool {
    use lcmd_core::{BasicPlatform, PlatformServices, VolumeKind};
    use std::path::Prefix;

    let path = plain(path);
    let unc = path.components().next().is_some_and(|first| {
        matches!(first, Component::Prefix(prefix)
            if matches!(prefix.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..)))
    });
    unc || BasicPlatform
        .volumes()
        .unwrap_or_default()
        .iter()
        .any(|volume| {
            volume.kind == VolumeKind::Network
                && matches!(&volume.location, Location::Local(mount) if path.starts_with(mount))
        })
}

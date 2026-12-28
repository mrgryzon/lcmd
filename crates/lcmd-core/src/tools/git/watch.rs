//! What to watch so that the Git status of a working tree is read again after a
//! commit, a checkout or staging done outside the application.
//!
//! [`GitWatchPlan::read`] looks at the repository's Git folder (starting
//! nothing) and names the folders to watch and the state of the files in them
//! that a status depends on: `HEAD`, `index`, `packed-refs`, `config`, the
//! current branch and its upstream (or `reftable/tables.list`), for the working
//! tree and for its checked out submodules. A `.git` file (worktree, submodule)
//! is followed. Two plans differ when something a status depends on did, so an
//! event that changed nothing (a lock file, a file only read) asks for nothing.
//!
//! The repository is untrusted: names from it are only joined below its Git
//! folder, only regular files are read, and only their beginning.

use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

/// The most submodules whose own Git folders are watched.
const MAX_SUBMODULES: usize = 32;
/// The most bytes read of `HEAD`, `.git` or `commondir`.
const MAX_POINTER: u64 = 4096;
/// The most bytes read of `.gitmodules`.
const MAX_MODULES: u64 = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    modified: Option<SystemTime>,
    len: u64,
    /// Replacing a file (Git renames a lock file over it) changes this.
    inode: u64,
}

fn stamp(path: &Path) -> Option<Stamp> {
    let metadata = fs::metadata(path).ok().filter(fs::Metadata::is_file)?;
    #[cfg(unix)]
    let inode = std::os::unix::fs::MetadataExt::ino(&metadata);
    #[cfg(not(unix))]
    let inode = 0;
    Some(Stamp {
        modified: metadata.modified().ok(),
        len: metadata.len(),
        inode,
    })
}

/// The folders to watch for one working tree and the state of what is in them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitWatchPlan {
    folders: Vec<PathBuf>,
    files: Vec<(PathBuf, Option<Stamp>)>,
}

impl GitWatchPlan {
    /// The plan for the working tree `root`, whose branch tracks one of
    /// `upstreams` (`origin/main`; several while some panels know an older
    /// status). `None` when `root` has no Git folder.
    pub fn read(root: &Path, upstreams: &[String]) -> Option<Self> {
        let mut plan = Self::default();
        plan.repository(root, upstreams)?;
        let modules = root.join(".gitmodules");
        if let Some(text) = read_start(&modules, MAX_MODULES) {
            plan.file(modules);
            let paths = text
                .lines()
                .filter_map(|line| line.trim().strip_prefix("path"))
                .filter_map(|rest| rest.trim_start().strip_prefix('='))
                .map(str::trim)
                .filter(|path| is_below(path))
                .take(MAX_SUBMODULES);
            for path in paths {
                // Not checked out: nothing to watch.
                let _ = plan.repository(&root.join(path), &[]);
            }
        }
        plan.folders.sort();
        plan.folders.dedup();
        Some(plan)
    }

    /// The folders to watch, each on its own (not its subfolders).
    pub fn folders(&self) -> &[PathBuf] {
        &self.folders
    }

    /// Whether one of the files changed less than `within` ago.
    pub fn changed_within(&self, within: Duration) -> bool {
        self.files
            .iter()
            .filter_map(|(_, stamp)| stamp.and_then(|stamp| stamp.modified))
            .any(|modified| modified.elapsed().map_or(true, |age| age < within))
    }

    fn repository(&mut self, root: &Path, upstreams: &[String]) -> Option<()> {
        let dot_git = root.join(".git");
        let git_dir = if dot_git.is_dir() {
            dot_git
        } else {
            let text = read_start(&dot_git, MAX_POINTER)?;
            let target = text.strip_prefix("gitdir:")?.trim();
            // A submodule names its folder relative to its own.
            let git_dir = root.join(target);
            self.file(dot_git);
            git_dir.is_dir().then_some(git_dir)?
        };
        // A linked worktree keeps its refs in the main repository's folder.
        let common = read_start(&git_dir.join("commondir"), MAX_POINTER)
            .map(|text| git_dir.join(text.trim()))
            .filter(|common| common.is_dir())
            .unwrap_or_else(|| git_dir.clone());
        self.folders.push(git_dir.clone());
        self.folders.push(common.clone());
        for name in ["HEAD", "index"] {
            self.file(git_dir.join(name));
        }
        for name in ["packed-refs", "config"] {
            self.file(common.join(name));
        }
        // The newer ref format keeps every ref in one list.
        for base in [&git_dir, &common] {
            let reftable = base.join("reftable");
            if reftable.is_dir() {
                self.file(reftable.join("tables.list"));
                self.folders.push(reftable);
            }
        }
        if let Some(head) = read_start(&git_dir.join("HEAD"), MAX_POINTER)
            && let Some(branch) = head.strip_prefix("ref:")
        {
            self.reference(&common, branch.trim());
        }
        for upstream in upstreams {
            self.reference(&common, &format!("refs/remotes/{upstream}"));
            // A branch may track another local one.
            self.reference(&common, &format!("refs/heads/{upstream}"));
        }
        Some(())
    }

    fn reference(&mut self, common: &Path, name: &str) {
        if !is_below(name) {
            return;
        }
        let path = common.join(name);
        // A packed ref has no file, maybe not even a folder yet: the nearest
        // one that exists tells when it appears.
        if let Some(folder) = path
            .ancestors()
            .skip(1)
            .take_while(|folder| folder.starts_with(common))
            .find(|folder| folder.is_dir())
        {
            self.folders.push(folder.to_path_buf());
        }
        self.file(path);
    }

    fn file(&mut self, path: PathBuf) {
        let stamp = stamp(&path);
        self.files.push((path, stamp));
    }
}

/// Whether `path` is a relative path that stays below where it is joined.
fn is_below(path: &str) -> bool {
    !path.is_empty()
        && Path::new(path)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

/// The first `limit` bytes of a regular file as text.
fn read_start(path: &Path, limit: u64) -> Option<String> {
    // A pipe in place of a file would block the read.
    if !fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(limit)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

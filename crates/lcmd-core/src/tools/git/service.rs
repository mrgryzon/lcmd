//! Running `git` for the status of a folder, off the caller's thread.
//!
//! [`GitService::request`] answers through a callback from a worker thread: it
//! finds the working tree of a folder (a `.git` entry in the folder or above it,
//! checked without starting anything), asks `git rev-parse` for the top level and
//! the folder's path inside it, then runs `git status` with a timeout. The
//! result is cached per working tree: a request that finds a cached status
//! answers with it at once and refreshes it afterwards, so moving between
//! folders of one repository shows the marks without a gap. Runs of one
//! repository are at least [`GitService::min_interval`] apart and requests that
//! arrive while one runs are served by a single further run.
//!
//! # Untrusted repositories
//!
//! Opening a folder must never run a program that the repository configures: a
//! working tree extracted from an archive or copied from a stick brings its own
//! `.git/config` and `.gitattributes`. System and global configuration are the
//! user's own and stay in effect. `git` is started with an argument list (no
//! shell), `-C <dir>`, and paths are never passed as options. Every run gets:
//!
//! - `--no-optional-locks` (and `GIT_OPTIONAL_LOCKS=0`): `status` does not write
//!   the index, so the `post-index-change` hook never fires (it does without
//!   them). `status` and `rev-parse` run no other hook; `core.hooksPath` is
//!   still pinned to `/dev/null` in case a git version ever does.
//! - `core.fsmonitor=false`: a hook path there would be run by `status`.
//!   `core.untrackedCache=false` keeps the run from writing the cache.
//! - `protocol.allow=never`, `GIT_NO_LAZY_FETCH=1` and, for every
//!   `protocol.<name>.allow` the configuration sets, `protocol.<name>.allow=never`:
//!   in a partial clone `status` fetches missing blobs (for rename detection or
//!   the `core.autocrlf` check of the index), which would run the
//!   repository's `core.sshCommand`, `core.gitProxy`, credential helpers or
//!   remote helpers. With fetching refused `status` fails there and the folder
//!   shows no marks.
//! - `status.submoduleSummary=false` and `--ignore-submodules=dirty`: with any
//!   other mode `status` starts `git status` inside each submodule, under the
//!   submodule's own configuration (its filters are not neutralised below).
//!   `dirty` still reports a submodule whose checked-out commit differs, read in
//!   process; `all` would hide that too.
//! - Before `status`: every filter driver is switched off. A read-only `git
//!   config --get-regexp` (all scopes, so `include`/`includeIf` count) lists the
//!   drivers, and each gets `filter.<name>.clean=`, `.smudge=`, `.process=` (an
//!   empty command is no driver) and `.required=false` (a required driver
//!   without a command makes `status` fail). Without this `status` rehashes a
//!   stat-dirty file through the repository's clean or process filter. If the
//!   query fails or times out, or a name cannot be overridden on the command
//!   line (it contains `=`, or is not UTF-8 on Windows), or there are more than
//!   [`MAX_OVERRIDES`] of them, `status` is not run.
//!
//! Not used by `status`/`rev-parse`, checked with `GIT_TRACE` (git 2.56):
//! `diff.<driver>.textconv`, `diff.external`, `core.pager` (stdout is a pipe),
//! `core.editor`, `gc.auto`/`maintenance.auto`, and outside fetching
//! `core.sshCommand`, `core.askPass` and `credential.helper`. Merge and diff
//! drivers in `.gitattributes` are not consulted either.
//!
//! Without `git` on `PATH` the service answers `None` and logs that once.

use crate::i18n::Fill;
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::{GitStatus, GitView, parse_status};

/// How long `git` may take before its result is dropped.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);
/// The least time between two runs of `git status` in one repository.
pub const DEFAULT_MIN_INTERVAL: Duration = Duration::from_millis(300);
/// More output than this is not read (a timeout follows).
const MAX_OUTPUT: u64 = 64 * 1024 * 1024;
/// The most filter drivers and protocols a repository may configure before its
/// status is not read (each costs command-line arguments).
pub const MAX_OVERRIDES: usize = 64;
/// Configuration given to every run; see the module documentation.
const PINNED_CONFIG: [&str; 5] = [
    "core.fsmonitor=false",
    "core.untrackedCache=false",
    "core.hooksPath=/dev/null",
    "protocol.allow=never",
    "status.submoduleSummary=false",
];
/// The configuration names whose values are overridden before `status`.
const OVERRIDDEN_NAMES: &str =
    r"^(filter\..+\.(clean|smudge|process|required)|protocol\..+\.allow)$";
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The answer to a request: the status seen from the requested folder, or `None`
/// when the folder is not in a Git working tree (or `git` is missing, refused or
/// too slow).
pub type GitOutcome = Option<GitView>;

type Reply = Arc<dyn Fn(GitOutcome) + Send + Sync>;

/// Why a `git` run gave nothing.
#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("{}", crate::i18n::gettext("could not start git: {error}").fill(&[("error", .0)]))]
    Unavailable(#[source] std::io::Error),
    #[error("{}", crate::i18n::gettext("git took longer than {time}").fill(&[("time", &format!("{:?}", .0))]))]
    Timeout(Duration),
    #[error("{}", crate::i18n::gettext("git failed (exit status {status})").fill(&[("status", &format!("{:?}", .0))]))]
    Failed(Option<i32>),
    #[error("{}", crate::i18n::gettext("the repository configures {setting}, which cannot be switched off").fill(&[("setting", .0)]))]
    Unsafe(String),
}

/// The folder above `dir` (or `dir` itself) that has a `.git` entry, if any. Starts
/// nothing: a plain look at the file system.
pub fn find_repository_dir(dir: &Path) -> Option<PathBuf> {
    dir.ancestors()
        .find(|ancestor| ancestor.join(".git").exists())
        .map(Path::to_path_buf)
}

#[derive(Default)]
struct State {
    /// Folder to (top level, path inside it).
    folders: HashMap<PathBuf, (PathBuf, PathBuf)>,
    repositories: HashMap<PathBuf, Repository>,
    logged: HashSet<String>,
}

#[derive(Default)]
struct Repository {
    running: bool,
    last_start: Option<Instant>,
    cached: Option<Arc<GitStatus>>,
    waiting: Vec<(PathBuf, Reply)>,
}

struct Inner {
    program: OsString,
    timeout: Duration,
    min_interval: Duration,
    state: Mutex<State>,
}

/// Runs and caches `git status`; cheap to clone, shared between threads.
#[derive(Clone)]
pub struct GitService {
    inner: Arc<Inner>,
}

impl Default for GitService {
    fn default() -> Self {
        Self::new()
    }
}

impl GitService {
    pub fn new() -> Self {
        Self::with_program("git", DEFAULT_TIMEOUT, DEFAULT_MIN_INTERVAL)
    }

    /// A service running `program` instead of `git` (tests use a fake).
    pub fn with_program(
        program: impl Into<OsString>,
        timeout: Duration,
        min_interval: Duration,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                program: program.into(),
                timeout,
                min_interval,
                state: Mutex::new(State::default()),
            }),
        }
    }

    pub fn min_interval(&self) -> Duration {
        self.inner.min_interval
    }

    pub fn timeout(&self) -> Duration {
        self.inner.timeout
    }

    /// Asks for the status of `dir`. `reply` is called from a worker thread, once
    /// with the cached status when there is one and then with the fresh one (or
    /// `None`). Returns at once.
    pub fn request(&self, dir: PathBuf, reply: impl Fn(GitOutcome) + Send + Sync + 'static) {
        let service = self.clone();
        let reply: Reply = Arc::new(reply);
        let spawned = std::thread::Builder::new()
            .name("lcmd-git".to_owned())
            .spawn(move || service.serve(&dir, &reply));
        if spawned.is_err() {
            eprintln!("lcmd: could not start a thread for the Git status");
        }
    }

    /// The status of `dir`, blocking: no cache, no spacing between runs.
    pub fn query(&self, dir: &Path) -> Result<GitOutcome, GitError> {
        let Some((root, prefix)) = self.resolve(dir)? else {
            return Ok(None);
        };
        let status = self.run_status(&root)?;
        Ok(Some(GitView {
            status: Arc::new(status),
            prefix,
        }))
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn log_once(&self, key: String, message: &str) {
        if self.lock().logged.insert(key) {
            eprintln!("lcmd: {message}");
        }
    }

    /// Runs one request: the body of the worker thread.
    fn serve(&self, dir: &Path, reply: &Reply) {
        let resolved = match self.resolve(dir) {
            Ok(Some(resolved)) => resolved,
            Ok(None) => return reply(None),
            Err(error) => {
                self.report(dir, &error);
                return reply(None);
            }
        };
        let (root, prefix) = resolved;
        let mut batch = vec![(prefix.clone(), Arc::clone(reply))];
        {
            let mut state = self.lock();
            let repository = state.repositories.entry(root.clone()).or_default();
            let cached = repository.cached.clone();
            if repository.running {
                repository.waiting.push((prefix.clone(), Arc::clone(reply)));
                drop(state);
                if let Some(status) = cached {
                    reply(Some(GitView { status, prefix }));
                }
                return;
            }
            repository.running = true;
            drop(state);
            if let Some(status) = cached {
                reply(Some(GitView {
                    status,
                    prefix: prefix.clone(),
                }));
            }
        }
        loop {
            let wait = {
                let mut state = self.lock();
                let repository = state.repositories.entry(root.clone()).or_default();
                repository
                    .last_start
                    .map(|start| self.inner.min_interval.saturating_sub(start.elapsed()))
                    .unwrap_or_default()
            };
            if !wait.is_zero() {
                std::thread::sleep(wait);
            }
            self.lock()
                .repositories
                .entry(root.clone())
                .or_default()
                .last_start = Some(Instant::now());
            let result = self.run_status(&root);
            let status = match result {
                Ok(status) => Some(Arc::new(status)),
                Err(error) => {
                    self.report(&root, &error);
                    None
                }
            };
            let next = {
                let mut state = self.lock();
                let repository = state.repositories.entry(root.clone()).or_default();
                repository.cached.clone_from(&status);
                let next = std::mem::take(&mut repository.waiting);
                if next.is_empty() {
                    repository.running = false;
                }
                next
            };
            for (prefix, reply) in batch {
                reply(status.clone().map(|status| GitView { status, prefix }));
            }
            if next.is_empty() {
                return;
            }
            batch = next;
        }
    }

    fn report(&self, dir: &Path, error: &GitError) {
        let key = match error {
            GitError::Unavailable(_) => "unavailable".to_owned(),
            other => format!("{}:{other}", dir.display()),
        };
        self.log_once(key, &format!("Git status of {}: {error}", dir.display()));
    }

    /// The top level of the working tree holding `dir` and the path of `dir`
    /// inside it; `None` outside any working tree.
    fn resolve(&self, dir: &Path) -> Result<Option<(PathBuf, PathBuf)>, GitError> {
        if let Some(known) = self.lock().folders.get(dir) {
            return Ok(Some(known.clone()));
        }
        if find_repository_dir(dir).is_none() {
            return Ok(None);
        }
        let output = match self.run(
            dir,
            &["rev-parse", "--show-toplevel", "--show-prefix"].map(OsStr::new),
        ) {
            Ok(output) => output,
            // Not a working tree after all (bare, inside `.git`, refused).
            Err(GitError::Failed(_)) => return Ok(None),
            Err(error) => return Err(error),
        };
        let output = output.strip_suffix(b"\n").unwrap_or(&output);
        let Some(split) = output.iter().rposition(|byte| *byte == b'\n') else {
            return Ok(None);
        };
        let root = path_from_output(&output[..split]);
        let prefix = path_from_output(&output[split + 1..]);
        if root.as_os_str().is_empty() {
            return Ok(None);
        }
        let mut state = self.lock();
        if state.folders.len() >= 512 {
            state.folders.clear();
        }
        state
            .folders
            .insert(dir.to_path_buf(), (root.clone(), prefix.clone()));
        Ok(Some((root, prefix)))
    }

    fn run_status(&self, root: &Path) -> Result<GitStatus, GitError> {
        let mut args = self.overrides(root)?;
        args.extend(
            [
                "status",
                "--porcelain=v2",
                "--branch",
                "-z",
                "--ignored=matching",
                "--ignore-submodules=dirty",
            ]
            .map(OsString::from),
        );
        let args: Vec<&OsStr> = args.iter().map(OsString::as_os_str).collect();
        let output = self.run(root, &args)?;
        Ok(parse_status(root.to_path_buf(), &output))
    }

    /// The `-c` arguments that switch off the filter drivers and the protocols the
    /// configuration of `root` names. Fails when they cannot be listed or
    /// overridden: then `status` must not run.
    fn overrides(&self, root: &Path) -> Result<Vec<OsString>, GitError> {
        let listed = self.run(
            root,
            &[
                "config",
                "--null",
                "--name-only",
                "--get-regexp",
                OVERRIDDEN_NAMES,
            ]
            .map(OsStr::new),
        );
        let output = match listed {
            Ok(output) => output,
            // Exit status 1: nothing matches.
            Err(GitError::Failed(Some(1))) => Vec::new(),
            Err(error) => return Err(error),
        };
        override_args(&output)
    }

    /// Runs `git -C <dir> --no-optional-locks -c ... <args>` and returns its
    /// output. Kills it after the timeout.
    fn run(&self, dir: &Path, args: &[&OsStr]) -> Result<Vec<u8>, GitError> {
        let mut command = Command::new(&self.inner.program);
        command
            .arg("--no-optional-locks")
            .arg("-C")
            .arg(dir)
            .args(PINNED_CONFIG.iter().flat_map(|setting| ["-c", setting]))
            .args(args)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // The repository the process was started in must not leak into the query.
        for variable in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            "GIT_COMMON_DIR",
            "GIT_NAMESPACE",
        ] {
            command.env_remove(variable);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command.spawn().map_err(GitError::Unavailable)?;
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            return Err(GitError::Failed(None));
        };
        let (sender, receiver) = mpsc::channel();
        // Never joined: a grandchild that keeps the pipe open must not hold us up.
        std::thread::spawn(move || {
            let mut output = Vec::new();
            let _ = stdout.take(MAX_OUTPUT).read_to_end(&mut output);
            let _ = sender.send(output);
        });
        let deadline = Instant::now() + self.inner.timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(GitError::Timeout(self.inner.timeout));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                Err(error) => return Err(GitError::Unavailable(error)),
            }
        };
        if !status.success() {
            return Err(GitError::Failed(status.code()));
        }
        receiver
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| GitError::Timeout(self.inner.timeout))
    }
}

/// Turns the NUL-separated names from `git config --null --name-only` into `-c`
/// arguments: `filter.<driver>.*` switches the driver off, `protocol.<name>.allow`
/// forbids the protocol. A driver name may contain dots: it ends at the last one.
pub(super) fn override_args(output: &[u8]) -> Result<Vec<OsString>, GitError> {
    let mut filters = std::collections::BTreeSet::new();
    let mut protocols = std::collections::BTreeSet::new();
    for name in output
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
    {
        let (set, rest) = if let Some(rest) = name.strip_prefix(b"filter.") {
            (&mut filters, rest)
        } else if let Some(rest) = name.strip_prefix(b"protocol.") {
            (&mut protocols, rest)
        } else {
            continue;
        };
        let Some(dot) = rest.iter().rposition(|byte| *byte == b'.') else {
            continue;
        };
        let subsection = &rest[..dot];
        // `-c` splits at the first `=`: such a name cannot be overridden.
        if subsection.contains(&b'=') {
            return Err(GitError::Unsafe(String::from_utf8_lossy(name).into_owned()));
        }
        set.insert(subsection.to_vec());
    }
    if filters.len() + protocols.len() > MAX_OVERRIDES {
        return Err(GitError::Unsafe(format!(
            "more than {MAX_OVERRIDES} filter drivers and protocols"
        )));
    }
    let mut args = Vec::new();
    let mut push = |prefix: &str, name: &[u8], setting: &str| -> Result<(), GitError> {
        let Some(name) = os_string_from_output(name) else {
            return Err(GitError::Unsafe(String::from_utf8_lossy(name).into_owned()));
        };
        let mut arg = OsString::from(prefix);
        arg.push(name);
        arg.push(setting);
        args.push(OsString::from("-c"));
        args.push(arg);
        Ok(())
    };
    for name in &filters {
        for setting in [".clean=", ".smudge=", ".process=", ".required=false"] {
            push("filter.", name, setting)?;
        }
    }
    for name in &protocols {
        push("protocol.", name, ".allow=never")?;
    }
    Ok(args)
}

#[cfg(unix)]
#[allow(clippy::unnecessary_wraps)] // The same signature as on Windows.
fn os_string_from_output(bytes: &[u8]) -> Option<OsString> {
    use std::os::unix::ffi::OsStrExt;
    Some(OsStr::from_bytes(bytes).to_os_string())
}

/// Names that are not UTF-8 could not be passed back unchanged.
#[cfg(not(unix))]
fn os_string_from_output(bytes: &[u8]) -> Option<OsString> {
    String::from_utf8(bytes.to_vec()).ok().map(OsString::from)
}

#[cfg(unix)]
fn path_from_output(bytes: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    PathBuf::from(OsStr::from_bytes(bytes))
}

#[cfg(not(unix))]
fn path_from_output(bytes: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
}

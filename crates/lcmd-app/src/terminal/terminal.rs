//! Standalone VTE shell, with no window, panel, or action dependencies.
//!
//! Keep the wrapper alive while its widget is in use. Construct it on the GTK
//! main thread with a local location. Shell selection is `command`, legacy
//! `shell`, `$SHELL`, then `/bin/sh`; arguments are passed literally, not parsed.
//! Directory following requires a POSIX-compatible shell or fish. Nothing is
//! ever typed into the terminal while it is busy: a `cd` is injected only when
//! the shell itself owns the terminal (it is the foreground process group) and
//! the integration has not reported a running command (this also covers `exec`,
//! which keeps the shell's pid). Changes made while a command (ssh, vim, a
//! build, a nested shell) runs are coalesced into the latest directory and
//! applied once the shell is back at its prompt. [`Terminal::feed`] fails with
//! [`TerminalError::Busy`] meanwhile. OSC 7 reports are ignored while busy and
//! when they name another host (e.g. a remote shell in an ssh session).
//! fish, bash and zsh get [`crate::shell_integration`]: no fish greeting, a
//! `cd` that erases its own echo, and OSC 7 reports of the shell's directory,
//! delivered to [`Terminal::connect_directory_changed`].
//!
//! A `wsl:NAME` shell is the login shell of a distribution of WSL (see
//! `wsl.rs`): the panel names folders the Windows way, the shell gets and
//! reports them as the distribution names them.
//!
//! Construction/input validation errors are returned to the caller. Asynchronous
//! spawn errors go to `on_error` on the main thread. No shell is substituted after
//! a failed launch. Input accepted during spawning is queued in order; a launch
//! failure discards that queue and makes subsequent input fail explicitly.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::fmt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
#[cfg(not(windows))]
use lcmd_core::platform::PlatformServices;
use lcmd_core::platform::blockers::TerminalFolder;
use lcmd_core::wsl::Message;
use lcmd_core::{Location, TerminalColorScheme, TerminalConfig};
use libadwaita as adw;

use crate::i18n::{Fill, gettext};
use crate::shell_integration::{self, Report, ShellKind};
use crate::term::{self, Backend, BackendEvent, SpawnRequest};
use crate::wsl_shell::{self, Target};

const SCROLLBACK_LINES: u32 = 10_000;
const TICK: Duration = Duration::from_millis(100);
/// Input for an integrated shell waits this long at most for its first prompt.
const FIRST_PROMPT_TIMEOUT: Duration = Duration::from_secs(3);
/// The same for a distribution of WSL, which may have to start first.
const WSL_PROMPT_TIMEOUT: Duration = Duration::from_secs(30);
/// Input waits this long at most for a signalled `cd` to be acknowledged.
const ACK_TIMEOUT: Duration = Duration::from_secs(1);
/// Output must have settled this long before a `cd` is sent, so the cursor
/// position used to erase its echo is the prompt's, not a stale one.
const QUIET_BEFORE_CD: Duration = Duration::from_millis(200);
type DirectoryHandler = Box<dyn Fn(&Path)>;
/// Called once with the exit status of a watched command (`None`: unknown).
type FinishedHandler = Box<dyn FnOnce(Option<i32>)>;
/// Called with the distribution and the folder it cannot reach.
type UnreachableHandler = Box<dyn Fn(&str, &Path)>;

/// A validation, shell-launch, or terminal-lifecycle error.
#[derive(Debug)]
pub enum TerminalError {
    InvalidInput(String),
    Spawn(glib::Error),
    NotRunning(String),
    /// A command runs in the foreground; the input was not sent.
    Busy(String),
    /// The chosen distribution of WSL is not installed.
    NoDistribution(String),
}

impl fmt::Display for TerminalError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(message) | Self::NotRunning(message) | Self::Busy(message) => {
                formatter.write_str(message)
            }
            Self::NoDistribution(name) => formatter.write_str(
                // Translators: {name} is a Linux distribution of WSL, e.g. Ubuntu.
                &gettext(
                    "The WSL distribution {name} is not installed. \
                     Choose another shell in Preferences.",
                )
                .fill(&[("name", name)]),
            ),
            Self::Spawn(error) => {
                // Translators: {error} is the reason, as reported by the system.
                formatter.write_str(
                    &gettext("Cannot start terminal shell: {error}").fill(&[("error", error)]),
                )
            }
        }
    }
}

impl std::error::Error for TerminalError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Spawn(error) => Some(error),
            _ => None,
        }
    }
}

#[derive(Debug)]
enum Phase {
    Spawning,
    Running,
    Stopped(String),
}

/// What runs in a terminal besides its shell ([`Terminal::running_program`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Running {
    /// The name of the program, without its arguments.
    Named(String),
    Unnamed,
}

/// What [`Terminal::leave_folders`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Leave {
    /// The shell holds none of those folders, or cannot tell.
    NotThere,
    /// A program runs in the shell: nothing was sent.
    Busy,
    /// The `cd` to this folder was sent; [`Terminal::is_leaving`] until the
    /// shell ran it.
    Sent(PathBuf),
}

/// What is known about an integrated shell's prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Prompt {
    /// Not shown yet: input is held so it is not echoed before the prompt.
    Waiting,
    /// Shown, or no longer waited for.
    Ready,
    /// A report carried an acknowledgement: the integration (and its signal
    /// handler) is installed.
    Confirmed,
}

struct State {
    phase: Phase,
    pending: VecDeque<Vec<u8>>,
    // Last requested or reported directory; without OSC 7 reports this is not
    // a claim about the shell's actual cwd.
    directory: PathBuf,
    // `directory` still has to be sent once the shell is idle.
    deferred: bool,
    // Directories sent with `cd` whose OSC 7 report has not arrived yet; only
    // used for reports without an acknowledgement (no shell integration).
    sent: VecDeque<PathBuf>,
    // Sequence number of the last `cd` sent, acknowledged by integrated shells.
    last_seq: u64,
    last_reported: Option<(PathBuf, Option<u64>)>,
    // Sequence number of the `cd` of `leave_folders` the shell has not run yet.
    leaving: Option<u64>,
    // Last terminal output or input sent by us.
    last_activity: Instant,
    kind: ShellKind,
    integrated: bool,
    prompt: Prompt,
    // A signalled `cd` whose acknowledgement input is held for.
    awaiting_ack: Option<u64>,
    hold_since: Instant,
    // The integration reported a command that has not returned to the prompt.
    command_running: bool,
    // A command passed to `feed_watched` whose end is awaited: its input and
    // whether it was sent to the shell yet. (The busy marker is no sign of
    // that: VTE merges reports that arrive together, so that of a quick
    // command is lost.)
    watch: Option<(Vec<u8>, bool)>,
    // The exit status of the watched command that ended, for the owner of
    // the watch to take.
    finished: Option<i32>,
    // Set for the shell of a distribution of WSL.
    wsl: Option<wsl_shell::Session>,
}

impl State {
    fn new(directory: PathBuf, kind: ShellKind, integrated: bool) -> Self {
        Self {
            phase: Phase::Spawning,
            pending: VecDeque::new(),
            leaving: None,
            directory,
            deferred: false,
            sent: VecDeque::new(),
            last_seq: 0,
            last_reported: None,
            last_activity: Instant::now(),
            kind,
            integrated,
            prompt: if integrated {
                Prompt::Waiting
            } else {
                Prompt::Ready
            },
            awaiting_ack: None,
            hold_since: Instant::now(),
            command_running: false,
            watch: None,
            finished: None,
            wsl: None,
        }
    }

    /// The input that changes the shell's folder to `directory`. `None` while
    /// a distribution has not said what it can reach.
    fn command_for(
        &self,
        directory: &Path,
        integrated: bool,
        seq: u64,
        rows: u32,
    ) -> Result<Option<(String, Option<String>)>, TerminalError> {
        let Some(session) = &self.wsl else {
            return cd_command(directory, self.kind, integrated, seq, rows)
                .map(|command| Some((command, None)));
        };
        let path = match session.target(directory) {
            Target::NotYet => return Ok(None),
            Target::Unreachable => {
                return Err(TerminalError::InvalidInput(
                    // Translators: {location} is a folder path, {name} a Linux distribution of WSL.
                    gettext("{location} is not reachable from {name}").fill(&[
                        ("location", &directory.display()),
                        ("name", &session.distribution),
                    ]),
                ));
            }
            Target::Path(path) => path,
        };
        // Keys that the line editor would act on.
        if path.chars().any(char::is_control) {
            return Err(not_quotable(&path));
        }
        // Without its first prompt the integration may not be there.
        let integrated = integrated && self.prompt == Prompt::Confirmed;
        let command = shell_integration::cd_input(&path, self.kind, integrated, seq, rows);
        Ok(Some((command, Some(path))))
    }

    /// The panel wants a folder that the distribution cannot reach: give up
    /// its `cd`. Returns what there is to say about it, once for each folder.
    fn strand(&mut self) -> Option<(String, PathBuf)> {
        let session = self.wsl.as_mut()?;
        if !self.deferred || session.target(&self.directory) != Target::Unreachable {
            return None;
        }
        self.deferred = false;
        session
            .strand(&self.directory)
            .then(|| (session.distribution.clone(), self.directory.clone()))
    }

    /// A report of the integration in a distribution. Returns the folder the
    /// shell changed to by itself, and a folder to report as unreachable.
    fn wsl_report(
        &mut self,
        report: lcmd_core::wsl::Report,
    ) -> (Option<PathBuf>, Option<(String, PathBuf)>) {
        let superseded = report.ack.is_some_and(|ack| ack < self.last_seq);
        let Some(session) = self.wsl.as_mut() else {
            return (None, None);
        };
        let reported = session.report(report, &self.directory, self.deferred, superseded);
        let unreachable = reported
            .unreachable
            .map(|folder| (session.distribution.clone(), folder));
        self.kind = reported.kind;
        let Some((folder, ack, status)) = reported.prompt else {
            // The greeting of a shell that reports nothing else.
            self.integrated = false;
            self.prompt = Prompt::Ready;
            return (None, None);
        };
        let moved = self.report(Report::Prompt(folder, ack, status), true);
        (moved, unreachable)
    }

    /// Handle a parsed OSC 7 report. `foreground_idle`: the shell is the
    /// foreground process group. Returns a directory the shell changed to by
    /// itself. While something else runs, reports are not about the shell.
    fn report(&mut self, report: Report, foreground_idle: bool) -> Option<PathBuf> {
        match report {
            Report::Busy => {
                self.command_running = true;
                None
            }
            Report::Prompt(reported, ack, status) => {
                let tracked = self.tracks_submit();
                let moved =
                    if !foreground_idle || (self.command_running && ack.is_none() && !tracked) {
                        None
                    } else {
                        if ack.is_some() || tracked {
                            self.command_running = false;
                        }
                        self.observe(reported, ack)
                    };
                // The prompt after a watched command, with its status.
                if foreground_idle
                    && self.watch.as_ref().is_some_and(|(_, sent)| *sent)
                    && status.is_some()
                {
                    self.watch = None;
                    self.finished = status;
                }
                moved
            }
        }
    }

    /// Shells without a hook that runs before each command (PowerShell and
    /// cmd under the integration): a command runs from the user's Enter until
    /// the next prompt report.
    fn tracks_submit(&self) -> bool {
        self.integrated && self.kind.tracks_submit()
    }

    /// The user submitted a line at the prompt.
    fn submitted(&mut self) {
        if self.tracks_submit() && matches!(self.phase, Phase::Running) && !self.holding() {
            self.command_running = true;
        }
    }

    /// A command line was sent to the shell (now, or when queued input was released).
    fn sent_command(&mut self, input: &[u8]) {
        if let Some((watched, sent)) = &mut self.watch
            && watched == input
        {
            *sent = true;
        }
    }

    /// Request `directory`; returns whether a `cd` now has to be sent.
    fn request(&mut self, directory: PathBuf) -> bool {
        if self.directory == directory {
            return self.deferred;
        }
        self.directory = directory;
        self.deferred = true;
        true
    }

    fn mark_sent(&mut self) {
        self.last_seq += 1;
        self.deferred = false;
        let directory = self.directory.clone();
        self.sent.push_back(directory);
    }

    /// Record an OSC 7 report and the last `cd` it acknowledges, if any.
    /// Returns the directory when the shell changed it by itself (not as an
    /// echo of a `cd` sent by [`Terminal`]).
    fn observe(&mut self, reported: PathBuf, ack: Option<u64>) -> Option<PathBuf> {
        if self.prompt == Prompt::Waiting {
            self.prompt = Prompt::Ready;
        }
        if let Some(ack) = ack {
            self.prompt = Prompt::Confirmed;
            if self.awaiting_ack.is_some_and(|awaited| ack >= awaited) {
                self.awaiting_ack = None;
            }
        }
        let report = (reported, ack);
        if self.last_reported.as_ref() == Some(&report) {
            return None;
        }
        self.last_reported = Some(report.clone());
        let (reported, ack) = report;
        // A `cd` after the one reported here is still on its way: the shell
        // will not stay where it is now, even if the panel is back there.
        let superseded = match ack {
            Some(ack) => ack < self.last_seq,
            None => self
                .sent
                .iter()
                .rposition(|sent| *sent == reported)
                .is_some_and(|index| index + 1 < self.sent.len()),
        };
        if self.directory == reported && !superseded {
            // Our latest `cd` arrived (reports of earlier ones may have been
            // coalesced by VTE), or the shell went where it was asked to.
            self.sent.clear();
            self.deferred = false;
            return None;
        }
        if self.deferred {
            // The panel changed after this report; its `cd` follows shortly.
            return None;
        }
        let ours_pending = match ack {
            Some(ack) => ack < self.last_seq,
            None => self
                .sent
                .iter()
                .rposition(|sent| *sent == reported)
                .map(|index| self.sent.drain(..=index))
                .is_some(),
        };
        if ours_pending {
            // An intermediate directory; later `cd`s are still on their way.
            return None;
        }
        // The shell changed directory by itself after all our `cd`s (or the
        // last one failed): follow the shell.
        self.sent.clear();
        self.directory.clone_from(&reported);
        Some(reported)
    }

    /// Where an integrated `PowerShell` or cmd (the shells of Windows) has to
    /// go so that it lets go of the folders for which `held` is true: `to`, or
    /// the folder it was last asked to be in when that one is free. `None`
    /// when it holds none of them, or reports nothing to tell.
    fn leave_target(&self, held: &dyn Fn(&Path) -> bool, to: &Path) -> Option<PathBuf> {
        let reported = if let Some(session) = &self.wsl {
            // bash, zsh and fish say when a command runs.
            if self.prompt != Prompt::Confirmed {
                return None;
            }
            session.folder()?
        } else {
            if !self.tracks_submit() {
                return None;
            }
            self.last_reported.as_ref()?.0.as_path()
        };
        if !held(reported) {
            return None;
        }
        let unreachable = self
            .wsl
            .as_ref()
            .is_some_and(|session| session.to_linux(&self.directory).is_none());
        Some(if held(&self.directory) || unreachable {
            to.to_path_buf()
        } else {
            self.directory.clone()
        })
    }

    /// Whether the `cd` of `leave_folders` is still to be run.
    fn leaving(&mut self) -> bool {
        let Some(seq) = self.leaving else {
            return false;
        };
        let arrived = !self.command_running
            && self.last_reported.as_ref().is_some_and(|(reported, ack)| {
                // cmd acknowledges nothing: its prompt's folder has to do.
                *reported == self.directory
                    && (self.kind == ShellKind::Cmd || ack.is_some_and(|ack| ack >= seq))
            });
        if arrived || !matches!(self.phase, Phase::Running) {
            self.leaving = None;
        }
        self.leaving.is_some()
    }

    /// Whether input must wait (first prompt or a signalled `cd` pending).
    fn holding(&mut self) -> bool {
        let waited = self.hold_since.elapsed();
        let first_prompt = if self.wsl.is_some() {
            WSL_PROMPT_TIMEOUT
        } else {
            FIRST_PROMPT_TIMEOUT
        };
        if self.prompt == Prompt::Waiting && waited >= first_prompt {
            self.prompt = Prompt::Ready;
        }
        if self.awaiting_ack.is_some() && waited >= ACK_TIMEOUT {
            self.awaiting_ack = None;
        }
        self.prompt == Prompt::Waiting || self.awaiting_ack.is_some()
    }

    fn accept(&mut self, input: Vec<u8>) -> Result<Option<Vec<u8>>, TerminalError> {
        let queue = match &self.phase {
            Phase::Spawning => true,
            Phase::Running => self.holding() || !self.pending.is_empty(),
            Phase::Stopped(reason) => return Err(TerminalError::NotRunning(reason.clone())),
        };
        if queue {
            self.pending.push_back(input);
            Ok(None)
        } else {
            Ok(Some(input))
        }
    }

    /// Queued input that may be sent now.
    fn release(&mut self) -> VecDeque<Vec<u8>> {
        if !matches!(self.phase, Phase::Running) || self.holding() {
            return VecDeque::new();
        }
        std::mem::take(&mut self.pending)
    }

    fn stop(&mut self, reason: String) {
        self.phase = Phase::Stopped(reason);
        self.pending.clear();
        self.deferred = false;
        self.command_running = false;
        self.watch = None;
    }

    /// The folder the shell's process keeps from being renamed on Windows: its
    /// current one. The integration moves `PowerShell`'s process, which
    /// `Set-Location` leaves where it was, to the user's own folder.
    fn held_folder(&self) -> Option<&Path> {
        if matches!(self.phase, Phase::Stopped(_))
            || (self.kind == ShellKind::PowerShell && self.integrated)
        {
            return None;
        }
        if let Some(session) = &self.wsl {
            // A plain `wsl` starts in the user's own folder.
            return (!session.setup).then(|| session.folder().unwrap_or(&self.directory));
        }
        let reported = self.last_reported.as_ref().map(|(folder, _)| folder);
        Some(reported.unwrap_or(&self.directory))
    }
}

/// State shared with signal handlers and timers.
struct Shared {
    backend: Rc<dyn Backend>,
    state: RefCell<State>,
    pid: Cell<Option<i32>>,
    /// Names the shell's folder in errors about renaming it (Windows).
    folder: TerminalFolder,
    ticking: Cell<bool>,
    on_directory: RefCell<Option<DirectoryHandler>>,
    on_finished: RefCell<Option<FinishedHandler>>,
    on_activity: RefCell<Option<Box<dyn Fn()>>>,
    // Where fish and zsh read a signalled `cd` (None: `cd` is typed).
    sync_file: Option<PathBuf>,
    on_unreachable: RefCell<Option<UnreachableHandler>>,
}

impl Shared {
    /// True while the shell is the foreground process group of its terminal
    /// (or still spawning, when input is queued).
    fn foreground_idle(&self) -> bool {
        self.pid
            .get()
            .is_none_or(|pid| self.backend.foreground_idle(pid))
    }

    /// What runs in the shell of a distribution, which only its reports can
    /// tell.
    fn wsl_program(&self) -> Option<Running> {
        let state = self.state.borrow();
        // Without integration it cannot be told from the prompt.
        (!state.integrated || state.command_running).then_some(Running::Unnamed)
    }

    #[cfg(target_os = "linux")]
    fn program(&self, pid: i32) -> Option<Running> {
        let group = self.backend.foreground_group(pid)?;
        Some(
            lcmd_core::platform::running_program::name(group)
                .map_or(Running::Unnamed, Running::Named),
        )
    }

    #[cfg(windows)]
    fn program(&self, pid: i32) -> Option<Running> {
        {
            let state = self.state.borrow();
            if state.integrated && !state.command_running {
                return None;
            }
        }
        lcmd_core::platform::running_program::child_name(u32::try_from(pid).ok()?)
            .map(Running::Named)
    }

    #[cfg(not(any(target_os = "linux", windows)))]
    #[allow(clippy::unused_self)]
    fn program(&self, _pid: i32) -> Option<Running> {
        None
    }

    /// True when nothing but the shell's prompt owns the terminal: the shell
    /// is the foreground process group and reported no running command.
    fn idle(&self) -> bool {
        // Reports the shell has already sent come first.
        self.backend.settle();
        self.foreground_idle() && !self.state.borrow().command_running
    }

    fn release(&self) {
        let inputs = self.state.borrow_mut().release();
        for input in inputs {
            if input.ends_with(b"\n") {
                // A queued command starts now; the shell has no marker for it.
                let mut state = self.state.borrow_mut();
                state.submitted();
                state.sent_command(&input);
            }
            self.backend.feed_child(&input);
        }
    }

    fn needs_tick(&self) -> bool {
        let mut state = self.state.borrow_mut();
        let holding = state.holding();
        // A distribution's `cd` waits for its first report, which wakes it.
        let waits = state.prompt != Prompt::Waiting
            && state
                .wsl
                .as_ref()
                .is_some_and(|session| !session.knows_mounts());
        matches!(state.phase, Phase::Running)
            && ((state.deferred && !waits) || (holding && !state.pending.is_empty()))
    }

    /// Say that the panel's folder is not reachable, when it is new.
    fn tell_unreachable(&self, unreachable: Option<(String, PathBuf)>) {
        if let Some((distribution, folder)) = unreachable
            && let Some(handler) = self.on_unreachable.borrow().as_ref()
        {
            handler(&distribution, &folder);
        }
    }

    /// Send the deferred `cd`, if any. Without `force` it waits until the
    /// shell is idle. Returns whether the `cd` is still deferred.
    fn flush(&self, force: bool) -> Result<bool, TerminalError> {
        if !self.state.borrow().deferred {
            return Ok(false);
        }
        // Before looking at the shell: nothing is typed for it.
        let unreachable = self.state.borrow_mut().strand();
        self.tell_unreachable(unreachable);
        {
            let state = self.state.borrow();
            if !state.deferred {
                return Ok(false);
            }
            if let Some(session) = &state.wsl
                && !session.knows_mounts()
            {
                if force {
                    return Err(TerminalError::Busy(
                        // Translators: {name} is a Linux distribution of WSL.
                        gettext("{name} is still starting")
                            .fill(&[("name", &session.distribution)]),
                    ));
                }
                return Ok(true);
            }
        }
        let idle = self.idle();
        if idle && self.signal_cd() {
            return Ok(false);
        }
        let settled = idle && self.state.borrow().last_activity.elapsed() >= QUIET_BEFORE_CD;
        if !settled && !force {
            return Ok(true);
        }
        let input = {
            let mut state = self.state.borrow_mut();
            let running = matches!(state.phase, Phase::Running);
            let seq = state.last_seq + 1;
            // Only erase the echo when the cursor is known to be at the prompt.
            let rows = if running && settled && state.integrated {
                let column = self.backend.cursor_column();
                let probe = state.command_for(&state.directory, true, seq, 0)?;
                probe.map_or(0, |(probe, _)| {
                    shell_integration::echo_rows(column, &probe, self.backend.column_count())
                })
            } else {
                0
            };
            let Some((command, path)) =
                state.command_for(&state.directory, state.integrated, seq, rows)?
            else {
                return Ok(true);
            };
            let input = state.accept(command.into_bytes())?;
            state.mark_sent();
            if let (Some(session), Some(path)) = (state.wsl.as_mut(), path) {
                session.sent(path);
            }
            state.last_activity = Instant::now();
            input
        };
        if let Some(input) = input {
            self.backend.feed_child(&input);
        }
        Ok(false)
    }

    /// Change directory through the shell's signal handler: nothing is
    /// echoed and the prompt is redrawn in place. Input is held until the
    /// shell acknowledges it, keeping the order of later commands.
    #[cfg(target_os = "linux")]
    fn signal_cd(&self) -> bool {
        let (Some(file), Some(pid)) = (&self.sync_file, self.pid.get()) else {
            return false;
        };
        let mut state = self.state.borrow_mut();
        if state.prompt != Prompt::Confirmed
            || !matches!(state.phase, Phase::Running)
            || !state.pending.is_empty()
        {
            return false;
        }
        let seq = state.last_seq + 1;
        let Ok(directory) = directory_text(&state.directory) else {
            return false;
        };
        let request = format!("{seq}\0{directory}\0");
        let Some(process) = rustix::process::Pid::from_raw(pid) else {
            return false;
        };
        if std::fs::write(file, request).is_err()
            || rustix::process::kill_process(process, rustix::process::Signal::USR1).is_err()
        {
            return false;
        }
        state.mark_sent();
        state.awaiting_ack = Some(seq);
        state.hold_since = Instant::now();
        true
    }

    /// Only fish and zsh have a signal handler for this, and only on Linux.
    #[cfg(not(target_os = "linux"))]
    #[allow(clippy::unused_self)]
    fn signal_cd(&self) -> bool {
        false
    }
}

/// Keep releasing held input and retrying a deferred `cd` while needed.
fn ensure_ticker(shared: &Rc<Shared>) {
    if shared.ticking.replace(true) {
        return;
    }
    let weak = Rc::downgrade(shared);
    glib::timeout_add_local(TICK, move || {
        let Some(shared) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        shared.release();
        let _ = shared.flush(false);
        shared.release();
        if shared.needs_tick() {
            glib::ControlFlow::Continue
        } else {
            shared.ticking.set(false);
            glib::ControlFlow::Break
        }
    });
}

/// An embeddable terminal. Hiding/reparenting its widget does not respawn the shell.
pub struct Terminal {
    shared: Rc<Shared>,
    /// The program of the shell, as configured or found.
    shell: String,
    follow_active_directory: bool,
    style: adw::StyleManager,
    scheme: Rc<Cell<TerminalColorScheme>>,
    style_handler: Option<glib::SignalHandlerId>,
}

impl Terminal {
    /// Start the configured shell asynchronously in `initial_location`.
    ///
    /// `on_error` also reports a shell exiting before spawn completion. Normal
    /// child exit leaves the buffer visible; further feeds return an error.
    ///
    /// # Errors
    /// Returns an error for a non-local initial location, non-UTF8/NUL input,
    /// or failure to resolve a relative directory. Async launch errors instead
    /// use `on_error`, including a missing executable or working directory.
    #[allow(clippy::too_many_lines)]
    pub fn new(
        config: &TerminalConfig,
        initial_location: &Location,
        on_error: impl Fn(TerminalError) + 'static,
    ) -> Result<Self, TerminalError> {
        let Location::Local(directory) = initial_location else {
            return Err(TerminalError::InvalidInput(
                // Translators: {location} is a place such as an archive or a network folder.
                gettext("Cannot start terminal in {location}: not a local folder")
                    .fill(&[("location", initial_location)]),
            ));
        };
        let directory = local_directory(directory)?;
        let working_directory = directory_text(&directory)?.to_owned();
        let argv = shell_argv(config)?;
        let shell = argv[0].clone();
        let kind = if lcmd_core::wsl::distribution_in(&shell).is_some() {
            term::titles_kind()
        } else {
            term::kind()
        };
        let reports = match kind {
            #[cfg(vte_terminal)]
            term::Kind::Vte => shell_integration::Reports::Osc7,
            #[cfg(builtin_terminal)]
            term::Kind::Builtin => shell_integration::Reports::Title,
        };
        let (launch, working_directory, session) =
            if let Some(name) = lcmd_core::wsl::distribution_in(&shell) {
                let distribution = lcmd_core::wsl::installed()
                    .into_iter()
                    .find(|distribution| distribution.name == name)
                    .ok_or_else(|| TerminalError::NoDistribution(name.to_owned()))?;
                let token = lcmd_core::wsl::report_token().unwrap_or_default();
                let launch = wsl_shell::prepare(&distribution, &directory, &argv[1..], &token);
                let session = wsl_shell::Session::new(&distribution, &directory, token);
                // `wsl.exe` would keep a folder it was started in from being
                // renamed: the script in the distribution goes there.
                let home = directory_text(&glib::home_dir())?.to_owned();
                (launch, home, Some(session))
            } else {
                (
                    shell_integration::prepare(argv, reports),
                    working_directory,
                    None,
                )
            };
        let backend = term::new_backend(kind, SCROLLBACK_LINES);

        let style = adw::StyleManager::default();
        let scheme = Rc::new(Cell::new(config.color_scheme));
        backend.set_dark(scheme.get().is_dark(style.is_dark()));
        let weak_backend = Rc::downgrade(&backend);
        let style_scheme = Rc::clone(&scheme);
        let style_handler = style.connect_dark_notify(move |style| {
            if let Some(backend) = weak_backend.upgrade() {
                backend.set_dark(style_scheme.get().is_dark(style.is_dark()));
            }
        });

        let mut state = State::new(directory.clone(), launch.kind, launch.integrated);
        state.wsl = session;
        let shared = Rc::new(Shared {
            backend: Rc::clone(&backend),
            state: RefCell::new(state),
            pid: Cell::new(None),
            folder: TerminalFolder::default(),
            ticking: Cell::new(false),
            on_directory: RefCell::new(None),
            on_finished: RefCell::new(None),
            on_activity: RefCell::new(None),
            sync_file: launch.sync_file.clone(),
            on_unreachable: RefCell::new(None),
        });
        let on_error = Rc::new(on_error);
        let weak = Rc::downgrade(&shared);
        let exit_error = Rc::clone(&on_error);
        let local_hosts = shell_integration::local_hosts();
        backend.connect(Box::new(move |event| {
            let Some(shared) = weak.upgrade() else {
                return;
            };
            match event {
                BackendEvent::Contents => shared.state.borrow_mut().last_activity = Instant::now(),
                BackendEvent::DirectoryUri(uri) => {
                    shared.directory_reported(&uri, &local_hosts);
                    // A `cd` may have waited for this report.
                    if shared.needs_tick() {
                        ensure_ticker(&shared);
                    }
                }
                BackendEvent::Submitted => shared.state.borrow_mut().submitted(),
                BackendEvent::Exited(status) => {
                    // Translators: {status} is the numeric wait status of the process.
                    let reason = gettext("Terminal shell exited (wait status {status})")
                        .fill(&[("status", &status)]);
                    let spawning = {
                        let mut state = shared.state.borrow_mut();
                        let spawning = matches!(state.phase, Phase::Spawning);
                        state.stop(reason.clone());
                        spawning
                    };
                    shared.note_folder();
                    shared.on_finished.borrow_mut().take();
                    if spawning {
                        exit_error(TerminalError::NotRunning(reason));
                    }
                }
            }
            if let Some(handler) = shared.on_activity.borrow().as_ref() {
                handler();
            }
        }));

        // From an AppImage, the shell gets the host environment back (not the
        // bundled library paths); the backend can only add variables, so `env`
        // does it.
        let argv: Vec<String> = host_env_prefix()
            .into_iter()
            .chain(launch.argv.iter().cloned())
            .collect();
        let weak = Rc::downgrade(&shared);
        backend.spawn(
            SpawnRequest {
                directory: working_directory,
                argv,
                env: launch.env.clone(),
            },
            Box::new(move |result| {
                let Some(shared) = weak.upgrade() else {
                    return;
                };
                if !matches!(shared.state.borrow().phase, Phase::Spawning) {
                    return;
                }
                match result {
                    Ok(pid) => {
                        shared.pid.set(Some(pid));
                        {
                            let mut state = shared.state.borrow_mut();
                            state.phase = Phase::Running;
                            state.hold_since = Instant::now();
                        }
                        shared.release();
                        if shared.needs_tick() {
                            ensure_ticker(&shared);
                        }
                    }
                    Err(error) => {
                        shared.state.borrow_mut().stop(
                            // Translators: {error} is the reason, as reported by the system.
                            gettext("Terminal shell failed to start: {error}")
                                .fill(&[("error", &error)]),
                        );
                        on_error(TerminalError::Spawn(error));
                    }
                }
            }),
        );

        Ok(Self {
            shell,
            shared,
            follow_active_directory: config.follow_active_directory,
            style,
            scheme,
            style_handler: Some(style_handler),
        })
    }

    /// The terminal widget to parent into a container.
    #[must_use]
    pub fn widget(&self) -> &gtk::Widget {
        self.shared.backend.widget()
    }

    /// Use `font` (`None`: the system monospace font).
    pub fn set_font(&self, font: Option<&gtk::pango::FontDescription>) {
        self.shared.backend.set_font(font);
    }

    /// Use the colours of `scheme` (follow the app's style, or always dark
    /// or light); the shell is not touched.
    pub fn set_color_scheme(&self, scheme: TerminalColorScheme) {
        self.scheme.set(scheme);
        self.shared
            .backend
            .set_dark(scheme.is_dark(self.style.is_dark()));
    }

    /// Whether the terminal currently uses the dark colours, for tests.
    #[doc(hidden)]
    #[must_use]
    pub fn is_dark(&self) -> bool {
        self.shared.backend.is_dark()
    }

    /// Scrollback and screen text, also while the terminal is not shown.
    #[must_use]
    pub fn text(&self) -> Option<String> {
        self.shared.backend.text()
    }

    /// Select everything, scrollback included.
    pub fn select_all(&self) {
        self.shared.backend.select_all();
    }

    /// The font in use, for tests.
    #[doc(hidden)]
    #[must_use]
    pub fn font(&self) -> Option<gtk::pango::FontDescription> {
        self.shared.backend.font()
    }

    /// Bytes straight to the shell, past the busy check and the input queue
    /// (Ctrl+D to a program that runs in the terminal), for tests.
    #[doc(hidden)]
    pub fn send_raw(&self, bytes: &[u8]) {
        self.shared.backend.feed_child(bytes);
    }

    /// Show `bytes` as if the shell had printed them, for tests.
    #[doc(hidden)]
    pub fn inject_output(&self, bytes: &[u8]) {
        self.shared.backend.feed_output(bytes);
    }

    /// The program of the running shell: what is typed into the terminal has
    /// to be quoted for it, whatever the configuration says by now.
    #[must_use]
    pub fn shell(&self) -> &str {
        &self.shell
    }

    /// Whether the shell has exited or failed to start.
    #[must_use]
    pub fn is_stopped(&self) -> bool {
        matches!(self.shared.state.borrow().phase, Phase::Stopped(_))
    }

    /// Focus the terminal; returns false if GTK cannot currently give it focus.
    #[must_use]
    pub fn focus(&self) -> bool {
        self.shared.backend.focus()
    }

    /// Send literal shell input. Include `\n` to execute a command.
    ///
    /// # Errors
    /// Returns an error after launch failure or child exit, and
    /// [`TerminalError::Busy`] (nothing is sent) while a program runs in the
    /// foreground. During spawning,
    /// until an integrated shell shows its first prompt, and while a
    /// signalled `cd` is unacknowledged, the input is queued in order.
    pub fn feed(&self, input: &str) -> Result<(), TerminalError> {
        if let Phase::Stopped(reason) = &self.shared.state.borrow().phase {
            return Err(TerminalError::NotRunning(reason.clone()));
        }
        if !self.shared.idle() {
            return Err(TerminalError::Busy(gettext(
                "The terminal is busy: a program is running in it",
            )));
        }
        self.shared.flush(true)?;
        let runs_command = input.ends_with('\n');
        let accepted = self
            .shared
            .state
            .borrow_mut()
            .accept(input.as_bytes().to_vec())?;
        match accepted {
            Some(input) => {
                if runs_command {
                    // The shell has no marker for the start of a command.
                    let mut state = self.shared.state.borrow_mut();
                    state.submitted();
                    state.sent_command(&input);
                }
                self.shared.backend.feed_child(&input);
            }
            None if self.shared.needs_tick() => ensure_ticker(&self.shared),
            None => {}
        }
        Ok(())
    }

    /// Like [`Self::feed`] for one command line (ending in `\n`), and call
    /// `finished` once when it ends, with its exit status. An integrated
    /// bash, zsh, fish or `PowerShell` reports the status; for other shells it
    /// is `None`, and since their end cannot be seen either, `finished` is
    /// called at once. The handler is dropped when the shell exits.
    ///
    /// # Errors
    /// The errors of [`Self::feed`]; then `finished` is not called.
    pub fn feed_watched(
        &self,
        input: &str,
        finished: impl FnOnce(Option<i32>) + 'static,
    ) -> Result<(), TerminalError> {
        let reports_end = {
            let state = self.shared.state.borrow();
            state.integrated && !matches!(state.kind, ShellKind::Cmd | ShellKind::Other)
        };
        if !reports_end {
            self.feed(input)?;
            finished(None);
            return Ok(());
        }
        self.shared.state.borrow_mut().watch = Some((input.as_bytes().to_vec(), false));
        *self.shared.on_finished.borrow_mut() = Some(Box::new(finished));
        let result = self.feed(input);
        if result.is_err() {
            self.shared.state.borrow_mut().watch = None;
            self.shared.on_finished.borrow_mut().take();
        }
        result
    }

    /// Follow a local panel location if enabled in the construction config.
    ///
    /// Non-local locations are intentionally ignored, keeping the last local
    /// directory. Updates and feeds retain their relative order. While a
    /// command runs in the foreground the `cd` is deferred until the shell is
    /// idle again (or until the next [`Self::feed`]); only the latest
    /// directory is sent. Diagnostics for a failed `cd` remain visible in the
    /// terminal.
    ///
    /// # Errors
    /// Rejects unrepresentable local paths and stopped shells. The requested
    /// directory is unchanged on validation/lifecycle failure.
    pub fn update_location(&self, location: &Location) -> Result<(), TerminalError> {
        let setup = self
            .shared
            .state
            .borrow()
            .wsl
            .as_ref()
            .is_some_and(|session| session.setup);
        if !self.follow_active_directory || setup {
            return Ok(());
        }
        let Location::Local(directory) = location else {
            return Ok(());
        };
        let directory = local_directory(directory)?;
        directory_text(&directory)?;
        {
            let mut state = self.shared.state.borrow_mut();
            if let Phase::Stopped(reason) = &state.phase {
                return Err(TerminalError::NotRunning(reason.clone()));
            }
            if !state.request(directory) {
                return Ok(());
            }
        }
        if self.shared.flush(false)? {
            ensure_ticker(&self.shared);
        }
        Ok(())
    }

    /// Before a drive goes away (Windows, where the shell's folder cannot be
    /// read from outside): if an integrated `PowerShell` or cmd works in a
    /// folder for which `held` is true and is idle at its prompt, send it away
    /// (see [`State::leave_target`]).
    pub fn leave_folders(&self, held: &dyn Fn(&Path) -> bool, to: &Path) -> Leave {
        // Also reads the reports the shell has already sent.
        let idle = self.shared.idle();
        let (input, target) = {
            let mut state = self.shared.state.borrow_mut();
            if !matches!(state.phase, Phase::Running) {
                return Leave::NotThere;
            }
            let Some(target) = state.leave_target(held, to) else {
                return Leave::NotThere;
            };
            if !idle || !state.pending.is_empty() || state.holding() {
                return Leave::Busy;
            }
            let seq = state.last_seq + 1;
            let Ok(Some((input, path))) = state.command_for(&target, true, seq, 0) else {
                return Leave::Busy;
            };
            state.directory.clone_from(&target);
            state.mark_sent();
            if let (Some(session), Some(path)) = (state.wsl.as_mut(), path) {
                session.sent(path);
            }
            state.submitted();
            state.leaving = Some(seq);
            state.last_activity = Instant::now();
            (input, target)
        };
        self.shared.backend.feed_child(input.as_bytes());
        Leave::Sent(target)
    }

    /// Whether the shell has not yet run what [`Self::leave_folders`] sent.
    #[must_use]
    pub fn is_leaving(&self) -> bool {
        self.shared.backend.settle();
        self.shared.state.borrow_mut().leaving()
    }

    /// Call `handler` when the shell reports (OSC 7) that it changed to a
    /// local directory by itself, e.g. after `cd` typed in the terminal or in
    /// a compound command. Reports caused by [`Self::update_location`] are
    /// not delivered. Requires shell integration or a shell emitting OSC 7.
    pub fn connect_directory_changed(&self, handler: impl Fn(&Path) + 'static) {
        *self.shared.on_directory.borrow_mut() = Some(Box::new(handler));
    }

    /// Call `handler` whenever the shell or a program in the terminal did
    /// something (output, a report, the shell's end), so that
    /// [`Self::running_program`] may answer differently. It is called often and
    /// must return at once.
    pub fn connect_activity(&self, handler: impl Fn() + 'static) {
        *self.shared.on_activity.borrow_mut() = Some(Box::new(handler));
    }

    /// The distribution of WSL the shell runs in.
    #[must_use]
    pub fn distribution(&self) -> Option<String> {
        let state = self.shared.state.borrow();
        state
            .wsl
            .as_ref()
            .map(|session| session.distribution.clone())
    }

    /// The family of the running shell, which decides how words are quoted
    /// for it.
    #[must_use]
    pub fn kind(&self) -> ShellKind {
        self.shared.state.borrow().kind
    }

    /// The path of the panel's `folder` as the shell of a distribution names
    /// it.
    ///
    /// # Errors
    /// The reason when it has no such path (yet), or the shell is not one of a
    /// distribution.
    pub fn path_in_distribution(&self, folder: &Path) -> Result<String, TerminalError> {
        let state = self.shared.state.borrow();
        let Some(session) = &state.wsl else {
            return directory_text(folder).map(str::to_owned);
        };
        match session.target(folder) {
            Target::Path(path) if !path.chars().any(char::is_control) => Ok(path),
            Target::Path(path) => Err(not_quotable(&path)),
            Target::Unreachable => Err(TerminalError::InvalidInput(
                gettext("{location} is not reachable from {name}").fill(&[
                    ("location", &folder.display()),
                    ("name", &session.distribution),
                ]),
            )),
            Target::NotYet => Err(TerminalError::Busy(
                gettext("{name} is still starting").fill(&[("name", &session.distribution)]),
            )),
        }
    }

    /// Why a command line for the panel's folder `location` must not be typed
    /// into this shell: a distribution that cannot reach it (the command would
    /// run elsewhere, unless it only `changes_folder`), or one that is still
    /// being set up.
    #[must_use]
    pub fn refusal(&self, location: &Location, changes_folder: bool) -> Option<String> {
        let state = self.shared.state.borrow();
        let session = state.wsl.as_ref()?;
        if session.setup {
            Some(
                // Translators: {name} is a Linux distribution of WSL; exit is a shell command.
                gettext(
                    "Finish setting up {name} in the terminal, then end its shell \
                     with “exit” and open the terminal again",
                )
                .fill(&[("name", &session.distribution)]),
            )
        } else if self.follow_active_directory && !changes_folder && session.stranded() {
            Some(
                // Translators: {location} is a folder path, {name} a Linux distribution of WSL.
                gettext("Cannot execute commands in {location}: not reachable from {name}")
                    .fill(&[("location", location), ("name", &session.distribution)]),
            )
        } else {
            None
        }
    }

    /// Call `handler` with the distribution and the folder when the panel
    /// shows one the shell cannot reach, once for each folder.
    pub fn connect_unreachable(&self, handler: impl Fn(&str, &Path) + 'static) {
        *self.shared.on_unreachable.borrow_mut() = Some(Box::new(handler));
    }

    /// Process id of the shell, once it has started.
    #[must_use]
    pub fn shell_pid(&self) -> Option<i32> {
        self.shared.pid.get()
    }

    /// Whether the shell is at its prompt: it owns the terminal and no command
    /// is reported running. Nothing is typed into the terminal otherwise.
    #[must_use]
    pub fn is_idle(&self) -> bool {
        self.shared.idle()
    }

    /// What runs in the terminal besides the shell, which closing it would
    /// stop: the program in the foreground (Linux). Windows has no such
    /// notion: a program the shell started while its integration says that a
    /// command runs (without the integration, any it started). `None` for a
    /// shell at its prompt, with jobs in the background only, or that ended.
    #[must_use]
    pub fn running_program(&self) -> Option<Running> {
        // Reports the shell has already sent come first.
        self.shared.backend.settle();
        if !matches!(self.shared.state.borrow().phase, Phase::Running) {
            return None;
        }
        if self.shared.state.borrow().wsl.is_some() {
            return self.shared.wsl_program();
        }
        self.shared.program(self.shared.pid.get()?)
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.shared.backend.cancel_spawn();
        if let Some(handler) = self.style_handler.take() {
            self.style.disconnect(handler);
        }
        if let Some(file) = &self.shared.sync_file {
            let _ = std::fs::remove_file(file);
        }
    }
}

/// Rejects text with a NUL byte; `nul_message` words the error.
fn validate_text(text: &str, nul_message: impl FnOnce() -> String) -> Result<(), TerminalError> {
    if text.contains('\0') {
        return Err(TerminalError::InvalidInput(nul_message()));
    }
    Ok(())
}

/// `env` and its arguments that restore the host environment (empty outside an
/// `AppImage`).
fn host_env_prefix() -> Vec<String> {
    host_env_prefix_for(lcmd_core::platform::host_env::current_host_env_changes())
}

fn host_env_prefix_for(changes: Vec<(String, Option<std::ffi::OsString>)>) -> Vec<String> {
    if changes.is_empty() {
        return Vec::new();
    }
    // `env` takes its options (-u) before the NAME=value assignments.
    let mut prefix = vec!["env".to_owned()];
    let mut assignments = Vec::new();
    for (name, value) in changes {
        if let Some(value) = value {
            assignments.push(format!("{name}={}", value.to_string_lossy()));
        } else {
            prefix.push("-u".to_owned());
            prefix.push(name);
        }
    }
    prefix.extend(assignments);
    prefix
}

/// The shell a terminal started with `config` runs.
///
/// # Errors
/// As [`Terminal::new`] for a shell that cannot be used.
pub fn shell_program(config: &TerminalConfig) -> Result<String, TerminalError> {
    shell_argv(config).map(|mut argv| argv.remove(0))
}

fn shell_argv(config: &TerminalConfig) -> Result<Vec<String>, TerminalError> {
    let shell = if !config.command.is_empty() {
        config.command.clone()
    } else if !config.shell.is_empty() {
        config.shell.clone()
    } else {
        default_shell()?
    };
    if shell.is_empty() {
        return Err(TerminalError::InvalidInput(gettext(
            "Shell command is empty",
        )));
    }
    let mut argv = vec![shell];
    argv.extend(config.arguments.iter().cloned());
    for argument in &argv {
        validate_text(argument, || {
            gettext("Shell command/argument contains a NUL byte")
        })?;
    }
    Ok(argv)
}

/// The shell when none is configured: `$SHELL` or `/bin/sh`, in the Flatpak
/// Bash (see [`unix_shell`]); on Windows PowerShell 7, Windows PowerShell or the
/// command interpreter.
#[cfg(not(windows))]
fn default_shell() -> Result<String, TerminalError> {
    let variable = match std::env::var("SHELL") {
        Ok(shell) => Some(shell),
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => {
            return Err(TerminalError::InvalidInput(gettext("$SHELL is not UTF-8")));
        }
    };
    let sandboxed = lcmd_gio::GioPlatform.capabilities().flatpak_sandbox;
    Ok(unix_shell(variable, sandboxed))
}

/// `variable` is `$SHELL`. Flatpak sets it to `/bin/sh` for every application,
/// whatever the user's shell is. That is Bash there, but started as `sh` it gets
/// no integration: the panel would not follow a `cd` and a failed command would
/// not show its output.
#[cfg_attr(windows, allow(dead_code))]
fn unix_shell(variable: Option<String>, sandboxed: bool) -> String {
    match variable {
        Some(shell) if !(sandboxed && shell == "/bin/sh") => shell,
        _ if sandboxed => "/bin/bash".into(),
        _ => "/bin/sh".into(),
    }
}

#[cfg(windows)]
#[allow(clippy::unnecessary_wraps)]
fn default_shell() -> Result<String, TerminalError> {
    let program_files: Vec<PathBuf> = ["ProgramW6432", "ProgramFiles"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .collect();
    Ok(windows_shell(
        std::env::var_os("PATH").as_deref(),
        &program_files,
        std::env::var("ComSpec").ok().as_deref(),
    ))
}

/// PowerShell 7 (`pwsh.exe`) if it is on `path` or in `PowerShell\7` under
/// one of the `program_files` folders (the zip and some MSI installs do not
/// add it to the `PATH`), else Windows PowerShell, else `comspec`
/// (`cmd.exe`). Application execution aliases (the Store's
/// `pwsh.exe`) are reparse points that cannot be opened, so existence is
/// checked without following links.
#[cfg_attr(not(windows), allow(dead_code))]
fn windows_shell(
    path: Option<&std::ffi::OsStr>,
    program_files: &[PathBuf],
    comspec: Option<&str>,
) -> String {
    let found = |name: &str| {
        path.into_iter()
            .flat_map(std::env::split_paths)
            .map(|directory| directory.join(name))
            .find(|candidate| std::fs::symlink_metadata(candidate).is_ok())
    };
    let installed = || {
        program_files
            .iter()
            .map(|base| base.join("PowerShell").join("7").join("pwsh.exe"))
            .find(|candidate| std::fs::symlink_metadata(candidate).is_ok())
    };
    found("pwsh.exe")
        .or_else(installed)
        .or_else(|| found("powershell.exe"))
        .map(|shell| shell.to_string_lossy().into_owned())
        .or_else(|| {
            comspec
                .filter(|comspec| !comspec.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "cmd.exe".to_owned())
}

/// The file name of the shell used when none is configured, for the shell
/// picker in Preferences ("Default (bash)").
#[must_use]
pub fn default_shell_name() -> String {
    default_shell()
        .ok()
        .and_then(|shell| {
            shell
                .rsplit(['/', '\\'])
                .next()
                .map(str::to_owned)
                .filter(|name| !name.is_empty())
        })
        .unwrap_or_default()
}

fn local_directory(path: &Path) -> Result<PathBuf, TerminalError> {
    if path.as_os_str().is_empty() {
        return Err(TerminalError::InvalidInput(gettext(
            "Terminal folder is empty",
        )));
    }
    let path = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()
            .map_err(|error| {
                TerminalError::InvalidInput(
                    // Translators: {error} is the reason, as reported by the system.
                    gettext("Cannot resolve terminal folder: {error}").fill(&[("error", &error)]),
                )
            })?
            .join(path)
    };
    directory_text(&path)?;
    Ok(path)
}

fn directory_text(path: &Path) -> Result<&str, TerminalError> {
    let text = path.to_str().ok_or_else(|| {
        TerminalError::InvalidInput(
            // Translators: {bytes} is the raw byte content of the path, shown for diagnosis.
            gettext("Terminal folder is not UTF-8 (bytes: {bytes})").fill(&[(
                "bytes",
                &format!("{:?}", path.as_os_str().as_encoded_bytes()),
            )]),
        )
    })?;
    validate_text(text, || gettext("Terminal folder contains a NUL byte"))?;
    Ok(text)
}

impl Shared {
    fn note_folder(&self) {
        if cfg!(windows) {
            self.folder.set(self.state.borrow().held_folder());
        }
    }

    /// Deliver an OSC 7 report that is not an echo of our own `cd` to the handler.
    fn directory_reported(&self, uri: &str, local_hosts: &[String]) {
        let foreground = self.foreground_idle();
        let (changed, finished, unreachable) = {
            let mut state = self.state.borrow_mut();
            let (changed, unreachable) = if let Some(session) = &state.wsl {
                // Only what carries the shell's token: the rest is output.
                match session.parse(uri) {
                    Some(Message::Busy) => (state.report(Report::Busy, foreground), None),
                    Some(Message::Report(report)) => state.wsl_report(report),
                    None => return,
                }
            } else {
                match shell_integration::parse_report(uri, local_hosts) {
                    Some(report) => (state.report(report, foreground), None),
                    None => return,
                }
            };
            (changed, state.finished.take(), unreachable)
        };
        self.release();
        self.note_folder();
        self.tell_unreachable(unreachable);
        if let Some(status) = finished
            && let Some(handler) = self.on_finished.borrow_mut().take()
        {
            handler(Some(status));
        }
        if let Some(changed) = changed
            && let Some(handler) = self.on_directory.borrow().as_ref()
        {
            handler(&changed);
        }
    }
}

#[cfg(all(test, unix))]
fn shell_quote(text: &str) -> String {
    shell_integration::quote(text, ShellKind::Other)
}

fn not_quotable(directory: &str) -> TerminalError {
    TerminalError::InvalidInput(
        // Translators: {directory} is a folder path.
        gettext("Cannot change the shell to {directory}: its name cannot be quoted for this shell")
            .fill(&[("directory", &directory)]),
    )
}

fn cd_command(
    directory: &Path,
    kind: ShellKind,
    integrated: bool,
    seq: u64,
    rows: u32,
) -> Result<String, TerminalError> {
    let directory = local_directory(directory)?;
    let text = directory_text(&directory)?;
    if !shell_integration::directory_is_quotable(text, kind) {
        return Err(not_quotable(text));
    }
    Ok(shell_integration::cd_input(
        text, kind, integrated, seq, rows,
    ))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::patience::PATIENCE;
    use std::os::unix::ffi::OsStringExt;
    use std::process::Command;
    use std::time::{Duration, Instant};

    #[test]
    fn the_shell_of_the_flatpak_is_bash() {
        let shell =
            |variable: Option<&str>, sandboxed| unix_shell(variable.map(str::to_owned), sandboxed);
        assert_eq!(shell(Some("/bin/sh"), true), "/bin/bash");
        assert_eq!(shell(None, true), "/bin/bash");
        assert_eq!(shell(Some("/usr/bin/zsh"), true), "/usr/bin/zsh");
        assert_eq!(shell(Some("/bin/sh"), false), "/bin/sh");
        assert_eq!(shell(None, false), "/bin/sh");
        assert_eq!(shell(Some("/bin/fish"), false), "/bin/fish");
    }

    #[test]
    fn quotes_are_literal_shell_words() {
        for value in [
            "",
            "simple",
            "space and\ttab",
            "'single' \"double\"",
            "$HOME; `pwd` $(pwd) & | < > * ? \\",
            "line\nbreak",
            "-option",
            "zażółć",
        ] {
            let output = Command::new("/bin/sh")
                .args(["-c", &format!("printf '%s' {}", shell_quote(value))])
                .output()
                .unwrap();
            assert!(output.status.success());
            assert_eq!(output.stdout, value.as_bytes());
        }
        assert_eq!(shell_quote("a'b"), "'a'\\''b'");
    }

    /// Asks `state` for `directory` and sends the `cd`.
    fn send_cd(state: &mut State, directory: &str) {
        assert!(state.request(directory.into()));
        state.mark_sent();
    }

    /// The panel goes b, c and back to b while the shell is still on its way.
    fn back_to_a_folder_on_the_way(ack: impl Fn(u64) -> Option<u64>) {
        let prompt = |folder: &str, seq| Report::Prompt(folder.into(), ack(seq), None);
        let mut state = State::new("/a".into(), ShellKind::Bash, true);
        state.phase = Phase::Running;
        assert_eq!(state.report(prompt("/a", 0), true), None);
        send_cd(&mut state, "/b");
        send_cd(&mut state, "/c");
        assert!(state.request("/b".into()));
        // The report of the first `cd`: the second is still to arrive, so
        // the third is still needed.
        assert_eq!(state.report(prompt("/b", 1), true), None);
        assert!(state.deferred);
        state.mark_sent();
        assert_eq!(state.report(prompt("/c", 2), true), None);
        assert_eq!(state.report(prompt("/b", 3), true), None);
        assert_eq!(state.directory, Path::new("/b"));
        // The shell's own `cd` is still followed.
        assert_eq!(state.report(prompt("/d", 3), true), Some("/d".into()));
    }

    #[test]
    fn a_folder_left_behind_does_not_come_back() {
        back_to_a_folder_on_the_way(Some);
    }

    #[test]
    fn a_folder_left_behind_does_not_come_back_without_acknowledgements() {
        back_to_a_folder_on_the_way(|_| None);
    }

    #[test]
    fn a_folder_left_behind_does_not_replace_an_unreachable_one() {
        let distribution = lcmd_core::wsl::Distribution {
            name: "Ubuntu".into(),
            first_run: false,
        };
        let mut state = State::new(r"C:\".into(), ShellKind::Bash, true);
        state.phase = Phase::Running;
        let session = wsl_shell::Session::new(&distribution, Path::new(r"C:\"), "t".into());
        state.wsl = Some(session);
        let report = |state: &mut State, folder: &str, ack: u64| {
            let uri = format!(
                "wsl:t:{folder}#lcmd-ack={ack}&lcmd-shell=bash\
                 &lcmd-mounts=C%3A%20/mnt/c%20drvfs%20rw%0A"
            );
            let Some(Message::Report(report)) = state.wsl.as_ref().unwrap().parse(&uri) else {
                panic!("{uri}");
            };
            state.wsl_report(report).0
        };
        assert_eq!(report(&mut state, "/mnt/c", 0), None);
        for (folder, path) in [(r"C:\a", "/mnt/c/a"), (r"C:\b", "/mnt/c/b")] {
            send_cd(&mut state, folder);
            state.wsl.as_mut().unwrap().sent(path.into());
        }
        let share = r"\\server\share";
        assert!(state.request(share.into()));
        assert!(state.strand().is_some());
        // Both `cd`s arrive after that.
        assert_eq!(report(&mut state, "/mnt/c/a", 1), None);
        assert_eq!(report(&mut state, "/mnt/c/b", 2), None);
        assert_eq!(state.directory, Path::new(share));
        // The shell's own `cd` is still followed.
        assert_eq!(report(&mut state, "/mnt/c/x", 2), Some(r"C:\x".into()));
    }

    #[test]
    fn a_windows_shell_leaves_only_the_folders_it_holds() {
        let held = |path: &Path| path.starts_with("/usb");
        let to = Path::new("/home");
        let shell = |kind, spawned: &str, reported: &str| {
            let mut state = State::new(spawned.into(), kind, true);
            state.phase = Phase::Running;
            state.observe(reported.into(), None);
            state
        };
        for kind in [ShellKind::Cmd, ShellKind::PowerShell] {
            let on_drive = shell(kind, "/home", "/usb/a");
            assert_eq!(on_drive.leave_target(&held, to), Some(to.into()));
            let elsewhere = shell(kind, "/home", "/tmp");
            assert_eq!(elsewhere.leave_target(&held, to), None);
        }
        // Only cmd's process stays in the folder of its shell.
        assert_eq!(
            shell(ShellKind::Cmd, "/home", "/usb/a").held_folder(),
            Some(Path::new("/usb/a"))
        );
        assert_eq!(
            shell(ShellKind::PowerShell, "/home", "/usb/a").held_folder(),
            None
        );
        let mut ended = shell(ShellKind::Cmd, "/home", "/usb/a");
        ended.stop("exited".into());
        assert_eq!(ended.held_folder(), None);
        // Nothing reported, or a shell whose commands cannot be seen.
        assert_eq!(
            State::new("/usb".into(), ShellKind::PowerShell, true).leave_target(&held, to),
            None
        );
        assert_eq!(
            shell(ShellKind::Bash, "/usb", "/usb").leave_target(&held, to),
            None
        );
    }

    #[test]
    fn leaving_ends_with_the_prompt_after_the_cd() {
        for (kind, ack) in [(ShellKind::Cmd, None), (ShellKind::PowerShell, Some(1))] {
            let mut state = State::new("/usb".into(), kind, true);
            state.phase = Phase::Running;
            state.prompt = Prompt::Ready;
            state.directory = "/home".into();
            state.mark_sent();
            state.submitted();
            state.leaving = Some(1);
            assert!(state.leaving(), "{kind:?}");
            state.report(Report::Prompt("/home".into(), ack, None), true);
            assert!(!state.leaving(), "{kind:?}");
        }
    }

    #[test]
    fn rejects_unrepresentable_paths_and_arguments() {
        let non_utf8 = PathBuf::from(std::ffi::OsString::from_vec(vec![b'/', 0xff]));
        assert!(local_directory(&non_utf8).is_err());
        assert!(cd_command(&non_utf8, ShellKind::Other, false, 1, 0).is_err());
        assert!(cd_command(Path::new("/tmp/a\0b"), ShellKind::Other, false, 1, 0).is_err());
        assert!(local_directory(Path::new("")).is_err());
        let config = TerminalConfig {
            command: "/bin/sh".into(),
            shell: "/ignored".into(),
            arguments: vec!["-i".into(), "literal argument".into()],
            ..TerminalConfig::default()
        };
        assert_eq!(
            shell_argv(&config).unwrap(),
            ["/bin/sh", "-i", "literal argument"]
        );
        let invalid = TerminalConfig {
            arguments: vec!["bad\0argument".into()],
            ..config
        };
        assert!(shell_argv(&invalid).is_err());
        let command = cd_command(Path::new("-relative"), ShellKind::Other, false, 1, 0).unwrap();
        assert!(command.starts_with("\x05\x15 cd '/"));
    }

    #[test]
    fn host_environment_prefix_puts_unsets_before_assignments() {
        assert_eq!(host_env_prefix_for(Vec::new()), Vec::<String>::new());
        let changes = vec![
            ("LD_LIBRARY_PATH".to_owned(), Some("/host/lib".into())),
            ("GTK_PATH".to_owned(), None),
        ];
        assert_eq!(
            host_env_prefix_for(changes),
            ["env", "-u", "GTK_PATH", "LD_LIBRARY_PATH=/host/lib"]
        );
    }

    #[test]
    fn spawning_preserves_input_order_and_stop_rejects_input() {
        let mut state = State::new("/tmp".into(), ShellKind::Other, false);
        for input in ["pwd\n", "cd '/'\n", "pwd\n"] {
            assert!(state.accept(input.as_bytes().to_vec()).unwrap().is_none());
        }
        assert_eq!(
            state.pending.iter().flatten().copied().collect::<Vec<_>>(),
            b"pwd\ncd '/'\npwd\n"
        );
        state.stop("launch failed".into());
        assert!(state.pending.is_empty());
        assert!(state.accept(b"pwd\n".to_vec()).is_err());
    }

    #[test]
    fn unacknowledged_reports_do_not_echo_requested_changes() {
        let path = |text: &str| PathBuf::from(text);
        let mut state = State::new(path("/a"), ShellKind::Other, false);
        assert!(!state.request(path("/a")));
        assert_eq!(state.observe(path("/a"), None), None, "initial prompt");
        // Two quick panel changes: both reports are echoes, not shell changes.
        assert!(state.request(path("/b")));
        state.mark_sent();
        assert!(state.request(path("/c")));
        state.mark_sent();
        assert_eq!(state.observe(path("/b"), None), None);
        assert_eq!(state.sent, [path("/c")]);
        assert_eq!(state.observe(path("/c"), None), None);
        assert!(state.sent.is_empty());
        // VTE may coalesce reports: only the last one arrives.
        for directory in ["/x", "/y"] {
            assert!(state.request(path(directory)));
            state.mark_sent();
        }
        assert_eq!(state.observe(path("/y"), None), None);
        assert!(state.sent.is_empty());
        // The shell changes directory by itself; following it back is a no-op.
        assert_eq!(state.observe(path("/d"), None), Some(path("/d")));
        assert!(!state.request(path("/d")));
        assert_eq!(state.observe(path("/d"), None), None, "repeated prompt");
        // A panel change waiting for the prompt wins over an older report.
        assert!(state.request(path("/e")));
        assert!(state.request(path("/e")), "still deferred");
        assert_eq!(state.observe(path("/f"), None), None);
        assert!(state.deferred);
        state.mark_sent();
        // A failed `cd` is never reported; the next report resynchronizes.
        assert_eq!(state.observe(path("/g"), None), Some(path("/g")));
        assert!(state.sent.is_empty());
        assert_eq!(state.directory, path("/g"));
    }

    #[test]
    fn integrated_input_waits_for_prompt_and_acknowledgement() {
        let path = |text: &str| PathBuf::from(text);
        let mut state = State::new(path("/a"), ShellKind::Fish, true);
        state.phase = Phase::Running;
        // Before the first prompt, input is queued in order.
        assert_eq!(state.accept(b"one\n".to_vec()).unwrap(), None);
        assert!(state.release().is_empty());
        assert_eq!(state.observe(path("/a"), Some(0)), None);
        assert_eq!(state.prompt, Prompt::Confirmed);
        assert_eq!(state.release(), [b"one\n".to_vec()]);
        assert_eq!(
            state.accept(b"two\n".to_vec()).unwrap(),
            Some(b"two\n".to_vec())
        );
        // A signalled `cd` holds later input until it is acknowledged.
        assert!(state.request(path("/b")));
        state.mark_sent();
        state.awaiting_ack = Some(state.last_seq);
        state.hold_since = Instant::now();
        assert_eq!(state.accept(b"three\n".to_vec()).unwrap(), None);
        assert_eq!(state.observe(path("/a"), Some(0)), None, "older report");
        assert!(state.release().is_empty());
        assert_eq!(state.observe(path("/b"), Some(1)), None);
        assert_eq!(state.release(), [b"three\n".to_vec()]);
        // Without an acknowledgement or prompt, input is released eventually.
        state.awaiting_ack = Some(9);
        state.hold_since = Instant::now().checked_sub(ACK_TIMEOUT).unwrap();
        assert_eq!(
            state.accept(b"four\n".to_vec()).unwrap(),
            Some(b"four\n".to_vec())
        );
        let mut silent = State::new(path("/a"), ShellKind::Bash, true);
        silent.phase = Phase::Running;
        silent.hold_since = Instant::now().checked_sub(FIRST_PROMPT_TIMEOUT).unwrap();
        assert_eq!(silent.accept(b"x".to_vec()).unwrap(), Some(b"x".to_vec()));
        let mut plain = State::new(path("/a"), ShellKind::Other, false);
        plain.phase = Phase::Running;
        assert_eq!(plain.accept(b"x".to_vec()).unwrap(), Some(b"x".to_vec()));
    }

    #[test]
    fn acknowledged_reports_identify_shell_changes() {
        let path = |text: &str| PathBuf::from(text);
        let mut state = State::new(path("/a"), ShellKind::Bash, true);
        assert_eq!(state.observe(path("/a"), None), None);
        // A user `cd` before any of ours.
        assert_eq!(state.observe(path("/u"), None), Some(path("/u")));
        for directory in ["/b", "/a", "/c"] {
            assert!(state.request(path(directory)));
            state.mark_sent();
        }
        assert_eq!(state.last_seq, 3);
        // Reports of earlier `cd`s, even of a directory requested again.
        assert_eq!(state.observe(path("/b"), Some(1)), None);
        assert_eq!(state.observe(path("/a"), Some(2)), None);
        assert_eq!(state.directory, path("/c"));
        // Coalesced: the shell ran all three, then `cd /a` by itself.
        assert_eq!(state.observe(path("/a"), Some(3)), Some(path("/a")));
        assert_eq!(state.directory, path("/a"));
        assert_eq!(state.observe(path("/a"), Some(3)), None, "same report");
        // The confirmation of our latest `cd` is not a change.
        assert!(state.request(path("/d")));
        state.mark_sent();
        assert_eq!(state.observe(path("/d"), Some(4)), None);
        // A failed `cd`: the shell stays and the panel follows it back.
        assert!(state.request(path("/gone")));
        state.mark_sent();
        assert_eq!(state.observe(path("/d"), Some(5)), Some(path("/d")));
    }

    #[test]
    fn busy_markers_defer_changes_until_the_prompt() {
        let path = |text: &str| PathBuf::from(text);
        let mut state = State::new(path("/a"), ShellKind::Bash, true);
        state.phase = Phase::Running;
        let prompt = |dir: &str, ack| Report::Prompt(path(dir), Some(ack), None);
        assert_eq!(state.report(prompt("/a", 0), true), None);
        assert!(!state.command_running);
        // A command starts (also true after `exec`, when the pgrp is the shell's).
        assert_eq!(state.report(Report::Busy, true), None);
        assert!(state.command_running);
        // Panel changes while busy coalesce into the latest directory.
        assert!(state.request(path("/b")));
        assert!(state.request(path("/c")));
        assert!(state.deferred);
        assert_eq!(state.directory, path("/c"));
        assert_eq!(state.last_seq, 0, "nothing was sent");
        // Reports while busy never move the panel, even for local paths.
        assert_eq!(
            state.report(Report::Prompt(path("/x"), None, None), true),
            None
        );
        assert_eq!(state.report(prompt("/y", 0), false), None);
        assert!(state.command_running && state.deferred);
        assert_eq!(state.directory, path("/c"));
        // The prompt returns: idle again and the pending cd is still wanted.
        assert_eq!(state.report(prompt("/a", 0), true), None);
        assert!(!state.command_running);
        assert!(state.deferred);
        state.mark_sent();
        assert_eq!(state.report(prompt("/c", 1), true), None, "our echo");
        // The shell is stopped: nothing stays pending.
        assert_eq!(state.report(Report::Busy, true), None);
        assert!(state.request(path("/d")));
        state.stop("exited".into());
        assert!(!state.command_running && !state.deferred);
    }

    #[test]
    fn a_watched_command_ends_with_the_status_of_its_prompt() {
        let path = |text: &str| PathBuf::from(text);
        let prompt = |status| Report::Prompt(path("/a"), Some(0), status);
        let mut state = State::new(path("/a"), ShellKind::Bash, true);
        state.phase = Phase::Running;
        // Nothing is watched: no end is recorded.
        assert_eq!(state.report(prompt(Some(0)), true), None);
        assert_eq!(state.finished, None);
        // Queued, the command has not run: the prompt before it is not its end.
        state.watch = Some((b"false\n".to_vec(), false));
        state.sent_command(b"cd /elsewhere\n");
        assert_eq!(state.report(prompt(Some(0)), true), None);
        assert_eq!(state.finished, None);
        state.sent_command(b"false\n");
        // A report without a status (a `cd`) or from another process group.
        assert_eq!(state.report(prompt(None), true), None);
        assert_eq!(state.report(prompt(Some(1)), false), None);
        assert_eq!(state.finished, None);
        // The prompt with the status ends it, once.
        assert_eq!(state.report(prompt(Some(1)), true), None);
        assert_eq!(state.finished.take(), Some(1));
        assert!(state.watch.is_none());
        assert_eq!(state.report(prompt(Some(1)), true), None);
        assert_eq!(state.finished, None);
        // A stopped shell drops the watch.
        state.watch = Some((b"x\n".to_vec(), true));
        state.stop("exited".into());
        assert!(state.watch.is_none());
    }

    #[test]
    fn nested_shell_reports_are_ignored_while_foreground_is_not_ours() {
        let mut state = State::new("/a".into(), ShellKind::Bash, true);
        // A nested `bash` (other pgrp) prints local, ack-less OSC 7 prompts.
        let nested = Report::Prompt("/home".into(), None, None);
        assert_eq!(state.report(nested.clone(), false), None);
        assert_eq!(state.directory, PathBuf::from("/a"));
        // Not busy and foreground ours: a plain shell report is followed.
        assert_eq!(state.report(nested, true), Some("/home".into()));
    }

    #[test]
    fn reports_of_foreign_hosts_and_markers_are_classified() {
        let hosts = vec!["box".to_owned(), "box.lan".to_owned()];
        assert_eq!(
            shell_integration::parse_report("file:///#lcmd-busy", &hosts),
            Some(Report::Busy)
        );
        assert_eq!(
            shell_integration::parse_report("file://box/tmp/x#lcmd-ack=3", &hosts),
            Some(Report::Prompt("/tmp/x".into(), Some(3), None))
        );
        assert_eq!(
            shell_integration::parse_report("file://BOX.lan/tmp", &hosts),
            Some(Report::Prompt("/tmp".into(), None, None))
        );
        assert_eq!(
            shell_integration::parse_report("file://remote.example/srv#lcmd-ack=1", &hosts),
            None
        );
        assert!(shell_integration::parse_report("file://localhost/a", &hosts).is_some());
    }

    fn wait_until(mut done: impl FnMut() -> bool) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + PATIENCE;
        while !done() {
            assert!(Instant::now() < deadline, "terminal smoke timed out");
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn gtk_shell_smoke() {
        if std::env::var_os("DISPLAY").is_none()
            && std::env::var_os("WAYLAND_DISPLAY").is_none()
            && std::env::var_os("GDK_BACKEND").is_none()
        {
            eprintln!("Skipping GTK test: no display; run with xvfb-run");
            return;
        }
        adw::init().unwrap();
        let root = std::env::temp_dir().join(format!(
            "lcmd-terminal-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let first = root.join("first ' ; $(pwd)\n");
        let second = root.join("second");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        let errors = Rc::new(RefCell::new(Vec::new()));
        let config = TerminalConfig {
            command: "/bin/sh".into(),
            arguments: vec!["-i".into()],
            ..TerminalConfig::default()
        };
        let terminal = Terminal::new(&config, &Location::local(&root), {
            let errors = Rc::clone(&errors);
            move |error| errors.borrow_mut().push(error.to_string())
        })
        .unwrap();
        let window = gtk::Window::new();
        window.set_child(Some(terminal.widget()));
        window.present();
        let record = |name| {
            format!(
                "pwd > {}\n",
                shell_quote(root.join(format!("{name}.out")).to_str().unwrap())
            )
        };
        terminal.feed(&record("initial")).unwrap();
        terminal.update_location(&Location::local(&first)).unwrap();
        terminal.feed(&record("first")).unwrap();
        terminal.update_location(&Location::local(&second)).unwrap();
        terminal
            .update_location(&Location::Remote {
                uri: "sftp://example/".into(),
            })
            .unwrap();
        terminal.feed(&record("second")).unwrap();
        wait_until(|| root.join("second.out").exists());
        terminal.update_location(&Location::local(&root)).unwrap();
        terminal.feed(&record("running")).unwrap();
        // The leading newline puts the output on its own line even when the
        // shell (dash, for one) prints prompts after the echoed input.
        terminal.feed("printf '\\nhello\\n'\n").unwrap();
        terminal.feed("exit\n").unwrap();
        wait_until(|| matches!(terminal.shared.state.borrow().phase, Phase::Stopped(_)));
        assert!(errors.borrow().is_empty(), "{:?}", errors.borrow());
        for (name, expected) in [
            ("initial", &root),
            ("first", &first),
            ("second", &second),
            ("running", &root),
        ] {
            assert_eq!(
                std::fs::read_to_string(root.join(format!("{name}.out"))).unwrap(),
                format!("{}\n", expected.display())
            );
        }
        assert!(terminal.feed("pwd\n").is_err());
        assert!(terminal.update_location(&Location::local(&root)).is_err());
        assert_widget_controls(&terminal);
        window.close();

        assert_spawn_failure(&config, &root);
        assert_follow_disabled(&config, &root, &second);
        drop(terminal);
        for name in [
            "initial.out",
            "first.out",
            "second.out",
            "running.out",
            "disabled.out",
        ] {
            std::fs::remove_file(root.join(name)).unwrap();
        }
        std::fs::remove_dir(first).unwrap();
        std::fs::remove_dir(second).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    fn assert_widget_controls(terminal: &Terminal) {
        let widget = terminal.widget();
        let controllers = widget.observe_controllers();
        let keys = (0..controllers.n_items())
            .filter_map(|index| controllers.item(index))
            .filter_map(|controller| controller.downcast::<gtk::EventControllerKey>().ok())
            .find(|controller| controller.propagation_phase() == gtk::PropagationPhase::Capture)
            .unwrap();
        let press =
            |key, modifiers| keys.emit_by_name::<bool>("key-pressed", &[&key, &0_u32, &modifiers]);
        let modifiers = gtk::gdk::ModifierType::CONTROL_MASK | gtk::gdk::ModifierType::SHIFT_MASK;
        assert!(!press(
            gtk::gdk::Key::c,
            gtk::gdk::ModifierType::CONTROL_MASK
        ));
        assert!(!press(
            gtk::gdk::Key::c,
            modifiers | gtk::gdk::ModifierType::ALT_MASK
        ));
        terminal.select_all();
        assert!(press(gtk::gdk::Key::C, modifiers));
        let copied = glib::MainContext::default()
            .block_on(widget.clipboard().read_text_future())
            .unwrap()
            .unwrap();
        assert!(
            copied.lines().any(|line| line.trim() == "hello"),
            "{copied}"
        );
        widget.clipboard().set_text("");
        assert!(press(gtk::gdk::Key::V, modifiers));
        let style = adw::StyleManager::default();
        let scheme = style.color_scheme();
        style.set_color_scheme(adw::ColorScheme::ForceDark);
        style.set_color_scheme(adw::ColorScheme::ForceLight);
        style.set_color_scheme(scheme);
        assert!(terminal.focus());
    }

    fn assert_spawn_failure(config: &TerminalConfig, root: &Path) {
        let errors = Rc::new(RefCell::new(Vec::new()));
        let failed = Terminal::new(
            &TerminalConfig {
                command: "/nonexistent/lcmd-test-shell".into(),
                ..config.clone()
            },
            &Location::local(root),
            {
                let errors = Rc::clone(&errors);
                move |error| errors.borrow_mut().push(error.to_string())
            },
        )
        .unwrap();
        failed.feed("echo queued\n").unwrap();
        wait_until(|| !errors.borrow().is_empty());
        assert_eq!(errors.borrow().len(), 1);
        assert!(failed.feed("pwd\n").is_err());
        assert!(failed.shared.state.borrow().pending.is_empty());
    }

    fn assert_follow_disabled(config: &TerminalConfig, root: &Path, second: &Path) {
        let no_follow = Terminal::new(
            &TerminalConfig {
                follow_active_directory: false,
                ..config.clone()
            },
            &Location::local(root),
            |error| panic!("{error}"),
        )
        .unwrap();
        no_follow.update_location(&Location::local(second)).unwrap();
        no_follow
            .feed(&format!(
                "pwd > {}\n",
                shell_quote(root.join("disabled.out").to_str().unwrap())
            ))
            .unwrap();
        no_follow.feed("exit\n").unwrap();
        wait_until(|| matches!(no_follow.shared.state.borrow().phase, Phase::Stopped(_)));
        assert_eq!(
            std::fs::read_to_string(root.join("disabled.out")).unwrap(),
            format!("{}\n", root.display())
        );
    }
}

#[cfg(test)]
mod shell_choice_tests {
    use super::windows_shell;
    use std::ffi::OsString;

    /// A fresh folder holding `names`, and a `PATH` of it. Each call gets its
    /// own folder: the tests run in parallel and delete theirs.
    fn path_with(names: &[&str]) -> (std::path::PathBuf, OsString) {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let call = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("lcmd-shell-{}-{call}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        for name in names {
            std::fs::write(root.join(name), b"").unwrap();
        }
        let path = std::env::join_paths([root.clone()]).unwrap();
        (root, path)
    }

    #[test]
    fn windows_prefers_pwsh_then_powershell_then_comspec() {
        let (root, path) = path_with(&["pwsh.exe", "powershell.exe"]);
        assert!(windows_shell(Some(&path), &[], Some("C:\\cmd.exe")).ends_with("pwsh.exe"));
        std::fs::remove_dir_all(&root).unwrap();

        let (root, path) = path_with(&["powershell.exe", "x"]);
        assert!(windows_shell(Some(&path), &[], None).ends_with("powershell.exe"));
        std::fs::remove_dir_all(&root).unwrap();

        let (root, path) = path_with(&["other"]);
        assert_eq!(
            windows_shell(Some(&path), &[], Some("C:\\Win\\cmd.exe")),
            "C:\\Win\\cmd.exe"
        );
        assert_eq!(windows_shell(Some(&path), &[], Some("")), "cmd.exe");
        assert_eq!(windows_shell(None, &[], None), "cmd.exe");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn windows_finds_pwsh_in_program_files_off_the_path() {
        let (root, path) = path_with(&["powershell.exe"]);
        let base = root.join("pf");
        let seven = base.join("PowerShell").join("7");
        std::fs::create_dir_all(&seven).unwrap();
        std::fs::write(seven.join("pwsh.exe"), b"").unwrap();
        let shell = windows_shell(Some(&path), std::slice::from_ref(&base), None);
        assert!(shell.ends_with("pwsh.exe") && shell.contains("PowerShell"));
        std::fs::remove_dir_all(&root).unwrap();
    }
}

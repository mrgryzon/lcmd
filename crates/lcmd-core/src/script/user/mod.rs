//! User command scripts: a Rhai script run as a user command (kind `script` of
//! `[[user_commands]]`).
//!
//! A script runs on its own [`rhai::Engine`], built on the same sandboxed base as
//! every other script ([`super::base_engine`]: no file, network or process access,
//! no `eval`, no modules) with higher limits ([`ScriptLimits::user_command`]) and a
//! set of functions registered on that instance only ([`registry::USER_FUNCTIONS`]).
//! Rename expressions, templates and custom columns keep the base engine and
//! cannot call them.
//!
//! The script sees the panels as they were when it started ([`ScriptContext`]) and
//! acts only through those functions. Each one becomes what the user could do in
//! the window: a [`ScriptEffect`] queued for the window (navigate, mark, copy,
//! move or delete through the normal jobs and questions, run a command, …) or a
//! [`Question`] the window asks and the script waits for. The only exception are
//! programs ([`process`]): `start`, `run` and `run_shell` start them from the
//! script's thread, with an argument list and no shell unless asked for, as the
//! user (never through the administrator helper), in the command's working folder
//! (which must be local), after the confirmation when the command asks for one.
//!
//! [`UserScript::run`] blocks; the app calls it on a worker thread. Cancel and a
//! wall-clock limit stop the script (and kill the programs it waits for).

pub mod process;

mod functions;
#[cfg(test)]
mod tests;

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rhai::{Dynamic, Scope};

use super::api::ScriptEntry;
use super::error::{ScriptError, SourcePosition, TERMINATED_BY_TIME};
use super::{ScriptLimits, TimeFormatter, Utc, base_engine, registry};
use crate::CancelToken;
use crate::config::WorkingFolder;
use crate::state::AppState;
use crate::{Entry, EntryKey, Location, Msg, Side};

/// The most bytes of standard output and of standard error a script gets from
/// one program; the rest is read and dropped (the result says it was truncated).
pub const OUTPUT_LIMIT: usize = 4 * 1024 * 1024;

/// The variables of a user command script, in the order they are bound.
pub const VARIABLES: &[&str] = &[
    "cursor",
    "marked",
    "selection",
    "files",
    "folder",
    "other_cursor",
    "other_marked",
    "other_files",
    "other_folder",
    "side",
];

/// One panel as a script sees it.
#[derive(Clone, Debug, Default)]
pub struct ScriptPanel {
    pub folder: Option<Location>,
    /// The file under the cursor (none on the `..` row or in an empty folder).
    pub cursor: Option<Arc<Entry>>,
    /// The marked files that are shown.
    pub marked: Vec<Arc<Entry>>,
    /// Every file that is shown, in the panel's order.
    pub files: Vec<Arc<Entry>>,
}

impl ScriptPanel {
    /// The active tab of `side` in `state`.
    #[must_use]
    pub fn from_state(state: &AppState, side: Side) -> Self {
        let tab = state.panel(side).active_tab();
        let files: Vec<Arc<Entry>> = tab.visible_entries().cloned().collect();
        let marked = files
            .iter()
            .filter(|entry| tab.marks.contains(&entry.key()))
            .cloned()
            .collect();
        let cursor = tab.cursor.as_ref().and_then(|key| {
            files
                .iter()
                .find(|entry| entry.has_key(key))
                .map(Arc::clone)
        });
        Self {
            folder: Some(tab.location.clone()),
            cursor,
            marked,
            files,
        }
    }

    /// The marked files, or the file under the cursor when nothing is marked.
    #[must_use]
    pub fn selection(&self) -> Vec<Arc<Entry>> {
        if self.marked.is_empty() {
            self.cursor.iter().cloned().collect()
        } else {
            self.marked.clone()
        }
    }
}

/// The panels when the script starts.
#[derive(Clone, Debug, Default)]
pub struct ScriptContext {
    pub active_side: Side,
    pub active: ScriptPanel,
    pub other: ScriptPanel,
    /// The window is in administrator mode. Programs still run with the user's
    /// rights (the script runner never uses the helper); jobs the script starts go
    /// through the window like the user's own.
    pub administrator: bool,
}

impl ScriptContext {
    /// Both panels of `state`, the active one first.
    #[must_use]
    pub fn from_state(state: &AppState) -> Self {
        Self {
            active_side: state.active,
            active: ScriptPanel::from_state(state, state.active),
            other: ScriptPanel::from_state(state, state.active.other()),
            administrator: false,
        }
    }

    fn panel(&self, side: Side) -> &ScriptPanel {
        if side == self.active_side {
            &self.active
        } else {
            &self.other
        }
    }
}

/// How marks change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkChange {
    Add,
    Remove,
    /// Exactly these files are marked afterwards.
    Replace,
}

/// What a script asks the window to do. The window applies them in order, as the
/// user's own actions: [`ScriptEffect::to_msgs`] for the panel changes, the
/// window's jobs and dialogs for the rest.
#[derive(Clone, Debug, PartialEq)]
pub enum ScriptEffect {
    Navigate {
        side: Side,
        location: Location,
    },
    OpenTab {
        side: Side,
        location: Location,
    },
    /// Changes the marks of the active tab of `side`; `names` are file names in
    /// its folder.
    Mark {
        side: Side,
        names: Vec<OsString>,
        change: MarkChange,
    },
    Clipboard(String),
    Message(String),
    /// A copy or move job, with the normal conflict questions and undo. `side`
    /// is the panel that shows the destination, if one does.
    Transfer {
        side: Option<Side>,
        sources: Vec<Location>,
        destination: Location,
        moving: bool,
    },
    /// Delete, with the normal confirmation (to the trash unless `permanent`).
    /// `entries` are shown in the panel `side`.
    Delete {
        side: Side,
        entries: Vec<Arc<Entry>>,
        permanent: bool,
    },
    /// Runs a command of the registry (built-in or `user.*`) by its id.
    RunCommand(String),
    /// Reloads both panels.
    Refresh,
}

impl ScriptEffect {
    /// The messages that make the change in `state`, for the effects that are
    /// panel changes (navigating, tabs, marks, refreshing); empty for the others,
    /// which the window carries out itself. A change of another panel than the
    /// active one switches to it and back, as the user would.
    #[must_use]
    pub fn to_msgs(&self, state: &AppState) -> Vec<Msg> {
        let active = state.active;
        let on = |side: Side, msg: Msg| {
            if side == active {
                vec![msg]
            } else {
                vec![Msg::SwitchActiveTo(side), msg, Msg::SwitchActiveTo(active)]
            }
        };
        match self {
            Self::Navigate { side, location } => on(*side, Msg::Navigate(location.clone())),
            Self::OpenTab { side, location } => on(*side, Msg::OpenTabAt(location.clone())),
            Self::Mark {
                side,
                names,
                change,
            } => {
                let tab = state.panel(*side).active_tab();
                let wanted: std::collections::HashSet<&std::ffi::OsStr> =
                    names.iter().map(OsString::as_os_str).collect();
                let named = |entry: &Entry| wanted.contains(entry.name.as_os_str());
                let keys: Vec<EntryKey> = tab
                    .visible_entries()
                    .filter(|entry| {
                        let key = entry.key();
                        let marked = tab.marks.contains(&key);
                        match change {
                            MarkChange::Add => marked || named(entry),
                            MarkChange::Remove => marked && !named(entry),
                            MarkChange::Replace => named(entry),
                        }
                    })
                    .map(|entry| entry.key())
                    .collect();
                vec![Msg::SetMarks { side: *side, keys }]
            }
            Self::Refresh => {
                let mut msgs = Vec::new();
                for side in [Side::Left, Side::Right] {
                    msgs.push(Msg::SwitchActiveTo(side));
                    msgs.push(Msg::Refresh);
                }
                msgs.push(Msg::SwitchActiveTo(active));
                msgs
            }
            Self::Clipboard(_)
            | Self::Message(_)
            | Self::Transfer { .. }
            | Self::Delete { .. }
            | Self::RunCommand(_) => Vec::new(),
        }
    }
}

/// A question the window asks while the script waits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Question {
    Text {
        prompt: String,
        default: String,
    },
    Choice {
        prompt: String,
        options: Vec<String>,
    },
    YesNo {
        question: String,
    },
    /// "Run …?" before a program starts, when the command asks first; `line` is
    /// the program and its arguments as the user reads them. Answered with
    /// [`Answer::Yes`] for this program or [`Answer::YesForRun`] for it and the
    /// ones that follow; anything else runs nothing.
    RunProgram {
        line: String,
    },
}

/// The user's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    Text(String),
    /// The index of the chosen option.
    Choice(usize),
    Yes,
    /// Yes to [`Question::RunProgram`], and to every later program of this run,
    /// which then starts without being shown. Means nothing for another
    /// question and is forgotten when the run ends.
    YesForRun,
    No,
}

/// The window side of a running script. Called from the script's thread.
pub trait ScriptHost: Send + Sync {
    /// Queues `effect` for the window; returns at once.
    fn effect(&self, effect: ScriptEffect);
    /// Asks `question` and waits for the answer: `None` when the question was
    /// closed, the window is gone or `cancel` was set.
    fn ask(&self, question: Question, cancel: &CancelToken) -> Option<Answer>;
}

/// How a script runs.
#[derive(Clone)]
pub struct RunOptions {
    pub limits: ScriptLimits,
    /// The longest a script may run, not counting the time it waits for the
    /// user's answers or for programs (those have [`Self::program_timeout`]).
    pub time_limit: Duration,
    /// The longest `run` and `run_shell` wait for a program unless the script
    /// gives its own `timeout`.
    pub program_timeout: Duration,
    /// The most a script may give as a program's `timeout`.
    pub max_program_timeout: Duration,
    /// Bytes kept of each output stream of a program.
    pub output_limit: usize,
    /// Ask before each program the script starts (the command's "Ask before
    /// running").
    pub confirm_programs: bool,
    /// Where programs start.
    pub working_folder: WorkingFolder,
    /// The folder for [`WorkingFolder::Path`].
    pub folder: String,
    /// The user's shell, for `run_shell`.
    pub shell: String,
    pub formatter: Arc<dyn TimeFormatter>,
}

impl std::fmt::Debug for RunOptions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RunOptions")
            .field("limits", &self.limits)
            .field("time_limit", &self.time_limit)
            .field("program_timeout", &self.program_timeout)
            .field("confirm_programs", &self.confirm_programs)
            .field("working_folder", &self.working_folder)
            .finish_non_exhaustive()
    }
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            limits: ScriptLimits::user_command(),
            time_limit: Duration::from_secs(60),
            program_timeout: Duration::from_mins(10),
            max_program_timeout: Duration::from_hours(24),
            output_limit: OUTPUT_LIMIT,
            confirm_programs: false,
            working_folder: WorkingFolder::ActivePanel,
            folder: String::new(),
            shell: if cfg!(windows) {
                "cmd.exe".to_owned()
            } else {
                "/bin/sh".to_owned()
            },
            formatter: Arc::new(Utc),
        }
    }
}

/// The time a script has run, without the time it waited.
#[derive(Debug)]
struct Clock {
    started: Instant,
    waited: Mutex<Duration>,
}

impl Clock {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            waited: Mutex::new(Duration::ZERO),
        }
    }

    fn running(&self) -> Duration {
        let waited = self.waited.lock().map_or(Duration::ZERO, |waited| *waited);
        self.started.elapsed().saturating_sub(waited)
    }

    /// Runs `wait` without counting its time.
    fn waiting<T>(&self, wait: impl FnOnce() -> T) -> T {
        let start = Instant::now();
        let result = wait();
        if let Ok(mut waited) = self.waited.lock() {
            *waited += start.elapsed();
        }
        result
    }
}

/// What the functions of one run share.
pub(crate) struct RunState {
    pub(crate) context: ScriptContext,
    pub(crate) host: Arc<dyn ScriptHost>,
    pub(crate) cancel: CancelToken,
    pub(crate) options: RunOptions,
    clock: Clock,
    /// The user answered [`Answer::YesForRun`]. Lives only as long as the run.
    pub(crate) programs_allowed: AtomicBool,
}

impl RunState {
    pub(crate) fn waiting<T>(&self, wait: impl FnOnce() -> T) -> T {
        self.clock.waiting(wait)
    }

    /// The folder programs start in.
    pub(crate) fn working_directory(&self) -> Result<PathBuf, String> {
        let location = match self.options.working_folder {
            WorkingFolder::ActivePanel => self.context.active.folder.as_ref(),
            WorkingFolder::OtherPanel => self.context.other.folder.as_ref(),
            WorkingFolder::Path => return Ok(PathBuf::from(&self.options.folder)),
        };
        match location {
            Some(Location::Local(path)) => Ok(path.clone()),
            Some(other) => Err(crate::user_program::not_local(other).to_string()),
            None => Err(crate::i18n::gettext(
                "There is no folder to run the program in",
            )),
        }
    }
}

/// A user command script, checked.
#[derive(Clone, Debug)]
pub struct UserScript {
    source: String,
}

/// The names [`functions::register`] registers (functions and getters), for the
/// registry test.
#[cfg(test)]
pub(crate) fn registered_names() -> Vec<&'static str> {
    let mut engine = rhai::Engine::new_raw();
    functions::register(&mut engine, &Arc::new(dummy_state()))
}

fn dummy_state() -> RunState {
    struct Nobody;
    impl ScriptHost for Nobody {
        fn effect(&self, _: ScriptEffect) {}
        fn ask(&self, _: Question, _: &CancelToken) -> Option<Answer> {
            None
        }
    }
    RunState {
        context: ScriptContext::default(),
        host: Arc::new(Nobody),
        cancel: CancelToken::default(),
        options: RunOptions::default(),
        clock: Clock::new(),
        programs_allowed: AtomicBool::new(false),
    }
}

/// The engine of one run: the sandboxed base, the limits, the user command
/// functions bound to `state`, and the check for Cancel and the time limit.
fn engine(state: &Arc<RunState>) -> rhai::Engine {
    let mut engine = base_engine(state.options.limits, &state.options.formatter, None);
    let _ = functions::register(&mut engine, state);
    let progress = Arc::clone(state);
    engine.on_progress(move |_| {
        if progress.cancel.is_cancelled() {
            Some(Dynamic::from("cancel"))
        } else if progress.clock.running() > progress.options.time_limit {
            Some(Dynamic::from(TERMINATED_BY_TIME))
        } else {
            None
        }
    });
    engine
}

/// A scope declaring the variables (for compiling with strict variables).
fn compile_scope() -> Scope<'static> {
    let mut scope = Scope::new();
    for name in VARIABLES {
        scope.push_dynamic(*name, Dynamic::UNIT);
    }
    scope
}

fn entry_value(entry: Option<&Arc<Entry>>) -> Dynamic {
    entry.map_or(Dynamic::UNIT, |entry| {
        Dynamic::from(ScriptEntry(Arc::clone(entry)))
    })
}

fn entries_value(entries: &[Arc<Entry>]) -> Dynamic {
    Dynamic::from_array(
        entries
            .iter()
            .map(|entry| Dynamic::from(ScriptEntry(Arc::clone(entry))))
            .collect(),
    )
}

fn folder_value(folder: Option<&Location>) -> Dynamic {
    folder.map_or(Dynamic::UNIT, |folder| {
        Dynamic::from(rhai::ImmutableString::from(folder.to_string()))
    })
}

fn bind(scope: &mut Scope<'_>, context: &ScriptContext) {
    let active = &context.active;
    let other = &context.other;
    let side = match context.active_side {
        Side::Left => "left",
        Side::Right => "right",
    };
    let values = [
        entry_value(active.cursor.as_ref()),
        entries_value(&active.marked),
        entries_value(&active.selection()),
        entries_value(&active.files),
        folder_value(active.folder.as_ref()),
        entry_value(other.cursor.as_ref()),
        entries_value(&other.marked),
        entries_value(&other.files),
        folder_value(other.folder.as_ref()),
        Dynamic::from(rhai::ImmutableString::from(side)),
    ];
    for (name, value) in VARIABLES.iter().zip(values) {
        scope.push_constant_dynamic(*name, value);
    }
}

impl UserScript {
    /// Checks the syntax of `source` (with every function and variable known).
    ///
    /// # Errors
    /// The first syntax error, with its position.
    pub fn compile(source: &str) -> Result<Self, ScriptError> {
        let state = Arc::new(dummy_state());
        engine(&state)
            .compile_with_scope(&compile_scope(), source)
            .map_err(|error| ScriptError::from_parse(&error, SourcePosition::new(1, 1)))?;
        Ok(Self {
            source: source.to_owned(),
        })
    }

    #[must_use]
    pub fn source(&self) -> &str {
        &self.source
    }

    /// Runs the script for `context` until it ends, fails, is cancelled through
    /// `cancel` or runs out of time. Blocks: call it on a worker thread.
    ///
    /// # Errors
    /// The error that stopped the script, with its position;
    /// [`ScriptError::Cancelled`] after Cancel or a declined question.
    pub fn run(
        &self,
        context: ScriptContext,
        host: Arc<dyn ScriptHost>,
        options: RunOptions,
        cancel: CancelToken,
    ) -> Result<(), ScriptError> {
        let state = Arc::new(RunState {
            context,
            host,
            cancel,
            options,
            clock: Clock::new(),
            programs_allowed: AtomicBool::new(false),
        });
        let engine = engine(&state);
        let origin = SourcePosition::new(1, 1);
        let ast = engine
            .compile_with_scope(&compile_scope(), &self.source)
            .map_err(|error| ScriptError::from_parse(&error, origin))?;
        let mut scope = Scope::new();
        bind(&mut scope, &state.context);
        match engine.run_ast_with_scope(&mut scope, &ast) {
            Ok(()) => Ok(()),
            // `exit()` ends the script early; that is not an error.
            Err(error) if matches!(*error, rhai::EvalAltResult::Exit(..)) => Ok(()),
            Err(error) => Err(ScriptError::from_eval(*error, origin)),
        }
    }
}

/// Whether `name` is a function of user command scripts.
#[must_use]
pub fn is_user_function(name: &str) -> bool {
    registry::USER_FUNCTIONS
        .iter()
        .any(|function| function.name == name)
}

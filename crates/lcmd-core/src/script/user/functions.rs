//! The functions of user command scripts and the properties of entries there.
//!
//! Registered on the engine of one run only ([`super::engine`]); each closure
//! holds the [`RunState`] of that run. Effects go to the host, questions wait for
//! it, programs run through [`super::process`]. Nothing here reads or writes
//! files.

use std::ffi::OsString;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rhai::{Array, Dynamic, Engine, EvalAltResult, ImmutableString, Map, NativeCallContext};

use super::process::{self, ProgramError, ProgramSpec};
use super::{Answer, MarkChange, Question, RunState, ScriptEffect};
use crate::i18n::{Fill, gettext};
use crate::script::api::{ScriptEntry, display, property_dynamic};
use crate::shells::ShellFlavor;
use crate::{Entry, Location, Side};

/// The most effects one run may queue: a script in a loop cannot flood the window.
pub(crate) const MAX_EFFECTS: usize = 10_000;
/// Characters of a message, prompt or option shown to the user.
const MAX_SHOWN: usize = 2_000;
/// Options of `choose`.
const MAX_OPTIONS: usize = 1_000;

type Outcome<T> = Result<T, Box<EvalAltResult>>;

#[allow(clippy::unnecessary_box_returns)] // Rhai's error type is always boxed.
fn fail(context: &NativeCallContext, message: impl Into<String>) -> Box<EvalAltResult> {
    EvalAltResult::ErrorRuntime(
        Dynamic::from(ImmutableString::from(message.into())),
        context.call_position(),
    )
    .into()
}

#[allow(clippy::unnecessary_box_returns)] // Rhai's error type is always boxed.
fn cancelled(context: &NativeCallContext) -> Box<EvalAltResult> {
    EvalAltResult::ErrorTerminated(Dynamic::from("cancel"), context.call_position()).into()
}

/// `text` cut to [`MAX_SHOWN`] characters.
fn shown(text: &str) -> String {
    match text.char_indices().nth(MAX_SHOWN) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_owned(),
    }
}

/// One file argument: an entry, or a name or path.
enum Item {
    Entry(Arc<Entry>),
    Text(String),
}

fn items(context: &NativeCallContext, value: Dynamic) -> Outcome<Vec<Item>> {
    let bad = || {
        fail(
            context,
            gettext("Expected files: an entry, a name, or an array of them"),
        )
    };
    let one = |value: Dynamic| -> Outcome<Item> {
        if let Some(entry) = value.read_lock::<ScriptEntry>() {
            return Ok(Item::Entry(Arc::clone(&entry.0)));
        }
        if let Some(text) = value.read_lock::<ImmutableString>() {
            return Ok(Item::Text(text.to_string()));
        }
        Err(bad())
    };
    if value.is_unit() {
        return Ok(Vec::new());
    }
    if value.is_array() {
        let array = value.into_array().map_err(|_| bad())?;
        return array.into_iter().map(one).collect();
    }
    one(value).map(|item| vec![item])
}

/// The panel named by `text`.
fn side_of(context: &NativeCallContext, state: &RunState, text: &str) -> Outcome<Side> {
    let active = state.context.active_side;
    match text.trim() {
        "active" => Ok(active),
        "other" => Ok(active.other()),
        "left" => Ok(Side::Left),
        "right" => Ok(Side::Right),
        _ => Err(fail(
            context,
            // Translators: {name} is what the script gave; the quoted words are
            // code and stay in English.
            gettext("Unknown panel “{name}”: use \"left\", \"right\", \"active\" or \"other\"")
                .fill(&[("name", &text)]),
        )),
    }
}

/// The location `text` names: a panel's folder as the script got it, an
/// absolute path or a URI, or a path relative to the active panel's folder.
fn location_of(context: &NativeCallContext, state: &RunState, text: &str) -> Outcome<Location> {
    for panel in [&state.context.active, &state.context.other] {
        if let Some(folder) = &panel.folder
            && folder.to_string() == text
        {
            return Ok(folder.clone());
        }
    }
    if let Some(location) = crate::places::to_location(text) {
        return Ok(location);
    }
    match &state.context.active.folder {
        Some(Location::Local(base)) if !text.trim().is_empty() => {
            Ok(Location::Local(base.join(text)))
        }
        _ => Err(fail(
            context,
            // Translators: {path} is what the script gave.
            gettext("“{path}” is not a folder lcmd can show").fill(&[("path", &text)]),
        )),
    }
}

/// Where the panel's own files are: `entry` if it is shown in `side`.
fn shown_in(state: &RunState, side: Side, entry: &Entry) -> Option<Arc<Entry>> {
    state
        .context
        .panel(side)
        .files
        .iter()
        .find(|candidate| candidate.location == entry.location && candidate.name == entry.name)
        .map(Arc::clone)
}

struct Functions {
    state: Arc<RunState>,
    effects: Arc<AtomicUsize>,
}

impl Functions {
    fn effect(&self, context: &NativeCallContext, effect: ScriptEffect) -> Outcome<()> {
        if self.state.cancel.is_cancelled() {
            return Err(cancelled(context));
        }
        if self.effects.fetch_add(1, Ordering::Relaxed) >= MAX_EFFECTS {
            return Err(fail(
                context,
                // Translators: {count} is a number.
                gettext("The script asked for more than {count} actions")
                    .fill(&[("count", &MAX_EFFECTS)]),
            ));
        }
        self.state.host.effect(effect);
        Ok(())
    }

    fn ask(&self, context: &NativeCallContext, question: Question) -> Outcome<Option<Answer>> {
        if self.state.cancel.is_cancelled() {
            return Err(cancelled(context));
        }
        let answer = self
            .state
            .waiting(|| self.state.host.ask(question, &self.state.cancel));
        if self.state.cancel.is_cancelled() {
            return Err(cancelled(context));
        }
        Ok(answer)
    }

    fn mark(&self, context: &NativeCallContext, files: Dynamic, change: MarkChange) -> Outcome<()> {
        let names = items(context, files)?
            .into_iter()
            .map(|item| match item {
                Item::Entry(entry) => entry.name.clone(),
                Item::Text(text) => OsString::from(text),
            })
            .collect();
        self.effect(
            context,
            ScriptEffect::Mark {
                side: self.state.context.active_side,
                names,
                change,
            },
        )
    }

    fn transfer(
        &self,
        context: &NativeCallContext,
        files: Dynamic,
        folder: &str,
        moving: bool,
    ) -> Outcome<()> {
        let destination = location_of(context, &self.state, folder)?;
        let mut sources = Vec::new();
        for item in items(context, files)? {
            sources.push(match item {
                Item::Entry(entry) => entry.location.clone(),
                Item::Text(text) => location_of(context, &self.state, &text)?,
            });
        }
        if sources.is_empty() {
            return Ok(());
        }
        let active = self.state.context.active_side;
        let side = [active, active.other()]
            .into_iter()
            .find(|side| self.state.context.panel(*side).folder.as_ref() == Some(&destination));
        self.effect(
            context,
            ScriptEffect::Transfer {
                side,
                sources,
                destination,
                moving,
            },
        )
    }

    fn delete(&self, context: &NativeCallContext, files: Dynamic, permanent: bool) -> Outcome<()> {
        let active = self.state.context.active_side;
        let mut found: Vec<(Side, Arc<Entry>)> = Vec::new();
        for item in items(context, files)? {
            let hit = match &item {
                Item::Entry(entry) => [active, active.other()]
                    .into_iter()
                    .find_map(|side| shown_in(&self.state, side, entry).map(|e| (side, e))),
                Item::Text(text) => [active, active.other()].into_iter().find_map(|side| {
                    self.state
                        .context
                        .panel(side)
                        .files
                        .iter()
                        .find(|entry| {
                            (side == active && entry.name.as_os_str() == text.as_str())
                                || entry.location.to_string() == *text
                        })
                        .map(|entry| (side, Arc::clone(entry)))
                }),
            };
            let Some(hit) = hit else {
                let name = match &item {
                    Item::Entry(entry) => entry.name.to_string_lossy().into_owned(),
                    Item::Text(text) => text.clone(),
                };
                return Err(fail(
                    context,
                    // Translators: {name} is a file name.
                    gettext(
                        "{name} is not shown in a panel; only files shown there can be deleted",
                    )
                    .fill(&[("name", &name)]),
                ));
            };
            found.push(hit);
        }
        let Some(side) = found.first().map(|(side, _)| *side) else {
            return Ok(());
        };
        if found.iter().any(|(other, _)| *other != side) {
            return Err(fail(
                context,
                gettext("The files to delete must all be in the same panel"),
            ));
        }
        self.effect(
            context,
            ScriptEffect::Delete {
                side,
                entries: found.into_iter().map(|(_, entry)| entry).collect(),
                permanent,
            },
        )
    }

    /// The arguments of a program: strings and numbers as text, entries as their
    /// exact local path.
    fn arguments(&self, context: &NativeCallContext, values: Array) -> Outcome<Vec<OsString>> {
        values
            .into_iter()
            .map(|value| self.argument(context, &value))
            .collect()
    }

    fn argument(&self, context: &NativeCallContext, value: &Dynamic) -> Outcome<OsString> {
        if let Some(entry) = value.read_lock::<ScriptEntry>() {
            return match &entry.0.location {
                Location::Local(path) => Ok(path.clone().into_os_string()),
                other => Err(fail(
                    context,
                    crate::user_program::not_local(other).to_string(),
                )),
            };
        }
        if value.is_array() || value.is_map() {
            return Err(fail(
                context,
                gettext("A program argument must be a string, a number or an entry"),
            ));
        }
        Ok(OsString::from(display(
            value,
            &*self.state.options.formatter,
        )))
    }

    /// Asks before a program starts when the command says so, unless the user
    /// allowed the programs of this run.
    fn confirm_program(&self, context: &NativeCallContext, line: &str) -> Outcome<()> {
        let allowed = &self.state.programs_allowed;
        if !self.state.options.confirm_programs || allowed.load(Ordering::Relaxed) {
            return Ok(());
        }
        let question = Question::RunProgram { line: shown(line) };
        match self.ask(context, question)? {
            Some(Answer::Yes) => Ok(()),
            Some(Answer::YesForRun) => {
                allowed.store(true, Ordering::Relaxed);
                Ok(())
            }
            _ => Err(cancelled(context)),
        }
    }

    fn spec(
        &self,
        context: &NativeCallContext,
        program: &Dynamic,
        arguments: Array,
        shell: bool,
    ) -> Outcome<(ProgramSpec, String)> {
        let program = self.argument(context, program)?;
        if program.is_empty() {
            return Err(fail(context, gettext("Enter the program to run")));
        }
        let args = self.arguments(context, arguments)?;
        let directory = self
            .state
            .working_directory()
            .map_err(|message| fail(context, message))?;
        let line = display_line(&program, &args);
        if !shell {
            return Ok((
                ProgramSpec {
                    program,
                    args,
                    raw_tail: None,
                    directory,
                },
                line,
            ));
        }
        let shell = self.state.options.shell.clone();
        let quote = |error: &crate::shells::QuoteError| {
            fail(context, crate::user_program::quote_error(error).to_string())
        };
        let program_text = program.to_string_lossy();
        let flavor = ShellFlavor::detect(&shell);
        let shell_line = crate::shells::command_line(flavor, &program_text, &args)
            .map_err(|error| quote(&error))?;
        // PowerShell writes its progress records as CLIXML into a captured
        // stderr; the script is to get what the program wrote there.
        let mut started = OsString::new();
        if flavor == ShellFlavor::PowerShell {
            started.push("$ProgressPreference = 'SilentlyContinue'; ");
        }
        started.push(&shell_line);
        let command =
            crate::shells::shell_command(&shell, &started).map_err(|error| quote(&error))?;
        let line = shell_line.to_string_lossy().into_owned();
        Ok((
            ProgramSpec {
                program: command.program,
                args: command.args,
                raw_tail: command.raw_tail,
                directory,
            },
            line,
        ))
    }

    fn start(
        &self,
        context: &NativeCallContext,
        program: &Dynamic,
        arguments: Array,
    ) -> Outcome<()> {
        let (spec, line) = self.spec(context, program, arguments, false)?;
        self.confirm_program(context, &line)?;
        process::start(&spec).map_err(|error| fail(context, error.message(&spec)))
    }

    fn run(
        &self,
        context: &NativeCallContext,
        program: &Dynamic,
        arguments: Array,
        options: &Map,
        shell: bool,
    ) -> Outcome<Map> {
        let mut input = None;
        let mut timeout = self.state.options.program_timeout;
        for (key, value) in options {
            match key.as_str() {
                "input" => {
                    input = Some(display(value, &*self.state.options.formatter).into_bytes());
                }
                "timeout" => {
                    let seconds = value.as_int().map_err(|_| {
                        fail(context, gettext("The timeout is a number of seconds"))
                    })?;
                    let seconds = u64::try_from(seconds.max(1)).unwrap_or(1);
                    timeout =
                        Duration::from_secs(seconds).min(self.state.options.max_program_timeout);
                }
                other => {
                    return Err(fail(
                        context,
                        // Translators: {name} is a key the script wrote; "input" and
                        // "timeout" are code and stay in English.
                        gettext("Unknown option “{name}”: use input or timeout")
                            .fill(&[("name", &other)]),
                    ));
                }
            }
        }
        let (spec, line) = self.spec(context, program, arguments, shell)?;
        self.confirm_program(context, &line)?;
        let limit = self.state.options.output_limit;
        let result = self
            .state
            .waiting(|| process::run(&spec, input, timeout, limit, &self.state.cancel));
        let output = match result {
            Ok(output) => output,
            Err(ProgramError::Cancelled) => return Err(cancelled(context)),
            Err(error) => return Err(fail(context, error.message(&spec))),
        };
        let mut map = Map::new();
        map.insert(
            "code".into(),
            output
                .code
                .map_or(Dynamic::UNIT, |code| Dynamic::from_int(i64::from(code))),
        );
        map.insert(
            "stdout".into(),
            Dynamic::from(ImmutableString::from(
                String::from_utf8_lossy(&output.stdout).into_owned(),
            )),
        );
        map.insert(
            "stderr".into(),
            Dynamic::from(ImmutableString::from(
                String::from_utf8_lossy(&output.stderr).into_owned(),
            )),
        );
        map.insert("truncated".into(), Dynamic::from_bool(output.truncated));
        map.insert("timed_out".into(), Dynamic::from_bool(output.timed_out));
        map.insert(
            "ok".into(),
            Dynamic::from_bool(output.code == Some(0) && !output.timed_out),
        );
        Ok(map)
    }
}

/// The program and arguments as the user reads them (for the confirmation).
fn display_line(program: &OsString, args: &[OsString]) -> String {
    let quote = |word: &OsString| {
        let text = word.to_string_lossy();
        if text.is_empty() || text.contains(char::is_whitespace) || text.contains(['"', '\'']) {
            format!("\"{}\"", text.replace('"', "\\\""))
        } else {
            text.into_owned()
        }
    };
    let mut line = quote(program);
    for arg in args {
        line.push(' ');
        line.push_str(&quote(arg));
    }
    line
}

/// Registers native functions on an engine and records their names.
struct Registrar<'a> {
    engine: &'a mut Engine,
    names: Vec<&'static str>,
}

macro_rules! register_fn {
    ($api:expr, $name:expr, $func:expr $(,)?) => {{
        $api.names.push($name);
        $api.engine.register_fn($name, $func);
    }};
}

/// Registers the entry properties and the functions on `engine` for one run;
/// returns their names (a test compares them with the registry).
#[allow(clippy::too_many_lines)]
pub(crate) fn register(engine: &mut Engine, state: &Arc<RunState>) -> Vec<&'static str> {
    let mut api = Registrar {
        engine,
        names: Vec::new(),
    };

    // Entry properties.
    for key in [
        "name", "ext", "size", "modified", "created", "accessed", "kind", "hidden",
    ] {
        api.names.push(key);
        api.engine
            .register_get(key, move |entry: &mut ScriptEntry| {
                property_dynamic(entry.0.property(key))
            });
    }
    api.names.push("is_dir");
    api.engine
        .register_get("is_dir", |entry: &mut ScriptEntry| entry.0.is_dir_like());
    api.names.push("is_link");
    api.engine
        .register_get("is_link", |entry: &mut ScriptEntry| entry.0.is_link());
    api.names.push("path");
    api.engine
        .register_get("path", |entry: &mut ScriptEntry| match &entry.0.location {
            Location::Local(path) => path.to_string_lossy().into_owned(),
            other => other.to_string(),
        });

    let functions = Arc::new(Functions {
        state: Arc::clone(state),
        effects: Arc::new(AtomicUsize::new(0)),
    });
    let f = || Arc::clone(&functions);

    // Panels.
    let this = f();
    register_fn!(
        api,
        "navigate",
        move |context: NativeCallContext, folder: &str| {
            let location = location_of(&context, &this.state, folder)?;
            let side = this.state.context.active_side;
            this.effect(&context, ScriptEffect::Navigate { side, location })
        }
    );
    let this = f();
    register_fn!(
        api,
        "navigate",
        move |context: NativeCallContext, panel: &str, folder: &str| {
            let side = side_of(&context, &this.state, panel)?;
            let location = location_of(&context, &this.state, folder)?;
            this.effect(&context, ScriptEffect::Navigate { side, location })
        }
    );
    let this = f();
    register_fn!(
        api,
        "open_tab",
        move |context: NativeCallContext, folder: &str| {
            let location = location_of(&context, &this.state, folder)?;
            let side = this.state.context.active_side;
            this.effect(&context, ScriptEffect::OpenTab { side, location })
        }
    );
    let this = f();
    register_fn!(
        api,
        "open_tab",
        move |context: NativeCallContext, panel: &str, folder: &str| {
            let side = side_of(&context, &this.state, panel)?;
            let location = location_of(&context, &this.state, folder)?;
            this.effect(&context, ScriptEffect::OpenTab { side, location })
        }
    );
    for (name, change) in [
        ("mark", MarkChange::Add),
        ("unmark", MarkChange::Remove),
        ("set_marks", MarkChange::Replace),
    ] {
        let this = f();
        register_fn!(
            api,
            name,
            move |context: NativeCallContext, files: Dynamic| {
                this.mark(&context, files, change)
            }
        );
    }
    let this = f();
    register_fn!(api, "clear_marks", move |context: NativeCallContext| {
        this.mark(&context, Dynamic::UNIT, MarkChange::Replace)
    });
    let this = f();
    register_fn!(api, "refresh", move |context: NativeCallContext| {
        this.effect(&context, ScriptEffect::Refresh)
    });

    // Text to the user and back.
    let this = f();
    register_fn!(
        api,
        "set_clipboard",
        move |context: NativeCallContext, text: Dynamic| {
            let text = display(&text, &*this.state.options.formatter);
            this.effect(&context, ScriptEffect::Clipboard(text))
        }
    );
    let this = f();
    register_fn!(
        api,
        "message",
        move |context: NativeCallContext, text: Dynamic| {
            let text = shown(&display(&text, &*this.state.options.formatter));
            this.effect(&context, ScriptEffect::Message(text))
        }
    );
    for with_default in [false, true] {
        let this = f();
        let ask =
            move |context: NativeCallContext, prompt: &str, default: &str| -> Outcome<Dynamic> {
                let question = Question::Text {
                    prompt: shown(prompt),
                    default: default.to_owned(),
                };
                Ok(match this.ask(&context, question)? {
                    Some(Answer::Text(text)) => Dynamic::from(ImmutableString::from(text)),
                    _ => Dynamic::UNIT,
                })
            };
        if with_default {
            register_fn!(api, "ask", ask);
        } else {
            register_fn!(
                api,
                "ask",
                move |context: NativeCallContext, prompt: &str| { ask(context, prompt, "") }
            );
        }
    }
    let this = f();
    register_fn!(api, "choose", move |context: NativeCallContext,
                                      prompt: &str,
                                      options: Array|
          -> Outcome<Dynamic> {
        if options.is_empty() || options.len() > MAX_OPTIONS {
            return Err(fail(
                &context,
                // Translators: {count} is a number.
                gettext("choose needs between 1 and {count} options")
                    .fill(&[("count", &MAX_OPTIONS)]),
            ));
        }
        let options: Vec<String> = options
            .iter()
            .map(|option| shown(&display(option, &*this.state.options.formatter)))
            .collect();
        let question = Question::Choice {
            prompt: shown(prompt),
            options: options.clone(),
        };
        Ok(match this.ask(&context, question)? {
            Some(Answer::Choice(index)) => options.get(index).map_or(Dynamic::UNIT, |text| {
                Dynamic::from(ImmutableString::from(text.as_str()))
            }),
            _ => Dynamic::UNIT,
        })
    });
    let this = f();
    register_fn!(
        api,
        "confirm",
        move |context: NativeCallContext, question: &str| {
            let question = Question::YesNo {
                question: shown(question),
            };
            Ok::<_, Box<EvalAltResult>>(matches!(this.ask(&context, question)?, Some(Answer::Yes)))
        }
    );

    // Jobs and commands.
    for (name, moving) in [("copy_files", false), ("move_files", true)] {
        let this = f();
        register_fn!(
            api,
            name,
            move |context: NativeCallContext, files: Dynamic, folder: &str| {
                this.transfer(&context, files, folder, moving)
            }
        );
    }
    for (name, permanent) in [("delete_files", false), ("delete_permanently", true)] {
        let this = f();
        register_fn!(
            api,
            name,
            move |context: NativeCallContext, files: Dynamic| {
                this.delete(&context, files, permanent)
            }
        );
    }
    let this = f();
    register_fn!(
        api,
        "run_command",
        move |context: NativeCallContext, id: &str| {
            this.effect(&context, ScriptEffect::RunCommand(id.trim().to_owned()))
        }
    );

    // Programs.
    let this = f();
    register_fn!(
        api,
        "start",
        move |context: NativeCallContext, program: Dynamic, arguments: Array| {
            this.start(&context, &program, arguments)
        }
    );
    for (name, shell) in [("run", false), ("run_shell", true)] {
        let this = f();
        register_fn!(
            api,
            name,
            move |context: NativeCallContext, program: Dynamic, arguments: Array| {
                this.run(&context, &program, arguments, &Map::new(), shell)
            }
        );
        let this = f();
        register_fn!(
            api,
            name,
            move |context: NativeCallContext, program: Dynamic, arguments: Array, options: Map| {
                this.run(&context, &program, arguments, &options, shell)
            }
        );
    }
    api.names
}

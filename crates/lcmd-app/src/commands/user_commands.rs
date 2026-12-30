//! User commands (`[[user_commands]]`): they are registered as `user.<id>`,
//! and those that run an external program run here (scripts run in
//! `user_scripts`).
//!
//! The templates, quoting and limits are `lcmd_core::UserProgram`; this
//! module reads the panels into a `ProgramContext`, asks for the values and
//! the confirmation, starts the program as the command says (background,
//! embedded terminal or external terminal) and reports the result. Nothing is
//! run through a shell unless the command asks for it, and then every value
//! is quoted.

use std::collections::BTreeMap;
use std::process::{Command, ExitStatus, Stdio};

use glib::prelude::*;
use lcmd_core::{
    ArgLimits, Config, Invocation, Msg, ProgramContext, RunMode, Side, UserCommandConfig,
    UserCommandKind, UserCommandProblem, UserProgram,
};

use super::dynamic_run;
use super::user_command_ui::{self, Finished};
use crate::i18n::{Fill, gettext};
use crate::window::LcmdWindow;
use crate::window::notice::Notice;

/// The most output kept for the output window.
const OUTPUT_LIMIT: usize = 4 * 1024 * 1024;

/// Makes the registry hold the program and script commands of `config` as `user.<id>`
/// (and no other `user.` command): adds, renames and removes them. Commands
/// with an invalid or repeated id are left out; the Preferences page tells
/// why.
pub(crate) fn sync(config: &Config) {
    let mut wanted: Vec<&UserCommandConfig> = Vec::new();
    for command in &config.user_commands {
        if matches!(
            command.kind,
            UserCommandKind::Program | UserCommandKind::Script
        ) && lcmd_core::is_dynamic_id(&command.command_id())
            && !wanted.iter().any(|known| known.id == command.id)
        {
            wanted.push(command);
        }
    }
    let wanted_ids: Vec<String> = wanted.iter().map(|command| command.command_id()).collect();
    let mut kept: Vec<String> = Vec::new();
    for known in lcmd_app::dynamic_commands::all() {
        if !known.id.starts_with("user.") {
            continue;
        }
        if wanted_ids.contains(&known.id) {
            kept.push(known.id);
        } else {
            dynamic_run::remove(&known.id);
        }
    }
    // The menu and the palette list the commands in the order they were
    // added: when what is left is not the start of the new order (a reorder,
    // a command inserted in the middle), add them all again in order.
    if !wanted_ids.starts_with(&kept) {
        for id in &kept {
            dynamic_run::remove(id);
        }
    }
    for command in wanted {
        let entry = command.dynamic_command();
        if lcmd_app::dynamic_commands::contains(&entry.id) {
            // Renaming keeps the handler; a failure cannot happen for a known id.
            let _ = dynamic_run::update(entry);
        } else {
            let id = command.id.clone();
            let _ = dynamic_run::add(entry, move |window| run_by_id(window, &id));
        }
    }
}

fn run_by_id(window: &LcmdWindow, id: &str) {
    let config = window.config_snapshot();
    match config.user_commands.iter().find(|command| command.id == id) {
        Some(command) => run(window, command),
        None => window.notify(Notice::new(
            // Translators: {id} is the id of a user command.
            gettext("The user command {id} no longer exists").fill(&[("id", &id)]),
        )),
    }
}

/// The panels as the placeholders see them.
#[must_use]
fn program_context(window: &LcmdWindow) -> ProgramContext {
    let side = window.active();
    let location_of = |entry: std::sync::Arc<lcmd_core::Entry>| entry.location.clone();
    let marked = if window.operation_marks_of(side).is_empty() {
        Vec::new()
    } else {
        window
            .operation_entries(side)
            .into_iter()
            .map(location_of)
            .collect()
    };
    ProgramContext {
        folder: window.location(side),
        other_folder: window.location(side.other()),
        cursor: window.panel(side).selected_entry().map(location_of),
        marked,
        other_cursor: window.panel(side.other()).selected_entry().map(location_of),
    }
}

/// The shell for the shell option of commands outside the embedded terminal:
/// the configured terminal shell, else the user's login shell (on Windows the
/// command interpreter).
pub(super) fn user_shell(config: &Config) -> String {
    let configured = config.terminal.shell.trim();
    // A distribution of WSL is for the terminal panel only.
    if !configured.is_empty() && lcmd_core::wsl::distribution_in(configured).is_none() {
        return configured.to_owned();
    }
    if cfg!(windows) {
        std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".to_owned())
    } else {
        std::env::var("SHELL")
            .ok()
            .filter(|shell| !shell.is_empty())
            .unwrap_or_else(|| "/bin/sh".to_owned())
    }
}

/// The shell the line of `command` is quoted for. A command for the embedded
/// terminal is typed into the shell that runs there, which on Windows is
/// PowerShell unless another one is configured: quoted for `cmd`, a name with
/// `$(…)` would be run by it.
fn command_shell(window: &LcmdWindow, command: &UserCommandConfig) -> Result<String, String> {
    #[cfg(embedded_terminal)]
    if command.run == RunMode::EmbeddedTerminal {
        return window.embedded_shell();
    }
    #[cfg(not(embedded_terminal))]
    let _ = command;
    Ok(user_shell(&window.config_snapshot()))
}

fn problem_text(problem: &UserCommandProblem) -> String {
    match problem {
        UserCommandProblem::BadId => gettext("The id may use letters, digits, “.”, “-” and “_”"),
        UserCommandProblem::DuplicateId => gettext("Another command has this id"),
        UserCommandProblem::NoProgram => gettext("Enter the program to run"),
        UserCommandProblem::NoFolder => gettext("Enter the folder to run in"),
        UserCommandProblem::Template { argument, reason } => {
            // Translators: {number} is the position of an argument, from 1; {reason} what is wrong with it.
            gettext("Argument {number}: {reason}").fill(&[("number", argument), ("reason", reason)])
        }
        UserCommandProblem::NoScript => gettext("Enter the script to run"),
        UserCommandProblem::Script(reason) => reason.clone(),
    }
}

/// The text of a problem found when a command is edited or run.
pub(crate) fn describe_problem(problem: &UserCommandProblem) -> String {
    problem_text(problem)
}

pub(super) fn failed(window: &LcmdWindow, command: &UserCommandConfig, reason: &str) {
    // Translators: {title} is the name of a user command, {reason} what went wrong.
    window.notify(
        Notice::new(
            gettext("Command {title} failed: {reason}")
                .fill(&[("title", &command.display_title()), ("reason", &reason)]),
        )
        .high(),
    );
}

/// Runs `command` for the panels as they are now.
pub(crate) fn run(window: &LcmdWindow, command: &UserCommandConfig) {
    run_as(window, command, false);
}

/// "Test run" of the command form: like [`run`], but a run that shows nothing
/// of its own says that it was made.
pub(crate) fn test_run(window: &LcmdWindow, command: &UserCommandConfig) {
    run_as(window, command, true);
}

/// Says that a test run ended well.
pub(super) fn finished(window: &LcmdWindow, command: &UserCommandConfig) {
    window.notify(Notice::new(
        // Translators: {title} is the name of a user command that was tried out.
        gettext("Command {title} finished").fill(&[("title", &command.display_title())]),
    ));
}

fn run_as(window: &LcmdWindow, command: &UserCommandConfig, test: bool) {
    if command.kind == UserCommandKind::Script {
        super::user_scripts::run(window, command, test);
        return;
    }
    let program = match UserProgram::compile(command) {
        Ok(program) => program,
        Err(problem) => {
            failed(window, command, &problem_text(&problem));
            return;
        }
    };
    let context = program_context(window);
    let prompts = program.prompts().to_vec();
    let title = command.display_title().to_owned();
    let mut command = command.clone();
    // Commands are Windows programs with Windows paths: a shell of WSL in the
    // terminal panel cannot take them, so they get a window of their own.
    if command.run == RunMode::EmbeddedTerminal && window.panel_shell_in_wsl() {
        command.run = RunMode::ExternalTerminal;
    }
    let weak = window.downgrade();
    let with_answers = move |answers: BTreeMap<String, String>| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let shell = match command_shell(&window, &command) {
            Ok(shell) => shell,
            Err(error) => {
                failed(&window, &command, &error);
                return;
            }
        };
        let invocation = match program.expand(&context, &answers, &shell, ArgLimits::system()) {
            Ok(invocation) => invocation,
            Err(error) => {
                failed(&window, &command, &error.to_string());
                return;
            }
        };
        if command.confirm {
            let line = invocation.display.clone();
            let weak = window.downgrade();
            let command = command.clone();
            let title = command.display_title().to_owned();
            user_command_ui::confirm(&window, &title, &line, move || {
                if let Some(window) = weak.upgrade() {
                    start(&window, &command, invocation, test);
                }
            });
        } else {
            start(&window, &command, invocation, test);
        }
    };
    if prompts.is_empty() {
        with_answers(BTreeMap::new());
    } else {
        user_command_ui::ask_values(window, &title, &prompts, with_answers);
    }
}

/// Starts the program the way the command says. Its folder (and the program,
/// when it is named by a path) may be on a computer that is off, where starting
/// it would hang: they are asked first, off the main thread. The embedded
/// terminal is only typed into.
fn start(window: &LcmdWindow, command: &UserCommandConfig, invocation: Invocation, test: bool) {
    let in_panel = match command.run {
        RunMode::EmbeddedTerminal => true,
        RunMode::ExternalTerminal => {
            cfg!(embedded_terminal)
                && crate::launch::run_program::no_terminal_window(
                    &window.config_snapshot().terminal,
                )
        }
        RunMode::Background => false,
    };
    if in_panel {
        start_now(window, command, invocation, test);
        return;
    }
    // Translators: {title} is the name of a user command whose program is being started.
    let title = gettext("Starting {title}…").fill(&[("title", &command.display_title())]);
    let command = command.clone();
    let directory = invocation.directory.clone();
    let program = std::path::PathBuf::from(&invocation.program);
    crate::launch::slow_lookup::after_lookup(
        window,
        None,
        &title,
        move || {
            // Only to wait for an answer: starting reports what is wrong.
            let _ = std::fs::metadata(directory);
            if program.is_absolute() {
                let _ = std::fs::metadata(program);
            }
        },
        move |window, ()| start_now(window, &command, invocation, test),
    );
}

fn start_now(window: &LcmdWindow, command: &UserCommandConfig, invocation: Invocation, test: bool) {
    let result = match command.run {
        RunMode::Background => {
            start_background(window, command, invocation, test);
            return;
        }
        RunMode::EmbeddedTerminal => start_embedded(window, command, invocation),
        // Where no window can be started (the Flatpak), the panel stands in.
        RunMode::ExternalTerminal
            if cfg!(embedded_terminal)
                && crate::launch::run_program::no_terminal_window(
                    &window.config_snapshot().terminal,
                ) =>
        {
            start_embedded(window, command, invocation)
        }
        RunMode::ExternalTerminal => start_external(window, command, invocation),
    };
    match result {
        // The terminal may be behind what the test was started from.
        Ok(()) if test => window.notify(Notice::new(
            // Translators: {title} is the name of a user command that was tried out.
            gettext("Command {title} was started in the terminal")
                .fill(&[("title", &command.display_title())]),
        )),
        Ok(()) => {}
        Err(reason) => failed(window, command, &reason),
    }
}

/// Reloads both panels (the program may have changed their folders).
pub(super) fn refresh_panels(window: &LcmdWindow) {
    let active = window.active();
    for side in [Side::Left, Side::Right] {
        window.dispatch(Msg::SwitchActiveTo(side));
        window.dispatch(Msg::Refresh);
    }
    window.dispatch(Msg::SwitchActiveTo(active));
}

/// The command ready to hand to the system.
fn process_command(invocation: &Invocation) -> Command {
    let mut command = Command::new(&invocation.program);
    command.args(&invocation.args);
    #[cfg(windows)]
    if let Some(tail) = &invocation.raw_tail {
        use std::os::windows::process::CommandExt as _;
        command.raw_arg(tail);
    }
    command.current_dir(&invocation.directory);
    lcmd_core::platform::host_env::restore_host_env(&mut command);
    command
}

fn spawn_error(
    command: &UserCommandConfig,
    invocation: &Invocation,
    error: &std::io::Error,
) -> String {
    if error.kind() == std::io::ErrorKind::NotFound {
        // Translators: {program} is the name of a program that is not installed.
        gettext("{program} was not found")
            .fill(&[("program", &invocation.program.to_string_lossy())])
    } else {
        let _ = command;
        error.to_string()
    }
}

fn status_text(status: ExitStatus) -> String {
    match status.code() {
        // Translators: {code} is the exit code of a program.
        Some(code) => gettext("Exit code {code}").fill(&[("code", &code)]),
        None => gettext("Stopped by a signal"),
    }
}

/// What a finished background program leaves.
struct Ended {
    status: ExitStatus,
    text: String,
    truncated: bool,
}

/// Reads `reader` to its end, keeping at most [`OUTPUT_LIMIT`] bytes.
fn read_bounded(mut reader: impl std::io::Read) -> (Vec<u8>, bool) {
    let mut kept = Vec::new();
    let mut truncated = false;
    let mut chunk = [0_u8; 16 * 1024];
    while let Ok(count) = reader.read(&mut chunk) {
        if count == 0 {
            break;
        }
        let room = OUTPUT_LIMIT.saturating_sub(kept.len());
        if count > room {
            truncated = true;
        }
        kept.extend_from_slice(&chunk[..count.min(room)]);
    }
    (kept, truncated)
}

/// Spawns the program of a background command. `None`: Windows asks for its
/// rights and starts it through the shell.
fn spawn_background(
    window: &LcmdWindow,
    command: &UserCommandConfig,
    invocation: &Invocation,
    process: &mut Command,
) -> std::io::Result<Option<std::process::Child>> {
    // For the command processor, which never asks for more rights.
    if invocation.raw_tail.is_some() {
        return process.spawn().map(Some);
    }
    let weak = window.downgrade();
    let command = command.clone();
    lcmd_gio::default_open::spawn_or_ask(process, move |error| {
        if let Some(window) = weak.upgrade() {
            failed(&window, &command, error.message());
        }
    })
}

fn start_background(
    window: &LcmdWindow,
    command: &UserCommandConfig,
    invocation: Invocation,
    test: bool,
) {
    let mut process = process_command(&invocation);
    crate::launch::launch_context::give_activation(
        &mut process,
        &crate::launch::launch_context::for_widget(window),
    );
    process.stdin(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        process.process_group(0);
    }
    let capture = if command.show_output {
        match std::io::pipe() {
            Ok((reader, writer)) => match writer.try_clone() {
                Ok(second) => {
                    process.stdout(second).stderr(writer);
                    Some(reader)
                }
                Err(error) => {
                    failed(window, command, &error.to_string());
                    return;
                }
            },
            Err(error) => {
                failed(window, command, &error.to_string());
                return;
            }
        }
    } else {
        process.stdout(Stdio::null()).stderr(Stdio::null());
        None
    };
    let child = spawn_background(window, command, &invocation, &mut process);
    // The writing ends live in `process`; the reader sees the end of the
    // output only when they are closed.
    drop(process);
    let mut child = match child {
        Ok(Some(child)) => child,
        // Started with administrator rights: its output and its end are out
        // of reach, so the list of files stays.
        Ok(None) => {
            let _kept = invocation.list_file.and_then(lcmd_core::ListFile::keep);
            return;
        }
        Err(error) => {
            failed(window, command, &spawn_error(command, &invocation, &error));
            return;
        }
    };
    let weak = window.downgrade();
    let command = command.clone();
    let line = invocation.display.clone();
    glib::spawn_future_local(async move {
        let ended = gio::spawn_blocking(move || {
            // The list of files lives until the program ends.
            let _keep = invocation;
            let (bytes, truncated) = capture.map_or((Vec::new(), false), read_bounded);
            child.wait().map(|status| Ended {
                status,
                text: String::from_utf8_lossy(&bytes).into_owned(),
                truncated,
            })
        })
        .await;
        let Some(window) = weak.upgrade() else {
            return;
        };
        let ended = match ended {
            Ok(Ok(ended)) => ended,
            Ok(Err(error)) => {
                failed(&window, &command, &error.to_string());
                return;
            }
            Err(_) => return,
        };
        if command.refresh_after {
            refresh_panels(&window);
        }
        let ok = ended.status.success();
        if command.show_output {
            user_command_ui::show_output(
                &window,
                &Finished {
                    title: command.display_title().to_owned(),
                    line,
                    text: ended.text,
                    truncated: ended.truncated,
                    status: status_text(ended.status),
                    ok,
                },
            );
        } else if !ok {
            failed(&window, &command, &status_text(ended.status));
        } else if test {
            finished(&window, &command);
        }
    });
}

/// `words` quoted for a shell of `flavor`, separated by spaces.
#[cfg(embedded_terminal)]
pub(crate) fn quoted_line(
    words: &[&std::ffi::OsStr],
    flavor: lcmd_core::shells::ShellFlavor,
) -> Result<String, String> {
    let quoted = words
        .iter()
        .map(|word| {
            lcmd_core::shells::quote_word(word, flavor)
                .ok()
                .and_then(|quoted| quoted.into_string().ok())
                .ok_or_else(|| gettext("The embedded terminal needs names in UTF-8"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(quoted.join(" "))
}

/// The command line for a shell that is already running: the program and
/// the arguments quoted for `flavor`, or the shell line of the command.
#[cfg(embedded_terminal)]
fn terminal_line(
    invocation: &Invocation,
    flavor: lcmd_core::shells::ShellFlavor,
) -> Result<String, String> {
    if let Some(line) = &invocation.shell_line {
        return line
            .to_str()
            .map(str::to_owned)
            .ok_or_else(|| gettext("The embedded terminal needs names in UTF-8"));
    }
    let words: Vec<_> = std::iter::once(invocation.program.as_os_str())
        .chain(invocation.args.iter().map(std::ffi::OsString::as_os_str))
        .collect();
    let mut line = quoted_line(&words, flavor)?;
    // PowerShell runs a quoted word only with the call operator; the words are
    // written for the legacy way of passing arguments (see
    // `lcmd_core::shells::command_line`).
    if flavor.is_powershell() {
        line = format!("& {{ $PSNativeCommandArgumentPassing = 'Legacy'; & {line} }}");
    }
    Ok(line)
}

#[cfg(embedded_terminal)]
fn start_embedded(
    window: &LcmdWindow,
    command: &UserCommandConfig,
    invocation: Invocation,
) -> Result<(), String> {
    let flavor = lcmd_core::shells::ShellFlavor::detect(&window.embedded_shell()?);
    let line = terminal_line(&invocation, flavor)?;
    let directory = invocation
        .directory
        .to_str()
        .ok_or_else(|| gettext("The embedded terminal needs names in UTF-8"))?
        .to_owned();
    let list = invocation.list_file.and_then(lcmd_core::ListFile::keep);
    let cleanup = list
        .as_ref()
        .and_then(|path| path.to_str().map(str::to_owned));
    let input = lcmd_core::shells::terminal_input(flavor, &directory, &line, cleanup.as_deref())
        .map_err(|_| gettext("The embedded terminal cannot take this name safely"))?;
    let refresh = command.refresh_after;
    let weak = window.downgrade();
    window.run_in_terminal_panel(&input, move |_status| {
        if refresh && let Some(window) = weak.upgrade() {
            refresh_panels(&window);
        }
    })
}

/// Without an embedded terminal the command runs in an external one.
#[cfg(not(embedded_terminal))]
fn start_embedded(
    window: &LcmdWindow,
    command: &UserCommandConfig,
    invocation: Invocation,
) -> Result<(), String> {
    start_external(window, command, invocation)
}

fn start_external(
    window: &LcmdWindow,
    _command: &UserCommandConfig,
    invocation: Invocation,
) -> Result<(), String> {
    let terminal = window.config_snapshot().terminal;
    #[cfg(not(embedded_terminal))]
    if crate::launch::run_program::no_terminal_window(&terminal) {
        return Err(crate::launch::run_program::no_terminal_window_reason());
    }
    let mut argv = Vec::new();
    // The window stays open until Enter; on Unix the wrapper also deletes the
    // list of files afterwards.
    let message = gettext("Press Enter to close this window.");
    let list = invocation.list_file.and_then(lcmd_core::ListFile::keep);
    let mut program = std::iter::once(invocation.program.clone())
        .chain(invocation.args.iter().cloned())
        .collect::<Vec<_>>();
    if let Some(tail) = &invocation.raw_tail {
        program.push(tail.clone());
    }
    if cfg!(windows) {
        argv.push("cmd.exe".into());
        argv.push("/K".into());
        argv.extend(program);
    } else {
        argv.extend([
            "sh".into(),
            "-c".into(),
            r#"m=$1; l=$2; shift 2; "$@"; s=$?; [ -z "$l" ] || rm -f -- "$l"; printf '\n%s ' "$m"; IFS= read -r _; exit "$s""#.into(),
            "lcmd-user-command".into(),
            message.into(),
            list.map_or_else(std::ffi::OsString::new, Into::into),
        ]);
        argv.extend(program);
    }
    lcmd_app::external_terminal::run(&invocation.directory, &argv, &terminal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_is_kept_up_to_the_limit_and_the_rest_is_read_and_dropped() {
        let small = vec![b'a'; 1000];
        assert_eq!(read_bounded(&small[..]), (small.clone(), false));
        let big = vec![b'b'; OUTPUT_LIMIT + 12_345];
        let (kept, truncated) = read_bounded(&big[..]);
        assert_eq!(kept.len(), OUTPUT_LIMIT);
        assert!(truncated);
        assert_eq!(read_bounded(&b""[..]), (Vec::new(), false));
    }

    #[cfg(unix)]
    #[test]
    fn exit_codes_and_missing_programs_are_named() {
        use std::os::unix::process::ExitStatusExt as _;
        assert_eq!(status_text(ExitStatus::from_raw(3 << 8)), "Exit code 3");
        assert_eq!(status_text(ExitStatus::from_raw(9)), "Stopped by a signal");
        let missing = std::process::Command::new("lcmd-no-such-program")
            .spawn()
            .unwrap_err();
        let invocation = Invocation {
            program: "lcmd-no-such-program".into(),
            args: Vec::new(),
            raw_tail: None,
            directory: std::path::PathBuf::from("/"),
            list_file: None,
            shell_line: None,
            display: String::new(),
        };
        assert_eq!(
            spawn_error(&UserCommandConfig::default(), &invocation, &missing),
            "lcmd-no-such-program was not found"
        );
    }
}

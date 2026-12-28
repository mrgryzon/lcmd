//! Enter on a file: what the launch rules (`[programs]` in `desktop.toml`)
//! say instead of opening it as a document. They run programs, or open a file
//! with the application of an "Open with" rule ([`super::open_rule`]).
//!
//! Only files of a plain local folder run: never archive members, remote or
//! cloud files, nor rows of a virtual result view (there Enter behaves as for
//! any file). Programs run in a new external terminal window or as an
//! independent process; only where no such window can be started (the Flatpak)
//! does "in a terminal window" mean the terminal panel. The command
//! lines come from [`lcmd_core::launch`] and never put a file name into a
//! shell string.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use glib::prelude::*;
use lcmd_core::launch::{self, LaunchAction, ProgramKind, RunCommand, Verdict};
use lcmd_core::platform::shell_open::needs_elevation;
use lcmd_core::{BasicPlatform, Entry, EntryKind, LaunchRule, Location, PlatformServices};
use libadwaita::prelude::*;

use crate::i18n::{Fill, gettext};
use crate::window::LcmdWindow;

/// What Enter does with a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    /// No rule says otherwise: open as a document.
    Document,
    /// A program on a file system that cannot run programs.
    NoExec,
    /// Open it with the application of this rule.
    OpenWith(LaunchRule),
    /// A program: do `action`.
    Run {
        path: PathBuf,
        kind: ProgramKind,
        action: LaunchAction,
    },
}

/// Decides what Enter does with `entry` shown in a folder at `folder`.
pub(crate) fn decide(config: &lcmd_core::Config, folder: &Location, entry: &Entry) -> Decision {
    // Cloud objects open in lcmd's viewer: no application can open them.
    let cloud = matches!(&entry.location, Location::Remote { uri } if lcmd_core::network::is_cloud_uri(uri));
    if cloud || !matches!(entry.kind, EntryKind::File | EntryKind::Symlink { .. }) {
        return Decision::Document;
    }
    // Only local files are programs.
    let path = match &entry.location {
        Location::Local(path) => Some(std::path::absolute(path).unwrap_or_else(|_| path.clone())),
        _ => None,
    };
    let program = path.as_deref().and_then(launch::detect);
    let may_run = config.programs.run_on_enter && matches!(folder, Location::Local(_));
    let name = entry.name.to_string_lossy();
    match launch::decide(&config.programs.rules, &name, program, may_run) {
        Verdict::Document => Decision::Document,
        Verdict::NoExec => Decision::NoExec,
        Verdict::OpenWith(rule) => Decision::OpenWith(rule.clone()),
        Verdict::Run(action, kind) => path.map_or(Decision::Document, |path| Decision::Run {
            path,
            kind,
            action,
        }),
    }
}

/// The notice while a file that is being opened is looked at.
pub(crate) fn opening_title(entry: &Entry) -> String {
    // Translators: {name} is a file name.
    gettext("Opening {name}…").fill(&[("name", &entry.name.to_string_lossy())])
}

/// Handles Enter on `entry`: what the launch rules say, else opening it as a
/// document. Deciding reads the file, which may be on a computer that is off,
/// so it is done off the main thread; the answer is dropped when the user has
/// gone to another folder meanwhile.
pub(crate) fn activate(window: &LcmdWindow, entry: &Entry) {
    let folder = window.location(window.active());
    let config = window.config_snapshot();
    let title = opening_title(entry);
    let entry = entry.clone();
    let looked = (folder.clone(), entry.clone());
    super::slow_lookup::after_lookup(
        window,
        Some(format!("open {}", looked.1.location)),
        &title,
        move || decide(&config, &looked.0, &looked.1),
        move |window, decision| {
            if window.location(window.active()) == folder && !act(window, &entry, &folder, decision)
            {
                window.interactions().open_default(&entry);
            }
        },
    );
}

/// Carries out `decision`; returns false when the file is to be opened as a
/// document.
fn act(window: &LcmdWindow, entry: &Entry, folder: &Location, decision: Decision) -> bool {
    match decision {
        Decision::Document => false,
        Decision::OpenWith(rule) => {
            super::open_rule::open(window, entry, &rule);
            true
        }
        Decision::NoExec => {
            // Translators: {name} is a file name.
            window.notify(crate::window::notice::Notice::new(
                gettext(
                    "{name} is on a file system mounted without permission to run programs; \
                     opening it as a document",
                )
                .fill(&[("name", &entry.name.to_string_lossy())]),
            ));
            false
        }
        Decision::Run { path, kind, action } => match action {
            LaunchAction::Open | LaunchAction::OpenWith => false,
            LaunchAction::Ask => {
                ask(window, entry, folder, path, kind);
                true
            }
            LaunchAction::Terminal | LaunchAction::Detached => {
                run(window, entry, folder, &path, kind, action);
                true
            }
        },
    }
}

/// Starts `path` as `action` says and reports a failure as a toast.
fn run(
    window: &LcmdWindow,
    entry: &Entry,
    folder: &Location,
    path: &Path,
    kind: ProgramKind,
    action: LaunchAction,
) {
    let Location::Local(directory) = folder else {
        return;
    };
    let result = match action {
        LaunchAction::Terminal => {
            run_in_terminal(window, directory, path, kind).map(|()| Started::Running)
        }
        _ => spawn_detached(
            &launch::detached_command(kind, path, cfg!(windows)),
            directory,
            &crate::launch::launch_context::for_widget(window),
        ),
    };
    // The shell asks for the rights and starts it, as for a document.
    if matches!(result, Ok(Started::NeedsRights)) {
        window.interactions().open_default(entry);
    }
    if let Err(error) = result {
        // Translators: {name} is a file name, {error} the reason.
        window.notify(crate::window::notice::Notice::new(
            gettext("Could not run {name}: {error}").fill(&[
                (
                    "name",
                    &path
                        .file_name()
                        .map_or_else(String::new, |name| name.to_string_lossy().into_owned()),
                ),
                ("error", &error),
            ]),
        ));
    }
}

fn run_in_terminal(
    window: &LcmdWindow,
    directory: &Path,
    path: &Path,
    kind: ProgramKind,
) -> Result<(), String> {
    let terminal = window.config_snapshot().terminal;
    if no_terminal_window(&terminal) {
        return run_in_panel(window, directory, path, kind);
    }
    let message = gettext("Press Enter to close this window.");
    let command = launch::terminal_command(kind, path, cfg!(windows), &message);
    lcmd_app::external_terminal::run(directory, &command.argv(), &terminal)
}

#[cfg(test)]
thread_local! {
    /// Stands in for the Flatpak sandbox in GUI tests.
    pub(crate) static TEST_SANDBOXED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether no terminal window can be started (the Flatpak): what was to run in
/// one runs in the terminal panel.
pub(crate) fn no_terminal_window(config: &lcmd_core::TerminalConfig) -> bool {
    let sandboxed = BasicPlatform.capabilities().flatpak_sandbox;
    #[cfg(test)]
    let sandboxed = sandboxed || TEST_SANDBOXED.get();
    lcmd_app::external_terminal::out_of_reach(sandboxed, config)
}

/// Runs a program in the terminal panel, which shows and takes the keyboard.
#[cfg(embedded_terminal)]
fn run_in_panel(
    window: &LcmdWindow,
    directory: &Path,
    path: &Path,
    kind: ProgramKind,
) -> Result<(), String> {
    let flavor = lcmd_core::shells::ShellFlavor::detect(&window.embedded_shell()?);
    let command = launch::detached_command(kind, path, cfg!(windows));
    let words: Vec<_> = std::iter::once(command.program.as_os_str())
        .chain(command.args.iter().map(std::ffi::OsString::as_os_str))
        .collect();
    let line = crate::commands::user_commands::quoted_line(&words, flavor)?;
    let directory = directory
        .to_str()
        .ok_or_else(|| gettext("The embedded terminal needs names in UTF-8"))?;
    let input = lcmd_core::shells::terminal_input(flavor, directory, &line, None)
        .map_err(|_| gettext("The embedded terminal cannot take this name safely"))?;
    window.run_in_terminal_panel(&input, |_status| {})?;
    window.focus_terminal_panel();
    Ok(())
}

#[cfg(not(embedded_terminal))]
fn run_in_panel(
    _window: &LcmdWindow,
    _directory: &Path,
    _path: &Path,
    _kind: ProgramKind,
) -> Result<(), String> {
    Err(no_terminal_window_reason())
}

/// Why nothing can run in a terminal where there is no window and no panel.
#[cfg(not(embedded_terminal))]
pub(crate) fn no_terminal_window_reason() -> String {
    gettext(
        "The Flatpak cannot start a terminal of the system, and this build has no terminal panel",
    )
}

/// Starts a program as an independent process: its own process group, no
/// input, no output, and not waited for by anything that would block lcmd (a
/// thread reaps it when it ends).
fn spawn_detached(
    command: &RunCommand,
    directory: &Path,
    context: &gio::AppLaunchContext,
) -> Result<Started, String> {
    let mut process = Command::new(&command.program);
    lcmd_core::platform::host_env::restore_host_env(&mut process);
    crate::launch::launch_context::give_activation(&mut process, context);
    process
        .args(&command.args)
        .current_dir(directory)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        process.process_group(0);
    }
    let mut child = match process.spawn() {
        Ok(child) => child,
        Err(error) if needs_elevation(&error) => return Ok(Started::NeedsRights),
        Err(error) => {
            return Err(launch::failure_reason(&error, Path::new(&command.program)));
        }
    };
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(Started::Running)
}

/// What became of a program that was to be started.
#[derive(Debug, PartialEq)]
enum Started {
    Running,
    /// Windows starts a program that asks for more rights through the shell
    /// only, which shows the question.
    NeedsRights,
}

/// The question of the `ask` action.
fn ask(window: &LcmdWindow, entry: &Entry, folder: &Location, path: PathBuf, kind: ProgramKind) {
    let dialog = crate::dialogs::question_dialog::QuestionDialog::new(
        Some(&gettext("Run this file?")),
        // Translators: {name} is a file name.
        Some(&gettext("{name} is a program.").fill(&[("name", &entry.name.to_string_lossy())])),
    );
    let terminal_label = gettext("Run in terminal");
    dialog.add_responses(&[
        ("cancel", &gettext("Cancel")),
        ("open", &gettext("Open as document")),
        ("run", &gettext("Run")),
        ("terminal", &terminal_label),
    ]);
    dialog.set_response_appearance("terminal", libadwaita::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("terminal"));
    dialog.set_close_response("cancel");
    let weak = window.downgrade();
    let folder = folder.clone();
    let entry = entry.clone();
    dialog.connect_response(None, move |_, response| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        match response {
            "open" => window.interactions().open_default(&entry),
            "run" => run(
                &window,
                &entry,
                &folder,
                &path,
                kind,
                LaunchAction::Detached,
            ),
            "terminal" => run(
                &window,
                &entry,
                &folder,
                &path,
                kind,
                LaunchAction::Terminal,
            ),
            _ => {}
        }
    });
    dialog.present(Some(window));
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct Cleanup(PathBuf);

    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn entry(path: &Path, kind: EntryKind) -> Entry {
        Entry {
            name: path.file_name().unwrap().to_owned(),
            location: Location::local(path),
            kind,
            size: None,
            modified: None,
            created: None,
            attrs: lcmd_core::Attrs::default(),
            content_type: None,
            extra: lcmd_core::Properties::default(),
        }
    }

    fn write(directory: &Path, name: &str, content: &[u8], mode: u32) -> Entry {
        let path = directory.join(name);
        std::fs::write(&path, content).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        entry(&path, EntryKind::File)
    }

    #[test]
    fn decides_by_place_content_rules_and_setting() {
        let directory =
            std::env::temp_dir().join(format!("lcmd-run-decide-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let directory = Cleanup(directory);
        let folder = Location::local(directory.0.as_path());
        let config = lcmd_core::Config::default();
        let script = write(directory.0.as_path(), "run", b"#!/bin/sh\n", 0o755);
        let decision = decide(&config, &folder, &script);
        assert!(matches!(
            decision,
            Decision::Run {
                kind: ProgramKind::Script,
                action: LaunchAction::Terminal,
                ..
            }
        ));
        let elf = write(
            directory.0.as_path(),
            "tool",
            b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0",
            0o755,
        );
        assert!(matches!(
            decide(&config, &folder, &elf),
            Decision::Run {
                kind: ProgramKind::Binary,
                action: LaunchAction::Detached,
                ..
            }
        ));
        let text = write(directory.0.as_path(), "notes.txt", b"hello", 0o755);
        assert_eq!(decide(&config, &folder, &text), Decision::Document);
        // Not in a virtual view, an archive or a remote folder.
        let remote = Location::Remote {
            uri: "sftp://example.invalid/".into(),
        };
        assert_eq!(decide(&config, &remote, &script), Decision::Document);
        let mut member = script.clone();
        member.location = remote.clone();
        assert_eq!(decide(&config, &folder, &member), Decision::Document);
        // Switched off.
        let mut off = config.clone();
        off.programs.run_on_enter = false;
        assert_eq!(decide(&off, &folder, &script), Decision::Document);
        // A rule changes the action.
        let mut custom = config;
        custom.programs.rules.insert(
            0,
            lcmd_core::LaunchRule {
                kind: lcmd_core::RuleKind::Script,
                mask: "run".into(),
                action: LaunchAction::Open,
                ..Default::default()
            },
        );
        assert_eq!(decide(&custom, &folder, &script), Decision::Document);
        // "Open with" also counts where nothing runs, and for documents.
        let rule = lcmd_core::LaunchRule {
            kind: lcmd_core::RuleKind::AnyFile,
            mask: "*.txt;run".into(),
            action: LaunchAction::OpenWith,
            app: "editor.desktop".into(),
            ..Default::default()
        };
        custom.programs.rules[0] = rule.clone();
        custom.programs.run_on_enter = false;
        let with = Decision::OpenWith(rule);
        assert_eq!(decide(&custom, &folder, &script), with);
        assert_eq!(decide(&custom, &folder, &text), with);
        assert_eq!(decide(&custom, &remote, &text), with);
        let mut cloud = text.clone();
        cloud.location = Location::Remote {
            uri: "s3://bucket/notes.txt".into(),
        };
        assert_eq!(decide(&custom, &remote, &cloud), Decision::Document);
    }
}

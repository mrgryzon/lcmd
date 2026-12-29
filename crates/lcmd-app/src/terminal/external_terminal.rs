use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::process::Command;

use lcmd_core::{Location, TerminalConfig};

use crate::i18n::{Fill, gettext};

struct LaunchCommand {
    executable: OsString,
    arguments: Vec<OsString>,
}

/// Opens a local location in an external terminal.
///
/// The configured external command is treated as an executable path and is
/// never interpreted by a shell.
///
/// # Errors
/// Returns an error for non-local locations or if no candidate can be started.
pub fn open(location: &Location, config: &TerminalConfig) -> Result<(), String> {
    let Location::Local(directory) = location else {
        // Translators: {location} is a place such as an archive or a network folder.
        return Err(
            gettext("Cannot open external terminal at {location}: location is not local")
                .fill(&[("location", location)]),
        );
    };

    start(directory, config, None)
}

/// Runs `argv` (a program and its arguments) in a new external terminal window
/// in `directory`. Terminals have no common option for this, so the "execute"
/// option of the one that starts is chosen by its name ([`execute_arguments`]);
/// a configured command is assumed to take `-e`. Nothing goes through a shell
/// here: each element reaches the terminal as one argument.
///
/// # Errors
/// Returns an error if `argv` is empty or no candidate can be started.
pub fn run(directory: &Path, argv: &[OsString], config: &TerminalConfig) -> Result<(), String> {
    if argv.is_empty() {
        return Err(gettext("Nothing to run"));
    }
    start(directory, config, Some(argv))
}

/// Whether no terminal window can be started at all: inside a Flatpak sandbox
/// (`sandboxed`) the terminals of the system cannot be run, unless a
/// configured command is there to be started.
#[must_use]
pub fn out_of_reach(sandboxed: bool, config: &TerminalConfig) -> bool {
    let command = &config.external_command;
    sandboxed
        && (command.is_empty()
            || !std::env::var_os("PATH").is_some_and(|path| in_path(OsStr::new(command), &path)))
}

/// Starts the terminal candidates in order until one starts; with `program`
/// the window runs it.
fn start(
    directory: &Path,
    config: &TerminalConfig,
    program: Option<&[OsString]>,
) -> Result<(), String> {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let path = std::env::var_os("PATH");
    let candidates = launch_commands(config, directory, &desktop, path.as_deref());
    if candidates.is_empty() {
        return Err(gettext(
            "No known external terminal is installed; set one in Preferences",
        ));
    }
    let mut failures = Vec::new();
    for candidate in candidates {
        let mut command = Command::new(&candidate.executable);
        lcmd_core::platform::host_env::restore_host_env(&mut command);
        command.args(&candidate.arguments);
        if let Some(program) = program {
            command.args(execute_arguments(&candidate.executable, program));
            // The terminal is not a child that reads lcmd's input.
            command.stdin(std::process::Stdio::null());
        }
        let result = command.current_dir(directory).spawn();
        match result {
            Ok(mut child) => {
                // Reap it when the window closes, without blocking.
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                return Ok(());
            }
            Err(error) => failures.push(format!(
                "{}: {error}",
                candidate.executable.to_string_lossy()
            )),
        }
    }

    if config.external_command.is_empty() {
        // Translators: {failures} lists the programs that failed, each with its reason.
        Err(
            gettext("Could not launch any known external terminal: {failures}")
                .fill(&[("failures", &failures.join("; "))]),
        )
    } else {
        // Translators: {command} is the configured program, {failures} the reasons.
        Err(
            gettext("Could not launch configured external terminal '{command}': {failures}").fill(
                &[
                    ("command", &config.external_command),
                    ("failures", &failures.join("; ")),
                ],
            ),
        )
    }
}

/// The commands to try: the configured one, or the installed terminals in the
/// order that suits the desktop (`XDG_CURRENT_DESKTOP`, a colon-separated list)
/// found in `path`.
fn launch_commands(
    config: &TerminalConfig,
    directory: &Path,
    desktop: &str,
    path: Option<&OsStr>,
) -> Vec<LaunchCommand> {
    if !config.external_command.is_empty() {
        return vec![LaunchCommand {
            executable: config.external_command.clone().into(),
            arguments: Vec::new(),
        }];
    }

    platform_commands(directory, desktop)
        .into_iter()
        .filter(|command| {
            cfg!(windows) || path.is_some_and(|path| in_path(&command.executable, path))
        })
        .collect()
}

/// What a terminal needs in front of the program it should run. `kitty` and
/// `foot` take it directly; GNOME terminals, Console and Ptyxis take `--`
/// (Ptyxis' `-x` takes one command string); the Xfce and MATE terminals `-x`; `WezTerm` `start --`; Windows Terminal takes it as
/// is, and `cmd.exe` is the program itself; everything else (konsole, xterm,
/// alacritty, qterminal, `x-terminal-emulator`, a configured command) `-e`.
fn execute_arguments(terminal: &OsStr, program: &[OsString]) -> Vec<OsString> {
    let name = Path::new(terminal)
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let flags: &[&str] = match name.as_str() {
        "kitty" | "foot" | "wt" => &[],
        "gnome-terminal" | "kgx" | "ptyxis" => &["--"],
        "xfce4-terminal" | "mate-terminal" => &["-x"],
        "wezterm" => &["start", "--"],
        "cmd" => {
            // `cmd.exe` is the terminal and the program: drop the duplicate.
            let skip = usize::from(
                program
                    .first()
                    .is_some_and(|first| first.eq_ignore_ascii_case("cmd.exe")),
            );
            return program[skip..].to_vec();
        }
        _ => &["-e"],
    };
    flags
        .iter()
        .map(OsString::from)
        .chain(program.iter().cloned())
        .collect()
}

fn in_path(executable: &OsStr, path: &OsStr) -> bool {
    std::env::split_paths(path).any(|directory| {
        let candidate = directory.join(executable);
        candidate.is_file() && is_executable(&candidate)
    })
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|metadata| metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(_path: &Path) -> bool {
    true
}

/// Terminal emulators in the order to try on `desktop`: the desktop's own
/// first, then the system default (`x-terminal-emulator`), then the rest.
#[cfg(target_os = "linux")]
fn terminal_order(desktop: &str) -> Vec<&'static str> {
    const DESKTOP_FIRST: &[(&str, &[&str])] = &[
        ("KDE", &["konsole"]),
        ("GNOME", &["ptyxis", "gnome-terminal", "kgx"]),
        ("Unity", &["gnome-terminal"]),
        ("X-Cinnamon", &["gnome-terminal"]),
        ("XFCE", &["xfce4-terminal"]),
        ("MATE", &["mate-terminal"]),
        ("LXQt", &["qterminal"]),
        ("COSMIC", &["cosmic-term"]),
        ("Budgie", &["gnome-terminal"]),
        ("Pantheon", &["io.elementary.terminal"]),
        ("Deepin", &["deepin-terminal"]),
    ];
    const REST: &[&str] = &[
        "gnome-terminal",
        "konsole",
        "ptyxis",
        "xfce4-terminal",
        "kgx",
        "foot",
        "kitty",
        "alacritty",
        "wezterm",
        "xterm",
    ];
    let mut order: Vec<&'static str> = Vec::new();
    for part in desktop.split(':') {
        if let Some((_, terminals)) = DESKTOP_FIRST
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(part))
        {
            order.extend(*terminals);
        }
    }
    order.push("x-terminal-emulator");
    order.extend(REST);
    let mut seen = Vec::new();
    order.retain(|name| {
        let new = !seen.contains(name);
        seen.push(name);
        new
    });
    order
}

/// Arguments that start `executable` in `directory`: terminals served by a
/// long-running process ignore the working directory of the client.
#[cfg(target_os = "linux")]
fn directory_arguments(executable: &str, directory: &Path) -> Vec<OsString> {
    let dir = directory.as_os_str();
    let joined = |prefix: &str| {
        let mut argument = OsString::from(prefix);
        argument.push(dir);
        vec![argument]
    };
    match executable {
        // Ptyxis uses the directory only together with a command that opens a
        // window or tab; alone, the running instance shows its default window.
        "ptyxis" => {
            let mut arguments = vec![OsString::from("--new-window")];
            arguments.extend(joined("--working-directory="));
            arguments
        }
        "gnome-terminal" | "kgx" | "xfce4-terminal" | "mate-terminal" | "foot" => {
            joined("--working-directory=")
        }
        "konsole" => vec![OsString::from("--workdir"), dir.to_owned()],
        "alacritty" => vec![OsString::from("--working-directory"), dir.to_owned()],
        "kitty" => vec![OsString::from("--directory"), dir.to_owned()],
        _ => Vec::new(),
    }
}

#[cfg(target_os = "linux")]
fn platform_commands(directory: &Path, desktop: &str) -> Vec<LaunchCommand> {
    terminal_order(desktop)
        .into_iter()
        .map(|executable| LaunchCommand {
            executable: executable.into(),
            arguments: directory_arguments(executable, directory),
        })
        .collect()
}

#[cfg(target_os = "windows")]
fn platform_commands(directory: &Path, _desktop: &str) -> Vec<LaunchCommand> {
    vec![
        LaunchCommand {
            executable: OsString::from("wt.exe"),
            arguments: vec![OsString::from("-d"), directory.as_os_str().to_owned()],
        },
        LaunchCommand {
            executable: OsString::from("cmd.exe"),
            arguments: Vec::new(),
        },
    ]
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn platform_commands(_directory: &Path, _desktop: &str) -> Vec<LaunchCommand> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "linux")]
    use crate::patience::PATIENCE;

    #[test]
    fn a_sandbox_has_no_terminal_window_unless_one_is_configured() {
        let mut config = TerminalConfig::default();
        assert!(!super::out_of_reach(false, &config));
        assert!(super::out_of_reach(true, &config));
        config.external_command = "no-such-terminal-anywhere".into();
        assert!(super::out_of_reach(true, &config));
        config.external_command = std::env::current_exe()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(!super::out_of_reach(true, &config));
    }

    use super::{execute_arguments, launch_commands, open};
    use lcmd_core::{Location, TerminalConfig};
    use std::path::Path;

    #[test]
    fn configured_executable_is_used_literally() {
        let config = TerminalConfig {
            external_command: "/path/to/a terminal".into(),
            ..TerminalConfig::default()
        };
        let commands = launch_commands(&config, Path::new("/tmp"), "", None);

        assert_eq!(commands.len(), 1);
        assert_eq!(
            commands[0].executable.to_string_lossy(),
            "/path/to/a terminal"
        );
        assert_eq!(commands[0].arguments, [] as [std::ffi::OsString; 0]);
    }

    #[test]
    fn programs_get_the_execute_option_of_their_terminal() {
        use std::ffi::{OsStr, OsString};
        let program = [OsString::from("sh"), OsString::from("-c")];
        let args = |terminal: &str| {
            execute_arguments(OsStr::new(terminal), &program)
                .iter()
                .map(|argument| argument.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(args("/usr/bin/gnome-terminal"), ["--", "sh", "-c"]);
        assert_eq!(args("kgx"), ["--", "sh", "-c"]);
        assert_eq!(args("ptyxis"), ["--", "sh", "-c"]);
        assert_eq!(args("foot"), ["sh", "-c"]);
        assert_eq!(args("xfce4-terminal"), ["-x", "sh", "-c"]);
        assert_eq!(args("kitty"), ["sh", "-c"]);
        assert_eq!(args("konsole"), ["-e", "sh", "-c"]);
        assert_eq!(args("/home/me/my terminal"), ["-e", "sh", "-c"]);
        assert_eq!(args("wezterm"), ["start", "--", "sh", "-c"]);
        let cmd = [OsString::from("cmd.exe"), OsString::from("/K")];
        assert_eq!(
            execute_arguments(OsStr::new("cmd.exe"), &cmd),
            [OsString::from("/K")]
        );
    }

    #[test]
    fn non_local_locations_are_rejected_without_launching() {
        let location = Location::Remote {
            uri: "sftp://example.invalid/home".into(),
        };
        let error = open(&location, &TerminalConfig::default()).unwrap_err();

        assert!(error.contains("location is not local"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn configured_launch_failures_are_reported_without_fallback() {
        let config = TerminalConfig {
            external_command: "/nonexistent/lcmd-app-test-terminal".into(),
            ..TerminalConfig::default()
        };
        let error = open(&Location::local("/tmp"), &config).unwrap_err();

        assert!(error.contains("Could not launch configured external terminal"));
        assert!(error.contains(&config.external_command));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn configured_terminal_starts_in_selected_directory() {
        use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

        let directory = std::env::temp_dir().join(format!(
            "lcmd-external-terminal-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&directory).unwrap();
        let executable = directory.join("terminal");
        let result = directory.join("cwd");
        let script = directory.join("terminal.sh");
        std::fs::write(&script, "#!/bin/sh\npwd > cwd\n").unwrap();
        // Another process creates the executable: had this one opened it for
        // writing, a child forked meanwhile by a parallel test would keep it
        // open until its exec, and launching it would fail with "text file busy".
        let installed = std::process::Command::new("install")
            .args(["-m", "700"])
            .args([&script, &executable])
            .status()
            .unwrap();
        assert!(installed.success());
        let config = TerminalConfig {
            external_command: executable.to_str().unwrap().into(),
            ..TerminalConfig::default()
        };
        open(&Location::local(&directory), &config).unwrap();
        let deadline = Instant::now() + PATIENCE;
        while !result.exists() || std::fs::metadata(&result).unwrap().len() == 0 {
            assert!(Instant::now() < deadline, "terminal launch timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            std::fs::read_to_string(&result).unwrap().trim(),
            directory.to_str().unwrap()
        );
        std::fs::remove_file(result).unwrap();
        std::fs::remove_file(executable).unwrap();
        std::fs::remove_file(script).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    /// A directory with executable files named `names`, as a `PATH` value.
    #[cfg(target_os = "linux")]
    fn fake_path(tag: &str, names: &[&str]) -> std::ffi::OsString {
        use std::os::unix::fs::PermissionsExt;
        let directory =
            std::env::temp_dir().join(format!("lcmd-fake-path-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        for name in names {
            let file = directory.join(name);
            std::fs::write(&file, "").unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        directory.into_os_string()
    }

    #[cfg(target_os = "linux")]
    fn chosen(desktop: &str, installed: &[&str]) -> Vec<String> {
        let path = fake_path(
            &format!("{}-{}", desktop.replace(':', "_"), installed.len()),
            installed,
        );
        launch_commands(
            &TerminalConfig::default(),
            Path::new("/tmp"),
            desktop,
            Some(&path),
        )
        .iter()
        .map(|command| command.executable.to_string_lossy().into_owned())
        .collect()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn terminal_order_follows_the_desktop() {
        let all = [
            "x-terminal-emulator",
            "gnome-terminal",
            "konsole",
            "ptyxis",
            "xfce4-terminal",
            "xterm",
        ];
        assert_eq!(chosen("KDE", &all)[0], "konsole");
        assert_eq!(chosen("GNOME", &all)[0], "ptyxis");
        assert_eq!(chosen("ubuntu:GNOME", &all)[0], "ptyxis");
        assert_eq!(chosen("XFCE", &all)[0], "xfce4-terminal");
        assert_eq!(chosen("", &all)[0], "x-terminal-emulator");
        assert_eq!(chosen("Sway", &all)[0], "x-terminal-emulator");
        // Without the desktop's own terminal the system default comes next.
        assert_eq!(
            chosen("KDE", &["xterm", "x-terminal-emulator"]),
            ["x-terminal-emulator", "xterm"]
        );
        assert_eq!(
            chosen("GNOME", &["gnome-terminal", "konsole"])[0],
            "gnome-terminal"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn terminals_get_the_directory_in_their_own_way() {
        use super::directory_arguments;
        let arguments = |executable: &str| -> Vec<String> {
            directory_arguments(executable, Path::new("/srv/my dir"))
                .iter()
                .map(|argument| argument.to_string_lossy().into_owned())
                .collect()
        };
        // Ptyxis ignores the directory unless told to open a window.
        assert_eq!(
            arguments("ptyxis"),
            ["--new-window", "--working-directory=/srv/my dir"]
        );
        assert_eq!(arguments("konsole"), ["--workdir", "/srv/my dir"]);
        assert_eq!(
            arguments("gnome-terminal"),
            ["--working-directory=/srv/my dir"]
        );
        assert_eq!(arguments("kgx"), ["--working-directory=/srv/my dir"]);
        assert_eq!(arguments("xterm"), [] as [String; 0]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn only_installed_terminals_are_candidates() {
        assert_eq!(chosen("KDE", &[]), [] as [String; 0]);
        assert_eq!(chosen("KDE", &["kitty"]), ["kitty"]);
        // A file that is not executable does not count.
        let path = fake_path("not-exec", &[]);
        std::fs::write(std::path::Path::new(&path).join("konsole"), "").unwrap();
        let commands = launch_commands(
            &TerminalConfig::default(),
            Path::new("/tmp"),
            "KDE",
            Some(&path),
        );
        assert!(commands.is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn known_terminals_get_the_working_directory() {
        let commands = launch_commands(
            &TerminalConfig::default(),
            Path::new("/work dir"),
            "KDE",
            Some(&fake_path("args", &["konsole", "gnome-terminal", "xterm"])),
        );
        let arguments: Vec<_> = commands
            .iter()
            .map(|c| {
                (
                    c.executable.to_string_lossy().into_owned(),
                    c.arguments
                        .iter()
                        .map(|a| a.to_string_lossy().into_owned())
                        .collect::<Vec<_>>(),
                )
            })
            .collect();
        assert_eq!(
            arguments[0],
            (
                "konsole".into(),
                vec!["--workdir".into(), "/work dir".into()]
            )
        );
        assert!(arguments.contains(&(
            "gnome-terminal".into(),
            vec!["--working-directory=/work dir".into()]
        )));
        assert!(arguments.contains(&("xterm".into(), vec![])));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_fallbacks_try_terminal_then_command_prompt() {
        let commands = launch_commands(&TerminalConfig::default(), Path::new(r"C:\work"), "", None);

        assert_eq!(commands[0].executable, "wt.exe");
        assert_eq!(commands[0].arguments, ["-d", r"C:\work"]);
        assert_eq!(commands[1].executable, "cmd.exe");
    }
}

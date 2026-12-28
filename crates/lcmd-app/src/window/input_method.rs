//! The option to turn off the system input method (IME), for Windows.
//!
//! GTK's Windows input method support (`GtkIMContextIME`) has crashed lcmd
//! (see `ime_focus.rs`). With the option off, text widgets get GTK's simple
//! input method context instead, which composes dead keys and `AltGr`
//! characters from the keyboard layout itself but cannot talk to the input
//! methods of Chinese, Japanese, Korean and similar scripts.
//!
//! The choice is made once, before any window exists (a text widget creates
//! its context when it is realized), by naming the module in GTK's
//! `gtk-im-module` setting. Changing it later has no effect on widgets that
//! exist, so the setting applies at the next start.
//!
//! GTK prefers the `GTK_IM_MODULE` variable to that setting. A process cannot
//! change its own environment without `unsafe`, so on Unix lcmd starts itself
//! again without the variable when the input method is to be off
//! ([`restart_without_module`]); programs it starts get the value back
//! (`lcmd_core::platform::host_env`).

#[cfg(unix)]
use std::ffi::OsString;
#[cfg(unix)]
use std::path::PathBuf;
#[cfg(unix)]
use std::process::Command;
use std::sync::OnceLock;

use gtk::prelude::*;
use lcmd_core::diagnostics;
#[cfg(unix)]
use lcmd_core::platform::host_env::{HELD_IM_MODULE, HELD_IM_MODULE_PID};
use lcmd_core::platform::host_env::{IM_MODULE, held_im_module_changes};

/// The id of GTK's built-in simple input method context.
pub(crate) const SIMPLE_MODULE: &str = "gtk-im-context-simple";

/// Why the system input method is in the state it is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reason {
    Default,
    Setting,
    Flag,
    Environment,
}

static STATE: OnceLock<(bool, Reason)> = OnceLock::new();

/// Replaces this process with one without `GTK_IM_MODULE`, when the system
/// input method is turned off for this run and the variable is set. Call
/// before GTK is initialised and before anything registers on D-Bus. Returns
/// when there is nothing to do, or when lcmd could not be started again (the
/// input method then stays as the variable says, and the log header says so).
#[cfg(unix)]
pub(crate) fn restart_without_module(flag_off: bool) {
    use std::os::unix::process::CommandExt;
    let env = std::env::var("LCMD_NATIVE_INPUT").ok();
    if diagnostics::native_input_enabled(true, flag_off, env.as_deref()) {
        return;
    }
    let Some(mut command) = restart_command(
        std::env::var_os(IM_MODULE),
        std::env::args_os(),
        std::env::current_exe(),
        std::process::id(),
    ) else {
        return;
    };
    let error = command.exec();
    eprintln!("lcmd: could not start again without {IM_MODULE}: {error}");
}

#[cfg(not(unix))]
pub(crate) fn restart_without_module(_flag_off: bool) {}

/// The command of the restart: the same program and arguments, without
/// `module`, which it carries along for child processes. `None` without a
/// module (so the restarted process cannot restart again) or a program path.
#[cfg(unix)]
fn restart_command(
    module: Option<OsString>,
    mut args: impl Iterator<Item = OsString>,
    program: std::io::Result<PathBuf>,
    pid: u32,
) -> Option<Command> {
    use std::os::unix::process::CommandExt;
    let module = module.filter(|module| !module.is_empty())?;
    let program = program
        .inspect_err(|error| eprintln!("lcmd: could not find the program to start again: {error}"))
        .ok()?;
    let mut command = Command::new(program);
    if let Some(name) = args.next() {
        command.arg0(name);
    }
    command
        .args(args)
        .env_remove(IM_MODULE)
        .env(HELD_IM_MODULE, module)
        // `exec` keeps the process id.
        .env(HELD_IM_MODULE_PID, pid.to_string());
    Some(command)
}

/// The module lcmd left out of its environment with this restart.
fn held_module() -> Option<String> {
    held_im_module_changes(|name| std::env::var_os(name), std::process::id())
        .into_iter()
        .find_map(|(name, value)| value.filter(|_| name == IM_MODULE))
        .map(|value| value.to_string_lossy().into_owned())
}

/// Decides whether the system input method is used and, when it is not,
/// selects the simple context. `setting` is `general.native_input`: it counts
/// on Windows only (elsewhere the option is not offered and the system's
/// input method framework is always used, unless `--no-native-input`
/// (`flag_off`) or `LCMD_NATIVE_INPUT=0` say otherwise for the run).
pub(crate) fn configure(setting: bool, flag_off: bool) {
    let env = std::env::var("LCMD_NATIVE_INPUT").ok();
    let setting = setting || !cfg!(windows);
    let native = diagnostics::native_input_enabled(setting, flag_off, env.as_deref());
    let reason = if flag_off {
        Reason::Flag
    } else if env.as_deref().and_then(diagnostics::parse_switch).is_some() {
        Reason::Environment
    } else if !setting {
        Reason::Setting
    } else {
        Reason::Default
    };
    if !native && let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_im_module(Some(SIMPLE_MODULE));
    }
    let _ = STATE.set((native, reason));
    diagnostics::breadcrumb(
        diagnostics::Kind::Info,
        &format!("input method: {}", describe()),
    );
}

/// "on", or "off (setting)", for the log and the debug information. Says so
/// when `GTK_IM_MODULE` was left out, or still overrides the choice.
pub(crate) fn describe() -> String {
    match STATE.get() {
        None | Some((true, _)) => "on".to_owned(),
        Some((false, reason)) => {
            let reason = match reason {
                Reason::Default => "default",
                Reason::Setting => "Preferences",
                Reason::Flag => "--no-native-input",
                Reason::Environment => "LCMD_NATIVE_INPUT",
            };
            let variable = std::env::var_os(IM_MODULE).filter(|value| !value.is_empty());
            if let Some(module) = held_module() {
                format!("off ({reason}, {IM_MODULE}={module} left out)")
            } else if let Some(module) = variable.filter(|_| cfg!(unix)) {
                format!(
                    "not off ({reason}): {IM_MODULE}={} overrides it",
                    module.to_string_lossy()
                )
            } else {
                format!("off ({reason})")
            }
        }
    }
}

/// The id of the input method module a text widget gets now (`ime` for the
/// system's on Windows, the simple context's id when turned off).
pub(crate) fn active_module() -> String {
    gtk::IMMulticontext::new().context_id().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_off_state_names_a_reason() {
        assert_eq!(describe(), "on");
    }

    #[cfg(unix)]
    #[test]
    fn the_restart_keeps_the_arguments_and_leaves_the_module_out() {
        use std::os::unix::ffi::OsStringExt;
        let odd = OsString::from_vec(vec![b'a', 0xff]);
        let args = [
            OsString::from("lcmd"),
            "--no-native-input".into(),
            odd.clone(),
        ];
        let command = restart_command(
            Some("fcitx".into()),
            args.into_iter(),
            Ok("/opt/lcmd".into()),
            7,
        )
        .unwrap();
        assert_eq!(command.get_program(), "/opt/lcmd");
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [OsString::from("--no-native-input").as_os_str(), &odd]
        );
        let env: Vec<_> = command.get_envs().collect();
        assert!(env.contains(&(IM_MODULE.as_ref(), None)));
        assert!(env.contains(&(HELD_IM_MODULE.as_ref(), Some("fcitx".as_ref()))));
        assert!(env.contains(&(HELD_IM_MODULE_PID.as_ref(), Some("7".as_ref()))));
        // Without the variable, as in the restarted process: no second restart.
        for module in [None, Some(OsString::new())] {
            let args = [OsString::from("lcmd")].into_iter();
            assert!(restart_command(module, args, Ok("/opt/lcmd".into()), 7).is_none());
        }
    }
}

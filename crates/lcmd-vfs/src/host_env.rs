//! The host environment of programs started from an `AppImage`.
//!
//! The `AppImage`'s `AppRun` exports variables that make the bundled libraries,
//! schemas and loaders visible (`LD_LIBRARY_PATH`, `XDG_DATA_DIRS`,
//! `GSETTINGS_SCHEMA_DIR`, ...). Programs lcmd starts (the user's editor,
//! 7-Zip, the terminal shell, default applications) must not inherit them: a
//! host Kate or GTK application would load lcmd's older bundled libraries and
//! fail. `AppRun` therefore records the names it changed in
//! `LCMD_APPIMAGE_ENV_VARS` (space separated) and the original value of each
//! one that was set in `LCMD_APPIMAGE_HOST_<NAME>`; the helpers here undo the
//! change for a child process. Outside an `AppImage` they do nothing.
//!
//! lcmd itself may also take `GTK_IM_MODULE` out of its own environment (it
//! starts itself again without it when the system input method is turned off,
//! see the app's `window/input_method.rs`): children get the user's value back.

use std::ffi::OsString;
use std::process::Command;

/// Space-separated names of the variables `AppRun` changed.
pub const CHANGED_VARIABLES: &str = "LCMD_APPIMAGE_ENV_VARS";
/// Prefix of the variables holding the original values.
pub const HOST_VALUE_PREFIX: &str = "LCMD_APPIMAGE_HOST_";

/// The variable lcmd leaves out of its own environment to turn the system
/// input method off.
pub const IM_MODULE: &str = "GTK_IM_MODULE";
/// Holds the value of [`IM_MODULE`] while lcmd runs without it.
pub const HELD_IM_MODULE: &str = "LCMD_GTK_IM_MODULE";
/// The process id of the lcmd that holds it: an inherited copy of these two
/// variables in another process means nothing.
pub const HELD_IM_MODULE_PID: &str = "LCMD_GTK_IM_MODULE_PID";

/// What a child process of process `pid` must get when that process holds the
/// user's [`IM_MODULE`] back: the value again, and not the variables that
/// carried it. Empty otherwise.
#[must_use]
pub fn held_im_module_changes(
    get: impl Fn(&str) -> Option<OsString>,
    pid: u32,
) -> Vec<(String, Option<OsString>)> {
    let holds = get(HELD_IM_MODULE_PID).is_some_and(|value| value == *pid.to_string());
    let Some(module) = get(HELD_IM_MODULE).filter(|_| holds) else {
        return Vec::new();
    };
    vec![
        (IM_MODULE.to_owned(), Some(module)),
        (HELD_IM_MODULE.to_owned(), None),
        (HELD_IM_MODULE_PID.to_owned(), None),
    ]
}

/// What a child process must get instead of the inherited environment: the
/// host value of each changed variable, or `None` to remove it.
#[must_use]
pub fn host_env_changes(get: impl Fn(&str) -> Option<OsString>) -> Vec<(String, Option<OsString>)> {
    let Some(names) = get(CHANGED_VARIABLES) else {
        return Vec::new();
    };
    names
        .to_string_lossy()
        .split_whitespace()
        .map(|name| (name.to_owned(), get(&format!("{HOST_VALUE_PREFIX}{name}"))))
        .collect()
}

/// [`host_env_changes`] of this process.
#[must_use]
pub fn current_host_env_changes() -> Vec<(String, Option<OsString>)> {
    let get = |name: &str| std::env::var_os(name);
    let mut changes = host_env_changes(get);
    changes.extend(held_im_module_changes(get, std::process::id()));
    changes
}

/// Gives `command` the host environment (see the module documentation).
pub fn restore_host_env(command: &mut Command) -> &mut Command {
    for (name, value) in current_host_env_changes() {
        match value {
            Some(value) => command.env(name, value),
            None => command.env_remove(name),
        };
    }
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup(name: &str) -> Option<OsString> {
        match name {
            CHANGED_VARIABLES => Some("LD_LIBRARY_PATH GTK_PATH".into()),
            "LCMD_APPIMAGE_HOST_LD_LIBRARY_PATH" => Some("/host/lib".into()),
            _ => None,
        }
    }

    #[test]
    fn changed_variables_get_their_host_value_or_are_removed() {
        assert_eq!(
            host_env_changes(lookup),
            [
                ("LD_LIBRARY_PATH".to_owned(), Some("/host/lib".into())),
                ("GTK_PATH".to_owned(), None),
            ]
        );
    }

    #[test]
    fn a_held_back_input_method_module_goes_to_children_of_its_holder_only() {
        let get = |name: &str| match name {
            HELD_IM_MODULE => Some(OsString::from("fcitx")),
            HELD_IM_MODULE_PID => Some(OsString::from("42")),
            _ => None,
        };
        assert_eq!(
            held_im_module_changes(get, 42),
            [
                (IM_MODULE.to_owned(), Some("fcitx".into())),
                (HELD_IM_MODULE.to_owned(), None),
                (HELD_IM_MODULE_PID.to_owned(), None),
            ]
        );
        // Variables another process left behind.
        let none: Vec<(String, Option<OsString>)> = Vec::new();
        assert_eq!(held_im_module_changes(get, 43), none);
        assert_eq!(held_im_module_changes(|_| None, 42), none);
    }

    #[test]
    fn nothing_changes_outside_an_appimage() {
        let none: Vec<(String, Option<OsString>)> = Vec::new();
        assert_eq!(host_env_changes(|_| None), none);
    }
}

//! Diagnostics for crashes that cannot be reproduced: the application side.
//!
//! What is recorded, where it goes and what is kept out of it is described in
//! `lcmd_core::diagnostics`. This module connects it to the program: the `GLib`
//! log writer and the panic hook ([`hooks`]), the facts about this run
//! ([`header`]), the watchers that note windows, dialogs and focus changes
//! ([`watch`]), and the commands of the Help menu. What happens after a crash
//! is in [`crash`].
//!
//! The ring of the latest events is always kept (it costs a few kilobytes);
//! the log file exists only when the setting, `--diagnostics` or
//! `LCMD_DIAGNOSTICS=1` ask for it.

pub(crate) mod crash;
mod header;
mod hooks;
#[cfg(test)]
mod tests;
mod watch;

use std::path::{Path, PathBuf};

use lcmd_core::diagnostics::{self as core, Kind};

pub(crate) use header::{debug_info, header_lines};
pub(crate) use hooks::install_hooks;
#[cfg_attr(not(windows), allow(unused_imports))]
pub(crate) use watch::describe;
pub(crate) use watch::watch_windows;

/// Records an event (see [`lcmd_core::diagnostics::breadcrumb`]); `text` must
/// not contain file names, paths, typed text or addresses.
pub(crate) fn breadcrumb(kind: Kind, text: &str) {
    core::breadcrumb(kind, text);
}

/// A command was dispatched; `id` is its action name.
pub(crate) fn command(id: &str) {
    breadcrumb(Kind::Command, id);
}

/// Names the folder of the log and turns the log on when `setting`, the
/// command line (`flag`) or `LCMD_DIAGNOSTICS` ask for it. Called once when
/// the application starts, with the configuration folder of the run.
pub(crate) fn configure(config_dir: Option<&Path>, setting: bool, flag: bool) {
    if let Some(dir) = core::default_log_dir(config_dir) {
        core::set_log_dir(dir);
    }
    #[cfg(windows)]
    if let Some(dir) = core::crash_dump_dir() {
        // The error reporting service writes the dumps here (the installer
        // names the folder in the registry); it does not always create it.
        let _ = std::fs::create_dir_all(dir);
    }
    let env = std::env::var("LCMD_DIAGNOSTICS").ok();
    if core::log_enabled(setting, flag, env.as_deref()) {
        start();
    }
}

/// The setting `general.diagnostic_log` changed (or was read at start).
pub(crate) fn apply_setting(on: bool) {
    if on == core::log_active() {
        return;
    }
    if on {
        start();
    } else {
        core::stop_log();
    }
}

fn start() {
    let header = header_lines();
    hooks::remember_header(&header);
    match core::start_log(&header) {
        Ok(path) => eprintln!("lcmd: diagnostic log: {}", path.display()),
        Err(error) => eprintln!("lcmd: cannot start the diagnostic log: {error}"),
    }
}

/// Whether "Open log folder" has something to open: the log is on or the
/// folder holds files.
pub(crate) fn folder_available() -> bool {
    core::log_active() || folders().iter().any(|dir| dir.is_dir())
}

/// The folders "Open log folder" shows: the logs and, on Windows, the crash
/// dumps.
pub(crate) fn folders() -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = core::log_dir().into_iter().collect();
    folders.extend(core::crash_dump_dir());
    folders
}

/// "Open log folder": the folders of the log and, on Windows, of the crash
/// dumps, as tabs of the active panel (lcmd is a file manager, so it shows
/// them itself).
pub(crate) fn open_folder(window: &crate::window::LcmdWindow) {
    let folders: Vec<PathBuf> = folders().into_iter().filter(|dir| dir.is_dir()).collect();
    // The log folder last, so that it is the one in front.
    for dir in folders.into_iter().rev() {
        window.dispatch(lcmd_core::Msg::OpenTabAt(lcmd_core::Location::local(dir)));
    }
}

/// Enables or disables the Help menu's "Open log folder" for the current state.
pub(crate) fn refresh_folder_action(window: &crate::window::LcmdWindow) {
    use gtk::prelude::*;
    if let Some(action) = window
        .lookup_action("open-diagnostics-folder")
        .and_then(|action| action.downcast::<gio::SimpleAction>().ok())
    {
        action.set_enabled(folder_available());
    }
}

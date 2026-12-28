// Several GUI test fixtures use symlinks, permission bits and owners, so their
// tests (and helpers only they call) exist on Unix only.
#![cfg_attr(all(test, not(unix)), allow(dead_code))]
// Release builds on Windows are GUI-subsystem programs, so that starting lcmd
// from the Start menu opens no console window. They print nothing to a
// terminal; `lcmdc.exe` (installed next to `lcmd.exe`) runs the same program
// with the terminal's input and output, e.g. for `--version` and `--self-test`.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use clap::Parser;
use glib::ExitCode;

// Translation lookups (see `i18n.rs`); the module lives in the library so that
// `command_surfaces` can use it too.
pub(crate) use lcmd_app::i18n;

mod a11y;
mod appearance;
mod application;
mod archives;
mod cli;
mod commands;
mod devtools;
mod diagnostics;
mod dialogs;
mod elevate;
mod file_types;
mod launch;
mod network;
mod operations;
mod panel;
mod places;
mod plugins;
mod properties;
mod search;
mod settings;
mod sync_window;
mod terminal;
#[cfg(test)]
mod tests;
mod tools;
mod viewer;
mod window;

#[cfg(feature = "alloc-profile")]
#[global_allocator]
static ALLOCATOR: dhat::Alloc = dhat::Alloc;

fn main() -> ExitCode {
    let _ = lcmd_gio::CRATE_NAME;
    // Started by ssh-add or ssh-keygen as their askpass program (see
    // lcmd_core::network::ssh): hand over the passphrase lcmd piped in.
    if std::env::var_os(lcmd_core::network::ssh::ASKPASS_ENV).is_some_and(|value| value == "1") {
        let answered = lcmd_core::network::ssh::run_askpass(
            &mut std::io::stdin().lock(),
            &mut std::io::stdout().lock(),
        );
        return if answered.is_ok() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    diagnostics::install_hooks();
    let cli = cli::Cli::parse();
    if cli.version {
        println!("lcmd {}", lcmd_core::VERSION);
        return ExitCode::SUCCESS;
    }
    // Before GTK starts and before lcmd registers on D-Bus.
    window::input_method::restart_without_module(cli.no_native_input);

    let cwd = std::env::current_dir().unwrap_or_else(|_| "/".into());
    let (initial, errors) = cli.initial(&cwd);
    for error in errors {
        eprintln!("lcmd: {error}");
    }
    application::run(application::AppOptions {
        self_test: cli.self_test,
        screenshot: cli.screenshot,
        config_dir: cli.config_dir,
        initial,
        scenario: cli.scenario,
        diagnostics: cli.diagnostics,
        no_native_input: cli.no_native_input,
    })
}

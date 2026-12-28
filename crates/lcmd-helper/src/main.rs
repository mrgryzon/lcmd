//! `lcmd-helper`: local file operations for lcmd with the rights it was started
//! with (root, through `pkexec`), so the GTK interface never runs as root.
//!
//! It serves the requests of `lcmd_core::elevate::helper::protocol` from stdin and
//! answers on stdout until stdin closes; diagnostics go to stderr. It takes no
//! arguments, reads no configuration and never runs another program; see
//! `lcmd_core::elevate::helper` for the security model.

use std::io;
use std::process::ExitCode;

fn main() -> ExitCode {
    if std::env::args_os().len() > 1 {
        eprintln!(
            "lcmd-helper takes no arguments; lcmd starts it and talks to it over its standard input and output"
        );
        return ExitCode::from(2);
    }
    match lcmd_core::elevate::helper::serve(io::stdin().lock(), io::stdout()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("lcmd-helper: {error}");
            ExitCode::FAILURE
        }
    }
}

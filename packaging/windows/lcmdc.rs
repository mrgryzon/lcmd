//! Console launcher for lcmd on Windows (`lcmdc.exe`).
//!
//! `lcmd.exe` is a GUI-subsystem program: started from a terminal it cannot
//! print. This tiny console program starts the `lcmd.exe` next to it with the
//! same arguments and the terminal's standard handles, waits for it and
//! returns its exit code, so that `lcmdc --version` and `lcmdc --self-test`
//! work in `cmd.exe` and PowerShell. Built by `cargo xtask dist-msi` with plain
//! `rustc` (it is not part of the Cargo workspace).

use std::process::{Command, ExitCode};

fn main() -> ExitCode {
    let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(std::path::Path::to_path_buf))
    else {
        eprintln!("lcmdc: cannot locate itself");
        return ExitCode::from(2);
    };
    match Command::new(dir.join("lcmd.exe"))
        .args(std::env::args_os().skip(1))
        .status()
    {
        Ok(status) => {
            let code = status.code().unwrap_or(1);
            ExitCode::from(u8::try_from(code & 0xff).unwrap_or(1))
        }
        Err(error) => {
            eprintln!("lcmdc: cannot start lcmd.exe: {error}");
            ExitCode::from(2)
        }
    }
}

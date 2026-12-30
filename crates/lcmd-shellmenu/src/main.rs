//! `lcmd-shellmenu.exe`: shows the context menu of the Windows shell for lcmd,
//! which starts it for one menu (see the library of this crate). It is a
//! program without a console: with one, each menu would open an empty terminal
//! window that takes the keyboard.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
#[allow(unsafe_code)]
mod shell;

#[cfg(windows)]
fn main() {
    shell::run();
}

/// Only Windows has this menu.
#[cfg(not(windows))]
fn main() {}

//! The context menu of the Windows shell, shown for lcmd by a program of its
//! own, `lcmd-shellmenu.exe`.
//!
//! The entries of that menu come from other programs, whose libraries run in
//! the process that shows it. One that crashes or hangs takes the helper down,
//! not lcmd. The dialogs and the copies started from the menu live in that
//! process too, so it stays until they are over, also after lcmd's end.
//!
//! - [`protocol`]: what lcmd writes to the helper's standard input and what the
//!   helper answers on its standard output, with the checks of both;
//! - [`rules`]: when the helper closes its menu and when it may end;
//! - [`client`]: lcmd's side: starts a helper and reports what becomes of it.
//!
//! The menu itself is in the program (`src/shell.rs`), the only place with
//! `unsafe` code.

pub mod client;
pub mod protocol;
pub mod rules;

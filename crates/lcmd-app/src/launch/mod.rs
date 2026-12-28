//! Starting other programs and opening locations: launch context, Open with, running programs, command-line arguments and `FileManager1`.

pub(crate) mod dbus_service;
#[cfg(test)]
#[path = "tests/mod.rs"]
pub(crate) mod gui_tests;
pub(crate) mod launch_context;
pub(crate) mod open;
pub(crate) mod open_rule;
pub(crate) mod open_with;
pub(crate) mod run_program;
pub(crate) mod slow_lookup;

//! Commands: the catalog (menus, toolbar, palette), shortcuts and the command line. The files of the library crate (`command_line`, `command_surfaces`, `palette_match`, `palette_terms`) are included by `lib.rs`.

pub(crate) mod command_palette;
pub(crate) mod dynamic_run;
#[cfg(test)]
#[path = "tests/mod.rs"]
pub(crate) mod gui_tests;
pub(crate) mod shortcuts;
pub(crate) mod user_command_ui;
pub(crate) mod user_commands;
pub(crate) mod user_scripts;

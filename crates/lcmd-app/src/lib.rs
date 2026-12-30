// The modules of the library are the ones that integration tests and the
// binary share; their files live in the folder of their area.
#[path = "commands/command_line.rs"]
pub mod command_line;
#[path = "commands/command_surfaces.rs"]
pub mod command_surfaces;
#[path = "commands/dynamic_commands.rs"]
pub mod dynamic_commands;
#[path = "terminal/external_terminal.rs"]
pub mod external_terminal;
#[path = "panel/filter_indicator.rs"]
pub mod filter_indicator;
pub mod i18n;
#[path = "commands/palette_match.rs"]
pub mod palette_match;
#[path = "commands/palette_terms.rs"]
pub mod palette_terms;
#[cfg(all(test, unix))]
#[path = "tests/patience.rs"]
mod patience;
#[path = "terminal/shell_integration.rs"]
pub mod shell_integration;
#[cfg(embedded_terminal)]
#[path = "terminal/term/mod.rs"]
pub mod term;
#[cfg(embedded_terminal)]
#[path = "terminal/terminal.rs"]
pub mod terminal;
#[cfg(embedded_terminal)]
#[path = "terminal/wsl.rs"]
mod wsl_shell;

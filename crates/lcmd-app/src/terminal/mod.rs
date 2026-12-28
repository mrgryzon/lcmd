//! The embedded terminal and shell integration. The files of the library crate (`terminal`, `term/`, `external_terminal`, `shell_integration`) are included by `lib.rs`; this module only holds the GUI tests of the binary.

#[cfg(test)]
#[path = "tests/mod.rs"]
pub(crate) mod gui_tests;

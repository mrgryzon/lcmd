#[cfg(all(test, unix, embedded_terminal))]
pub(crate) mod builtin_terminal_tests;
#[cfg(all(test, embedded_terminal))]
pub(crate) mod shell_picker_tests;

#[cfg(test)]
pub(crate) mod command_palette_tests;
#[cfg(test)]
pub(crate) mod dynamic_commands_tests;
#[cfg(test)]
pub(crate) mod shortcuts_window_tests;
#[cfg(all(test, unix))]
pub(crate) mod slow_start_tests;
#[cfg(test)]
pub(crate) mod user_commands_tests;

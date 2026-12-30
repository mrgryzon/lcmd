#[cfg(test)]
pub(crate) mod about_tests;
#[cfg(test)]
pub(crate) mod auto_panels_tests;
#[cfg(test)]
pub(crate) mod close_tests;
#[cfg(test)]
pub(crate) mod default_toolbar_tests;
#[cfg(test)]
pub(crate) mod dialog_focus_tests;
#[cfg(test)]
pub(crate) mod dialog_layout_tests;
#[cfg(all(test, not(windows)))]
pub(crate) mod divider_tests;
#[cfg(test)]
pub(crate) mod help_tests;
#[cfg(test)]
pub(crate) mod idle_tests;
#[cfg(all(test, windows))]
pub(crate) mod ime_focus_tests;
#[cfg(test)]
pub(crate) mod inline_tools_tests;
#[cfg(test)]
pub(crate) mod late_tab_tests;
#[cfg(test)]
pub(crate) mod locked_tab_tests;
#[cfg(all(test, not(windows)))]
pub(crate) mod logout_tests;
#[cfg(test)]
pub(crate) mod low_window_tests;
#[cfg(test)]
pub(crate) mod many_marks_tests;
#[cfg(test)]
pub(crate) mod moved_tab_tests;
#[cfg(test)]
pub(crate) mod new_window_tests;
#[cfg(test)]
pub(crate) mod notice_tests;
#[cfg(test)]
pub(crate) mod quick_tour_tests;
#[cfg(test)]
pub(crate) mod quit_tests;
#[cfg(test)]
pub(crate) mod saved_folder_tests;
#[cfg(test)]
pub(crate) mod session_autosave_tests;
#[cfg(all(test, target_os = "linux"))]
pub(crate) mod shutdown_tests;
#[cfg(test)]
pub(crate) mod slow_gone_tests;
#[cfg(test)]
pub(crate) mod startup_focus_tests;
#[cfg(test)]
pub(crate) mod tab_title_tests;
#[cfg(all(test, embedded_terminal, target_os = "linux"))]
pub(crate) mod terminal_quit_tests;
#[cfg(test)]
pub(crate) mod update_tests;
#[cfg(test)]
pub(crate) mod watch_rest_tests;
#[cfg(test)]
pub(crate) mod window_state_tests;

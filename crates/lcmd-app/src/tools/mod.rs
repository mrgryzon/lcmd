//! Tools with their own windows or panel views: multi-rename, disk usage, duplicates, Git and branch views, trash view, comparing and file comments.

pub(crate) mod branch_view;
pub(crate) mod comments_ui;
pub(crate) mod compare_commands;
pub(crate) mod duplicates_view;
pub(crate) mod file_list_ui;
pub(crate) mod git_view;
#[cfg(test)]
#[path = "tests/mod.rs"]
pub(crate) mod gui_tests;
pub(crate) mod multi_rename;
mod multi_rename_keys;
mod multi_rename_preview;
pub(crate) mod multi_rename_split;
pub(crate) mod owner_names;
pub(crate) mod trash_view;
pub(crate) mod usage_view;

//! The Places popup and history: bookmarks, drives, mounts and the rows of the popup.

pub(crate) mod bookmarks;
#[cfg(not(windows))]
pub(crate) mod busy;
pub(crate) mod drives;
#[cfg(test)]
#[path = "tests/mod.rs"]
pub(crate) mod gui_tests;
pub(crate) mod mounts;
pub(crate) mod navigation;
pub(crate) mod user_folders;
pub(crate) mod volume_cache;

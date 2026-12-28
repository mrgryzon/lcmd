//! Archives and disk images in the window: opening members, password and certificate prompts, names that had to be changed.

pub(crate) mod archive_names;
pub(crate) mod archive_open;
pub(crate) mod archive_password;
pub(crate) mod efs_certificate;
#[cfg(test)]
#[path = "tests/mod.rs"]
pub(crate) mod gui_tests;

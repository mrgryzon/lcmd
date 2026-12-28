#[cfg(test)]
pub(crate) mod viewer_tests;
// The chooser tests rely on the freedesktop application database (XDG data
// directories, desktop entries), which Windows does not have.
#[cfg(all(test, unix))]
pub(crate) mod local_special_view_tests;

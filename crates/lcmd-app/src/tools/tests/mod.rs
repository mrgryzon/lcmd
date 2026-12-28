#[cfg(all(test, target_os = "linux"))]
pub(crate) mod comments_tests;
#[cfg(test)]
pub(crate) mod compare_commands_tests;
#[cfg(all(test, unix))]
pub(crate) mod disk_usage_tests;
#[cfg(all(test, unix))]
pub(crate) mod duplicates_tests;
#[cfg(all(test, unix))]
pub(crate) mod file_list_tests;
#[cfg(all(test, unix))]
pub(crate) mod git_status_tests;
#[cfg(test)]
pub(crate) mod multi_rename_tests;
#[cfg(all(test, unix))]
pub(crate) mod owner_column_tests;

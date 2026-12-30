#[cfg(all(test, target_os = "linux"))]
pub(crate) mod cancel_scan_tests;
#[cfg(test)]
pub(crate) mod checksum_tests;
#[cfg(test)]
pub(crate) mod coding_tests;
#[cfg(all(test, target_os = "linux"))]
pub(crate) mod conflict_answers_tests;
#[cfg(all(test, target_os = "linux"))]
pub(crate) mod copy_here_tests;
#[cfg(all(test, target_os = "linux"))]
pub(crate) mod delete_read_only_tests;
#[cfg(test)]
pub(crate) mod destination_tests;
#[cfg(all(test, unix))]
pub(crate) mod error_all_tests;
#[cfg(test)]
pub(crate) mod error_details_tests;
#[cfg(all(test, unix))]
pub(crate) mod failure_details_tests;
#[cfg(all(test, unix))]
pub(crate) mod follow_symlinks_tests;
#[cfg(test)]
pub(crate) mod free_space_tests;
#[cfg(test)]
pub(crate) mod history_entry_tests;
#[cfg(test)]
pub(crate) mod jobs_list_tests;
#[cfg(all(test, target_os = "linux"))]
pub(crate) mod name_question_tests;
#[cfg(test)]
pub(crate) mod new_disk_image_tests;
#[cfg(test)]
pub(crate) mod pack_tests;
#[cfg(test)]
pub(crate) mod paste_content_tests;
#[cfg(test)]
pub(crate) mod policy_ui_tests;
#[cfg(test)]
pub(crate) mod progress_announce_tests;
#[cfg(test)]
pub(crate) mod quick_commands_tests;
#[cfg(all(test, target_os = "linux"))]
pub(crate) mod quick_transfer_tests;
#[cfg(test)]
pub(crate) mod reconnect_retry_tests;
#[cfg(test)]
pub(crate) mod rename_mask_tests;
#[cfg(all(test, target_os = "linux"))]
pub(crate) mod rename_tests;
#[cfg(test)]
pub(crate) mod server_dead_tests;
#[cfg(test)]
pub(crate) mod shared_jobs_tests;
#[cfg(test)]
pub(crate) mod split_tests;
#[cfg(all(test, unix))]
pub(crate) mod target_folder_tests;
#[cfg(all(test, target_os = "linux"))]
pub(crate) mod trash_tests;
#[cfg(all(test, target_os = "linux"))]
pub(crate) mod undo_tests;
#[cfg(all(test, target_os = "linux"))]
pub(crate) mod unfinished_tests;
#[cfg(all(test, unix))]
pub(crate) mod unpack_batch_tests;
#[cfg(test)]
pub(crate) mod unpack_folders_tests;

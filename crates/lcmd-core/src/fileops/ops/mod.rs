use crate::Mask;
use crate::jobs::ConflictPolicy;

pub mod archive;
pub mod link;
pub mod native_copy;
pub mod new_file;
pub mod new_image;
pub mod pack_spec;
mod restore;
pub use archive::{
    AddToArchive, DeleteFromZip, Pack, PackFormat, PackOptions, PluginPack, TestArchive, Unpack,
    set_local_utc_offset,
};
pub use link::{
    Link, LinkError, LinkItem, LinkKind, PlanError as LinkPlanError, TargetStyle, create_link,
    link_privilege_message, plan_links,
};
pub use restore::Restore;
pub(crate) use restore::job_trash;
pub(crate) use space::NAMED_FILES;
mod blocked;
pub(crate) mod conflict;
mod copy;
mod delete;
pub(crate) mod durable;
mod filtered;
mod folder_attributes;
mod follow;
mod helper_look;
pub(crate) mod in_place;
#[cfg(test)]
mod in_place_tests;
mod late;
mod locations;
mod merge;
mod mkdir;
mod move_op;
pub mod name_mask;
mod not_recycled;
pub(crate) mod owner;
mod remembered;
mod rename;
pub(crate) mod replacing;
mod same;
mod space;
mod target_folders;
#[cfg(test)]
mod tests;
mod transfer;
pub(crate) use conflict::{Compared, rule_allows};
pub use copy::{Copy, CopyOperation};
pub(crate) use delete::TRASH_AT_ONCE;
pub use delete::{Delete, DeleteOperation};
use filtered::is_single_component;
pub(crate) use filtered::{auto_rename, source_name};
pub(crate) use folder_attributes::{FolderAttributes, not_kept};
pub use locations::remote_folder_chain;
pub use mkdir::{Mkdir, MkdirOperation};
use move_op::remove_moved_source;
pub use move_op::{Move, MoveOperation};
pub(crate) use remembered::Remembered;
pub use rename::{Rename, RenameOperation};
pub(crate) use target_folders::TargetFolders;
pub use transfer::rename_sibling;
#[cfg(unix)]
pub(crate) use transfer::settable;
use transfer::{CopyDest, copy_location_recursive_with_vfs, metadata_summary};
pub(crate) use transfer::{
    concerns_entry_only, metadata_summary_with_vfs, metadata_text, move_into_place,
    temporary_remote_sibling,
};

/// Default copy buffer: 1 MiB.
pub const DEFAULT_BUFFER_SIZE: usize = 1024 * 1024;

/// Converts `file_ops.buffer_size_kib` to a buffer size in bytes, kept within
/// 64 KiB and 64 MiB (the Preferences range) so a bad value cannot make
/// copying crawl or exhaust memory.
#[must_use]
pub fn clamp_buffer_size(kib: u32) -> usize {
    (kib as usize).clamp(64, 64 * 1024) * 1024
}

#[derive(Clone, Debug)]
pub struct CopyOptions {
    pub preserve_permissions: bool,
    pub preserve_times: bool,
    /// With `preserve_permissions`: keep all but what would stop a later copy over
    /// this one. On Windows, where they are the attributes, that is Read-only (FAT
    /// and exFAT refuse to delete a read-only file); elsewhere a read-only folder,
    /// which its owner may go on writing into. A read-only file can be replaced
    /// there and stays read-only.
    pub without_read_only: bool,
    pub follow_symlinks: bool,
    pub verify: bool,
    /// Size in bytes of the read/write buffer of the userspace copy and verify
    /// loops (`file_ops.buffer_size_kib`); see [`clamp_buffer_size`].
    pub buffer_size: usize,
    pub exact_destination: bool,
    /// A name mask (`*.bak`, see [`name_mask::apply_name_mask`]) for the names of
    /// the top-level sources inside the target folder, which must exist. Files
    /// inside copied folders keep their names. Ignored with `exact_destination`.
    pub rename_mask: Option<String>,
    /// A top-level source that is already in the target folder (a paste or a
    /// drop into its own folder) becomes a copy with a free name, `name
    /// (1).ext`, without a question.
    pub duplicate_in_place: bool,
    pub conflict_policy: ConflictPolicy,
    /// Ask about what cannot be replaced (a file onto a folder, an item onto
    /// itself) when `conflict_policy` or an answer for all cannot be carried
    /// out on it. Off for a synchronization, whose two sides keep their names.
    pub ask_blocked: bool,
    pub mask: Option<Mask>,
    /// Let the kernel copy local file data (reflink, then `copy_file_range`).
    /// Off means the plain userspace read/write loop.
    pub native_copy: bool,
    pub native_strategy: native_copy::Strategy,
    /// Commit local destination files to storage while copying (fdatasync every
    /// few MiB and fsync at the end) so progress follows what the destination
    /// accepted. `None` decides per file: only on network and FUSE filesystems,
    /// where the page cache otherwise swallows the whole file in seconds and
    /// `close` blocks for minutes. Local disks keep the fast buffered path.
    pub sync_destination: Option<bool>,
    /// Tally of the methods used, shared by clones of these options.
    pub method_counts: std::sync::Arc<native_copy::MethodCounts>,
    /// Set when the user chose to skip the files the destination cannot store
    /// because of their size (`space::confirm_room`): such a file is left out
    /// and reported instead of asked about, one by one. Shared by clones.
    pub skip_too_large: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Default for CopyOptions {
    fn default() -> Self {
        Self {
            preserve_permissions: false,
            preserve_times: true,
            without_read_only: false,
            follow_symlinks: false,
            verify: false,
            buffer_size: DEFAULT_BUFFER_SIZE,
            exact_destination: false,
            rename_mask: None,
            duplicate_in_place: false,
            conflict_policy: ConflictPolicy::Ask,
            ask_blocked: true,
            mask: None,
            native_copy: true,
            native_strategy: native_copy::Strategy::default(),
            sync_destination: None,
            method_counts: std::sync::Arc::default(),
            skip_too_large: std::sync::Arc::default(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct MoveOptions {
    pub copy_options: CopyOptions,
}

#[derive(Clone, Debug)]
pub struct DeleteOptions {
    pub recursive: bool,
    pub mode: crate::jobs::DeleteMode,
}

impl Default for DeleteOptions {
    fn default() -> Self {
        Self {
            recursive: true,
            mode: crate::jobs::DeleteMode::Permanent,
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod blocker_question_tests;

#[cfg(all(test, windows))]
mod blocker_windows_tests;

#[cfg(test)]
mod error_policy_tests;

#[cfg(all(test, target_os = "linux"))]
mod read_only_delete_tests;

#[cfg(test)]
mod blocked_tests;
#[cfg(test)]
mod case_move_tests;

#[cfg(test)]
mod comment_sync_tests;

#[cfg(test)]
mod leftover_tests;

#[cfg(test)]
mod server_fault_tests;

#[cfg(test)]
mod conflict_tests;

#[cfg(all(test, target_os = "linux"))]
pub(crate) mod fault_tests;

#[cfg(all(test, target_os = "linux"))]
mod late_tests;

#[cfg(all(test, target_os = "linux"))]
mod late_name_tests;

#[cfg(all(test, target_os = "linux"))]
mod replacing_tests;

#[cfg(all(test, unix))]
mod folder_attributes_tests;
#[cfg(test)]
mod merge_tests;

#[cfg(all(test, unix))]
mod same_tests;

#[cfg(all(test, target_os = "linux"))]
mod same_elevated_tests;

#[cfg(all(test, target_os = "linux"))]
mod rename_elevated_tests;

#[cfg(test)]
mod rename_mask_tests;

#[cfg(all(test, target_os = "linux"))]
mod rename_failure_tests;

#[cfg(all(test, target_os = "linux"))]
mod mkdir_failure_tests;

#[cfg(test)]
mod progress_tests;

#[cfg(test)]
mod space_tests;

#[cfg(all(test, unix))]
mod follow_tests;

#[cfg(test)]
mod cancel_scan_tests;

#[cfg(test)]
mod duplicate_in_place_tests;
#[cfg(all(test, unix))]
mod refused_name_tests;

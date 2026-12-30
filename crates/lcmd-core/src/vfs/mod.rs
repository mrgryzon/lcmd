//! File systems: the [`Vfs`] interface and the types around it come from
//! `lcmd-vfs` (re-exported here under their old paths), the archive formats
//! from `lcmd-formats` (`vfs::archive`, `vfs::rar`); this module adds the
//! backends that need the rest of core (local files, memory, branch views) and
//! the registry that routes a location to its backend.

pub mod branch;
pub mod local;
pub mod memory;
pub mod plugin;
pub mod registry;
pub mod unsupported;

pub use lcmd_formats::{archive, rar};

pub use archive::{ArchiveFormat, ArchiveVfs, is_archive_name};
pub use branch::{
    BRANCH_DEPTH_LIMIT, BRANCH_ENTRY_LIMIT, BRANCH_ID_PREFIX, BranchLimits, BranchSummary,
    BranchVfs, is_branch_location, relative_path, result_path, walk_branch,
};
pub use lcmd_vfs::info;
pub use lcmd_vfs::info::{
    CaseSensitivity, DirectoryModel, FsInfo, FsKind, FsTraits, HiddenModel, NameLength,
    NameProblem, NameRules, PathStyle, PermissionModel, ReadOnlyReason, WINDOWS_FORBIDDEN_CHARS,
    WINDOWS_RESERVED_NAMES,
};
pub use lcmd_vfs::listing;
pub use lcmd_vfs::vfs::{
    CancelToken, DirectorySize, ListingDelta, ReadOnlyFolders, ReadSeek, TrashArrivals, Vfs,
    VfsCaps, WriteOpts, calculate_directory_size, closes_to_others, mode_while_written,
};
pub use local::{LocalVfs, MountDetails};
pub(crate) use local::{refuse_endless, refuse_mounted};
pub use memory::{DroppedRows, MemoryVfs, follow_renames};
pub use registry::{RemoteSchemes, VfsRegistry, uri_scheme};
pub use unsupported::{UnsupportedVfs, error_message};

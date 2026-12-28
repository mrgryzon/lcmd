//! Tools: search, synchronisation, duplicates, disk usage, comparison, multi-rename, viewer, metadata readers and the Git service.
//!
//! Every module here is re-exported at the crate root under its old path
//! (`lcmd_core::ops`, `crate::state`, …).

pub mod diff;
pub mod disk_usage;
pub mod duplicates;
pub mod file_list;
pub mod folder_size;
pub mod git;
pub mod mark_conditions;
pub mod metadata;
pub mod owner;
pub mod plugin_fields;
pub mod plugin_viewer;
pub mod quick_compare;
pub mod rename;
pub mod results_check;
pub mod search;
pub mod sync;
pub mod viewer;

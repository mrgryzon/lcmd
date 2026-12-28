//! File operations: copy/move/delete/pack/unpack, the job manager, undo, trash, splitting, checksums, comments and the checks they share.
//!
//! Every module here is re-exported at the crate root under its old path
//! (`lcmd_core::ops`, `crate::state`, …).

pub mod checksum;
pub mod coding;
pub mod comments;
pub mod failure_text;
pub(crate) mod fault;
pub mod jobs;
pub(crate) mod left_out_links;
pub mod names;
pub mod open_temp;
pub mod ops;
pub mod perms;
pub mod plain_error;
pub mod plugin_command;
pub mod policy;
pub mod save;
pub mod split;
pub mod trash;
pub mod undo;
pub mod unfinished;

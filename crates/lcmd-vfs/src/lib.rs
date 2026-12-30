//! The base types every other lcmd crate builds on: [`Location`] and [`Entry`],
//! [`VfsError`], the [`Vfs`] trait with the description of a file system
//! ([`FsInfo`]), property keys, translation hooks ([`i18n`]) and a few helpers
//! they need. No GTK, `GLib` or GIO, and no dependency on the other lcmd crates:
//! `lcmd-formats` and `lcmd-core` (and through it the app) depend on this one.
//!
//! `lcmd-core` re-exports these modules under their old paths
//! (`lcmd_core::location`, `lcmd_core::vfs::info`, …).
#![cfg_attr(not(windows), forbid(unsafe_code))]
#![allow(
    clippy::cast_precision_loss,
    clippy::missing_errors_doc,
    clippy::must_use_candidate,
    clippy::struct_excessive_bools,
    clippy::too_many_lines
)]

pub mod denial;
pub mod diagnosis;
pub mod entry;
pub mod error;
pub mod file_id;
pub mod host_env;
pub mod i18n;
pub mod info;
pub mod job_scope;
pub mod listing;
pub mod local;
pub mod location;
pub mod plural;
pub mod probe;
pub mod property;
pub mod secret;
pub mod shown;
pub mod temp;
pub mod time;
pub mod units;
pub mod vfs;
pub mod wording;

pub use entry::{Attrs, Entry, EntryKey, EntryKind, Listing};
pub use error::{CertificateNeeded, HelperError, PasswordError, ReadOnlyFoldersError, VfsError};
pub use info::{
    CaseSensitivity, DirectoryModel, FsInfo, FsKind, FsTraits, HiddenModel, NameLength,
    NameProblem, NameRules, PathStyle, PermissionModel, ReadOnlyReason,
};
pub use location::{Location, VirtualId};
pub use property::{Properties, PropertyDescriptor, PropertyKey, PropertyType, PropertyValue};
pub use shown::shown_name;
pub use vfs::{CancelToken, ReadOnlyFolders, ReadSeek, TrashArrivals, Vfs, VfsCaps, WriteOpts};

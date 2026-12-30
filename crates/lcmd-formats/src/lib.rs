//! Archives, disc images, disk images, file systems, volume managers and
//! encrypted volumes that lcmd reads (and, for some, writes): everything that
//! parses bytes of untrusted files. Each format is an
//! [`archive::ArchiveFormat`]; [`archive::ArchiveVfs`] browses them as folders
//! through the [`Vfs`](lcmd_vfs::Vfs) interface.
//!
//! The crate depends on `lcmd-vfs` only (no GTK, `GLib` or GIO, and not on
//! `lcmd-core`, which registers the formats in its `VfsRegistry`, applies the
//! extraction checks of file operations and re-exports these modules under
//! their old paths: `lcmd_core::vfs::archive`, `lcmd_core::code_page`, …).
#![cfg_attr(not(windows), forbid(unsafe_code))]
#![allow(
    clippy::cast_precision_loss,
    clippy::missing_errors_doc,
    clippy::must_use_candidate,
    clippy::struct_excessive_bools,
    clippy::too_many_lines
)]

pub mod archive;
mod charset;
pub mod code_page;
pub mod coding;
pub mod config;
pub use lcmd_vfs::host_env;
pub mod image;
pub mod links;
pub mod rar;
#[doc(hidden)]
pub mod tar_headers;
pub mod time;

pub use config::{ArchivesConfig, ZipNameEncoding};

// The base types, under the paths the readers used inside lcmd-core.
pub(crate) use lcmd_vfs::secret::{self, Password};
pub(crate) use lcmd_vfs::{
    Location, PasswordError, VfsError, entry, error, file_id, i18n, location, n_, property, units,
    vfs,
};

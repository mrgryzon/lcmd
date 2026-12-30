//! Cloud object stores as an lcmd file system: Amazon S3 (and S3-compatible
//! servers such as `MinIO`, Backblaze B2, Wasabi, Cloudflare R2) and Azure
//! Blob Storage, through the `object_store` crate.
//!
//! [`CloudVfs`] is one [`Vfs`](lcmd_core::Vfs) for the `s3:`, `azure:` and
//! `az:` schemes (see [`lcmd_core::network::CloudUri`] for the URI form). It
//! owns a small Tokio runtime; every call blocks the calling thread on it, so
//! it must only be used from worker threads (listings, jobs), never from the
//! GTK main loop. Cancellation tokens abort the request in flight.
//!
//! **Folders.** Object stores have no folders: a listing with the delimiter
//! `/` shows common key prefixes as folders, and "New folder" writes an empty
//! marker object `prefix/` (as the S3 console and the Azure portal do; through
//! the small REST client in `rest`, since `object_store` paths cannot end with
//! `/`). A folder disappears when its last object is deleted (unless it has a
//! marker). Renaming copies every object and deletes the originals: it is not
//! atomic.
//!
//! **Account level.** A location without a bucket or container (`s3:///`,
//! `azure://account/`) lists the buckets or containers of the account as
//! folders; creating a folder there creates a bucket or container, deleting
//! one deletes it (an S3 bucket is emptied first).
//!
//! [`releases`] holds the one request that has nothing to do with stores:
//! the update check.
//!
//! **Credentials.** A bucket or container is reached anonymously unless the
//! app configured it ([`CloudVfs::configure`]) from a saved location: keys
//! (the secret comes from the keyring or the encrypted settings store) or,
//! when the user chose it, the environment. URIs never carry credentials.

#![allow(clippy::missing_errors_doc, clippy::must_use_candidate)]

mod config;
mod error;
mod hier;
mod io;
pub mod releases;
mod rest;
mod vfs;

pub use config::{CloudConfig, CloudCredentials, Timeouts};
pub use error::{detail_of, refused_secret};
pub use vfs::{CloudVfs, Tuning};

/// The `object_store` interface, for tests and other stores plugged in with
/// [`CloudVfs::insert_store`].
pub use object_store;

#[cfg(test)]
#[path = "blob_hns_tests.rs"]
mod blob_hns_tests;
#[cfg(test)]
#[path = "hier_tests.rs"]
mod hier_tests;

#[cfg(test)]
#[path = "tests.rs"]
mod cloud_tests;

//! The plugin protocol of the lcmd file manager: what lcmd and a plugin (a
//! separate program) say to each other over the plugin's standard input and
//! output. The specification is `docs/PLUGIN_PROTOCOL.md`; this crate is its
//! types, used by both sides:
//!
//! - [`frame`]: the binary frames, with their limits;
//! - [`message`]: the JSON messages, error codes and method parameters;
//! - [`archive`]: archive types in the manifest, and the `archive.` methods;
//! - [`archive_write`]: writing them;
//! - [`filesystem`]: file systems in the manifest, and the `filesystem.` methods;
//! - [`metadata`]: metadata providers in the manifest, and `metadata.read`;
//! - [`command`]: commands in the manifest, and `command.run`;
//! - [`viewer`]: viewer providers in the manifest, and the `viewer.` methods;
//! - [`form`]: fields of forms and settings, and the method `form`;
//! - [`credit`]: the flow control of data streams;
//! - [`manifest`]: the file `plugin.toml`.
//!
//! It depends on no other lcmd crate. Plugin authors normally use the
//! `lcmd-plugin` crate instead.
#![allow(clippy::missing_errors_doc, clippy::must_use_candidate)]

pub mod archive;
pub mod archive_write;
pub mod command;
pub mod credit;
pub mod filesystem;
pub mod form;
pub mod frame;
pub mod manifest;
pub mod message;
pub mod metadata;
pub mod viewer;

pub use credit::{ReceiveCredit, SendCredit};
pub use frame::{Frame, FrameError, FrameKind};
pub use manifest::{Manifest, ManifestError, Program};
pub use message::{ErrorCode, ErrorReply, Message};

/// The protocol version of this crate.
pub const PROTOCOL_VERSION: u32 = 1;
/// The request id of the handshake.
pub const HELLO_ID: u32 = 1;
/// The first request id of a plugin; lcmd's are 1 to the one before.
pub const FIRST_PLUGIN_ID: u32 = 0x8000_0000;
/// The most requests lcmd has open with a plugin.
pub const MAX_REQUESTS: usize = 32;
/// The most requests of its own a plugin may have open.
pub const MAX_PLUGIN_REQUESTS: usize = 16;

//! Finds plugins, starts them and talks to them. A plugin is a separate
//! program; the protocol is `docs/PLUGIN_PROTOCOL.md`, its types are in
//! `lcmd-plugin-protocol` (re-exported as [`protocol`]).
//!
//! [`PluginHost`] is the entry point: it lists the plugins of the folders it was
//! given and sends them requests ([`PluginHost::call`], [`PluginHost::open`]).
//! Each plugin has at most one process, started by the first request and stopped
//! when idle. A process has four threads of lcmd: one writes to it, one reads its
//! answers, one keeps the end of its standard error, and one watches it (time
//! limits, idle stop, its end). Data has credit, so the reading thread never
//! waits for whoever reads the answers.
//!
//! **Trust:** a plugin runs with all rights of the user. The host starts whatever
//! it is asked for; whether the user has allowed a plugin is for the caller to
//! check first. What a plugin returns is untrusted.
//!
//! No GTK, `GLib` or GIO; below `lcmd-formats`, so that archive types can use it.
//! `lcmd-core` re-exports it as `lcmd_core::plugins`, with the folders of this
//! system.
#![allow(
    clippy::missing_errors_doc,
    clippy::must_use_candidate,
    clippy::struct_excessive_bools
)]

mod call;
mod connection;
mod discover;
mod error;
mod host;
mod launch;
mod text;

pub use lcmd_plugin_protocol as protocol;

pub use call::{Abandoned, Call, CallReader, Callbacks, Event, NoCallbacks, PluginSettings};
pub use discover::{FoundPlugin, Origin, PluginFolder, find_plugins};
pub use error::{PluginError, Problem};
pub use host::{HostOptions, PluginHost, Status, Times};
pub use launch::{AdoptTree, ProcessTree, program_problem};
pub use text::clean as clean_text;

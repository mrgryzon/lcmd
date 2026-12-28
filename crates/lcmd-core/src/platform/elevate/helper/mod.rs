//! The elevation helper: local file operations with administrator rights in a
//! small separate process, so the GTK interface never runs as root.
//!
//! # Pieces
//!
//! - [`protocol`]: the framed, versioned request and response messages.
//! - [`server`]: the request loop the `lcmd-helper` binary runs on its stdin and
//!   stdout ([`serve`]); generic over the streams, so tests run it in-process.
//! - [`client`]: [`HelperConnection`] (any pair of streams; the helper's pipes in
//!   production) and [`HelperVfs`], a [`crate::Vfs`] for local paths that forwards
//!   every operation to the helper. Copies between two elevated local paths run as
//!   one [`protocol::Request::CopyFile`] inside the helper (reflink, then
//!   `copy_file_range`), never through lcmd.
//! - [`launch`]: starts the helper program (in the app: through `pkexec`) and
//!   connects to it ([`spawn_helper`]).
//!
//! # Security model
//!
//! The helper runs with the rights it was started with (root through `pkexec`,
//! after polkit asked for the password) and does exactly what lcmd asks over its
//! pipes. Only the process that started it holds the other end of the pipes; the
//! helper opens no socket, reads no other input and exits when its stdin closes.
//!
//! What it accepts is a closed set of file-system requests
//! ([`protocol::Request`]): list, stat, read and write files through handles it
//! gives out, create, remove, rename, copy, set times, change permissions, owner
//! and group. It never runs a program or a shell, never expands or interprets a
//! name (no globs, `~`, environment variables or URIs), and does not load
//! plugins or configuration. That keeps what a bug or a confused client can make
//! it do to plain file operations, which are reviewed here.
//!
//! Every input is checked before use: the frame lengths ([`protocol::MAX_HEADER`],
//! [`protocol::MAX_PAYLOAD`]) before anything is allocated, then the message itself
//! (unknown requests and fields of the wrong type are refused, a payload only
//! where data belongs), every path (absolute, no NUL byte, at most
//! [`protocol::MAX_PATH_BYTES`]), read sizes ([`protocol::MAX_CHUNK`]), the number
//! of open handles ([`server::MAX_HANDLES`]) and of requests running at once
//! ([`server::MAX_IN_FLIGHT`]). A request that fails a check is answered with
//! [`protocol::WireError::Invalid`] and nothing is done; a frame that cannot be
//! read ends the helper.
//!
//! What is copied belongs to root first. [`protocol::Request::Give`] gives it to
//! another owner, and only what the helper made itself (`created`), through a
//! descriptor: whatever a user puts under that name meanwhile is refused.
//!
//! What the helper lists, reads, writes, removes or changes it reaches through
//! open folders (`place`), and no link that another user could have put on the way
//! leads it out of what is that user's own.
//!
//! This is not a sandbox against a hostile lcmd: whoever can write arbitrary files
//! as root owns the machine anyway. Its purpose is that the privileged process is
//! small, has no GUI, no toolkit, no scripting and no archive parsers, and that
//! authentication stays with polkit.

pub mod client;
mod created;
pub mod launch;
mod place;
pub mod protocol;
pub mod server;

#[cfg(all(test, target_os = "linux"))]
mod created_tests;
#[cfg(all(test, target_os = "linux"))]
mod owner_tests;
#[cfg(all(test, target_os = "linux"))]
mod place_tests;
#[cfg(all(test, target_os = "linux"))]
pub(crate) mod routing_tests;
#[cfg(test)]
mod tests;

pub use client::{HelperConnection, HelperVfs};
pub use launch::{
    HELPER_PROGRAM, INSTALLED_HELPER, find_helper, helper_candidates, helper_path_next_to,
    spawn_helper,
};
pub use protocol::PROTOCOL_VERSION;
pub(crate) use protocol::{Given, Owner};
pub use server::serve;

pub use lcmd_vfs::HelperError;

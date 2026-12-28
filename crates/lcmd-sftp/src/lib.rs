//! lcmd's built-in SFTP client: `sftp://` locations as an lcmd file system
//! through a pure-Rust SSH implementation (`russh` on `ring` and `RustCrypto`,
//! `russh-sftp`), with no OpenSSL, libssh2 or system `ssh`.
//!
//! Windows has no `GVfs`, so SFTP always goes through this client there; on
//! Linux `GVfs` is the default and this client is a setting
//! (`network.sftp_builtin`).
//!
//! [`SftpVfs`] is one [`Vfs`](lcmd_core::Vfs) for the `sftp` scheme. It owns
//! a small Tokio runtime; every call blocks the calling thread on it, so it
//! must only be used from worker threads (listings, jobs), never from the
//! GTK main loop. Cancellation tokens abort the request in flight.
//!
//! **Connections.** One per user, host and port, shared by every panel and
//! job, with keepalives; a lost connection is made again (without asking
//! anything) by the next operation, which is then tried once more.
//!
//! **Login** ([`SftpVfs::connect`]), the agent first: the SSH agent's keys
//! (`SSH_AUTH_SOCK`; on Windows the OpenSSH agent pipe, then Pageant), then
//! the location's key file and `ssh`'s key files (`IdentitiesOnly`
//! honoured: then only the location's key, also among the agent's), a
//! passphrase asked only for a key the server accepts, then the password
//! and keyboard-interactive. Questions go to a [`Prompter`]; what the user
//! typed stays in memory for reconnections, never in a file.
//!
//! **Host keys**: OpenSSH `known_hosts` semantics (see
//! [`lcmd_core::network::known_hosts`]): a known key connects silently, an
//! unknown one is shown to the user (refusing is the default) and appended
//! to `known_hosts` when accepted, a changed or revoked one is refused.

#![allow(clippy::missing_errors_doc, clippy::must_use_candidate)]

mod agent;
mod connection;
mod error;
mod io;
mod login;
mod lsetstat;
mod settings;
mod uri;
mod vfs;

pub use login::{Answer, Attempts, ConnectError, LoggedIn, Login, NoPrompter, Prompt, Prompter};
pub use settings::{AgentSource, SshSettings, WINDOWS_AGENT_PIPE, default_identity_files};
pub use uri::{ConnKey, SftpUri};
pub use vfs::{Connected, SftpVfs, user_known_hosts};

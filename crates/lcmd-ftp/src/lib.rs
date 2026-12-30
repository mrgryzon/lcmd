//! lcmd's built-in FTP client: `ftp://`, `ftps://` and `ftpis://` locations as
//! an lcmd file system, with TLS through `rustls` and no system library.
//!
//! Windows has no `GVfs`, so FTP goes through this client there; on Linux
//! `GVfs` stays the default.
//!
//! [`FtpVfs`] is one [`Vfs`](lcmd_core::Vfs) for every server. It owns a small
//! Tokio runtime; every call blocks the calling thread on it, so it must only
//! be used from worker threads (listings, jobs), never from the GTK main loop.
//! A cancelled token ends the request in flight and its connection.
//!
//! **Addresses** mean what they mean to `GVfs`: `ftp` is not encrypted, `ftps`
//! is explicit TLS on port 21, `ftpis` implicit TLS on port 990; `ftps` with
//! port 990 is implicit TLS as well (see [`FtpUri`]). A server that does not
//! offer the encryption the address asks for is an error
//! ([`ConnectError::TlsNotOffered`], [`ConnectError::DataNotEncrypted`]), never
//! a reason to go on without.
//!
//! **Connections.** One per transfer, so a small pool per server (user, host,
//! port and protection), three by default ([`Options::max_connections`]);
//! panels can be used while a job copies. A server that allows fewer gets
//! fewer, and the operations wait for each other. A lost connection is made
//! again by the operation that finds out, once and without asking. Data
//! connections are passive only and always go to the host of the control
//! connection.
//!
//! **Login** ([`FtpVfs::connect`]): anonymous when no user is given, else the
//! password of the [`Login`] or one asked for with a [`Prompter`]. What the
//! user typed stays in memory for more connections, never in a file.
//!
//! **Certificates** are verified as the platform does it. One it does not
//! trust is shown ([`Prompt::Certificate`]) and can be accepted for now or for
//! good; then the one who answers stores its fingerprint ([`Answer::Trust`]).
//! Nothing but the greeting and `AUTH TLS` is exchanged before that. A data
//! connection must show the certificate of its control connection.
//!
//! **TLS sessions.** Servers want a data connection to resume the session of
//! the control connection (`ProFTPD` and vsftpd by default), as a proof that
//! both come from one client. A session of TLS 1.2 can be resumed any number
//! of times; with TLS 1.3 every ticket works once, and a server that hands out
//! one or two runs out of them after a few transfers. So TLS 1.2 is offered
//! first, and TLS 1.3 only to a server without 1.2, where a connection whose
//! tickets are used up is replaced.
//!
//! **Listings** are read with `MLSD` where the server has it, else with `LIST`,
//! whose format nothing defines: Unix and Windows styles are understood. A line
//! that is not understood fails the listing, rather than hiding a file from a
//! copy or a synchronization. Times of `LIST` are good to a day only. Entries
//! are passed on while the listing arrives; an error at any point, also after
//! some were passed on, says that the list is not complete.
//!
//! # Why no FTP library
//!
//! `suppaftp` 13.1 was tried against `ProFTPD` and vsftpd. It resumes TLS
//! sessions as well as this crate, that being the work of `rustls`, but has
//! the same trouble with TLS 1.3, which has to be solved with the choice of
//! the version and of the connection, below the library. It would have added
//! five crates; this client uses only crates lcmd has already. And
//! the parts lcmd is particular about would have been its own anyway: listings
//! where no line is lost, names as bytes, the server's words behind each
//! failure, limits on everything the server sends, cancelling, and the pool.

#![allow(clippy::missing_errors_doc, clippy::must_use_candidate)]

mod cache;
mod caps;
mod connection;
mod encoding;
mod error;
mod io;
mod listing;
mod login;
mod ops;
mod pool;
mod reply;
mod session;
mod stream;
mod time;
mod tls;
mod uri;
mod vfs;

pub use encoding::NameEncoding;
pub use login::{
    Answer, CertificateInfo, CertificateProblem, ConnectError, Fingerprint, Login, NoPrompter,
    Prompt, Prompter,
};
pub use uri::{ConnKey, FtpUri, Security};
pub use vfs::{Connected, FtpVfs, Options};

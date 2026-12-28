//! How a connection logs in: the location's settings ([`Login`]), the
//! questions it may ask the user ([`Prompt`], answered by a [`Prompter`]),
//! and why it failed ([`ConnectError`]).

use std::path::PathBuf;

use lcmd_core::i18n::{Fill as _, gettext};
use lcmd_core::network::Secret;
use lcmd_core::network::ssh::changed_key_message;
use lcmd_core::network::ssh_hostkey::HostKey;

/// The login settings of a saved location (or of a typed address).
#[derive(Clone, Debug, Default)]
pub struct Login {
    /// The user name (the URI's wins; else `ssh`'s `User`, else the local
    /// user).
    pub user: Option<String>,
    /// The location's key file (tried first; only its key with
    /// `identities_only`).
    pub key_file: Option<PathBuf>,
    /// OpenSSH `IdentitiesOnly`: only the key file, also among the agent's
    /// keys.
    pub identities_only: bool,
    /// A saved password, tried before asking.
    pub password: Option<Secret>,
}

/// A question the connection asks the user.
#[derive(Clone, Debug)]
pub enum Prompt {
    /// The server's host key is not in `known_hosts`. Accepting appends it
    /// to `known_hosts` (the first user file) and goes on.
    UnknownHostKey {
        /// The server as shown (`host` or `[host]:port`).
        host: String,
        key: HostKey,
        /// The key types the host is already known with (a server
        /// presenting a key of a new type deserves a warning).
        other_types: Vec<String>,
        /// Where an accepted key is written.
        known_hosts: PathBuf,
    },
    /// The passphrase of an encrypted key file the server would accept.
    /// `retry`: the last one was wrong.
    KeyPassphrase {
        key: PathBuf,
        host: String,
        retry: bool,
        /// An SSH agent runs (then a passphrase is never remembered by
        /// lcmd; the key can be added to the agent instead).
        agent_running: bool,
    },
    /// The login password (`retry`: the last one was refused).
    Password {
        user: String,
        host: String,
        retry: bool,
    },
    /// Keyboard-interactive questions of the server (other than a single
    /// password prompt).
    KeyboardInteractive {
        host: String,
        name: String,
        instructions: String,
        /// The prompts and whether the answer may be shown while typed.
        prompts: Vec<(String, bool)>,
    },
}

/// The user's answer.
#[derive(Debug)]
pub enum Answer {
    /// Trust the host key.
    Accept,
    /// A passphrase or password.
    Secret(Secret),
    /// The answers to keyboard-interactive prompts, in order.
    Responses(Vec<Secret>),
    /// Refused or cancelled: the connection stops.
    Cancel,
}

/// Answers [`Prompt`]s; called from a worker thread of the backend's
/// runtime, it may block until the user answered.
pub trait Prompter: Send + Sync {
    fn ask(&self, prompt: Prompt) -> Answer;

    /// Whether a user answers (`false`: every question would be
    /// cancelled, so the connection fails with
    /// [`ConnectError::NeedsUser`] or [`ConnectError::HostKeyUnverified`]
    /// instead of asking).
    fn interactive(&self) -> bool {
        true
    }
}

/// Answers nothing: a connection made without the user (a reconnection
/// from a job) fails instead of asking.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoPrompter;

impl Prompter for NoPrompter {
    fn ask(&self, _prompt: Prompt) -> Answer {
        Answer::Cancel
    }

    fn interactive(&self) -> bool {
        false
    }
}

/// How the login succeeded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoggedIn {
    /// With a key of the SSH agent.
    Agent,
    /// With a key file; `typed`: its passphrase was given by the prompter in
    /// this connection (it may be remembered or the key added to an agent).
    KeyFile { path: PathBuf, typed: bool },
    /// With the password the prompter gave or [`Login::password`].
    Password,
    /// Keyboard-interactive.
    KeyboardInteractive,
    /// The server asked for nothing.
    None,
}

/// What was tried when a login was refused, for the explanation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Attempts {
    /// An agent answered; how many keys it offered.
    pub agent_keys: Option<usize>,
    /// The key files tried, and those the server did not accept.
    pub key_files: Vec<PathBuf>,
    pub refused_keys: Vec<PathBuf>,
    /// Key files that could not be used (missing, unreadable, too open, not
    /// a key), with their state.
    pub unusable_keys: Vec<(PathBuf, lcmd_core::network::ssh::KeyFileState)>,
    /// A password (or keyboard-interactive answer) was refused.
    pub password_refused: bool,
    /// The authentication methods the server offers (`publickey`,
    /// `password`, …).
    pub server_methods: Vec<String>,
}

/// Why a connection could not be made.
#[derive(Clone, Debug, thiserror::Error)]
pub enum ConnectError {
    #[error("{}", gettext("Connection cancelled."))]
    Cancelled,
    #[error("{}", gettext("Connection timed out."))]
    TimedOut,
    /// The server could not be reached (name, network, refused).
    // Translators: {host} is a server, {reason} the system's error message.
    #[error("{}", gettext("Cannot reach {host}: {reason}").fill(&[("host", .host), ("reason", .reason)]))]
    Unreachable { host: String, reason: String },
    /// The user refused the unknown host key.
    #[error("{}", gettext("The server's host key was not trusted."))]
    HostKeyRefused,
    /// An unknown host key while nobody can be asked.
    // Translators: {host} is a server.
    #[error("{}", gettext("The host key of {host} is not known yet; connect from Manage network locations or the address bar to check it.").fill(&[("host", .host)]))]
    HostKeyUnverified { host: String },
    /// The host key differs from the one in `known_hosts`.
    #[error("{}", changed_key_message(.host, .name, &[(.file.clone(), *.line)]))]
    HostKeyChanged {
        host: String,
        /// The name the key has in `known_hosts`.
        name: String,
        file: PathBuf,
        line: usize,
        /// The key the server presented.
        key: Box<HostKey>,
    },
    /// The host key is marked `@revoked`.
    // Translators: {path} is a known_hosts file, {line} a line number.
    #[error("{}", gettext("The server's host key is revoked ({path}, line {line}).").fill(&[("path", &.file.display().to_string()), ("line", &.line.to_string())]))]
    HostKeyRevoked { file: PathBuf, line: usize },
    /// No method was accepted.
    // Translators: {user} is a user name, {host} a server.
    #[error("{}", gettext("The server refused the login of {user} to {host}.").fill(&[("user", .user), ("host", .host)]))]
    LoginRefused {
        user: String,
        host: String,
        attempts: Box<Attempts>,
    },
    /// A login needs the user (a passphrase or password) while nobody can be
    /// asked.
    // Translators: {host} is a server.
    #[error("{}", gettext("Logging in to {host} needs a password or passphrase; connect again from Manage network locations or with Retry.").fill(&[("host", .host)]))]
    NeedsUser { host: String },
    /// `ProxyJump`/`ProxyCommand` in `~/.ssh/config`.
    // Translators: {host} is a server.
    #[error("{}", gettext("{host} is reached through a ProxyJump or ProxyCommand in ~/.ssh/config, which the built-in SFTP client does not support. Turn off Preferences > Network > “SFTP: use the built-in client instead of GVfs”.").fill(&[("host", .host)]))]
    Proxied { host: String },
    /// An SSH or SFTP protocol error.
    // Translators: {reason} is a technical error message.
    #[error("{}", gettext("SSH error: {reason}").fill(&[("reason", .0)]))]
    Protocol(String),
}

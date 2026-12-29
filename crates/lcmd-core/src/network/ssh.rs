//! SSH logins of SFTP locations (no GTK, no GIO).
//!
//! SFTP goes through `GVfs`, whose `gvfsd-sftp` runs the system `ssh` in a
//! pseudo terminal and turns its prompts into mount operation requests: a key
//! passphrase and a login password both arrive as `ask-password`, an unknown
//! host key as `ask-question`, and a changed host key only as the error "Host
//! key verification failed". This module recognises those requests from
//! `GVfs`'s own message texts ([`GvfsTexts`]), checks the things a refused
//! login depends on (the SSH agent, the key files) and explains them
//! ([`diagnose_refused_login`]). The parts that do not depend on `GVfs`
//! (agent, key files, `ssh -G`, `ssh-add`) also serve the built-in SFTP
//! `Vfs` (the crate `lcmd-sftp`).
//!
//! Security rules: nothing here ever answers a host key question (the app
//! asks the user, with the safe choice as the default), nothing remembers a
//! host key outside OpenSSH's own `known_hosts`, and passphrases only pass
//! through [`Secret`]s (never in an argument, an environment variable or a
//! message).

use std::ffi::OsString;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use super::Secret;
use crate::i18n::{Fill, gettext};

/// The gettext domain of `GVfs`'s messages.
pub const GVFS_DOMAIN: &str = "gvfs";

/// `GVfs`'s request for a key passphrase (user and host given).
pub const PASSPHRASE_USER_FORMAT: &str =
    "Authentication Required\nEnter passphrase for secure key for “%s” on “%s”:";
/// `GVfs`'s request for a key passphrase (host only).
pub const PASSPHRASE_FORMAT: &str =
    "Authentication Required\nEnter passphrase for secure key for “%s”:";
/// `GVfs`'s question about a host key that is not in `known_hosts` yet.
pub const UNKNOWN_HOST_FORMAT: &str = "Identity Verification Failed\nVerifying the identity of “%s” failed, this happens when you log in to a computer the first time.\n\nThe identity sent by the remote computer is “%s”. If you want to be absolutely sure it is safe to continue, contact the system administrator.";
/// `GVfs`'s question about a host key that differs from the key known for
/// the server's IP address.
pub const IP_MISMATCH_FORMAT: &str = "Identity Verification Failed\nThe host key for “%s” differs from the key for the IP address “%s”\nIf you want to be absolutely sure it is safe to continue, contact the system administrator.";
/// The choice of `GVfs`'s host key questions that refuses the key.
pub const CANCEL_CHOICE: &str = "Cancel Login";
/// The error `GVfs` reports when `ssh` refused a changed host key.
pub const HOST_KEY_FAILED: &str = "Host key verification failed";
/// The error `GVfs` reports when the server refused every way to log in.
pub const PERMISSION_DENIED: &str = "Permission denied";
/// The error `GVfs` reports when `ssh` ended without a reason it recognised
/// (also when `ssh` refused a key file others may read: its long warning
/// is not read in time).
pub const CONNECTION_FAILED: &str = "Connection failed";
/// The error `GVfs` reports when `ssh` found no server of that name. It knows
/// only "Name or service not known": after "Temporary failure in name
/// resolution" (no network) it says [`CONNECTION_FAILED`].
pub const UNKNOWN_HOST_NAME: &str = "Hostname not known";

/// The environment variable naming the SSH agent's socket.
pub const AUTH_SOCK: &str = "SSH_AUTH_SOCK";
/// Set (to `1`) in the environment of the askpass helper that lcmd starts for
/// `ssh-add` and `ssh-keygen`: the program then only copies its standard
/// input to its standard output (see [`run_askpass`]).
pub const ASKPASS_ENV: &str = "LCMD_SSH_ASKPASS";

/// `GVfs`'s message texts, in English and as translated for the session
/// (`gvfsd` runs in the user's language, so its messages are translated).
#[derive(Clone, Debug)]
pub struct GvfsTexts {
    pub passphrase: Vec<String>,
    pub unknown_host: Vec<String>,
    pub ip_mismatch: Vec<String>,
    pub cancel: Vec<String>,
    pub host_key_failed: Vec<String>,
    pub permission_denied: Vec<String>,
    pub connection_failed: Vec<String>,
    pub unknown_name: Vec<String>,
}

impl Default for GvfsTexts {
    fn default() -> Self {
        Self::english()
    }
}

impl GvfsTexts {
    /// Only `GVfs`'s original (English) texts.
    #[must_use]
    pub fn english() -> Self {
        let one = |text: &str| vec![text.to_owned()];
        Self {
            passphrase: vec![
                PASSPHRASE_USER_FORMAT.to_owned(),
                PASSPHRASE_FORMAT.to_owned(),
            ],
            unknown_host: one(UNKNOWN_HOST_FORMAT),
            ip_mismatch: one(IP_MISMATCH_FORMAT),
            cancel: one(CANCEL_CHOICE),
            host_key_failed: one(HOST_KEY_FAILED),
            permission_denied: one(PERMISSION_DENIED),
            connection_failed: one(CONNECTION_FAILED),
            unknown_name: one(UNKNOWN_HOST_NAME),
        }
    }

    /// The English texts plus their translations by `translate` (the app
    /// passes `GVfs`'s own catalog).
    #[must_use]
    pub fn with_translations(translate: impl Fn(&str) -> String) -> Self {
        let mut texts = Self::english();
        for list in [
            &mut texts.passphrase,
            &mut texts.unknown_host,
            &mut texts.ip_mismatch,
            &mut texts.cancel,
            &mut texts.host_key_failed,
            &mut texts.permission_denied,
            &mut texts.connection_failed,
            &mut texts.unknown_name,
        ] {
            let translated: Vec<String> = list.iter().map(|text| translate(text)).collect();
            for text in translated {
                if !text.is_empty() && !list.contains(&text) {
                    list.push(text);
                }
            }
        }
        texts
    }
}

enum Piece {
    Text(String),
    Arg(usize),
}

/// The pieces of a printf format with only `%s` and `%N$s` conversions
/// (`%%` is a literal `%`); `None` for any other conversion.
fn format_pieces(format: &str) -> Option<Vec<Piece>> {
    let mut pieces = Vec::new();
    let mut text = String::new();
    let mut next_arg = 0;
    let mut chars = format.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '%' {
            text.push(c);
            continue;
        }
        match chars.next()? {
            '%' => text.push('%'),
            's' => {
                pieces.push(Piece::Text(std::mem::take(&mut text)));
                pieces.push(Piece::Arg(next_arg));
                next_arg += 1;
            }
            digit @ '1'..='9' => {
                let mut number = String::from(digit);
                while let Some(&d) = chars.peek().filter(|d| d.is_ascii_digit()) {
                    number.push(d);
                    chars.next();
                }
                if chars.next()? != '$' || chars.next()? != 's' {
                    return None;
                }
                pieces.push(Piece::Text(std::mem::take(&mut text)));
                pieces.push(Piece::Arg(number.parse::<usize>().ok()?.checked_sub(1)?));
            }
            _ => return None,
        }
    }
    pieces.push(Piece::Text(text));
    Some(pieces)
}

/// Matches `message` against a printf `format` with `%s` conversions and
/// returns the strings that filled them, in argument order. `None` when the
/// message is not made from the format (or two conversions touch, which
/// cannot be split).
#[must_use]
pub fn match_format(message: &str, format: &str) -> Option<Vec<String>> {
    let pieces = format_pieces(format)?;
    let args = pieces
        .iter()
        .filter(|piece| matches!(piece, Piece::Arg(_)))
        .count();
    let mut values: Vec<Option<String>> = vec![None; args];
    let mut rest = message;
    let mut pending: Option<usize> = None;
    let last = pieces.len() - 1;
    for (index, piece) in pieces.iter().enumerate() {
        match piece {
            Piece::Arg(arg) => {
                if pending.is_some() {
                    return None;
                }
                pending = Some(*arg);
            }
            Piece::Text(text) => match pending.take() {
                None => rest = rest.strip_prefix(text.as_str())?,
                Some(arg) => {
                    let end = if index == last {
                        rest.strip_suffix(text.as_str())?.len()
                    } else if text.is_empty() {
                        return None;
                    } else {
                        rest.find(text.as_str())?
                    };
                    *values.get_mut(arg)? = Some(rest[..end].to_owned());
                    rest = &rest[end + text.len()..];
                }
            },
        }
    }
    if !rest.is_empty() {
        return None;
    }
    values.into_iter().collect()
}

fn match_any(message: &str, formats: &[String]) -> Option<Vec<String>> {
    formats
        .iter()
        .find_map(|format| match_format(message, format))
}

/// What an `ask-password` request of `GVfs` asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PasswordRequest {
    /// The passphrase of a private key (`ssh` read the key file and found it
    /// encrypted). `GVfs` names the server, not the key file.
    KeyPassphrase { host: Option<String> },
    /// Anything else: a login password, a verification code, …
    Login,
}

/// Tells a key passphrase request from a login password request by
/// `GVfs`'s message (`needs_username`: the request's `NEED_USERNAME` flag,
/// which `GVfs` never sets for a passphrase).
#[must_use]
pub fn classify_password_request(
    message: &str,
    needs_username: bool,
    texts: &GvfsTexts,
) -> PasswordRequest {
    if needs_username {
        return PasswordRequest::Login;
    }
    if let Some(args) = match_any(message, &texts.passphrase) {
        return PasswordRequest::KeyPassphrase {
            host: args.last().cloned(),
        };
    }
    // A translation lcmd could not load (gvfsd runs in another language):
    // at least the English word is recognised.
    if message.to_lowercase().contains("passphrase") {
        return PasswordRequest::KeyPassphrase { host: None };
    }
    PasswordRequest::Login
}

/// What an `ask-question` request is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuestionKind {
    /// The server's host key is not in `known_hosts` (first connection).
    UnknownHostKey,
    /// The host key known for the name differs from the one for its address.
    HostKeyMismatch,
    /// A question lcmd does not recognise (shown as `GVfs` words it).
    Other,
}

/// A question of a mount operation, prepared for the dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    pub kind: QuestionKind,
    pub host: Option<String>,
    /// The key fingerprint `GVfs` passed on, if any (`GVfs` cannot read it
    /// from the prompt of recent OpenSSH versions and says `???` then).
    pub fingerprint: Option<String>,
    /// The IP address of a [`QuestionKind::HostKeyMismatch`].
    pub address: Option<String>,
    /// The choices exactly as `GVfs` offers them.
    pub choices: Vec<String>,
    /// The choice that refuses (the dialog's default and its Escape
    /// answer); `None` when no choice is known to be safe, so the dialog's
    /// own Cancel (which aborts the operation) is the default.
    pub safe_choice: Option<usize>,
}

/// A fingerprint in `text`: OpenSSH's `SHA256:` (43 base64 characters) or
/// `MD5:` form.
#[must_use]
pub fn find_fingerprint(text: &str) -> Option<String> {
    if let Some(start) = text.find("SHA256:") {
        let value: String = text[start + 7..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '+' || *c == '/')
            .collect();
        if value.len() == 43 {
            return Some(format!("SHA256:{value}"));
        }
    }
    if let Some(start) = text.find("MD5:") {
        let value: String = text[start + 4..]
            .chars()
            .take_while(|c| c.is_ascii_hexdigit() || *c == ':')
            .collect();
        if value.len() == 47 {
            return Some(format!("MD5:{value}"));
        }
    }
    None
}

/// Reads a question of `GVfs`. The safe choice is the one named like
/// `GVfs`'s "Cancel Login"; for a recognised host key question, where
/// `GVfs` accepts the key only for the first choice, any other choice refuses
/// it, so the last one is safe even when the cancel text is not recognised.
#[must_use]
pub fn classify_question(message: &str, choices: &[String], texts: &GvfsTexts) -> Question {
    let mut question = Question {
        kind: QuestionKind::Other,
        host: None,
        fingerprint: None,
        address: None,
        choices: choices.to_vec(),
        safe_choice: choices
            .iter()
            .position(|choice| texts.cancel.contains(choice)),
    };
    if let Some(args) = match_any(message, &texts.unknown_host) {
        question.kind = QuestionKind::UnknownHostKey;
        question.host = args.first().cloned();
        question.fingerprint = args
            .get(1)
            .filter(|value| !value.is_empty() && value.as_str() != "???")
            .cloned();
    } else if let Some(args) = match_any(message, &texts.ip_mismatch) {
        question.kind = QuestionKind::HostKeyMismatch;
        question.host = args.first().cloned();
        question.address = args.get(1).filter(|value| value.as_str() != "???").cloned();
    }
    if question.fingerprint.is_none() && question.kind != QuestionKind::HostKeyMismatch {
        question.fingerprint = find_fingerprint(message);
    }
    if question.kind != QuestionKind::Other {
        // GVfs accepts the key for the first choice and refuses it for any
        // other: the first one is never the safe answer.
        question.safe_choice = question
            .safe_choice
            .filter(|index| *index != 0)
            .or_else(|| (choices.len() > 1).then(|| choices.len() - 1));
    }
    question
}

/// Why `GVfs` failed to mount an SFTP location, as far as SSH matters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureKind {
    /// `ssh` refused the server's key: it is not the one in `known_hosts`.
    HostKeyChanged,
    /// The server refused every way to log in.
    PermissionDenied,
    /// `ssh` ended without a reason `GVfs` recognised.
    ConnectionFailed,
    /// `ssh` found no server of that name.
    UnknownName,
    Other,
}

/// Reads `GVfs`'s error message.
#[must_use]
pub fn classify_failure(message: &str, texts: &GvfsTexts) -> FailureKind {
    if texts
        .host_key_failed
        .iter()
        .any(|text| message.contains(text.as_str()))
    {
        FailureKind::HostKeyChanged
    } else if texts
        .permission_denied
        .iter()
        .any(|text| message.contains(text.as_str()))
    {
        FailureKind::PermissionDenied
    } else if texts
        .connection_failed
        .iter()
        .any(|text| message.trim() == text)
    {
        FailureKind::ConnectionFailed
    } else if texts.unknown_name.iter().any(|text| message.trim() == text) {
        FailureKind::UnknownName
    } else {
        FailureKind::Other
    }
}

/// Whether a failed mount never reached `target`'s server because its name
/// gives no address, so that nothing about keys or the login applies.
/// `looks_up` asks the system ([`system_looks_up`]) about the name `ssh`
/// connects to (`config`: [`effective_config`]). Through a proxy the name is
/// the proxy's to look up, which says nothing here. Nor does a `.local` name
/// that lcmd does not find from a Flatpak sandbox (`sandboxed`): the sandbox
/// has no mDNS, unlike the host where `ssh` runs.
#[must_use]
pub fn name_not_found(
    failure: FailureKind,
    target: &SshTarget,
    config: Option<&EffectiveConfig>,
    sandboxed: bool,
    looks_up: impl FnOnce(&str) -> bool,
) -> bool {
    if config.is_some_and(|config| config.proxied) {
        return false;
    }
    match failure {
        FailureKind::UnknownName => true,
        FailureKind::ConnectionFailed => {
            let host = config
                .and_then(|config| config.hostname.as_deref())
                .unwrap_or(&target.host);
            !(looks_up(host) || sandboxed && is_mdns_name(host))
        }
        _ => false,
    }
}

/// Whether `host` is a name of multicast DNS (`nas.local`).
fn is_mdns_name(host: &str) -> bool {
    host.strip_suffix('.')
        .unwrap_or(host)
        .rsplit_once('.')
        .is_some_and(|(_, last)| last.eq_ignore_ascii_case("local"))
}

/// Whether the system finds an address for `host` (it may wait for the
/// resolver: not for the main thread).
#[must_use]
pub fn system_looks_up(host: &str) -> bool {
    std::net::ToSocketAddrs::to_socket_addrs(&(host, 0))
        .is_ok_and(|mut addresses| addresses.next().is_some())
}

/// The SSH side of an SFTP address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshTarget {
    pub host: String,
    pub port: Option<u16>,
    pub user: Option<String>,
}

impl SshTarget {
    /// The target of an `sftp://[user@]host[:port]/…` URI.
    #[must_use]
    pub fn from_uri(uri: &str) -> Option<Self> {
        let (user, plain) = super::split_uri_user(uri);
        let address = super::ServerAddress::parse(&plain).ok()?;
        if address.protocol != super::Protocol::Sftp || address.host.starts_with('-') {
            return None;
        }
        Some(Self {
            host: address.host,
            port: address.port,
            user: user.filter(|user| !user.starts_with('-')),
        })
    }

    /// The host as `ssh-keygen -R` and `known_hosts` name it.
    #[must_use]
    pub fn known_hosts_name(&self) -> String {
        match self.port {
            Some(port) if port != 22 => format!("[{}]:{port}", self.host),
            _ => self.host.clone(),
        }
    }

    /// The arguments of `ssh -G` for this target (the effective
    /// configuration, as `GVfs`'s `ssh` will use it).
    #[must_use]
    pub fn config_args(&self) -> Vec<String> {
        let mut args = vec!["-G".to_owned()];
        if let Some(port) = self.port {
            args.extend(["-p".to_owned(), port.to_string()]);
        }
        if let Some(user) = &self.user {
            args.extend(["-l".to_owned(), user.clone()]);
        }
        args.push(self.host.clone());
        args
    }
}

/// The parts of `ssh -G`'s output lcmd uses.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EffectiveConfig {
    /// The key files `ssh` tries, in order (`~` and the common `%` tokens
    /// expanded).
    pub identity_files: Vec<PathBuf>,
    pub identities_only: bool,
    /// `HostKeyAlias`: the name of the server's key in `known_hosts`.
    pub host_key_alias: Option<String>,
    /// `HostName`: the server `ssh` really connects to (an alias resolved).
    pub hostname: Option<String>,
    pub port: Option<u16>,
    /// `User`: who `ssh` logs in as; the local user when nothing says.
    pub user: Option<String>,
    /// `HostKeyAlgorithms`, in `ssh`'s order of preference.
    pub host_key_algorithms: Vec<String>,
    /// `UserKnownHostsFile`: `ssh` adds new host keys to the first one.
    pub user_known_hosts_files: Vec<PathBuf>,
    /// `HashKnownHosts`: new `known_hosts` lines hash the host name.
    pub hash_known_hosts: bool,
    /// `ProxyJump` or `ProxyCommand` is set: the server is not reached
    /// directly (so `ssh-keyscan`, which cannot use a proxy, must not ask it).
    pub proxied: bool,
}

/// Expands what `ssh` expands in an `IdentityFile` value: `~`, `%d` (home),
/// `%u` (local user), `%h` (host), `%r` (remote user) and `%%`. Unknown
/// tokens stay as they are.
fn expand_identity(value: &str, home: &Path, host: &str, user: &str, local: &str) -> PathBuf {
    let home_text = home.to_string_lossy();
    let value = if let Some(rest) = value.strip_prefix("~/") {
        format!("{home_text}/{rest}")
    } else if value == "~" {
        home_text.to_string()
    } else {
        value.to_owned()
    };
    let mut out = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('d') => out.push_str(&home_text),
            Some('u') => out.push_str(local),
            Some('h') => out.push_str(host),
            Some('r') => out.push_str(user),
            Some('%') | None => out.push('%'),
            Some(other) => {
                out.push('%');
                out.push(other);
            }
        }
    }
    PathBuf::from(out)
}

/// The words of an `ssh_config` value: separated by spaces, a word in double
/// quotes may contain spaces.
fn split_config_words(value: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quoted = false;
    let mut started = false;
    for c in value.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            c => {
                word.push(c);
                started = true;
            }
        }
    }
    if started {
        words.push(word);
    }
    words
}

/// Reads the output of `ssh -G` (`home`: the home directory `ssh` uses,
/// `local_user`: the local user name).
#[must_use]
pub fn parse_effective_config(output: &str, home: &Path, local_user: &str) -> EffectiveConfig {
    let mut host = String::new();
    let mut user = String::new();
    let mut raw = Vec::new();
    let mut known_hosts = Vec::new();
    let mut config = EffectiveConfig::default();
    for line in output.lines() {
        let Some((key, value)) = line.split_once(' ') else {
            continue;
        };
        match key.to_ascii_lowercase().as_str() {
            "hostname" => value.clone_into(&mut host),
            "user" => value.clone_into(&mut user),
            "identityfile" => raw.push(value.to_owned()),
            "identitiesonly" => config.identities_only = value.eq_ignore_ascii_case("yes"),
            "hostkeyalias" if !value.eq_ignore_ascii_case("none") => {
                config.host_key_alias = Some(value.to_owned());
            }
            "port" => config.port = value.trim().parse().ok(),
            "hostkeyalgorithms" => {
                config.host_key_algorithms = value
                    .split(',')
                    .map(str::trim)
                    .filter(|algorithm| !algorithm.is_empty())
                    .map(ToOwned::to_owned)
                    .collect();
            }
            "userknownhostsfile" => known_hosts.push(value.to_owned()),
            "hashknownhosts" => config.hash_known_hosts = value.eq_ignore_ascii_case("yes"),
            "proxyjump" | "proxycommand" if !value.eq_ignore_ascii_case("none") => {
                config.proxied = true;
            }
            _ => {}
        }
    }
    config.hostname = (!host.is_empty()).then(|| host.clone());
    config.user = (!user.is_empty()).then(|| user.clone());
    // `ssh -G` prints the files expanded, separated by spaces (a file name
    // with a space is shown quoted).
    for value in known_hosts {
        for file in split_config_words(&value) {
            let path = expand_identity(&file, home, &host, &user, local_user);
            if !config.user_known_hosts_files.contains(&path) {
                config.user_known_hosts_files.push(path);
            }
        }
    }
    for value in raw {
        let path = expand_identity(&value, home, &host, &user, local_user);
        if !config.identity_files.contains(&path) {
            config.identity_files.push(path);
        }
    }
    config
}

/// What a private key file looks like to `ssh`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyFileState {
    Missing,
    /// It exists but cannot be read (permissions, a folder, …).
    Unreadable,
    /// Group or others may read it: `ssh` refuses to use such a key
    /// ("UNPROTECTED PRIVATE KEY FILE").
    TooOpen {
        mode: u32,
    },
    Encrypted,
    Unencrypted,
    /// Readable, but not a private key format `ssh` reads.
    NotAKey,
}

impl KeyFileState {
    /// Whether `ssh` can use the key (perhaps after asking its passphrase).
    #[must_use]
    pub fn usable(self) -> bool {
        matches!(self, Self::Encrypted | Self::Unencrypted)
    }
}

/// Whether the text of a private key file is encrypted: `Some(true)` or
/// `Some(false)` for OpenSSH and PEM keys, `None` for anything else.
#[must_use]
pub fn key_is_encrypted(text: &str) -> Option<bool> {
    const OPENSSH: &str = "-----BEGIN OPENSSH PRIVATE KEY-----";
    if text.contains(OPENSSH) {
        let bytes = openssh_key_bytes(text)?;
        let rest = bytes.strip_prefix(b"openssh-key-v1\0")?;
        let length = u32::from_be_bytes(rest.get(..4)?.try_into().ok()?) as usize;
        let cipher = rest.get(4..4 + length)?;
        return Some(cipher != b"none");
    }
    if text.contains("-----BEGIN ENCRYPTED PRIVATE KEY-----") {
        return Some(true);
    }
    let pem = ["RSA", "EC", "DSA", ""].iter().any(|kind| {
        let label = if kind.is_empty() {
            "-----BEGIN PRIVATE KEY-----".to_owned()
        } else {
            format!("-----BEGIN {kind} PRIVATE KEY-----")
        };
        text.contains(&label)
    });
    pem.then(|| text.contains("Proc-Type: 4,ENCRYPTED"))
}

/// Whether the agent at `socket` can ask before it uses a key. GNOME's agents
/// (gcr's, and the older one of GNOME Keyring) take the order to ask and then
/// have no way to do it, so that every signature fails.
#[must_use]
pub fn agent_can_confirm(socket: &Path, runtime_dir: &Path) -> bool {
    let resolve = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    let socket = resolve(socket);
    let runtime_dir = resolve(runtime_dir);
    !["gcr/ssh", "keyring/ssh", "keyring/.ssh"]
        .iter()
        .any(|name| socket == runtime_dir.join(name))
}

/// [`agent_can_confirm`] for the agent of this session.
#[must_use]
pub fn own_agent_can_confirm() -> bool {
    match (own_agent_socket(), std::env::var_os("XDG_RUNTIME_DIR")) {
        (Some(socket), Some(runtime_dir)) => {
            agent_can_confirm(Path::new(&socket), Path::new(&runtime_dir))
        }
        _ => true,
    }
}

/// The public key, in base64, of the private key file `path`: from its `.pub`
/// file, else from the unencrypted part of an `OpenSSH` key file. Needs no
/// passphrase.
#[must_use]
pub fn public_key_blob(path: &Path) -> Option<String> {
    use base64::Engine as _;
    let small = |path: &Path| {
        let mut text = String::new();
        std::fs::File::open(path)
            .and_then(|file| file.take(256 * 1024).read_to_string(&mut text))
            .ok()
            .map(|_| text)
    };
    let mut public = path.as_os_str().to_owned();
    public.push(".pub");
    if let Some(text) = small(Path::new(&public))
        && let Some(blob) = text.split_whitespace().nth(1)
    {
        return Some(blob.to_owned());
    }
    let bytes = openssh_key_bytes(&small(path)?)?;
    let mut rest = bytes.strip_prefix(b"openssh-key-v1\0")?;
    let mut string = || {
        let length = u32::from_be_bytes(rest.get(..4)?.try_into().ok()?) as usize;
        let value = rest.get(4..4_usize.checked_add(length)?)?;
        rest = &rest[4 + length..];
        Some(value)
    };
    // The cipher, the key derivation and its options.
    for _ in 0..3 {
        string()?;
    }
    // The number of keys, then the first public key.
    rest = rest.get(4..)?;
    let length = u32::from_be_bytes(rest.get(..4)?.try_into().ok()?) as usize;
    let blob = rest.get(4..4_usize.checked_add(length)?)?;
    Some(base64::engine::general_purpose::STANDARD.encode(blob))
}

/// The bytes of the text of an `OpenSSH` private key file.
fn openssh_key_bytes(text: &str) -> Option<Vec<u8>> {
    use base64::Engine as _;
    const OPENSSH: &str = "-----BEGIN OPENSSH PRIVATE KEY-----";
    let body = &text[text.find(OPENSSH)? + OPENSSH.len()..];
    let body = &body[..body.find("-----END")?];
    let compact: String = body.chars().filter(|c| !c.is_whitespace()).collect();
    base64::engine::general_purpose::STANDARD
        .decode(compact)
        .ok()
}

/// Those of the key files `keys` whose key is in `listed`, the output of
/// `ssh-add -L`.
#[must_use]
pub fn keys_listed(keys: &[PathBuf], listed: &str) -> Vec<PathBuf> {
    let held: Vec<&str> = listed
        .lines()
        .filter_map(|line| line.split_whitespace().nth(1))
        .collect();
    keys.iter()
        .filter(|key| public_key_blob(key).is_some_and(|blob| held.contains(&blob.as_str())))
        .cloned()
        .collect()
}

/// Those of the key files `keys` whose key the agent holds (`ssh-add -L`;
/// call off the main thread).
#[must_use]
pub fn keys_held_by_agent(keys: &[PathBuf]) -> Vec<PathBuf> {
    match ask_agent("-L", None) {
        Ok(output) if output.status.success() => {
            keys_listed(keys, &String::from_utf8_lossy(&output.stdout))
        }
        _ => Vec::new(),
    }
}

/// Looks at a private key file the way `ssh` would.
#[must_use]
pub fn inspect_key_file(path: &Path) -> KeyFileState {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return KeyFileState::Missing;
        }
        Err(_) => return KeyFileState::Unreadable,
    };
    if !metadata.is_file() {
        return KeyFileState::Unreadable;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let mode = metadata.permissions().mode() & 0o7777;
        // ssh only insists on this for keys the user owns.
        let own = crate::fileops::open_temp::current_uid().is_none_or(|uid| uid == metadata.uid());
        if own && mode & 0o077 != 0 {
            return KeyFileState::TooOpen { mode };
        }
    }
    // Private keys are small; a large file is not one.
    let mut text = String::new();
    let read =
        std::fs::File::open(path).and_then(|file| file.take(256 * 1024).read_to_string(&mut text));
    match read {
        Ok(_) => match key_is_encrypted(&text) {
            Some(true) => KeyFileState::Encrypted,
            Some(false) => KeyFileState::Unencrypted,
            None => KeyFileState::NotAKey,
        },
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => KeyFileState::NotAKey,
        Err(_) => KeyFileState::Unreadable,
    }
}

/// Whether the SSH agent the `GVfs` service uses is the one lcmd sees.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServiceAgent {
    /// The service has the same `SSH_AUTH_SOCK`.
    Same,
    /// The service has no `SSH_AUTH_SOCK`.
    Missing,
    /// The service has another one.
    Different(String),
    /// The service's environment cannot be read (not running yet, another
    /// PID namespace such as the Flatpak sandbox, another platform).
    Unknown,
}

/// The SSH agent as seen from lcmd and from the `GVfs` service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentFacts {
    /// lcmd's `SSH_AUTH_SOCK`.
    pub socket: Option<String>,
    /// Whether that socket accepts a connection.
    pub reachable: bool,
    pub service: ServiceAgent,
    /// How many keys the agent holds (`ssh-add -l`), when known.
    pub keys: Option<usize>,
}

impl AgentFacts {
    /// Whether an agent runs for lcmd: then lcmd never stores a key
    /// passphrase and offers to add a typed key to the agent instead.
    #[must_use]
    pub fn running(&self) -> bool {
        self.reachable
    }

    /// Whether lcmd's agent runs but the `GVfs` service does not use it.
    #[must_use]
    pub fn hidden_from_service(&self) -> bool {
        self.reachable
            && matches!(
                self.service,
                ServiceAgent::Missing | ServiceAgent::Different(_)
            )
    }
}

/// The value of `name` in a NUL-separated environment block (as in
/// `/proc/PID/environ`).
#[must_use]
pub fn environ_value(environ: &[u8], name: &str) -> Option<String> {
    environ.split(|byte| *byte == 0).find_map(|entry| {
        let rest = entry.strip_prefix(name.as_bytes())?.strip_prefix(b"=")?;
        Some(String::from_utf8_lossy(rest).into_owned())
    })
}

/// Compares the service's `SSH_AUTH_SOCK` (`None`: unset) with lcmd's.
#[must_use]
pub fn compare_service_agent(own: Option<&str>, service: Option<&str>) -> ServiceAgent {
    match service.filter(|value| !value.is_empty()) {
        None => ServiceAgent::Missing,
        Some(value) if Some(value) == own => ServiceAgent::Same,
        Some(value) => {
            // The same socket under another spelling (a symlink).
            let same = own.is_some_and(|own| {
                std::fs::canonicalize(own).ok() == std::fs::canonicalize(value).ok()
                    && std::fs::canonicalize(value).is_ok()
            });
            if same {
                ServiceAgent::Same
            } else {
                ServiceAgent::Different(value.to_owned())
            }
        }
    }
}

/// lcmd's `SSH_AUTH_SOCK`, if set.
#[must_use]
pub fn own_agent_socket() -> Option<String> {
    std::env::var(AUTH_SOCK)
        .ok()
        .filter(|value| !value.is_empty())
}

/// How long [`agent_reachable`] waits for an agent that does not accept.
pub const AGENT_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

/// Connects to the socket, giving up after [`AGENT_CONNECT_TIMEOUT`]: a plain
/// `connect` waits without end at a stopped agent whose queue is full.
#[cfg(target_os = "linux")]
fn connect_agent(socket: &str) -> rustix::io::Result<()> {
    use rustix::net::sockopt::{Timeout, set_socket_timeout};
    use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType};

    let stream = rustix::net::socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC,
        None,
    )?;
    // The send timeout also bounds `connect`.
    set_socket_timeout(&stream, Timeout::Send, Some(AGENT_CONNECT_TIMEOUT))?;
    rustix::net::connect(&stream, &SocketAddrUnix::new(socket)?)
}

/// Whether an agent answers at `socket`. Waits up to
/// [`AGENT_CONNECT_TIMEOUT`].
#[must_use]
pub fn agent_reachable(socket: &str) -> bool {
    #[cfg(target_os = "linux")]
    {
        connect_agent(socket).is_ok()
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        std::os::unix::net::UnixStream::connect(socket).is_ok()
    }
    #[cfg(not(unix))]
    {
        let _ = socket;
        false
    }
}

/// The `SSH_AUTH_SOCK` of the running `GVfs` daemon (`gvfsd`, which starts
/// `gvfsd-sftp` with its own environment), read from `/proc`.
#[must_use]
pub fn service_agent(own: Option<&str>) -> ServiceAgent {
    #[cfg(target_os = "linux")]
    {
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return ServiceAgent::Unknown;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if !name.to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let path = entry.path();
            let Ok(comm) = std::fs::read_to_string(path.join("comm")) else {
                continue;
            };
            if comm.trim_end() != "gvfsd" {
                continue;
            }
            // Only our own gvfsd's environment is readable.
            if let Ok(environ) = std::fs::read(path.join("environ")) {
                return compare_service_agent(own, environ_value(&environ, AUTH_SOCK).as_deref());
            }
        }
        ServiceAgent::Unknown
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = own;
        ServiceAgent::Unknown
    }
}

/// Collects [`AgentFacts`] (runs `ssh-add -l`; call off the main thread).
#[must_use]
pub fn agent_facts() -> AgentFacts {
    let socket = own_agent_socket();
    let reachable = socket.as_deref().is_some_and(agent_reachable);
    let counted = reachable.then(|| count_agent_keys(None));
    // One that takes the connection and then says nothing is of no use.
    let silent = matches!(&counted, Some(Err(error)) if error.kind() == ErrorKind::TimedOut);
    let reachable = reachable && !silent;
    let keys = counted.and_then(Result::ok).flatten();
    AgentFacts {
        service: service_agent(socket.as_deref()),
        socket,
        reachable,
        keys,
    }
}

/// A command for one of `OpenSSH`'s console programs. On Windows it must not
/// open a console window over lcmd, which has none of its own.
pub(super) fn ssh_tool(program: impl AsRef<std::ffi::OsStr>) -> Command {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// How long an agent may take to list its keys, which it does without asking
/// the user anything.
const AGENT_ANSWER_TIMEOUT: Duration = Duration::from_secs(3);

/// Asks the agent for its keys with `ssh-add` and `option` (`-l` or `-L`): the
/// agent at `socket`, else that of this process. [`ErrorKind::TimedOut`] when it
/// takes the connection and does not answer in [`AGENT_ANSWER_TIMEOUT`].
fn ask_agent(option: &str, socket: Option<&Path>) -> std::io::Result<Output> {
    let mut command = ssh_tool("ssh-add");
    command.arg(option);
    if let Some(socket) = socket {
        command.env(AUTH_SOCK, socket);
    }
    output_within(&mut command, AGENT_ANSWER_TIMEOUT)
}

/// The standard output of `command`, which is ended after `limit`
/// ([`ErrorKind::TimedOut`]).
fn output_within(command: &mut Command, limit: Duration) -> std::io::Result<Output> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    // Read meanwhile: many keys do not fit the pipe.
    let reader = child.stdout.take().map(|mut stdout| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = stdout.read_to_end(&mut bytes);
            bytes
        })
    });
    let deadline = Instant::now() + limit;
    let status = loop {
        let error = match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            Ok(None) => ErrorKind::TimedOut.into(),
            Err(error) => error,
        };
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    };
    let stdout = reader.and_then(|reader| reader.join().ok());
    Ok(Output {
        status,
        stdout: stdout.unwrap_or_default(),
        stderr: Vec::new(),
    })
}

/// How many keys the agent holds, `None` when it is not known (no agent, or
/// one that does not answer).
#[must_use]
pub fn agent_key_count() -> Option<usize> {
    count_agent_keys(None).ok().flatten()
}

/// [`agent_key_count`] of the agent at `socket`, with the reason when `ssh-add` did
/// not run to its end. `ssh-add -l` lists one key per line and exits with 1 when
/// there are none.
fn count_agent_keys(socket: Option<&Path>) -> std::io::Result<Option<usize>> {
    let output = ask_agent("-l", socket)?;
    Ok(match output.status.code() {
        Some(0) => Some(
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter(|line| !line.trim().is_empty())
                .count(),
        ),
        Some(1) => Some(0),
        _ => None,
    })
}

/// The home directory `ssh` uses: the user database's, not `$HOME`.
pub fn ssh_home() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        nix::unistd::User::from_uid(nix::unistd::geteuid())
            .ok()
            .flatten()
            .map(|user| user.dir)
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
    }
    #[cfg(not(unix))]
    {
        std::env::var_os("USERPROFILE").map(PathBuf::from)
    }
}

/// The local user name (`ssh`'s default remote user).
#[must_use]
pub fn local_user_name() -> String {
    #[cfg(unix)]
    {
        nix::unistd::User::from_uid(nix::unistd::geteuid())
            .ok()
            .flatten()
            .map(|user| user.name)
            .unwrap_or_default()
    }
    #[cfg(not(unix))]
    {
        std::env::var("USERNAME").unwrap_or_default()
    }
}

/// The effective `ssh` configuration for `target` (`ssh -G`; call off the
/// main thread). `None` when `ssh` is missing or fails.
#[must_use]
pub fn effective_config(target: &SshTarget) -> Option<EffectiveConfig> {
    let mut command = ssh_tool("ssh");
    command
        .args(target.config_args())
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    let output = command.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let home = ssh_home()?;
    Some(parse_effective_config(
        &String::from_utf8_lossy(&output.stdout),
        &home,
        &local_user_name(),
    ))
}

/// The key files `ssh` will try for `target`, with their state. When `ssh
/// -G` cannot run, OpenSSH's default key files.
///
/// A key file of a saved location goes in front of
/// these and reports it with [`LoginFacts::explicit_key`].
#[must_use]
pub fn key_files(target: &SshTarget) -> Vec<(PathBuf, KeyFileState)> {
    let files = effective_config(target).map_or_else(
        || {
            ssh_home()
                .map(|home| {
                    [
                        "id_rsa",
                        "id_ecdsa",
                        "id_ecdsa_sk",
                        "id_ed25519",
                        "id_ed25519_sk",
                    ]
                    .iter()
                    .map(|name| home.join(".ssh").join(name))
                    .collect()
                })
                .unwrap_or_default()
        },
        |config| config.identity_files,
    );
    files
        .into_iter()
        .map(|path| {
            let state = inspect_key_file(&path);
            (path, state)
        })
        .collect()
}

/// Everything a refused SSH login is checked against.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoginFacts {
    pub agent: AgentFacts,
    /// The key files `ssh` tries ([`key_files`]).
    pub keys: Vec<(PathBuf, KeyFileState)>,
    /// A key file the user chose for this location: a missing
    /// one is reported, unlike missing default key files.
    pub explicit_key: Option<PathBuf>,
    /// Key files of [`Self::keys`] whose key the agent holds.
    pub held_keys: Vec<PathBuf>,
}

/// One reason a login may have been refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SshProblem {
    KeyMissing(PathBuf),
    KeyUnreadable(PathBuf),
    KeyTooOpen {
        path: PathBuf,
        mode: u32,
    },
    /// No key file exists and no agent holds a key.
    NoKeys,
    /// No agent runs (`socket`: the `SSH_AUTH_SOCK` that does not answer).
    NoAgent {
        socket: Option<String>,
    },
    /// The agent runs but holds no key.
    AgentEmpty,
    /// The agent runs, but the `GVfs` service does not use it.
    AgentHiddenFromService {
        socket: String,
    },
    /// The agent holds this key, and the login did not work with it: the
    /// server did not take it, or the agent did not sign with it.
    AgentKeyNotUsed(PathBuf),
    /// Keys were offered and the server accepted none of them.
    KeysRefused,
}

/// The reasons a login with `facts` may have failed, most specific first.
#[must_use]
pub fn diagnose_refused_login(facts: &LoginFacts) -> Vec<SshProblem> {
    let mut problems = Vec::new();
    if let Some(explicit) = &facts.explicit_key
        && facts
            .keys
            .iter()
            .any(|(path, state)| path == explicit && *state == KeyFileState::Missing)
    {
        problems.push(SshProblem::KeyMissing(explicit.clone()));
    }
    for (path, state) in &facts.keys {
        match state {
            KeyFileState::Unreadable => problems.push(SshProblem::KeyUnreadable(path.clone())),
            KeyFileState::TooOpen { mode } => problems.push(SshProblem::KeyTooOpen {
                path: path.clone(),
                mode: *mode,
            }),
            _ => {}
        }
    }
    let usable_files = facts.keys.iter().any(|(_, state)| state.usable());
    let agent_keys = facts.agent.reachable && facts.agent.keys.is_none_or(|count| count > 0);
    if facts.agent.hidden_from_service()
        && let Some(socket) = &facts.agent.socket
    {
        problems.push(SshProblem::AgentHiddenFromService {
            socket: socket.clone(),
        });
    }
    if !facts.agent.reachable {
        problems.push(SshProblem::NoAgent {
            socket: facts.agent.socket.clone(),
        });
    } else if facts.agent.keys == Some(0) {
        problems.push(SshProblem::AgentEmpty);
    }
    if !usable_files
        && !agent_keys
        && problems.iter().all(|problem| {
            !matches!(
                problem,
                SshProblem::KeyUnreadable(_) | SshProblem::KeyTooOpen { .. }
            )
        })
    {
        problems.insert(0, SshProblem::NoKeys);
    }
    let key_problem = problems.iter().any(|problem| {
        matches!(
            problem,
            SshProblem::KeyMissing(_)
                | SshProblem::KeyUnreadable(_)
                | SshProblem::KeyTooOpen { .. }
                | SshProblem::NoKeys
                | SshProblem::AgentHiddenFromService { .. }
        )
    });
    if !key_problem && (usable_files || agent_keys) {
        // The chosen key in the agent says more than "refused".
        match &facts.explicit_key {
            Some(key) if facts.held_keys.contains(key) => {
                problems.insert(0, SshProblem::AgentKeyNotUsed(key.clone()));
            }
            _ => problems.insert(0, SshProblem::KeysRefused),
        }
    }
    problems
}

/// The problems that are certain from lcmd's side alone (a key file `ssh`
/// cannot or will not use, no key at all, an agent the service does not
/// see), for a
/// failure that may also have other causes.
#[must_use]
pub fn local_problems(problems: Vec<SshProblem>) -> Vec<SshProblem> {
    let no_keys = problems.contains(&SshProblem::NoKeys);
    problems
        .into_iter()
        .filter(|problem| match problem {
            SshProblem::KeyMissing(_)
            | SshProblem::KeyUnreadable(_)
            | SshProblem::KeyTooOpen { .. }
            | SshProblem::AgentHiddenFromService { .. }
            | SshProblem::NoKeys => true,
            // Without any key, the missing agent is part of the reason.
            SshProblem::NoAgent { .. } => no_keys,
            SshProblem::AgentEmpty | SshProblem::AgentKeyNotUsed(_) | SshProblem::KeysRefused => {
                false
            }
        })
        .collect()
}

/// How to let the `GVfs` service see the session's agent.
#[must_use]
pub fn service_agent_fix() -> String {
    gettext(
        "Run “systemctl --user import-environment SSH_AUTH_SOCK” (or \
         “dbus-update-activation-environment SSH_AUTH_SOCK” on a system without \
         systemd) in your session's start-up, then log out and back in, or restart \
         the service with “systemctl --user restart gvfs-daemon” (this closes its \
         open connections).",
    )
}

impl SshProblem {
    /// A user-facing sentence (or two).
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            // Translators: {path} is a file name.
            Self::KeyMissing(path) => gettext("The key file {path} does not exist.")
                .fill(&[("path", &path.display().to_string())]),
            // Translators: {path} is a file name.
            Self::KeyUnreadable(path) => {
                gettext("The key file {path} cannot be read: check its owner and permissions.")
                    .fill(&[("path", &path.display().to_string())])
            }
            // Translators: {path} is a file name, {mode} its permissions in octal (such as 644).
            Self::KeyTooOpen { path, mode } => gettext(
                "SSH does not use the key file {path}: others may read it (permissions \
                 {mode}). Make it private with “chmod 600 {path}”.",
            )
            .fill(&[
                ("path", &path.display().to_string()),
                ("mode", &format!("{mode:o}")),
            ]),
            Self::NoKeys => gettext(
                "No SSH key was found: none of the key files SSH tries exists, and no SSH \
                 agent holds a key.",
            ),
            Self::NoAgent { socket: None } => {
                gettext("No SSH agent is running (SSH_AUTH_SOCK is not set).")
            }
            // Translators: {socket} is the path of the SSH agent's socket.
            Self::NoAgent {
                socket: Some(socket),
            } => gettext("The SSH agent at {socket} does not answer.").fill(&[("socket", socket)]),
            Self::AgentEmpty => gettext("The SSH agent holds no key: add yours with “ssh-add”."),
            // Translators: {socket} is the path of the SSH agent's socket; {fix} says how to fix it.
            Self::AgentHiddenFromService { socket } => gettext(
                "The GVfs service that makes SFTP connections does not use your SSH agent \
                 ({socket}), so it cannot use the keys in it. {fix}",
            )
            .fill(&[("socket", socket), ("fix", &service_agent_fix())]),
            // Translators: {path} is an SSH key file.
            Self::AgentKeyNotUsed(path) => gettext(
                "The SSH agent holds the key {path}, but the login did not work with it: \
                 the server does not accept it, or the agent refused to use it. GNOME’s \
                 agent refuses a key that was added to be confirmed at each use, as it \
                 cannot ask.",
            )
            .fill(&[("path", &path.display().to_string())]),
            Self::KeysRefused => gettext(
                "The server did not accept your SSH keys. Check that your public key is in \
                 the server's authorized_keys file for this user.",
            ),
        }
    }
}

/// The message for a refused SFTP login: a first sentence and the reasons.
#[must_use]
pub fn refused_login_message(problems: &[SshProblem]) -> String {
    let mut text = gettext("The server refused the login.");
    for problem in problems {
        text.push('\n');
        text.push_str(&problem.message());
    }
    text
}

/// The message for a failed SFTP connection with `problems` found locally.
#[must_use]
pub fn failed_connection_message(problems: &[SshProblem]) -> String {
    let mut text = gettext("The connection failed.");
    for problem in problems {
        text.push('\n');
        text.push_str(&problem.message());
    }
    text
}

/// The message for a changed host key (`ssh` refused to connect);
/// `alias`: the configured `HostKeyAlias`, which names the key instead.
/// `saved`: where the old keys are (file and line).
#[must_use]
pub fn host_key_changed_message(
    target: &SshTarget,
    alias: Option<&str>,
    saved: &[(PathBuf, usize)],
) -> String {
    let name = alias.map_or_else(|| target.known_hosts_name(), ToOwned::to_owned);
    changed_key_message(&target.host, &name, saved)
}

/// The same for a server known as `host` whose key is filed under `name`.
#[must_use]
pub fn changed_key_message(host: &str, name: &str, saved: &[(PathBuf, usize)]) -> String {
    /// The most places of old keys that are listed.
    const LISTED: usize = 3;
    let mut command = format!("ssh-keygen -R {}", shell_word(name));
    if let Some((file, _)) = saved.first() {
        command.push_str(" -f ");
        command.push_str(&shell_word(&file.display().to_string()));
    }
    // Translators: {host} is a server name; {command} is a command line.
    let mut text = gettext(
        "The host key of {host} is not the one saved in your known_hosts file. Someone may \
         be intercepting the connection (a man-in-the-middle attack), or the server was \
         reinstalled or got a new key. lcmd did not connect. Ask the server's administrator \
         whether its key changed and what its fingerprint is; only then remove the old key \
         with “{command}” and connect again to confirm the new one.",
    )
    .fill(&[("host", &host), ("command", &command)]);
    for (file, line) in saved.iter().take(LISTED) {
        text.push('\n');
        // Translators: {path} is a known_hosts file, {line} a line number.
        text.push_str(&gettext("The old key is in {path}, line {line}.").fill(&[
            ("path", &file.display().to_string()),
            ("line", &line.to_string()),
        ]));
    }
    text
}

/// `text` as one word of a command line the user can paste.
fn shell_word(text: &str) -> String {
    let plain = !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_alphanumeric() || "-_./:@\\".contains(c));
    if plain && (cfg!(windows) || !text.contains('\\')) {
        text.to_owned()
    } else if cfg!(windows) {
        format!("\"{text}\"")
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

/// How long `ssh-add` keeps a key in the agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentLifetime {
    /// The agent's own default (usually until it stops).
    AgentDefault,
    Seconds(u32),
}

/// The arguments of `ssh-add` for `key` (like `ssh-add [-t SECONDS] [-c]
/// KEY`).
#[must_use]
pub fn ssh_add_args(key: &Path, lifetime: AgentLifetime, confirm: bool) -> Vec<OsString> {
    let mut args = Vec::new();
    if let AgentLifetime::Seconds(seconds) = lifetime {
        args.push(OsString::from("-t"));
        args.push(OsString::from(seconds.max(1).to_string()));
    }
    if confirm {
        args.push(OsString::from("-c"));
    }
    args.push(OsString::from("--"));
    args.push(key.as_os_str().to_owned());
    args
}

/// Why a helper program failed.
#[derive(Debug, thiserror::Error)]
pub enum SshToolError {
    #[error("{}", gettext("the program cannot be started: {error}").fill(&[("error", .0)]))]
    Spawn(#[from] std::io::Error),
    #[error("{}", gettext("the program failed: {message}").fill(&[("message", .0)]))]
    Failed(String),
}

/// Runs `program` with `args`, answering its passphrase prompt with
/// `secret` through `askpass` (lcmd itself, which then copies its standard
/// input, the secret, to its standard output; see [`run_askpass`]). The
/// secret travels only through a pipe.
fn run_with_passphrase(
    program: &str,
    args: &[OsString],
    secret: &Secret,
    askpass: &Path,
) -> Result<std::process::Output, SshToolError> {
    let mut child = ssh_tool(program)
        .args(args)
        .env("SSH_ASKPASS", askpass)
        .env("SSH_ASKPASS_REQUIRE", "force")
        .env(ASKPASS_ENV, "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        // A program that never asks closes its end: that is fine.
        let _ = stdin.write_all(secret.expose().as_bytes());
        let _ = stdin.write_all(b"\n");
    }
    Ok(child.wait_with_output()?)
}

/// Whether `secret` is the passphrase of the key file `key` (`ssh-keygen
/// -y`, which needs it to derive the public key).
#[must_use]
pub fn key_accepts_passphrase(key: &Path, secret: &Secret, askpass: &Path) -> bool {
    let args = [
        OsString::from("-y"),
        OsString::from("-f"),
        key.as_os_str().to_owned(),
    ];
    run_with_passphrase("ssh-keygen", &args, secret, askpass)
        .is_ok_and(|output| output.status.success())
}

/// The first of `keys` that `secret` unlocks.
#[must_use]
pub fn key_for_passphrase(keys: &[PathBuf], secret: &Secret, askpass: &Path) -> Option<PathBuf> {
    keys.iter()
        .find(|key| key_accepts_passphrase(key, secret, askpass))
        .cloned()
}

/// Adds `key` to the agent, like `ssh-add`, with its passphrase `secret`.
pub fn add_to_agent(
    key: &Path,
    secret: &Secret,
    lifetime: AgentLifetime,
    confirm: bool,
    askpass: &Path,
) -> Result<(), SshToolError> {
    let output = run_with_passphrase(
        "ssh-add",
        &ssh_add_args(key, lifetime, confirm),
        secret,
        askpass,
    )?;
    if output.status.success() {
        Ok(())
    } else {
        let message = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        Err(SshToolError::Failed(message))
    }
}

/// The askpass helper: copies the first line of `input` (the secret lcmd
/// wrote into the pipe) to `output`.
pub fn run_askpass(input: &mut impl Read, output: &mut impl Write) -> std::io::Result<()> {
    let mut secret = zeroize::Zeroizing::new(Vec::new());
    input.take(64 * 1024).read_to_end(&mut secret)?;
    let line = secret.split(|byte| *byte == b'\n').next().unwrap_or(&[]);
    output.write_all(line)?;
    output.write_all(b"\n")?;
    output.flush()
}

/// The keyring id of a key file's remembered passphrase (one per key, never
/// a location's password).
#[must_use]
pub fn key_passphrase_id(key: &Path) -> String {
    format!("ssh-key:{}", key.display())
}

/// The keyring label of a key file's remembered passphrase.
#[must_use]
pub fn key_passphrase_label(key: &Path) -> String {
    // Translators: label of a keyring item; {path} is an SSH key file.
    gettext("SSH key passphrase for {path}").fill(&[("path", &key.display().to_string())])
}

#[cfg(test)]
#[path = "ssh_tests.rs"]
mod tests;

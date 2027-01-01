//! One SSH connection with its SFTP channel: the host key check against
//! `known_hosts`, the login (agent first, then key files, then password and
//! keyboard-interactive) and the SFTP session.
//!
//! Security rules: a host key is accepted only when `known_hosts` has it, or
//! when the user accepted it through the [`Prompter`] (then it is appended to
//! `known_hosts` first); a changed or revoked key is refused and never
//! offered for acceptance; nothing is accepted without asking. Passphrases
//! and passwords only pass through [`Secret`]s; decrypted keys stay in
//! memory for reconnections and are never written anywhere.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use lcmd_core::network::Secret;
use lcmd_core::network::known_hosts::{self, HostKeyCheck, KnownHostsFiles};
use lcmd_core::network::ssh::{self as core_ssh, KeyFileState};
use lcmd_core::network::ssh_hostkey::{self, HostKey};
use russh::MethodKind;
use russh::client::{AuthResult, Handle, KeyboardInteractiveAuthResponse};
use russh::keys::PublicKeyOrCertificate;
use russh::keys::{HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKey};
use russh_sftp::client::RawSftpSession;

use crate::agent;
use crate::login::{Answer, Attempts, ConnectError, LoggedIn, Login, Prompt, Prompter};
use crate::settings::SshSettings;
use crate::uri::ConnKey;

/// How long an SFTP request may wait for its answer (a hung server; the
/// cancel token of the caller stops waiting earlier).
const REQUEST_TIMEOUT_SECONDS: u64 = 120;
/// Keepalives: a dead connection is noticed after about a minute.
const KEEPALIVE: Duration = Duration::from_secs(15);
const KEEPALIVE_MAX: usize = 4;
/// Attempts per passphrase or password, as `ssh`'s `NumberOfPasswordPrompts`.
const PROMPTS: usize = 3;
/// Private key files are small; a larger file is no key.
const MAX_KEY_FILE: u64 = 256 * 1024;
/// Default SFTP read and write sizes without the `limits@openssh.com`
/// extension (what every server accepts).
const DEFAULT_CHUNK: u32 = 32 * 1024;
/// Upper bound with the extension (OpenSSH offers 255 KiB).
const MAX_CHUNK: u64 = 255 * 1024;

/// What the user gave in an earlier connection to the same server, kept in
/// memory for reconnections (a dropped connection, a new job).
#[derive(Default)]
pub(crate) struct Memory {
    /// Keys decrypted with a passphrase the user typed.
    pub(crate) keys: Vec<(PathBuf, Arc<PrivateKey>)>,
    pub(crate) password: Option<Secret>,
}

/// An established SFTP connection.
pub(crate) struct Conn {
    handle: Handle<Client>,
    pub(crate) sftp: Arc<RawSftpSession>,
    pub(crate) posix_rename: bool,
    /// The server can change a symbolic link itself (`lsetstat@openssh.com`).
    pub(crate) lsetstat: bool,
    pub(crate) read_len: u32,
    pub(crate) write_len: u32,
    closed: Arc<AtomicBool>,
}

impl Conn {
    /// Whether the connection is gone (dropped by the server or the
    /// network, or keepalives unanswered).
    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire) || self.handle.is_closed()
    }

    pub(crate) async fn close(&self) {
        let _ = self.sftp.close_session();
        let _ = self
            .handle
            .disconnect(russh::Disconnect::ByApplication, "", "")
            .await;
    }
}

/// What the host key check decided, when it refused.
#[derive(Clone, Debug)]
enum KeyOutcome {
    Refused,
    Unverified,
    Changed {
        file: PathBuf,
        line: usize,
        key: HostKey,
    },
    Revoked {
        file: PathBuf,
        line: usize,
    },
    NotAKey,
}

/// Checks the server's host key against `known_hosts`.
struct Verifier {
    /// The name of the keys in `known_hosts` (`HostKeyAlias`, else
    /// `host` or `[host]:port`).
    lookup: String,
    /// The server as the user knows it, for the question.
    shown: String,
    files: Vec<PathBuf>,
    /// Where an accepted key is appended.
    append_to: Option<PathBuf>,
    hash: bool,
    prompter: Arc<dyn Prompter>,
    outcome: Mutex<Option<KeyOutcome>>,
    /// The user is being asked about the key (the connect timeout waits).
    asking: AtomicBool,
}

impl Verifier {
    fn refuse(&self, outcome: KeyOutcome) -> bool {
        *self.outcome.lock().unwrap_or_else(PoisonError::into_inner) = Some(outcome);
        false
    }

    async fn check(&self, key: &PublicKeyOrCertificate) -> bool {
        // Host certificates are never requested (no certificate algorithms
        // are offered), so a certificate here is refused.
        let PublicKeyOrCertificate::PublicKey { key, .. } = key else {
            return self.refuse(KeyOutcome::NotAKey);
        };
        let Ok(blob) = key.to_bytes() else {
            return self.refuse(KeyOutcome::NotAKey);
        };
        let Some(key_type) = known_hosts::blob_key_type(&blob).map(str::to_owned) else {
            return self.refuse(KeyOutcome::NotAKey);
        };
        let host_key = HostKey {
            key_type,
            blob: base64::engine::general_purpose::STANDARD.encode(&blob),
        };
        let files = self.files.clone();
        let lookup = self.lookup.clone();
        let check = tokio::task::spawn_blocking(move || {
            KnownHostsFiles::read(&files).check(&lookup, &blob)
        })
        .await;
        match check {
            Ok(HostKeyCheck::Known) => true,
            Ok(HostKeyCheck::Changed { file, line }) => self.refuse(KeyOutcome::Changed {
                file,
                line,
                key: host_key,
            }),
            Ok(HostKeyCheck::Revoked { file, line }) => {
                self.refuse(KeyOutcome::Revoked { file, line })
            }
            Ok(HostKeyCheck::Unknown { other_types }) => {
                self.ask_unknown(host_key, other_types).await
            }
            Err(_) => self.refuse(KeyOutcome::Unverified),
        }
    }

    async fn ask_unknown(&self, key: HostKey, other_types: Vec<String>) -> bool {
        let Some(known_hosts) = self.append_to.clone() else {
            return self.refuse(KeyOutcome::Unverified);
        };
        if !self.prompter.interactive() {
            return self.refuse(KeyOutcome::Unverified);
        }
        let prompter = self.prompter.clone();
        let prompt = Prompt::UnknownHostKey {
            host: self.shown.clone(),
            key: key.clone(),
            other_types,
            known_hosts: known_hosts.clone(),
        };
        self.asking.store(true, Ordering::Release);
        let answer = tokio::task::spawn_blocking(move || prompter.ask(prompt))
            .await
            .unwrap_or(Answer::Cancel);
        self.asking.store(false, Ordering::Release);
        if !matches!(answer, Answer::Accept) {
            return self.refuse(KeyOutcome::Refused);
        }
        let lookup = self.lookup.clone();
        let hash = self.hash;
        // The key is trusted because the user accepted it; a file that
        // cannot be written only means the next connection asks again.
        let _ = tokio::task::spawn_blocking(move || {
            let salt = if hash {
                let mut salt = [0_u8; 20];
                getrandom_salt(&mut salt).then_some(salt)
            } else {
                None
            };
            let line = ssh_hostkey::known_hosts_line(&lookup, &key, salt.as_ref());
            ssh_hostkey::append_known_hosts(&known_hosts, &line)
        })
        .await;
        true
    }

    fn outcome(&self) -> Option<KeyOutcome> {
        self.outcome
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// A random salt for a hashed `known_hosts` name (`false`: none could be
/// made; the name is then written in plain text).
fn getrandom_salt(salt: &mut [u8; 20]) -> bool {
    getrandom::fill(salt).is_ok()
}

pub(crate) struct Client {
    verifier: Arc<Verifier>,
    closed: Arc<AtomicBool>,
}

/// lcmd opens one session channel itself and asks for nothing else, so
/// every channel a server opens (session, forwarded TCP or socket, X11,
/// agent, unknown types) is refused: the library's default handlers do that,
/// and `tests/hostile_server.rs` checks it. The same holds for a host key that
/// changes when the session keys are renewed (the default
/// `check_server_key_rekey`).
impl russh::client::Handler for Client {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        Ok(self.verifier.check(server_public_key).await)
    }

    fn disconnected(
        &mut self,
        reason: russh::client::DisconnectReason<Self::Error>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        self.closed.store(true, Ordering::Release);
        let result = match reason {
            russh::client::DisconnectReason::ReceivedDisconnect(_) => Ok(()),
            russh::client::DisconnectReason::Error(error) => Err(error),
        };
        std::future::ready(result)
    }
}

/// The `known_hosts` key type of a host key algorithm (RSA signatures all
/// use `ssh-rsa` keys).
fn algorithm_key_type(algorithm: &russh::keys::Algorithm) -> String {
    if matches!(algorithm, russh::keys::Algorithm::Rsa { .. }) {
        "ssh-rsa".to_owned()
    } else {
        algorithm.as_str().to_owned()
    }
}

/// The large fixed Diffie-Hellman groups, which the library no longer offers
/// by itself (they cost CPU time). They stay the last choice, for servers
/// that accept nothing else: the client's order decides, so they are used
/// only then, and the private exponents are bounded by the library.
const LARGE_DH_GROUPS: [russh::kex::Name; 4] = [
    russh::kex::DH_G16_SHA512,
    russh::kex::DH_G18_SHA512,
    russh::kex::DH_G15_SHA512,
    russh::kex::DH_G17_SHA512,
];

/// The library's preferences, with the large DH groups last and with the
/// host key algorithms `known_hosts` already has for the server first, so a
/// known server presents a key that can be checked (as `ssh` orders
/// `HostKeyAlgorithms`).
fn preferred_for(known_types: &[String]) -> russh::Preferred {
    let mut preferred = russh::Preferred::DEFAULT.clone();
    let mut kex = preferred.kex.to_vec();
    kex.extend(LARGE_DH_GROUPS);
    preferred.kex = std::borrow::Cow::Owned(kex);
    let mut keys: Vec<russh::keys::Algorithm> = preferred.key.to_vec();
    keys.sort_by_key(|algorithm| !known_types.contains(&algorithm_key_type(algorithm)));
    preferred.key = std::borrow::Cow::Owned(keys);
    preferred
}

/// Everything one connection attempt needs.
pub(crate) struct Attempt<'a> {
    pub(crate) key: &'a ConnKey,
    pub(crate) login: &'a Login,
    pub(crate) settings: &'a SshSettings,
    pub(crate) prompter: Arc<dyn Prompter>,
    pub(crate) memory: &'a Mutex<Memory>,
    pub(crate) timeout: Duration,
}

fn io_reason(error: &russh::Error) -> Option<String> {
    match error {
        russh::Error::IO(error) => Some(error.to_string()),
        russh::Error::Disconnect => {
            Some(lcmd_core::i18n::gettext("the server closed the connection"))
        }
        _ => None,
    }
}

/// Connects, checks the host key and logs in; then opens the SFTP channel.
pub(crate) async fn connect(attempt: Attempt<'_>) -> Result<(Conn, LoggedIn), ConnectError> {
    let Attempt {
        key,
        login,
        settings,
        prompter,
        memory,
        timeout,
    } = attempt;
    let shown = key.display_host();
    if settings.proxied {
        return Err(ConnectError::Proxied { host: shown });
    }
    let host = settings
        .hostname
        .clone()
        .unwrap_or_else(|| key.host.clone());
    let port = key.port.or(settings.port).unwrap_or(22);
    let user = key
        .user
        .clone()
        .or_else(|| login.user.clone())
        .or_else(|| settings.user.clone())
        .unwrap_or_else(core_ssh::local_user_name);
    let lookup = settings
        .host_key_alias
        .clone()
        .unwrap_or_else(|| known_hosts::lookup_name(&host, port));
    let files = settings.known_hosts_files();
    let known_types = {
        let files = files.clone();
        let lookup = lookup.clone();
        tokio::task::spawn_blocking(move || KnownHostsFiles::read(&files).known_types(&lookup))
            .await
            .unwrap_or_default()
    };
    let verifier = Arc::new(Verifier {
        lookup,
        shown: shown.clone(),
        files,
        append_to: settings.user_known_hosts.first().cloned(),
        hash: settings.hash_known_hosts,
        prompter: prompter.clone(),
        outcome: Mutex::new(None),
        asking: AtomicBool::new(false),
    });
    let closed = Arc::new(AtomicBool::new(false));
    let mut config = russh::client::Config::default();
    config.keepalive_interval = Some(KEEPALIVE);
    config.keepalive_max = KEEPALIVE_MAX;
    config.nodelay = true;
    config.preferred = preferred_for(&known_types);
    let config = Arc::new(config);
    let client = Client {
        verifier: verifier.clone(),
        closed: closed.clone(),
    };
    // Looked up on its own: a lookup that fails or takes too long has not
    // reached the server, and the connection's error would not say so.
    let found = tokio::time::timeout(timeout, tokio::net::lookup_host((host.as_str(), port))).await;
    let Ok(Ok(found)) = found else {
        return Err(ConnectError::Unreachable {
            host: shown,
            reason: lcmd_core::network::name_lookup_failed(),
        });
    };
    let addresses: Vec<SocketAddr> = found.collect();
    // The TCP connection and the key exchange are bounded by the timeout,
    // except while the user answers the host key question (they may take
    // their time; the caller's cancel token ends it).
    let connecting = russh::client::connect(config, &addresses[..], client);
    let connected = within_timeout(connecting, timeout, &verifier).await;
    let mut handle = match connected {
        None if verifier.outcome().is_none() => return Err(ConnectError::TimedOut),
        None => return Err(host_key_error(&verifier, &shown)),
        Some(Ok(handle)) => handle,
        Some(Err(error)) => {
            if verifier.outcome().is_some() {
                return Err(host_key_error(&verifier, &shown));
            }
            return Err(match io_reason(&error) {
                Some(reason) => ConnectError::Unreachable {
                    host: shown,
                    reason,
                },
                None => ConnectError::Protocol(error.to_string()),
            });
        }
    };
    let logged_in = authenticate(
        &mut handle,
        &Auth {
            user: &user,
            shown: &shown,
            login,
            settings,
            prompter: prompter.as_ref(),
            memory,
        },
    )
    .await?;
    let conn = open_sftp(handle, closed).await?;
    Ok((conn, logged_in))
}

/// Waits for `future` for at most `timeout`, except while the user answers
/// the host key question (`None`: timed out).
async fn within_timeout<T>(
    future: impl Future<Output = T>,
    timeout: Duration,
    verifier: &Verifier,
) -> Option<T> {
    let mut future = std::pin::pin!(future);
    loop {
        match tokio::time::timeout(timeout, &mut future).await {
            Ok(result) => return Some(result),
            Err(_) if verifier.asking.load(Ordering::Acquire) => {}
            Err(_) => return None,
        }
    }
}

fn host_key_error(verifier: &Verifier, shown: &str) -> ConnectError {
    match verifier.outcome() {
        Some(KeyOutcome::Refused) => ConnectError::HostKeyRefused,
        Some(KeyOutcome::Changed { file, line, key }) => ConnectError::HostKeyChanged {
            host: shown.to_owned(),
            name: verifier.lookup.clone(),
            file,
            line,
            key: Box::new(key),
        },
        Some(KeyOutcome::Revoked { file, line }) => ConnectError::HostKeyRevoked { file, line },
        Some(KeyOutcome::Unverified) | None => ConnectError::HostKeyUnverified {
            host: shown.to_owned(),
        },
        Some(KeyOutcome::NotAKey) => ConnectError::Protocol(lcmd_core::i18n::gettext(
            "the server sent no usable host key",
        )),
    }
}

async fn open_sftp(handle: Handle<Client>, closed: Arc<AtomicBool>) -> Result<Conn, ConnectError> {
    let protocol = |error: &dyn std::fmt::Display| ConnectError::Protocol(error.to_string());
    let channel = handle
        .channel_open_session()
        .await
        .map_err(|error| protocol(&error))?;
    channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(|error| protocol(&error))?;
    let config = russh_sftp::client::Config {
        request_timeout_secs: REQUEST_TIMEOUT_SECONDS,
        ..russh_sftp::client::Config::default()
    };
    let mut sftp = RawSftpSession::new_with_config(channel.into_stream(), config);
    let version = sftp.init().await.map_err(|error| protocol(&error))?;
    let has = |name: &str, value: &str| {
        version
            .extensions
            .get(name)
            .is_some_and(|found| found == value)
    };
    let posix_rename = has(russh_sftp::extensions::POSIX_RENAME, "1");
    let lsetstat = has(crate::lsetstat::EXTENSION, "1");
    let (mut read_len, mut write_len) = (DEFAULT_CHUNK, DEFAULT_CHUNK);
    if has(russh_sftp::extensions::LIMITS, "1")
        && let Ok(limits) = sftp.limits().await
    {
        let bound = |value: u64| {
            u32::try_from(value.clamp(u64::from(DEFAULT_CHUNK), MAX_CHUNK)).unwrap_or(DEFAULT_CHUNK)
        };
        if limits.max_read_len > 0 {
            read_len = bound(limits.max_read_len);
        }
        if limits.max_write_len > 0 {
            write_len = bound(limits.max_write_len);
        }
        sftp.set_limits(limits.into());
    }
    Ok(Conn {
        handle,
        sftp: Arc::new(sftp),
        posix_rename,
        lsetstat,
        read_len,
        write_len,
        closed,
    })
}

struct Auth<'a> {
    user: &'a str,
    shown: &'a str,
    login: &'a Login,
    settings: &'a SshSettings,
    prompter: &'a dyn Prompter,
    memory: &'a Mutex<Memory>,
}

/// Asks `prompter` off the runtime's worker threads.
fn ask(prompter: &dyn Prompter, prompt: Prompt) -> Answer {
    // The prompter may block for as long as the user takes: that must not
    // hold a worker of the runtime.
    tokio::task::block_in_place(|| prompter.ask(prompt))
}

/// A signer that only learns whether the server would accept a key (the
/// server asks for a signature only for a key it accepts), so an encrypted
/// key's passphrase is asked only when it is worth it.
struct Probe {
    accepted: bool,
}

#[derive(Debug)]
struct ProbeDone;

impl From<russh::SendError> for ProbeDone {
    fn from(_: russh::SendError) -> Self {
        Self
    }
}

impl russh::Signer for Probe {
    type Error = ProbeDone;

    #[allow(clippy::manual_async_fn)]
    fn auth_sign(
        &mut self,
        _key: &russh::keys::agent::AgentIdentity,
        _hash_alg: Option<HashAlg>,
        _to_sign: Vec<u8>,
    ) -> impl Future<Output = Result<Vec<u8>, Self::Error>> + Send {
        self.accepted = true;
        async { Err(ProbeDone) }
    }
}

fn read_key_text(path: &Path) -> Option<String> {
    use std::io::Read as _;
    let mut text = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_KEY_FILE)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

/// The public key of the private key file `path` (whose text is `text`):
/// from `path.pub`, else from the OpenSSH key file itself (its public part
/// is not encrypted).
fn public_key_of(path: &Path, text: &str) -> Option<PublicKey> {
    let mut public = path.as_os_str().to_owned();
    public.push(".pub");
    if let Ok(key) = russh::keys::load_public_key(PathBuf::from(public)) {
        return Some(key);
    }
    russh::keys::ssh_key::PrivateKey::from_openssh(text)
        .ok()
        .map(|key| key.public_key().clone())
}

fn methods_of(set: &[MethodKind]) -> Vec<String> {
    set.iter()
        .map(|kind| <&'static str>::from(kind).to_owned())
        .collect()
}

async fn rsa_hash(handle: &Handle<Client>, algorithm: &russh::keys::Algorithm) -> Option<HashAlg> {
    if !matches!(algorithm, russh::keys::Algorithm::Rsa { .. }) {
        return None;
    }
    handle
        .best_supported_rsa_hash()
        .await
        .ok()
        .flatten()
        .flatten()
}

/// The key files to try, in order: the location's first, then (unless
/// only that one may be used) `ssh`'s `IdentityFile`s or the defaults.
fn key_files(auth: &Auth<'_>, identities_only: bool) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = auth.login.key_file.iter().cloned().collect();
    if !(identities_only && auth.login.key_file.is_some()) {
        for path in &auth.settings.identity_files {
            if !files.contains(path) {
                files.push(path.clone());
            }
        }
    }
    files
}

enum KeyResult {
    LoggedIn(LoggedIn),
    Refused,
    Skipped,
}

#[allow(clippy::too_many_lines)]
async fn authenticate(
    handle: &mut Handle<Client>,
    auth: &Auth<'_>,
) -> Result<LoggedIn, ConnectError> {
    let protocol = |error: &dyn std::fmt::Display| ConnectError::Protocol(error.to_string());
    let mut attempts = Attempts::default();
    let methods = match handle
        .authenticate_none(auth.user)
        .await
        .map_err(|error| protocol(&error))?
    {
        AuthResult::Success => return Ok(LoggedIn::None),
        AuthResult::Failure {
            remaining_methods, ..
        } => remaining_methods.to_vec(),
    };
    attempts.server_methods = methods_of(&methods);
    let identities_only = auth.login.identities_only || auth.settings.identities_only;
    let files = key_files(auth, identities_only);
    if methods.contains(&MethodKind::PublicKey) {
        if let Some(logged_in) =
            agent_login(handle, auth, &files, identities_only, &mut attempts).await
        {
            return Ok(logged_in);
        }
        // Keys unlocked in an earlier connection.
        let remembered: Vec<(PathBuf, Arc<PrivateKey>)> = auth
            .memory
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .keys
            .clone();
        for (path, key) in remembered {
            if !files.contains(&path) {
                continue;
            }
            let hash = rsa_hash(handle, &key.algorithm()).await;
            if let Ok(AuthResult::Success) = handle
                .authenticate_publickey(auth.user, PrivateKeyWithHashAlg::new(key, hash))
                .await
            {
                return Ok(LoggedIn::KeyFile { path, typed: false });
            }
        }
        let agent_running = agent::running(&auth.settings.agent).await;
        for path in &files {
            let explicit = auth.login.key_file.as_ref() == Some(path);
            match key_file_login(handle, auth, path, explicit, agent_running, &mut attempts).await?
            {
                KeyResult::LoggedIn(logged_in) => return Ok(logged_in),
                KeyResult::Refused | KeyResult::Skipped => {}
            }
        }
    }
    if methods.contains(&MethodKind::Password) {
        if let Some(logged_in) = password_login(handle, auth, &mut attempts).await? {
            return Ok(logged_in);
        }
    } else if methods.contains(&MethodKind::KeyboardInteractive)
        && let Some(logged_in) = keyboard_login(handle, auth, &mut attempts).await?
    {
        return Ok(logged_in);
    }
    Err(ConnectError::LoginRefused {
        user: auth.user.to_owned(),
        host: auth.shown.to_owned(),
        attempts: Box::new(attempts),
    })
}

/// Tries the agent's keys (with `IdentitiesOnly` only those of `files`).
async fn agent_login(
    handle: &mut Handle<Client>,
    auth: &Auth<'_>,
    files: &[PathBuf],
    identities_only: bool,
    attempts: &mut Attempts,
) -> Option<LoggedIn> {
    let mut agent = agent::connect(&auth.settings.agent).await?;
    let mut keys = agent::identities(&mut agent).await;
    attempts.agent_keys = Some(keys.len());
    if identities_only {
        let allowed: Vec<PublicKey> = files
            .iter()
            .filter_map(|path| {
                let text = read_key_text(path)?;
                public_key_of(path, &text)
            })
            .collect();
        keys.retain(|key| {
            allowed
                .iter()
                .any(|allowed| allowed.key_data() == key.key_data())
        });
    }
    for key in keys {
        let hash = rsa_hash(handle, &key.algorithm()).await;
        let mut signing = agent::Signing::new(&mut agent);
        if let Ok(AuthResult::Success) = handle
            .authenticate_publickey_with(auth.user, key, hash, &mut signing)
            .await
        {
            return Some(LoggedIn::Agent);
        }
        if signing.gave_up {
            break;
        }
    }
    None
}

async fn key_file_login(
    handle: &mut Handle<Client>,
    auth: &Auth<'_>,
    path: &Path,
    explicit: bool,
    agent_running: bool,
    attempts: &mut Attempts,
) -> Result<KeyResult, ConnectError> {
    let state = {
        let path = path.to_owned();
        tokio::task::spawn_blocking(move || core_ssh::inspect_key_file(&path))
            .await
            .unwrap_or(KeyFileState::Unreadable)
    };
    match state {
        KeyFileState::Encrypted | KeyFileState::Unencrypted => {}
        // The default key files usually do not all exist.
        KeyFileState::Missing if !explicit => return Ok(KeyResult::Skipped),
        state => {
            attempts.unusable_keys.push((path.to_owned(), state));
            return Ok(KeyResult::Skipped);
        }
    }
    let Some(text) = read_key_text(path) else {
        attempts
            .unusable_keys
            .push((path.to_owned(), KeyFileState::Unreadable));
        return Ok(KeyResult::Skipped);
    };
    attempts.key_files.push(path.to_owned());
    let refused = |attempts: &mut Attempts| {
        attempts.refused_keys.push(path.to_owned());
        KeyResult::Refused
    };
    if state == KeyFileState::Unencrypted {
        let Ok(key) = russh::keys::decode_secret_key(&text, None) else {
            attempts
                .unusable_keys
                .push((path.to_owned(), KeyFileState::NotAKey));
            return Ok(KeyResult::Skipped);
        };
        let hash = rsa_hash(handle, &key.algorithm()).await;
        return match handle
            .authenticate_publickey(auth.user, PrivateKeyWithHashAlg::new(Arc::new(key), hash))
            .await
        {
            Ok(AuthResult::Success) => Ok(KeyResult::LoggedIn(LoggedIn::KeyFile {
                path: path.to_owned(),
                typed: false,
            })),
            _ => Ok(refused(attempts)),
        };
    }
    // Encrypted: ask for the passphrase only when the server would take the
    // key.
    if let Some(public) = public_key_of(path, &text) {
        let hash = rsa_hash(handle, &public.algorithm()).await;
        let mut probe = Probe { accepted: false };
        let result = handle
            .authenticate_publickey_with(auth.user, public, hash, &mut probe)
            .await;
        if let Ok(AuthResult::Success) = result {
            return Ok(KeyResult::LoggedIn(LoggedIn::KeyFile {
                path: path.to_owned(),
                typed: false,
            }));
        }
        if !probe.accepted {
            return Ok(refused(attempts));
        }
    }
    if !auth.prompter.interactive() {
        return Err(ConnectError::NeedsUser {
            host: auth.shown.to_owned(),
        });
    }
    let result = passphrase_login(handle, auth, path, &text, agent_running).await?;
    Ok(result.unwrap_or_else(|| refused(attempts)))
}

/// Asks for the passphrase of the encrypted key file `path` (up to
/// [`PROMPTS`] times) and logs in with the key: `None` when the server
/// refused it or no passphrase was right.
async fn passphrase_login(
    handle: &mut Handle<Client>,
    auth: &Auth<'_>,
    path: &Path,
    text: &str,
    agent_running: bool,
) -> Result<Option<KeyResult>, ConnectError> {
    for round in 0..PROMPTS {
        let prompt = Prompt::KeyPassphrase {
            key: path.to_owned(),
            host: auth.shown.to_owned(),
            retry: round > 0,
            agent_running,
        };
        let Answer::Secret(passphrase) = ask(auth.prompter, prompt) else {
            return Err(ConnectError::Cancelled);
        };
        let Ok(key) = russh::keys::decode_secret_key(text, Some(passphrase.expose())) else {
            continue;
        };
        let key = Arc::new(key);
        let hash = rsa_hash(handle, &key.algorithm()).await;
        let result = handle
            .authenticate_publickey(auth.user, PrivateKeyWithHashAlg::new(key.clone(), hash))
            .await;
        if !matches!(result, Ok(AuthResult::Success)) {
            return Ok(None);
        }
        auth.memory
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .keys
            .push((path.to_owned(), key));
        return Ok(Some(KeyResult::LoggedIn(LoggedIn::KeyFile {
            path: path.to_owned(),
            typed: true,
        })));
    }
    Ok(None)
}

/// The password to try in round `round`: a remembered or saved one first,
/// then the prompter's.
fn password_for(
    auth: &Auth<'_>,
    round: usize,
    stored: Option<&Secret>,
) -> Result<Secret, ConnectError> {
    if round == 0
        && let Some(secret) = stored
    {
        return Ok(secret.clone());
    }
    if !auth.prompter.interactive() {
        return Err(ConnectError::NeedsUser {
            host: auth.shown.to_owned(),
        });
    }
    let prompt = Prompt::Password {
        user: auth.user.to_owned(),
        host: auth.shown.to_owned(),
        retry: round > 0,
    };
    match ask(auth.prompter, prompt) {
        Answer::Secret(secret) => Ok(secret),
        _ => Err(ConnectError::Cancelled),
    }
}

fn stored_password(auth: &Auth<'_>) -> Option<Secret> {
    auth.memory
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .password
        .clone()
        .or_else(|| auth.login.password.clone())
}

async fn password_login(
    handle: &mut Handle<Client>,
    auth: &Auth<'_>,
    attempts: &mut Attempts,
) -> Result<Option<LoggedIn>, ConnectError> {
    let stored = stored_password(auth);
    let rounds = PROMPTS + usize::from(stored.is_some());
    for round in 0..rounds {
        let secret = password_for(auth, round, stored.as_ref())?;
        match handle
            .authenticate_password(auth.user, secret.expose())
            .await
        {
            Ok(AuthResult::Success) => {
                auth.memory
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .password = Some(secret);
                return Ok(Some(LoggedIn::Password));
            }
            Ok(AuthResult::Failure { .. }) => attempts.password_refused = true,
            Err(error) => return Err(ConnectError::Protocol(error.to_string())),
        }
    }
    Ok(None)
}

async fn keyboard_login(
    handle: &mut Handle<Client>,
    auth: &Auth<'_>,
    attempts: &mut Attempts,
) -> Result<Option<LoggedIn>, ConnectError> {
    let stored = stored_password(auth);
    let mut password_rounds = 0;
    // The password given in this attempt, kept once the server took it.
    let mut given: Option<Secret> = None;
    for _ in 0..=PROMPTS {
        let mut response = handle
            .authenticate_keyboard_interactive_start(auth.user, None)
            .await
            .map_err(|error| ConnectError::Protocol(error.to_string()))?;
        // A server may ask several rounds of questions in one attempt.
        for _ in 0..16 {
            match response {
                KeyboardInteractiveAuthResponse::Success => {
                    if let Some(secret) = given {
                        auth.memory
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .password = Some(secret);
                    }
                    return Ok(Some(LoggedIn::KeyboardInteractive));
                }
                KeyboardInteractiveAuthResponse::Failure { .. } => {
                    attempts.password_refused = true;
                    break;
                }
                KeyboardInteractiveAuthResponse::InfoRequest {
                    name,
                    instructions,
                    prompts,
                } => {
                    let answers: Vec<Secret> = if prompts.is_empty() {
                        Vec::new()
                    } else if prompts.len() == 1 && !prompts[0].echo {
                        // The usual PAM "Password:" question.
                        let secret = password_for(auth, password_rounds, stored.as_ref())?;
                        password_rounds += 1;
                        given = Some(secret.clone());
                        vec![secret]
                    } else {
                        if !auth.prompter.interactive() {
                            return Err(ConnectError::NeedsUser {
                                host: auth.shown.to_owned(),
                            });
                        }
                        let prompt = Prompt::KeyboardInteractive {
                            host: auth.shown.to_owned(),
                            name,
                            instructions,
                            prompts: prompts
                                .iter()
                                .map(|prompt| (prompt.prompt.clone(), prompt.echo))
                                .collect(),
                        };
                        match ask(auth.prompter, prompt) {
                            Answer::Responses(answers) if answers.len() == prompts.len() => answers,
                            _ => return Err(ConnectError::Cancelled),
                        }
                    };
                    response = handle
                        .authenticate_keyboard_interactive_respond(
                            answers
                                .iter()
                                .map(|answer| answer.expose().to_owned())
                                .collect(),
                        )
                        .await
                        .map_err(|error| ConnectError::Protocol(error.to_string()))?;
                }
            }
        }
    }
    Ok(None)
}

/// Decrypts the key file `path` with `passphrase` (to add it to an agent).
pub(crate) fn decrypt_key(path: &Path, passphrase: &Secret) -> Result<PrivateKey, String> {
    let text = read_key_text(path)
        .ok_or_else(|| lcmd_core::i18n::gettext("the key file cannot be read"))?;
    russh::keys::decode_secret_key(&text, Some(passphrase.expose()))
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_key_types_come_first() {
        let preferred = preferred_for(&["ecdsa-sha2-nistp256".to_owned()]);
        assert_eq!(algorithm_key_type(&preferred.key[0]), "ecdsa-sha2-nistp256");
        let preferred = preferred_for(&["ssh-rsa".to_owned()]);
        assert!(matches!(
            preferred.key[0],
            russh::keys::Algorithm::Rsa { .. }
        ));
        // Nothing known: russh's own order.
        assert_eq!(preferred_for(&[]).key, russh::Preferred::DEFAULT.key);
    }
}

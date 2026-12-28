//! A server's host keys fetched with `ssh-keyscan`, their fingerprints, and
//! the `known_hosts` lines for them (no GTK, no GIO).
//!
//! `GVfs` cannot read the fingerprint from the host key prompt of OpenSSH 10
//! ("key fingerprint is: SHA256:…") and passes on `???`. lcmd then refuses
//! `GVfs`'s question, fetches the keys itself with `ssh-keyscan` (same host,
//! port and key types as `ssh` would use, from `ssh -G`), shows their
//! fingerprints, and only when the user accepts them appends exactly those
//! keys to the `known_hosts` file `ssh` uses ([`append_known_hosts`]). The
//! next connection is checked by `ssh` itself: a server that presents another
//! key is refused ("Host key verification failed").

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use super::ssh::{EffectiveConfig, SshTarget};

/// The `ssh-keyscan -t` type of a host key algorithm of `HostKeyAlgorithms`
/// (`None` for certificates and types `ssh-keyscan` cannot fetch).
#[must_use]
pub fn scan_type(algorithm: &str) -> Option<&'static str> {
    if algorithm.contains("-cert-") {
        return None;
    }
    if algorithm.starts_with("sk-ssh-ed25519") {
        Some("ed25519-sk")
    } else if algorithm.starts_with("sk-ecdsa-") {
        Some("ecdsa-sk")
    } else if algorithm == "ssh-ed25519" {
        Some("ed25519")
    } else if algorithm.starts_with("ecdsa-sha2-") {
        Some("ecdsa")
    } else if algorithm == "ssh-rsa" || algorithm.starts_with("rsa-sha2-") {
        Some("rsa")
    } else {
        None
    }
}

/// The `ssh-keyscan -t` types of `algorithms`, in order, each once.
#[must_use]
pub fn scan_types(algorithms: &[String]) -> Vec<&'static str> {
    let mut types = Vec::new();
    for algorithm in algorithms {
        if let Some(kind) = scan_type(algorithm)
            && !types.contains(&kind)
        {
            types.push(kind);
        }
    }
    types
}

/// One host key of a server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostKey {
    /// The key type as in `known_hosts` (`ssh-ed25519`, `ecdsa-sha2-nistp256`,
    /// `ssh-rsa`, …).
    pub key_type: String,
    /// The public key blob, base64 as in `known_hosts`.
    pub blob: String,
}

impl HostKey {
    /// The key's SHA256 fingerprint as OpenSSH shows it (`SHA256:…`).
    #[must_use]
    pub fn fingerprint(&self) -> String {
        use base64::Engine as _;
        use sha2::Digest as _;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&self.blob)
            .unwrap_or_default();
        let digest = sha2::Sha256::digest(&bytes);
        format!(
            "SHA256:{}",
            base64::engine::general_purpose::STANDARD_NO_PAD.encode(digest)
        )
    }

    /// The key type as `ssh-keygen -l` names it (`ED25519`, `ECDSA`, `RSA`,
    /// `ED25519-SK`, `ECDSA-SK`).
    #[must_use]
    pub fn type_label(&self) -> String {
        let kind = self.key_type.as_str();
        if kind.starts_with("sk-ssh-ed25519") {
            "ED25519-SK".to_owned()
        } else if kind.starts_with("sk-ecdsa") {
            "ECDSA-SK".to_owned()
        } else if kind == "ssh-ed25519" {
            "ED25519".to_owned()
        } else if kind.starts_with("ecdsa-") {
            "ECDSA".to_owned()
        } else if kind == "ssh-rsa" {
            "RSA".to_owned()
        } else {
            kind.to_ascii_uppercase()
        }
    }
}

/// Whether `blob` is base64 of an SSH public key of type `key_type` (its
/// first field names the type again).
fn valid_blob(key_type: &str, blob: &str) -> bool {
    use base64::Engine as _;
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(blob) else {
        return false;
    };
    let Some(length) = bytes
        .get(..4)
        .and_then(|length| <[u8; 4]>::try_from(length).ok())
        .map(|length| u32::from_be_bytes(length) as usize)
    else {
        return false;
    };
    bytes.get(4..4 + length) == Some(key_type.as_bytes())
}

/// The keys in `ssh-keyscan`'s output (`host type base64` lines; comments
/// and anything malformed skipped; each key once).
#[must_use]
pub fn parse_keyscan(output: &str) -> Vec<HostKey> {
    let mut keys: Vec<HostKey> = Vec::new();
    for line in output.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split_whitespace();
        let (Some(_host), Some(key_type), Some(blob)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let plain = key_type
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'@' | b'.'));
        if !plain || !valid_blob(key_type, blob) {
            continue;
        }
        let key = HostKey {
            key_type: key_type.to_owned(),
            blob: blob.to_owned(),
        };
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys
}

/// What `ssh-keyscan` asks and where the keys go, from `ssh -G`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanPlan {
    /// The server `ssh` connects to (`HostName`).
    pub host: String,
    pub port: u16,
    /// The `ssh-keyscan -t` types, in `ssh`'s order.
    pub types: Vec<&'static str>,
    /// The name of the server's keys in `known_hosts`: `HostKeyAlias`, else
    /// the host (`[host]:port` for another port than 22).
    pub known_hosts_name: String,
    /// The `known_hosts` file `ssh` adds keys to (the first
    /// `UserKnownHostsFile`).
    pub known_hosts_file: PathBuf,
    /// `HashKnownHosts`.
    pub hash: bool,
}

impl ScanPlan {
    /// The plan for `target` with its effective configuration; `None` when
    /// `ssh-keyscan` cannot ask the server as `ssh` would (a proxy, no key
    /// types it knows, no `known_hosts` file).
    #[must_use]
    pub fn new(target: &SshTarget, config: &EffectiveConfig) -> Option<Self> {
        if config.proxied {
            return None;
        }
        let host = config
            .hostname
            .clone()
            .unwrap_or_else(|| target.host.clone());
        if host.is_empty() || host.starts_with('-') {
            return None;
        }
        let port = config.port.or(target.port).unwrap_or(22);
        let types = if config.host_key_algorithms.is_empty() {
            vec!["ed25519", "ecdsa", "rsa"]
        } else {
            scan_types(&config.host_key_algorithms)
        };
        if types.is_empty() {
            return None;
        }
        let known_hosts_name = config.host_key_alias.clone().unwrap_or_else(|| {
            SshTarget {
                host: host.to_ascii_lowercase(),
                port: Some(port),
                user: None,
            }
            .known_hosts_name()
        });
        Some(Self {
            host,
            port,
            types,
            known_hosts_name,
            known_hosts_file: config.user_known_hosts_files.first()?.clone(),
            hash: config.hash_known_hosts,
        })
    }

    /// The arguments of `ssh-keyscan` (`timeout` in seconds).
    #[must_use]
    pub fn args(&self, timeout: u32) -> Vec<String> {
        vec![
            "-T".to_owned(),
            timeout.max(1).to_string(),
            "-p".to_owned(),
            self.port.to_string(),
            "-t".to_owned(),
            self.types.join(","),
            "--".to_owned(),
            self.host.clone(),
        ]
    }
}

/// Why the keys could not be fetched.
#[derive(Debug, thiserror::Error)]
pub enum ScanError {
    #[error("ssh-keyscan cannot be started: {0}")]
    Spawn(#[from] std::io::Error),
    #[error("ssh-keyscan did not answer in time")]
    TimedOut,
    #[error("ssh-keyscan found no host key")]
    NoKeys,
}

/// Runs `program` (`ssh-keyscan`) for `plan`, waiting at most `timeout`
/// (call off the main thread).
pub fn scan(program: &Path, plan: &ScanPlan, timeout: Duration) -> Result<Vec<HostKey>, ScanError> {
    let seconds = u32::try_from(timeout.as_secs()).unwrap_or(u32::MAX);
    let mut child = super::ssh::ssh_tool(program)
        .args(plan.args(seconds))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    // The output is a few short lines: it fits the pipe, so waiting first
    // cannot block the program.
    let deadline = Instant::now() + timeout + Duration::from_secs(2);
    loop {
        if child.try_wait()?.is_some() {
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(ScanError::TimedOut);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut output = String::new();
    if let Some(stdout) = child.stdout.take() {
        stdout.take(256 * 1024).read_to_string(&mut output)?;
    }
    let keys = parse_keyscan(&output);
    if keys.is_empty() {
        Err(ScanError::NoKeys)
    } else {
        Ok(keys)
    }
}

/// HMAC-SHA1 (RFC 2104), as `known_hosts` hashes host names.
pub(crate) fn hmac_sha1(key: &[u8], message: &[u8]) -> [u8; 20] {
    use sha1::Digest as _;
    let mut block = [0_u8; 64];
    if key.len() > block.len() {
        block[..20].copy_from_slice(&sha1::Sha1::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner = sha1::Sha1::new();
    inner.update(block.map(|byte| byte ^ 0x36));
    inner.update(message);
    let inner = inner.finalize();
    let mut outer = sha1::Sha1::new();
    outer.update(block.map(|byte| byte ^ 0x5c));
    outer.update(inner);
    let mut digest = [0_u8; 20];
    digest.copy_from_slice(&outer.finalize());
    digest
}

/// A host name hashed as with `HashKnownHosts` (`|1|salt|hash`, base64).
#[must_use]
pub fn hashed_name(name: &str, salt: &[u8; 20]) -> String {
    use base64::Engine as _;
    let engine = base64::engine::general_purpose::STANDARD;
    format!(
        "|1|{}|{}",
        engine.encode(salt),
        engine.encode(hmac_sha1(salt, name.as_bytes()))
    )
}

/// The `known_hosts` line of `key` for `name`, its name hashed with `salt`
/// when given.
#[must_use]
pub fn known_hosts_line(name: &str, key: &HostKey, salt: Option<&[u8; 20]>) -> String {
    let name = salt.map_or_else(|| name.to_owned(), |salt| hashed_name(name, salt));
    format!("{name} {} {}\n", key.key_type, key.blob)
}

/// The lines for `keys` as `plan` says (a fresh random salt per hashed line).
pub fn known_hosts_lines(plan: &ScanPlan, keys: &[HostKey]) -> std::io::Result<String> {
    let mut text = String::new();
    for key in keys {
        let salt = if plan.hash {
            let mut salt = [0_u8; 20];
            getrandom::fill(&mut salt).map_err(|error| std::io::Error::other(error.to_string()))?;
            Some(salt)
        } else {
            None
        };
        text.push_str(&known_hosts_line(
            &plan.known_hosts_name,
            key,
            salt.as_ref(),
        ));
    }
    Ok(text)
}

/// Appends `lines` to the `known_hosts` file `path`, creating it with mode
/// 0600 (and a missing folder with 0700). A last line without a line break
/// gets one first.
pub fn append_known_hosts(path: &Path, lines: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        super::ssh_alias::create_private_dir(parent)?;
    }
    let needs_break = std::fs::read(path)
        .ok()
        .and_then(|bytes| bytes.last().copied())
        .is_some_and(|last| last != b'\n');
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    if needs_break {
        file.write_all(b"\n")?;
    }
    file.write_all(lines.as_bytes())?;
    file.sync_all()
}

#[cfg(test)]
#[path = "ssh_hostkey_tests.rs"]
mod tests;

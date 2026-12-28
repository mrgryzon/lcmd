//! OpenSSH `known_hosts` files, as lcmd's built-in SFTP client checks a
//! server's host key against them (no GTK, no GIO).
//!
//! The format is the one of `sshd(8)`, "`SSH_KNOWN_HOSTS` FILE FORMAT": one
//! key per line, `[marker] names type base64 [comment]`, where `names` is a
//! comma-separated list of patterns (`*` and `?` wildcards, `!` negation,
//! `[host]:port` for another port than 22) or a single name hashed with
//! `HashKnownHosts` (`|1|salt|hash`). `@revoked` marks a key that must never
//! be accepted; `@cert-authority` lines name certificate authorities, which
//! lcmd does not use (they never make a host known).
//!
//! The files are written by other programs and may be large or damaged:
//! reading never panics, skips lines it does not understand (as `ssh`
//! does), reads at most [`MAX_FILE_SIZE`] bytes and ignores lines longer
//! than [`MAX_LINE`]. A key is accepted only when a line names the host and
//! holds exactly that key; nothing here ever trusts a key by itself.

use std::io::Read as _;
use std::path::{Path, PathBuf};

use base64::Engine as _;

/// The most bytes of one `known_hosts` file that are read.
pub const MAX_FILE_SIZE: u64 = 16 * 1024 * 1024;
/// Longer lines are skipped (an RSA key of 16384 bits is about 2.8 KiB).
pub const MAX_LINE: usize = 64 * 1024;

/// Where `files` keep a key of the server named `name` (see [`lookup_name`]):
/// the file and line of every plain (unmarked) line that names it. Files that
/// cannot be read are skipped.
#[must_use]
pub fn lines_naming(files: &[PathBuf], name: &str) -> Vec<(PathBuf, usize)> {
    let name = name.to_ascii_lowercase();
    let mut found = Vec::new();
    for file in files {
        let Ok(known) = KnownHosts::read(file) else {
            continue;
        };
        found.extend(
            known
                .lines
                .iter()
                .filter(|line| line.marker == Marker::None && line.names.matches(&name))
                .map(|line| (file.clone(), line.number)),
        );
    }
    found
}

/// The name a server's keys have in `known_hosts`: the host in lowercase,
/// as `[host]:port` for another port than 22.
#[must_use]
pub fn lookup_name(host: &str, port: u16) -> String {
    let host = host.to_ascii_lowercase();
    if port == 22 {
        host
    } else {
        format!("[{host}]:{port}")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Marker {
    None,
    Revoked,
    CertAuthority,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Names {
    /// `|1|salt|hash`: HMAC-SHA1 of the name with the salt.
    Hashed { salt: Vec<u8>, hash: [u8; 20] },
    /// Patterns, lowercase; `!` negates.
    Patterns(Vec<String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Line {
    /// 1-based, for messages.
    number: usize,
    marker: Marker,
    names: Names,
    /// The key type the blob itself names (`ssh-ed25519`, …).
    key_type: String,
    /// The decoded public key blob.
    blob: Vec<u8>,
}

/// What `known_hosts` says about a server's key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostKeyCheck {
    /// A line names the host with exactly this key.
    Known,
    /// The key is marked `@revoked`: never accept it.
    Revoked { file: PathBuf, line: usize },
    /// The host is known with another key of the same type: someone may be
    /// intercepting the connection, or the server's key was replaced.
    Changed { file: PathBuf, line: usize },
    /// The host is not known with a key of this type. `other_types` lists
    /// the types it is known with (a server presenting a key of a new type
    /// deserves a warning).
    Unknown { other_types: Vec<String> },
}

/// One parsed `known_hosts` file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KnownHosts {
    lines: Vec<Line>,
}

/// The type a public key blob names in its first field (`None` when the
/// blob is not one).
#[must_use]
pub fn blob_key_type(blob: &[u8]) -> Option<&str> {
    let length = u32::from_be_bytes(blob.get(..4)?.try_into().ok()?) as usize;
    let name = blob.get(4..4_usize.checked_add(length)?)?;
    let name = std::str::from_utf8(name).ok()?;
    (!name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'@' | b'.')))
    .then_some(name)
}

fn parse_hashed(field: &str) -> Option<Names> {
    let rest = field.strip_prefix("|1|")?;
    let (salt, hash) = rest.split_once('|')?;
    let engine = base64::engine::general_purpose::STANDARD;
    let salt = engine.decode(salt).ok()?;
    let hash: [u8; 20] = engine.decode(hash).ok()?.try_into().ok()?;
    if salt.is_empty() {
        return None;
    }
    Some(Names::Hashed { salt, hash })
}

fn parse_line(number: usize, line: &str) -> Option<Line> {
    if line.len() > MAX_LINE {
        return None;
    }
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let mut fields = line.split_ascii_whitespace();
    let mut first = fields.next()?;
    let marker = if let Some(marker) = first.strip_prefix('@') {
        let marker = match marker {
            "revoked" => Marker::Revoked,
            "cert-authority" => Marker::CertAuthority,
            _ => return None,
        };
        first = fields.next()?;
        marker
    } else {
        Marker::None
    };
    let names = if first.starts_with('|') {
        parse_hashed(first)?
    } else {
        let patterns: Vec<String> = first
            .split(',')
            .filter(|pattern| !pattern.is_empty() && *pattern != "!")
            .map(str::to_ascii_lowercase)
            .collect();
        if patterns.is_empty() {
            return None;
        }
        Names::Patterns(patterns)
    };
    let key_type = fields.next()?;
    let blob = base64::engine::general_purpose::STANDARD
        .decode(fields.next()?)
        .ok()?;
    if blob_key_type(&blob)? != key_type {
        return None;
    }
    Some(Line {
        number,
        marker,
        names,
        key_type: key_type.to_owned(),
        blob,
    })
}

/// `*` and `?` glob matching of ASCII-lowercased bytes, linear in practice
/// and at most `text.len() * pattern.len()` steps.
fn glob(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        match pattern.get(p) {
            Some(b'*') => {
                star = Some((p, t));
                p += 1;
            }
            Some(&c) if c == b'?' || c == text[t] => {
                p += 1;
                t += 1;
            }
            _ => match star {
                Some((star_p, star_t)) => {
                    p = star_p + 1;
                    t = star_t + 1;
                    star = Some((star_p, star_t + 1));
                }
                None => return false,
            },
        }
    }
    pattern[p.min(pattern.len())..]
        .iter()
        .all(|byte| *byte == b'*')
}

impl Names {
    /// Whether these names cover `name` (lowercase): a negated pattern
    /// that matches excludes the host even when another pattern matches.
    fn matches(&self, name: &str) -> bool {
        match self {
            Self::Hashed { salt, hash } => {
                super::ssh_hostkey::hmac_sha1(salt, name.as_bytes()) == *hash
            }
            Self::Patterns(patterns) => {
                let mut found = false;
                for pattern in patterns {
                    if let Some(negated) = pattern.strip_prefix('!') {
                        if glob(negated.as_bytes(), name.as_bytes()) {
                            return false;
                        }
                    } else if glob(pattern.as_bytes(), name.as_bytes()) {
                        found = true;
                    }
                }
                found
            }
        }
    }
}

impl KnownHosts {
    /// Parses the text of a `known_hosts` file (lines it does not
    /// understand are skipped).
    #[must_use]
    pub fn parse(text: &str) -> Self {
        Self {
            lines: text
                .lines()
                .enumerate()
                .filter_map(|(index, line)| parse_line(index + 1, line))
                .collect(),
        }
    }

    /// Reads the file `path`: empty when it does not exist; at most
    /// [`MAX_FILE_SIZE`] bytes; bytes that are not UTF-8 spoil only their
    /// line.
    ///
    /// # Errors
    /// The error of reading an existing file.
    pub fn read(path: &Path) -> std::io::Result<Self> {
        let file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => return Err(error),
        };
        let mut bytes = Vec::new();
        file.take(MAX_FILE_SIZE).read_to_end(&mut bytes)?;
        Ok(Self::parse(&String::from_utf8_lossy(&bytes)))
    }

    fn naming<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Line> + 'a {
        let name = name.to_ascii_lowercase();
        self.lines
            .iter()
            .filter(move |line| line.names.matches(&name))
    }

    /// The key types `name` is known with (no revoked or CA lines), each
    /// once, in file order.
    #[must_use]
    pub fn known_types(&self, name: &str) -> Vec<String> {
        let mut types: Vec<String> = Vec::new();
        for line in self.naming(name) {
            if line.marker == Marker::None && !types.contains(&line.key_type) {
                types.push(line.key_type.clone());
            }
        }
        types
    }

    /// Whether the key `blob` is revoked for `name` (`Some(line)`).
    fn revoked(&self, name: &str, blob: &[u8]) -> Option<usize> {
        // `@revoked` applies whatever names the line has: OpenSSH refuses a
        // revoked key for every host.
        let _ = name;
        self.lines
            .iter()
            .find(|line| line.marker == Marker::Revoked && line.blob == blob)
            .map(|line| line.number)
    }

    fn known(&self, name: &str, blob: &[u8]) -> bool {
        self.naming(name)
            .any(|line| line.marker == Marker::None && line.blob == blob)
    }

    /// The first line that names `name` with another key of type
    /// `key_type`.
    fn changed(&self, name: &str, key_type: &str, blob: &[u8]) -> Option<usize> {
        self.naming(name)
            .find(|line| {
                line.marker == Marker::None && line.key_type == key_type && line.blob != blob
            })
            .map(|line| line.number)
    }
}

/// The `known_hosts` files a connection is checked against, in order (the
/// user's first, then the system's).
#[derive(Clone, Debug, Default)]
pub struct KnownHostsFiles {
    files: Vec<(PathBuf, KnownHosts)>,
}

impl KnownHostsFiles {
    /// Reads `paths`; missing files count as empty, unreadable ones are
    /// skipped (`ssh` skips them too).
    #[must_use]
    pub fn read(paths: &[PathBuf]) -> Self {
        Self {
            files: paths
                .iter()
                .filter_map(|path| {
                    KnownHosts::read(path)
                        .ok()
                        .map(|hosts| (path.clone(), hosts))
                })
                .collect(),
        }
    }

    /// Files already parsed (tests).
    #[must_use]
    pub fn from_parsed(files: Vec<(PathBuf, KnownHosts)>) -> Self {
        Self { files }
    }

    /// Checks the key `blob` that the server known as `name` (see
    /// [`lookup_name`]) presented. A revoked key is refused even when a
    /// line also accepts it; a matching line anywhere makes it known;
    /// otherwise a line with another key of its type means it changed.
    #[must_use]
    pub fn check(&self, name: &str, blob: &[u8]) -> HostKeyCheck {
        let Some(key_type) = blob_key_type(blob) else {
            return HostKeyCheck::Unknown {
                other_types: self.known_types(name),
            };
        };
        for (file, hosts) in &self.files {
            if let Some(line) = hosts.revoked(name, blob) {
                return HostKeyCheck::Revoked {
                    file: file.clone(),
                    line,
                };
            }
        }
        if self.files.iter().any(|(_, hosts)| hosts.known(name, blob)) {
            return HostKeyCheck::Known;
        }
        for (file, hosts) in &self.files {
            if let Some(line) = hosts.changed(name, key_type, blob) {
                return HostKeyCheck::Changed {
                    file: file.clone(),
                    line,
                };
            }
        }
        HostKeyCheck::Unknown {
            other_types: self.known_types(name),
        }
    }

    /// The key types `name` is known with in any of the files.
    #[must_use]
    pub fn known_types(&self, name: &str) -> Vec<String> {
        let mut types: Vec<String> = Vec::new();
        for (_, hosts) in &self.files {
            for kind in hosts.known_types(name) {
                if !types.contains(&kind) {
                    types.push(kind);
                }
            }
        }
        types
    }
}

/// The system-wide `known_hosts` files `ssh` reads after the user's
/// (`GlobalKnownHostsFile`'s default).
#[must_use]
pub fn global_files() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("ProgramData")
            .map(|data| {
                let base = PathBuf::from(data).join("ssh");
                vec![base.join("ssh_known_hosts"), base.join("ssh_known_hosts2")]
            })
            .unwrap_or_default()
    }
    #[cfg(not(windows))]
    {
        vec![
            PathBuf::from("/etc/ssh/ssh_known_hosts"),
            PathBuf::from("/etc/ssh/ssh_known_hosts2"),
        ]
    }
}

/// The user's `known_hosts` files by default (`UserKnownHostsFile`'s
/// default), in the `.ssh` folder of `home`.
#[must_use]
pub fn user_files(home: &Path) -> Vec<PathBuf> {
    let ssh = home.join(".ssh");
    vec![ssh.join("known_hosts"), ssh.join("known_hosts2")]
}

#[cfg(test)]
#[path = "known_hosts_tests.rs"]
mod tests;

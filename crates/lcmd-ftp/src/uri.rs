//! `ftp://`, `ftps://` and `ftpis://` addresses of the built-in client.
//!
//! The schemes mean what they mean to `GVfs`, so saved locations, bookmarks
//! and history work with either client:
//!
//! - `ftp`: no encryption, port 21;
//! - `ftps`: explicit TLS (`AUTH TLS` after connecting), port 21;
//! - `ftpis`: implicit TLS (TLS from the first byte), port 990.
//!
//! One addition: `ftps://host:990` is implicit TLS, the only thing spoken on
//! that port (`GVfs` waits there for a greeting that never comes).
//!
//! The path is absolute on the server and percent-encoded the way GIO writes
//! it. Its bytes are the names as text in UTF-8, or the server's own bytes
//! where they are not text (see [`crate::encoding`]).

use std::fmt::Write as _;

/// How a connection is protected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Security {
    /// Plain FTP: names, data and the password can be read on the way.
    Plain,
    /// TLS is required and started with `AUTH TLS`.
    Explicit,
    /// TLS from the first byte.
    Implicit,
}

impl Security {
    #[must_use]
    pub fn is_encrypted(self) -> bool {
        self != Self::Plain
    }

    /// The port used when the address names none.
    #[must_use]
    pub fn default_port(self) -> u16 {
        match self {
            Self::Plain | Self::Explicit => 21,
            Self::Implicit => 990,
        }
    }
}

/// Which connections an address belongs to: the protection, the user as
/// written (`None`: the location's user, else anonymous), the host in
/// lowercase and the port as written.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ConnKey {
    pub security: Security,
    pub user: Option<String>,
    pub host: String,
    pub port: Option<u16>,
}

impl ConnKey {
    /// The port to connect to.
    #[must_use]
    pub fn port_or_default(&self) -> u16 {
        self.port.unwrap_or_else(|| self.security.default_port())
    }

    /// `host` or `host:port` (`[v6]:port`), for messages.
    #[must_use]
    pub fn display_host(&self) -> String {
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        match self.port {
            Some(port) if port != self.security.default_port() => format!("{host}:{port}"),
            _ => host,
        }
    }
}

/// The longest path a child location may have: a server nesting folders
/// endlessly cannot make a walk grow its paths without end.
pub const MAX_PATH: usize = 16 * 1024;

/// A parsed address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FtpUri {
    /// The scheme and the authority as given (children keep them).
    prefix: String,
    pub key: ConnKey,
    /// The decoded absolute path: starts with `/`, no trailing `/` except
    /// for the root.
    pub path: Vec<u8>,
}

/// Decodes `%XX` escapes into bytes; `None` for a broken escape.
fn percent_decode(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = text.get(index + 1..index + 3)?;
            if !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return None;
            }
            decoded.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    Some(decoded)
}

/// Percent-encodes a path as GIO does: unreserved characters, the
/// sub-delimiters, `:`, `@` and `/` stay, everything else is `%XX`.
fn percent_encode_path(path: &[u8]) -> String {
    let mut encoded = String::with_capacity(path.len());
    for &byte in path {
        if byte.is_ascii_alphanumeric() || b"/-._~!$&'()*+,;=:@".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

fn valid_host(host: &str) -> bool {
    if host.contains(':') {
        return host
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() || matches!(byte, b':' | b'.'));
    }
    !host.is_empty()
        && !host.starts_with(['.', '-'])
        && host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

/// Removes empty and `.` segments and a trailing `/` (`..` is kept: the
/// server resolves it).
fn normalise(path: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(path.len() + 1);
    for segment in path.split(|byte| *byte == b'/') {
        if segment.is_empty() || segment == b"." {
            continue;
        }
        out.push(b'/');
        out.extend_from_slice(segment);
    }
    if out.is_empty() {
        out.push(b'/');
    }
    out
}

/// Whether `name` can be one entry of a folder: not empty, `.` or `..`, and
/// without `/` or NUL.
pub(crate) fn valid_name(name: &[u8]) -> bool {
    !name.is_empty() && name != b"." && name != b".." && !name.contains(&b'/') && !name.contains(&0)
}

impl FtpUri {
    /// Parses `text`; `None` for another scheme, a password in the address, a
    /// query or fragment, or a bad host, port or escape.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        if text.chars().any(char::is_control) {
            return None;
        }
        let (scheme, rest) = text.split_once("://")?;
        let scheme = scheme.to_ascii_lowercase();
        let security = match scheme.as_str() {
            "ftp" => Security::Plain,
            "ftps" => Security::Explicit,
            "ftpis" => Security::Implicit,
            _ => return None,
        };
        if rest.contains(['?', '#']) {
            return None;
        }
        let (authority, raw_path) = rest.find('/').map_or((rest, ""), |at| rest.split_at(at));
        let (user, host_port) = match authority.rsplit_once('@') {
            Some((info, host)) => {
                if info.contains(':') || info.is_empty() {
                    return None;
                }
                let user = String::from_utf8(percent_decode(info)?).ok()?;
                if user.chars().any(char::is_control) {
                    return None;
                }
                (Some(user), host)
            }
            None => (None, authority),
        };
        let (host, port) = if let Some(inner) = host_port.strip_prefix('[') {
            let (host, after) = inner.split_once(']')?;
            let port = match after {
                "" => None,
                _ => Some(after.strip_prefix(':')?),
            };
            (host, port)
        } else {
            match host_port.rsplit_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (host_port, None),
            }
        };
        if !valid_host(host) {
            return None;
        }
        let port = match port {
            None => None,
            Some(text) => Some(
                text.parse::<u16>()
                    .ok()
                    .filter(|port| *port != 0 && text.bytes().all(|byte| byte.is_ascii_digit()))?,
            ),
        };
        let security = match (security, port) {
            (Security::Explicit, Some(990)) => Security::Implicit,
            (security, _) => security,
        };
        let path = normalise(&percent_decode(raw_path)?);
        if path.contains(&0) {
            return None;
        }
        Some(Self {
            prefix: format!("{scheme}://{authority}"),
            key: ConnKey {
                security,
                user,
                host: host.to_ascii_lowercase(),
                port,
            },
            path,
        })
    }

    /// The address (the authority as given, the path encoded as GIO does).
    #[must_use]
    pub fn to_uri(&self) -> String {
        format!("{}{}", self.prefix, percent_encode_path(&self.path))
    }

    /// The address of `name` in this folder; `None` for a name no entry can
    /// have or a path that would be too long.
    #[must_use]
    pub fn child(&self, name: &[u8]) -> Option<Self> {
        if !valid_name(name) || self.path.len() + 1 + name.len() > MAX_PATH {
            return None;
        }
        let mut path = self.path.clone();
        if path != b"/" {
            path.push(b'/');
        }
        path.extend_from_slice(name);
        Some(Self {
            path,
            ..self.clone()
        })
    }

    #[must_use]
    pub fn is_root(&self) -> bool {
        self.path == b"/"
    }

    /// The parent folder (`None` at the root).
    #[must_use]
    pub fn parent(&self) -> Option<Self> {
        if self.is_root() {
            return None;
        }
        let at = self.path.iter().rposition(|byte| *byte == b'/')?;
        Some(Self {
            path: self.path[..at.max(1)].to_vec(),
            ..self.clone()
        })
    }

    /// The last path segment (empty at the root).
    #[must_use]
    pub fn name(&self) -> &[u8] {
        let at = self.path.iter().rposition(|byte| *byte == b'/');
        &self.path[at.map_or(0, |at| at + 1)..]
    }

    /// The address of `path` on the same server.
    #[must_use]
    pub fn with_path(&self, path: &[u8]) -> Self {
        Self {
            path: normalise(path),
            ..self.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schemes_mean_what_they_mean_to_gvfs() {
        for (text, security, port) in [
            ("ftp://host/", Security::Plain, 21),
            ("ftps://host/", Security::Explicit, 21),
            ("ftps://host:2121/", Security::Explicit, 2121),
            ("ftpis://host/", Security::Implicit, 990),
            ("ftps://host:990/", Security::Implicit, 990),
            ("FTPIS://host:991/", Security::Implicit, 991),
        ] {
            let uri = FtpUri::parse(text).unwrap();
            assert_eq!(uri.key.security, security, "{text}");
            assert_eq!(uri.key.port_or_default(), port, "{text}");
        }
    }

    #[test]
    fn addresses_parse_into_user_host_port_and_path() {
        let uri = FtpUri::parse("ftp://first%40corp@Example.org:2121//home/./me/a%20b/").unwrap();
        assert_eq!(uri.key.user.as_deref(), Some("first@corp"));
        assert_eq!(uri.key.host, "example.org");
        assert_eq!(uri.key.display_host(), "example.org:2121");
        assert_eq!(uri.path, b"/home/me/a b");
        assert_eq!(
            uri.to_uri(),
            "ftp://first%40corp@Example.org:2121/home/me/a%20b"
        );
        let v6 = FtpUri::parse("ftps://[::1]").unwrap();
        assert_eq!(v6.key.host, "::1");
        assert_eq!(v6.key.display_host(), "[::1]");
        assert_eq!(v6.to_uri(), "ftps://[::1]/");
    }

    #[test]
    fn unsafe_or_foreign_addresses_are_refused() {
        for text in [
            "sftp://host/x",
            "ftp://me:secret@host/",
            "ftp://@host/",
            "ftp://a%0D%0ADELE@host/",
            "ftp://host/?q",
            "ftp://host/#f",
            "ftp://host:0/",
            "ftp://host:99999/",
            "ftp://host:+21/",
            "ftp://-host/",
            "ftp:///path",
            "ftp://host/%zz",
            "ftp://host/a%00b",
            "ftp://host/a\nb",
            "ftp://[::1/",
        ] {
            assert_eq!(FtpUri::parse(text), None, "{text}");
        }
    }

    #[test]
    fn children_and_parents_keep_the_authority() {
        let root = FtpUri::parse("ftps://me@host/").unwrap();
        let child = root.child(b"dir").unwrap().child(b"\xff name").unwrap();
        assert_eq!(child.to_uri(), "ftps://me@host/dir/%FF%20name");
        assert_eq!(child.name(), b"\xff name");
        assert_eq!(FtpUri::parse(&child.to_uri()).unwrap(), child);
        assert_eq!(child.parent().unwrap().to_uri(), "ftps://me@host/dir");
        assert_eq!(child.parent().unwrap().parent().unwrap(), root);
        assert_eq!(root.parent(), None);
        for bad in [&b""[..], b".", b"..", b"a/b", b"a\0b"] {
            assert_eq!(root.child(bad), None);
        }
        let mut deep = root;
        while let Some(child) = deep.child(&[b'x'; 255]) {
            deep = child;
        }
        assert!(deep.path.len() <= MAX_PATH);
    }

    proptest::proptest! {
        #[test]
        fn names_round_trip(name in proptest::collection::vec(1_u8..=255, 1..60)) {
            let root = FtpUri::parse("ftp://host/").unwrap();
            if let Some(child) = root.child(&name) {
                let parsed = FtpUri::parse(&child.to_uri()).unwrap();
                proptest::prop_assert_eq!(parsed.path, child.path);
            }
        }

        #[test]
        fn parsing_never_panics(text in ".{0,80}") {
            let _ = FtpUri::parse(&text);
            let _ = FtpUri::parse(&format!("ftp://{text}"));
        }
    }
}

//! `sftp://[user@]host[:port]/path` URIs of the built-in client.
//!
//! The path is absolute on the server, as with `GVfs`, and percent-encoded
//! the way GIO writes it (so panels, bookmarks and history keep the same
//! addresses whichever client is used). Names are bytes: a name that is not
//! UTF-8 survives as `%XX` escapes.

use std::fmt::Write as _;

/// Which connection a URI belongs to: the user as written (`None`: the
/// default user), the host in lowercase and the port as written.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ConnKey {
    pub user: Option<String>,
    pub host: String,
    pub port: Option<u16>,
}

impl ConnKey {
    /// The port to connect to.
    #[must_use]
    pub fn port_or_default(&self) -> u16 {
        self.port.unwrap_or(22)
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
            Some(port) if port != 22 => format!("{host}:{port}"),
            _ => host,
        }
    }
}

/// The longest path a child location may have: names a server lists below
/// this are skipped (a server nesting folders endlessly cannot make a walk
/// such as removing a folder grow its paths without end).
pub const MAX_PATH: usize = 64 * 1024;

/// A parsed `sftp://` URI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SftpUri {
    /// `sftp://` and the authority exactly as given (children keep it).
    prefix: String,
    pub key: ConnKey,
    /// The decoded absolute path: starts with `/`, no trailing `/` except
    /// for the root.
    pub path: Vec<u8>,
}

/// Decodes `%XX` escapes into bytes; `None` for a broken escape.
#[must_use]
pub fn percent_decode(text: &str) -> Option<Vec<u8>> {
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
#[must_use]
pub fn percent_encode_path(path: &[u8]) -> String {
    let mut encoded = String::with_capacity(path.len());
    for &byte in path {
        if byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'/' | b'-'
                    | b'.'
                    | b'_'
                    | b'~'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b';'
                    | b'='
                    | b':'
                    | b'@'
            )
        {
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
/// server resolves it, as `GVfs` lets it).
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

impl SftpUri {
    /// Parses `text`; `None` for another scheme, a password in the URI, a
    /// query or fragment, a bad host, port or escape, or a user name that
    /// could be read as an option (`-…`).
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        if text.chars().any(char::is_control) {
            return None;
        }
        let (scheme, rest) = text.split_once("://")?;
        if !scheme.eq_ignore_ascii_case("sftp") || rest.contains(['?', '#']) {
            return None;
        }
        let (authority, raw_path) = rest.find('/').map_or((rest, ""), |at| rest.split_at(at));
        let (user, host_port) = match authority.rsplit_once('@') {
            Some((info, host)) => {
                if info.contains(':') || info.is_empty() {
                    return None;
                }
                let user = String::from_utf8(percent_decode(info)?).ok()?;
                if user.starts_with('-') || user.chars().any(char::is_control) {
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
        let path = normalise(&percent_decode(raw_path)?);
        if path.contains(&0) {
            return None;
        }
        Some(Self {
            prefix: format!("sftp://{authority}"),
            key: ConnKey {
                user,
                host: host.to_ascii_lowercase(),
                port,
            },
            path,
        })
    }

    /// The URI (the authority as given, the path encoded as GIO does).
    #[must_use]
    pub fn to_uri(&self) -> String {
        format!("{}{}", self.prefix, percent_encode_path(&self.path))
    }

    /// The URI of `name` in this folder; `None` for a name the server could
    /// not have (empty, `.`, `..`, with `/` or NUL).
    #[must_use]
    pub fn child(&self, name: &[u8]) -> Option<Self> {
        if name.is_empty() || name == b"." || name == b".." || name.contains(&b'/') {
            return None;
        }
        if name.contains(&0) || self.path.len() + 1 + name.len() > MAX_PATH {
            return None;
        }
        let mut path = self.path.clone();
        if path != b"/" {
            path.push(b'/');
        }
        path.extend_from_slice(name);
        Some(Self {
            prefix: self.prefix.clone(),
            key: self.key.clone(),
            path,
        })
    }

    /// The parent folder (`None` at the root).
    #[must_use]
    pub fn parent(&self) -> Option<Self> {
        if self.path == b"/" {
            return None;
        }
        let at = self.path.iter().rposition(|byte| *byte == b'/')?;
        let path = if at == 0 {
            b"/".to_vec()
        } else {
            self.path[..at].to_vec()
        };
        Some(Self {
            prefix: self.prefix.clone(),
            key: self.key.clone(),
            path,
        })
    }

    /// The last path segment (empty at the root).
    #[must_use]
    pub fn name(&self) -> &[u8] {
        let at = self
            .path
            .iter()
            .rposition(|byte| *byte == b'/')
            .map_or(0, |at| at + 1);
        &self.path[at..]
    }

    /// The URI of `path` on the same server.
    #[must_use]
    pub fn with_path(&self, path: &[u8]) -> Self {
        Self {
            prefix: self.prefix.clone(),
            key: self.key.clone(),
            path: normalise(path),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uris_parse_into_user_host_port_and_path() {
        let uri = SftpUri::parse("sftp://me@Example.org:2222/home/me/a%20b/").unwrap();
        assert_eq!(
            uri.key,
            ConnKey {
                user: Some("me".to_owned()),
                host: "example.org".to_owned(),
                port: Some(2222),
            }
        );
        assert_eq!(uri.path, b"/home/me/a b");
        assert_eq!(uri.to_uri(), "sftp://me@Example.org:2222/home/me/a%20b");
        let root = SftpUri::parse("SFTP://[::1]").unwrap();
        assert_eq!(root.key.host, "::1");
        assert_eq!(root.path, b"/");
        assert_eq!(root.key.display_host(), "[::1]");
        assert_eq!(root.to_uri(), "sftp://[::1]/");
        let user = SftpUri::parse("sftp://first%40corp@host/").unwrap();
        assert_eq!(user.key.user.as_deref(), Some("first@corp"));
    }

    #[test]
    fn unsafe_or_foreign_uris_are_refused() {
        for text in [
            "smb://host/x",
            "sftp://me:secret@host/",
            "sftp://@host/",
            "sftp://-oProxyCommand=x@host/",
            "sftp://host/?q",
            "sftp://host/#f",
            "sftp://host:0/",
            "sftp://host:99999/",
            "sftp://host:+22/",
            "sftp://-host/",
            "sftp:///path",
            "sftp://host/%zz",
            "sftp://host/a%00b",
            "sftp://host/a\nb",
            "sftp://[::1/",
        ] {
            assert_eq!(SftpUri::parse(text), None, "{text}");
        }
    }

    #[test]
    fn children_and_parents_keep_the_authority() {
        let root = SftpUri::parse("sftp://me@host:2222/").unwrap();
        let child = root.child(b"dir").unwrap().child(b"\xff name").unwrap();
        assert_eq!(child.to_uri(), "sftp://me@host:2222/dir/%FF%20name");
        assert_eq!(child.name(), b"\xff name");
        assert_eq!(
            SftpUri::parse(&child.to_uri()).unwrap().path,
            b"/dir/\xff name"
        );
        assert_eq!(child.parent().unwrap().to_uri(), "sftp://me@host:2222/dir");
        assert_eq!(
            child.parent().unwrap().parent().unwrap().to_uri(),
            "sftp://me@host:2222/"
        );
        assert_eq!(root.parent(), None);
        for bad in [&b""[..], b".", b"..", b"a/b", b"a\0b"] {
            assert_eq!(root.child(bad), None);
        }
        // A server's endless nesting stops at the path limit.
        let mut deep = root.clone();
        while let Some(child) = deep.child(&[b'x'; 255]) {
            deep = child;
        }
        assert!(deep.path.len() <= MAX_PATH);
        assert!(deep.path.len() > MAX_PATH - 257);
    }

    #[test]
    fn paths_are_normalised() {
        let uri = SftpUri::parse("sftp://host//a/./b//").unwrap();
        assert_eq!(uri.path, b"/a/b");
        assert_eq!(uri.with_path(b"x/../y").path, b"/x/../y");
    }

    proptest::proptest! {
        #[test]
        fn encoding_round_trips(path in proptest::collection::vec(1_u8..=255, 0..60)) {
            let path: Vec<u8> = path.into_iter().map(|byte| if byte == b'/' { b'_' } else { byte }).collect();
            let root = SftpUri::parse("sftp://host/").unwrap();
            if let Some(child) = root.child(&path) {
                let parsed = SftpUri::parse(&child.to_uri()).unwrap();
                proptest::prop_assert_eq!(parsed.path, child.path);
            }
        }

        #[test]
        fn parsing_never_panics(text in ".{0,80}") {
            let _ = SftpUri::parse(&text);
            let _ = SftpUri::parse(&format!("sftp://{text}"));
        }
    }
}

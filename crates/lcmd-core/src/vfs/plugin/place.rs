//! The URI of a place of a plugin:
//! `lcmd-plugin://<connection>@<scheme>.<plugin id>/<path>`.
//!
//! No system has the scheme `lcmd-plugin`, and the plugin's id keeps plugins
//! apart. The path is encoded like that of every other remote location, so the
//! functions that make a child or a parent of one need to know nothing of it.

use std::fmt::Write as _;

use lcmd_plugin_host::protocol::filesystem::{is_valid_entry_name, is_valid_scheme};
use lcmd_plugin_host::protocol::manifest::is_valid_id;

use crate::Location;

/// The scheme of the URIs of all places of plugins.
pub const SCHEME: &str = "lcmd-plugin";

/// The longest path of a request, in bytes.
const MAX_PATH: usize = 32 * 1024;

/// A place of a plugin, or a file or folder in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginPlace {
    /// The id of the plugin.
    pub plugin: String,
    /// The name of its file system.
    pub scheme: String,
    /// The id of the saved connection, when the file system has any.
    pub connection: Option<String>,
    /// The names from the root to the file or folder.
    pub path: Vec<String>,
}

impl PluginPlace {
    /// The root of a place.
    #[must_use]
    pub fn root(plugin: &str, scheme: &str, connection: Option<&str>) -> Self {
        Self {
            plugin: plugin.to_owned(),
            scheme: scheme.to_owned(),
            connection: connection.map(str::to_owned),
            path: Vec::new(),
        }
    }

    /// Reads a URI; `None` when it is none of these, or not a valid one.
    #[must_use]
    pub fn parse(uri: &str) -> Option<Self> {
        let (scheme, rest) = uri.split_once("://")?;
        if !scheme.eq_ignore_ascii_case(SCHEME) || rest.contains(['?', '#']) {
            return None;
        }
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        let (connection, host) = match authority.split_once('@') {
            Some((connection, host)) => (Some(decode(connection)?), host),
            None => (None, authority),
        };
        let (scheme, plugin) = host.split_once('.')?;
        if !is_valid_scheme(scheme)
            || !is_valid_id(plugin)
            || connection.as_ref().is_some_and(String::is_empty)
            || path.len() > 3 * MAX_PATH
        {
            return None;
        }
        let path = path.strip_suffix('/').unwrap_or(path);
        let path = if path.is_empty() {
            Vec::new()
        } else {
            path.split('/')
                .map(|name| decode(name).filter(|name| is_valid_entry_name(name)))
                .collect::<Option<Vec<_>>>()?
        };
        let place = Self {
            plugin: plugin.to_owned(),
            scheme: scheme.to_owned(),
            connection,
            path,
        };
        (place.request_path().len() <= MAX_PATH).then_some(place)
    }

    /// The place of a location, see [`PluginPlace::parse`].
    #[must_use]
    pub fn of(location: &Location) -> Option<Self> {
        match location {
            Location::Remote { uri } => Self::parse(uri),
            _ => None,
        }
    }

    #[must_use]
    pub fn to_uri(&self) -> String {
        let mut uri = format!("{SCHEME}://");
        if let Some(connection) = &self.connection {
            encode(connection, &mut uri);
            uri.push('@');
        }
        // Writing to a string cannot fail.
        let _ = write!(uri, "{}.{}", self.scheme, self.plugin);
        for name in &self.path {
            uri.push('/');
            encode(name, &mut uri);
        }
        if self.path.is_empty() {
            uri.push('/');
        }
        uri
    }

    /// The path as a plugin gets it.
    #[must_use]
    pub fn request_path(&self) -> String {
        format!("/{}", self.path.join("/"))
    }

    /// The file or folder `name` in this folder.
    #[must_use]
    pub fn child(&self, name: &str) -> Self {
        let mut child = self.clone();
        child.path.push(name.to_owned());
        child
    }

    /// Whether both are in the same place.
    #[must_use]
    pub fn is_with(&self, other: &Self) -> bool {
        (&self.plugin, &self.scheme, &self.connection)
            == (&other.plugin, &other.scheme, &other.connection)
    }
}

/// Whether `uri` has the scheme of places of plugins, valid or not.
#[must_use]
pub fn is_plugin_uri(uri: &str) -> bool {
    uri.split_once("://")
        .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case(SCHEME))
}

/// As the copy jobs do it (`ops::locations`).
pub(super) fn encode(text: &str, uri: &mut String) {
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            let _ = write!(uri, "%{byte:02X}");
        }
    }
}

fn decode(text: &str) -> Option<String> {
    let mut decoded = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let digit = |byte: Option<u8>| char::from(byte?).to_digit(16);
            let value = digit(bytes.next())? * 16 + digit(bytes.next())?;
            decoded.push(u8::try_from(value).ok()?);
        } else {
            decoded.push(byte);
        }
    }
    String::from_utf8(decoded).ok()
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::parent_location;

    #[test]
    fn uris_name_places() {
        let place =
            PluginPlace::parse("LCMD-plugin://5f@mail.org.example.mail/INBOX/1%20x").unwrap();
        assert_eq!(place.plugin, "org.example.mail");
        assert_eq!(place.scheme, "mail");
        assert_eq!(place.connection.as_deref(), Some("5f"));
        assert_eq!(place.request_path(), "/INBOX/1 x");
        for root in ["lcmd-plugin://m.p", "lcmd-plugin://m.p/"] {
            let place = PluginPlace::parse(root).unwrap();
            assert_eq!(place.request_path(), "/");
            assert_eq!(place.to_uri(), "lcmd-plugin://m.p/");
        }
        for bad in [
            "",
            "sftp://m.p/",
            "lcmd-plugin:/m.p",
            "lcmd-plugin://m",
            "lcmd-plugin://m./",
            "lcmd-plugin://M.p/",
            "lcmd-plugin://@m.p/",
            "lcmd-plugin://m.../",
            "lcmd-plugin://m.p//x",
            "lcmd-plugin://m.p/a//b",
            "lcmd-plugin://m.p/..",
            "lcmd-plugin://m.p/%2E",
            "lcmd-plugin://m.p/a%2fb",
            "lcmd-plugin://m.p/a%00",
            "lcmd-plugin://m.p/%FF",
            "lcmd-plugin://m.p/%2",
            "lcmd-plugin://m.p/x?y",
        ] {
            assert_eq!(PluginPlace::parse(bad), None, "{bad}");
        }
        let long = format!("lcmd-plugin://m.p{}", "/abc".repeat(MAX_PATH / 4 + 1));
        assert_eq!(PluginPlace::parse(&long), None);
    }

    proptest! {
        #[test]
        fn uris_survive(
            connection in proptest::option::of("\\PC{1,8}"),
            names in proptest::collection::vec("[^/\\x00]{1,12}", 0..4),
        ) {
            prop_assume!(names.iter().all(|name| is_valid_entry_name(name)));
            let mut place = PluginPlace::root("a_b.c", "s-1", connection.as_deref());
            place.path = names;
            let uri = place.to_uri();
            prop_assert_eq!(PluginPlace::parse(&uri), Some(place.clone()));
            // The general code for remote locations finds the folder.
            let parent = parent_location(&Location::Remote { uri });
            let folder = place.path.pop().map(|_| place);
            prop_assert_eq!(parent.as_ref().and_then(PluginPlace::of), folder);
        }
    }
}

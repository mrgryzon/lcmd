//! Saved network locations (`[[network.locations]]`) and the server URIs they
//! point to.
//!
//! A location's URI never carries credentials: no user info, query or
//! fragment. The user name is a separate field and the password lives in a
//! [`CredentialStore`](super::CredentialStore), keyed by the location's id.

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};

use crate::i18n::{Fill, gettext};
use crate::n_;
use crate::vfs::plugin::{PluginConnection, PluginPlace, is_plugin_uri};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// A remote file system protocol lcmd can save a location for (through `GVfs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Protocol {
    Sftp,
    Ftp,
    /// FTP with explicit TLS (`AUTH TLS`).
    Ftps,
    /// FTP with implicit TLS (port 990).
    Ftpis,
    Dav,
    Davs,
    Smb,
    Nfs,
    Afp,
}

impl Protocol {
    /// Every protocol, in the order the edit form offers them.
    pub const ALL: [Self; 9] = [
        Self::Sftp,
        Self::Ftp,
        Self::Ftps,
        Self::Ftpis,
        Self::Dav,
        Self::Davs,
        Self::Smb,
        Self::Nfs,
        Self::Afp,
    ];

    /// The URI scheme (also the `GVfs` backend name).
    pub fn scheme(self) -> &'static str {
        match self {
            Self::Sftp => "sftp",
            Self::Ftp => "ftp",
            Self::Ftps => "ftps",
            Self::Ftpis => "ftpis",
            Self::Dav => "dav",
            Self::Davs => "davs",
            Self::Smb => "smb",
            Self::Nfs => "nfs",
            Self::Afp => "afp",
        }
    }

    /// The user-facing name.
    pub fn label(self) -> &'static str {
        match self {
            Self::Sftp => n_!("SFTP (SSH)"),
            Self::Ftp => "FTP",
            // Translators: FTP with TLS asked for after connecting ("explicit TLS").
            Self::Ftps => n_!("FTPS"),
            // Translators: FTP with TLS from the first byte.
            Self::Ftpis => n_!("FTPS, implicit TLS"),
            Self::Dav => "WebDAV",
            Self::Davs => n_!("Secure WebDAV (HTTPS)"),
            Self::Smb => n_!("Windows share (SMB)"),
            Self::Nfs => "NFS",
            Self::Afp => n_!("Apple Filing Protocol (AFP)"),
        }
    }

    /// The protocol of a scheme, case-insensitively.
    pub fn from_scheme(scheme: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|protocol| protocol.scheme().eq_ignore_ascii_case(scheme))
    }
}

/// Why a text is not an acceptable server URI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum UriProblem {
    #[error("{}", crate::i18n::gettext("Enter a server address."))]
    Empty,
    #[error(
        "{}",
        crate::i18n::gettext("The address contains spaces or control characters.")
    )]
    InvalidCharacters,
    #[error("{}", crate::i18n::gettext("This protocol is not supported."))]
    UnsupportedScheme,
    #[error("{}", crate::i18n::gettext("Enter a host name."))]
    MissingHost,
    #[error("{}", crate::i18n::gettext("The host name is not valid."))]
    InvalidHost,
    #[error(
        "{}",
        crate::i18n::gettext("The port must be a number from 1 to 65535.")
    )]
    InvalidPort,
    #[error(
        "{}",
        crate::i18n::gettext("Do not put a user name or password in the address.")
    )]
    Credentials,
    #[error(
        "{}",
        crate::i18n::gettext("The address must not contain a query (?) or fragment (#).")
    )]
    QueryOrFragment,
    #[error("{}", crate::i18n::gettext("The path must start with a slash."))]
    InvalidPath,
    #[error("{}", crate::i18n::gettext("Enter a bucket name."))]
    MissingBucket,
    #[error("{}", crate::i18n::gettext("The bucket name is not valid."))]
    InvalidBucket,
    #[error("{}", crate::i18n::gettext("Enter a container name."))]
    MissingContainer,
    #[error("{}", crate::i18n::gettext("The container name is not valid."))]
    InvalidContainer,
    #[error(
        "{}",
        crate::i18n::gettext(
            "A bucket name has 3 to 63 lowercase letters, digits, dots and hyphens, and starts and ends with a letter or digit."
        )
    )]
    InvalidNewBucket,
    #[error(
        "{}",
        crate::i18n::gettext(
            "A container name has 3 to 63 lowercase letters, digits and single hyphens, and starts and ends with a letter or digit."
        )
    )]
    InvalidNewContainer,
    #[error(
        "{}",
        crate::i18n::gettext("The storage account name may only contain letters and digits.")
    )]
    InvalidAccount,
    #[error(
        "{}",
        crate::i18n::gettext("The folder contains an empty, “.” or “..” part.")
    )]
    InvalidKey,
    #[error("{}", crate::i18n::gettext("The endpoint is not valid."))]
    InvalidEndpoint,
    #[error(
        "{}",
        crate::i18n::gettext("The region may only contain letters, digits, “-” and “_”.")
    )]
    InvalidRegion,
}

impl UriProblem {
    /// The explanation in the user's language (the `Display` text is English).
    #[must_use]
    pub fn translated(self) -> String {
        match self {
            Self::Empty => gettext("Enter a server address."),
            Self::InvalidCharacters => {
                gettext("The address contains spaces or control characters.")
            }
            Self::UnsupportedScheme => gettext("This protocol is not supported."),
            Self::MissingHost => gettext("Enter a host name."),
            Self::InvalidHost => gettext("The host name is not valid."),
            Self::InvalidPort => gettext("The port must be a number from 1 to 65535."),
            Self::Credentials => gettext("Do not put a user name or password in the address."),
            Self::QueryOrFragment => {
                gettext("The address must not contain a query (?) or fragment (#).")
            }
            Self::InvalidPath => gettext("The path must start with a slash."),
            Self::MissingBucket => gettext("Enter a bucket name."),
            Self::InvalidBucket => gettext("The bucket name is not valid."),
            Self::MissingContainer => gettext("Enter a container name."),
            Self::InvalidContainer => gettext("The container name is not valid."),
            Self::InvalidNewBucket => gettext(
                "A bucket name has 3 to 63 lowercase letters, digits, dots and hyphens, and starts and ends with a letter or digit.",
            ),
            Self::InvalidNewContainer => gettext(
                "A container name has 3 to 63 lowercase letters, digits and single hyphens, and starts and ends with a letter or digit.",
            ),
            Self::InvalidAccount => {
                gettext("The storage account name may only contain letters and digits.")
            }
            Self::InvalidKey => gettext("The folder contains an empty, “.” or “..” part."),
            Self::InvalidEndpoint => gettext("The endpoint is not valid."),
            Self::InvalidRegion => {
                gettext("The region may only contain letters, digits, “-” and “_”.")
            }
        }
    }
}

/// The parts of a server URI `scheme://host[:port][/path]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerAddress {
    pub protocol: Protocol,
    /// Host name or IP address (IPv6 without brackets).
    pub host: String,
    pub port: Option<u16>,
    /// Decoded path: empty or starting with `/`.
    pub path: String,
}

impl ServerAddress {
    /// Parses a server URI, refusing anything that could carry a secret
    /// (user info, query, fragment) or that `GVfs` would not understand.
    pub fn parse(text: &str) -> Result<Self, UriProblem> {
        if text.is_empty() {
            return Err(UriProblem::Empty);
        }
        if text
            .chars()
            .any(|character| character.is_control() || character.is_whitespace())
        {
            return Err(UriProblem::InvalidCharacters);
        }
        let (scheme, rest) = text
            .split_once("://")
            .ok_or(UriProblem::UnsupportedScheme)?;
        let protocol = Protocol::from_scheme(scheme).ok_or(UriProblem::UnsupportedScheme)?;
        if rest.contains(['?', '#']) {
            return Err(UriProblem::QueryOrFragment);
        }
        let (authority, raw_path) = rest.find('/').map_or((rest, ""), |at| rest.split_at(at));
        if authority.contains('@') {
            return Err(UriProblem::Credentials);
        }
        let (host, port) = split_host_port(authority)?;
        let path = percent_decode(raw_path).ok_or(UriProblem::InvalidPath)?;
        Ok(Self {
            protocol,
            host,
            port,
            path,
        })
    }

    /// Checks the parts entered in a form (the host and path as typed).
    pub fn validate(&self) -> Result<(), UriProblem> {
        if self.host.is_empty() {
            return Err(UriProblem::MissingHost);
        }
        if !valid_host(&self.host) {
            return Err(UriProblem::InvalidHost);
        }
        if self.port == Some(0) {
            return Err(UriProblem::InvalidPort);
        }
        if !self.path.is_empty() && !self.path.starts_with('/') {
            return Err(UriProblem::InvalidPath);
        }
        if self.path.chars().any(char::is_control) {
            return Err(UriProblem::InvalidCharacters);
        }
        Ok(())
    }

    /// The URI, with the path percent-encoded.
    pub fn to_uri(&self) -> String {
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        let port = self.port.map(|port| format!(":{port}")).unwrap_or_default();
        let path = if self.path.is_empty() {
            "/".to_owned()
        } else {
            percent_encode_path(&self.path)
        };
        format!("{}://{host}{port}{path}", self.protocol.scheme())
    }

    /// A short name for a new location: host and path, e.g. `nas/share`.
    pub fn default_name(&self) -> String {
        let path = self.path.trim_end_matches('/');
        format!("{}{path}", self.host)
    }
}

pub(super) fn split_host_port(authority: &str) -> Result<(String, Option<u16>), UriProblem> {
    if authority.is_empty() {
        return Err(UriProblem::MissingHost);
    }
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let (host, after) = rest.split_once(']').ok_or(UriProblem::InvalidHost)?;
        match after {
            "" => (host, None),
            _ => (
                host,
                Some(after.strip_prefix(':').ok_or(UriProblem::InvalidHost)?),
            ),
        }
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        }
    };
    if host.is_empty() {
        return Err(UriProblem::MissingHost);
    }
    if !valid_host(host) {
        return Err(UriProblem::InvalidHost);
    }
    let port = match port {
        None => None,
        Some(text) => Some(
            text.parse::<u16>()
                .ok()
                .filter(|port| *port != 0 && text.bytes().all(|byte| byte.is_ascii_digit()))
                .ok_or(UriProblem::InvalidPort)?,
        ),
    };
    Ok((host.to_owned(), port))
}

fn valid_host(host: &str) -> bool {
    if host.contains(':') {
        // An IPv6 address.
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

/// Decodes `%XX` escapes; `None` for broken escapes or text that is not UTF-8.
pub(super) fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = text.get(index + 1..index + 3)?;
            decoded.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

/// `uri` with `user` before the host; unchanged when it has a user already
/// or no `scheme://` authority.
#[must_use]
pub fn uri_with_user(uri: &str, user: &str) -> String {
    let Some((scheme, rest)) = uri.split_once("://") else {
        return uri.to_owned();
    };
    let end = rest.find('/').unwrap_or(rest.len());
    if rest[..end].contains('@') {
        return uri.to_owned();
    }
    format!("{scheme}://{}@{rest}", percent_encode_user(user))
}

/// The user name of a URI's authority (decoded) and the URI without it.
#[must_use]
pub fn split_uri_user(uri: &str) -> (Option<String>, String) {
    let Some((scheme, rest)) = uri.split_once("://") else {
        return (None, uri.to_owned());
    };
    let end = rest.find('/').unwrap_or(rest.len());
    let Some((info, host)) = rest[..end].rsplit_once('@') else {
        return (None, uri.to_owned());
    };
    // Never keep anything after a colon: that would be a password.
    let user = info.split_once(':').map_or(info, |(user, _)| user);
    (
        percent_decode(user),
        format!("{scheme}://{host}{}", &rest[end..]),
    )
}

fn percent_encode_user(user: &str) -> String {
    let mut encoded = String::with_capacity(user.len());
    for byte in user.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b';') {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

fn percent_encode_path(path: &str) -> String {
    let mut encoded = String::with_capacity(path.len());
    for byte in path.bytes() {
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
            )
        {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

/// Whether `text` is a server URI a location may store.
pub fn valid_server_uri(text: &str) -> bool {
    ServerAddress::parse(text).is_ok()
}

/// How lcmd answers a server's password request for a location.
/// Unknown values in the file fall back to the default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialMode {
    /// Log in anonymously when the server allows it.
    Anonymous,
    /// Use the saved password (asks when none is saved or it is rejected).
    Stored,
    /// Cloud object stores: credentials from the environment and the
    /// provider's usual configuration (`AWS_ACCESS_KEY_ID`, `AZURE_STORAGE_*`,
    /// instance metadata), never asked for or saved by lcmd.
    Environment,
    /// Ask every time. Also the fallback for unknown values.
    #[default]
    #[serde(other)]
    Ask,
}

impl CredentialMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Anonymous => "anonymous",
            Self::Stored => "stored",
            Self::Environment => "environment",
        }
    }
}

/// Where new passwords are saved (`network.credential_storage`).
/// Unknown values in the file fall back to the default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialStorage {
    /// Encrypted in the settings file, never in the keyring.
    Encrypted,
    /// Passwords are never saved.
    Never,
    /// The system keyring when one answers, otherwise encrypted in the
    /// settings file. Also the fallback for unknown values.
    #[default]
    #[serde(other)]
    Automatic,
}

impl CredentialStorage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Automatic => "automatic",
            Self::Encrypted => "encrypted",
            Self::Never => "never",
        }
    }
}

/// The code pages a location's file names can be in, with their labels (see
/// [`NetworkLocation::name_encoding`]); automatic is the absence of one.
pub const NAME_ENCODINGS: &[(&str, &str)] = &[
    ("cp1250", n_!("Windows Central European (CP1250)")),
    ("cp1251", n_!("Windows Cyrillic (CP1251)")),
    ("cp1252", n_!("Windows Western European (CP1252)")),
    ("cp437", n_!("DOS Latin US (CP437)")),
    ("cp850", n_!("DOS Western European (CP850)")),
    ("cp852", n_!("DOS Central European (CP852)")),
    ("cp866", n_!("DOS Cyrillic (CP866)")),
    ("cp855", n_!("DOS Cyrillic, IBM (CP855)")),
    ("cp737", n_!("DOS Greek (CP737)")),
    ("cp869", n_!("DOS Greek 2 (CP869)")),
    ("cp857", n_!("DOS Turkish (CP857)")),
    ("cp775", n_!("DOS Baltic (CP775)")),
    ("cp862", n_!("DOS Hebrew (CP862)")),
    ("cp860", n_!("DOS Portuguese (CP860)")),
    ("cp861", n_!("DOS Icelandic (CP861)")),
    ("cp863", n_!("DOS Canadian French (CP863)")),
    ("cp865", n_!("DOS Nordic (CP865)")),
];

/// The code page a value of [`NAME_ENCODINGS`] names.
#[must_use]
pub fn name_code_page(value: &str) -> Option<crate::code_page::CodePage> {
    use crate::code_page::CodePage;
    let number: u16 = value.strip_prefix("cp")?.parse().ok()?;
    CodePage::ANSI
        .into_iter()
        .chain(CodePage::ALL)
        .find(|page| page.number() == number)
}

/// A saved network location (`[[network.locations]]`).
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetworkLocation {
    /// Stable random id (32 hex digits); keys the saved password, so renaming
    /// or editing a location keeps it.
    pub id: String,
    pub name: String,
    /// Server URI without credentials, query or fragment.
    pub uri: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    pub credential: CredentialMode,
    /// The password encrypted for the settings file (`v1:<base64>`), bound to
    /// `id`; absent when it is in the keyring or not saved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
    /// A password was saved in the system keyring (not secret: only shows
    /// where it is; lookups always ask the keyring).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub in_keyring: bool,
    /// Cloud object stores: the service endpoint of an S3-compatible server or
    /// an Azure emulator (`https://host[:port]`); `None` for the provider's
    /// own. Never holds credentials.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Cloud object stores: the region (S3; `None` for `us-east-1`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    /// S3: address the bucket in the path (`endpoint/bucket/key`) instead of
    /// the host name (`bucket.endpoint/key`), as most S3-compatible servers
    /// need.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub path_style: bool,
    /// SFTP: the private key file to log in with (an absolute or `~/` path on
    /// the computer where `ssh` runs; never the key itself). It reaches `ssh`
    /// through a generated `Host` alias (see [`super::ssh_alias`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_file: Option<String>,
    /// SFTP: use only [`Self::key_file`] (OpenSSH `IdentitiesOnly`), not the
    /// agent's other keys and the default key files.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub identities_only: bool,
    /// FTPS with the built-in client: the SHA-256 of the certificate the user
    /// chose to trust for this server's host and port (`AB:CD:…`), although
    /// the system does not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trusted_certificate: Option<String>,
    /// FTP with the built-in client: the code page of file names (`cp1250`,
    /// see [`NAME_ENCODINGS`]); `None` for UTF-8, or the bytes as they are.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name_encoding: Option<String>,
    /// Places of plugins: the values of the form, by the keys of its fields.
    /// Never the password, which is kept like that of any other location.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub settings: BTreeMap<String, toml::Value>,
    /// Places of plugins: answers of the user to keep, by question (to trust a
    /// certificate, say).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub answers: BTreeMap<String, String>,
    /// Places of plugins: the passwords the plugin asks for with a key, by
    /// [`Self::password_slot`]: encrypted as in `secret`, or `keyring`.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub keyed_passwords: BTreeMap<String, String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl fmt::Debug for NetworkLocation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NetworkLocation")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("uri", &self.uri)
            .field("username", &self.username)
            .field("credential", &self.credential)
            .field("secret", &self.secret.as_ref().map(|_| "<sealed>"))
            .field("in_keyring", &self.in_keyring)
            .field("endpoint", &self.endpoint)
            .field("region", &self.region)
            .field("path_style", &self.path_style)
            .field("key_file", &self.key_file)
            .field("identities_only", &self.identities_only)
            .field("trusted_certificate", &self.trusted_certificate)
            .field("name_encoding", &self.name_encoding)
            .field("settings", &self.settings.keys())
            .field("keyed_passwords", &self.keyed_passwords.len())
            .finish_non_exhaustive()
    }
}

/// Why a location cannot be saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum LocationProblem {
    #[error("{}", crate::i18n::gettext("Enter a name."))]
    MissingName,
    #[error(transparent)]
    Uri(#[from] UriProblem),
    #[error(
        "{}",
        crate::i18n::gettext("The user name contains invalid characters.")
    )]
    InvalidUsername,
}

impl LocationProblem {
    /// The explanation in the user's language (the `Display` text is English).
    #[must_use]
    pub fn translated(&self) -> String {
        match self {
            Self::MissingName => gettext("Enter a name."),
            Self::Uri(problem) => problem.translated(),
            Self::InvalidUsername => gettext("The user name contains invalid characters."),
        }
    }
}

impl NetworkLocation {
    /// A new location with a fresh id, asking for the password.
    pub fn new(name: &str, uri: &str) -> Result<Self, super::CredentialError> {
        Ok(Self {
            id: new_location_id()?,
            name: name.to_owned(),
            uri: uri.to_owned(),
            ..Self::default()
        })
    }

    /// The URI to hand to `GVfs` when mounting and browsing: the saved URI
    /// with the saved user name in front of the host (`sftp://user@host/`).
    /// `GVfs` matches a URI without a user to any existing mount of the same
    /// server, so two accounts on one host would share the first one's mount.
    /// The URI is unchanged without a user name, for cloud locations and when
    /// it already names a user. For a place of a plugin it is the URI with this
    /// location's id, by which its [`PluginConnection`] is found.
    #[must_use]
    pub fn mount_uri(&self) -> String {
        if let Some(place) = self.plugin_place() {
            return place.to_uri();
        }
        match self.username.as_deref() {
            Some(user) if !user.is_empty() && !self.is_cloud() => uri_with_user(&self.uri, user),
            _ => self.uri.clone(),
        }
    }

    /// The place, when it is one of a plugin (`lcmd-plugin://<scheme>.<plugin>/…`, saved
    /// without the connection, which is this location).
    #[must_use]
    pub fn plugin_place(&self) -> Option<PluginPlace> {
        let place = PluginPlace::parse(&self.uri)?;
        Some(PluginPlace {
            connection: Some(self.id.clone()).filter(|id| !id.is_empty()),
            ..place
        })
    }

    /// The connection of a place of a plugin, for
    /// [`crate::vfs::plugin::PluginFileSystems::set_connections`].
    #[must_use]
    pub fn plugin_connection(&self) -> Option<PluginConnection> {
        let place = self.plugin_place()?;
        Some(PluginConnection {
            id: place.connection?,
            name: self.name.clone(),
            plugin: place.plugin,
            scheme: place.scheme,
            settings: self
                .settings
                .iter()
                .filter_map(|(key, value)| Some((key.clone(), serde_json::to_value(value).ok()?)))
                .collect(),
            answers: self.answers.clone(),
        })
    }

    /// The name shown for the location: its name, or the URI's host and path.
    pub fn display_name(&self) -> String {
        if !self.name.trim().is_empty() {
            return self.name.clone();
        }
        if let Some(cloud) = self.cloud() {
            return cloud.default_name();
        }
        ServerAddress::parse(&self.uri)
            .map_or_else(|_| self.uri.clone(), |address| address.default_name())
    }

    pub fn validate(&self) -> Result<(), LocationProblem> {
        if self.name.trim().is_empty() {
            return Err(LocationProblem::MissingName);
        }
        if self.is_cloud() {
            super::CloudUri::parse(&self.uri)?;
            if let Some(endpoint) = &self.endpoint {
                super::cloud::validate_endpoint(endpoint)
                    .map_err(|_| UriProblem::InvalidEndpoint)?;
            }
            if self
                .region
                .as_deref()
                .is_some_and(|region| !super::cloud::valid_region(region))
            {
                return Err(UriProblem::InvalidRegion.into());
            }
        } else if is_plugin_uri(&self.uri) {
            // The fields are the plugin's; it may not even be installed.
            if self.plugin_place().is_none() {
                return Err(UriProblem::InvalidPath.into());
            }
        } else {
            ServerAddress::parse(&self.uri)?.validate()?;
        }
        if self
            .username
            .as_deref()
            .is_some_and(|user| user.chars().any(char::is_control))
        {
            return Err(LocationProblem::InvalidUsername);
        }
        Ok(())
    }

    /// A copy with a new id and name. The password is bound to the original's
    /// id, so it is not copied: a copy that used it asks for it instead.
    pub fn duplicate(&self) -> Result<Self, super::CredentialError> {
        Ok(Self {
            id: new_location_id()?,
            // Translators: {name} is the name of a network location that is copied.
            name: gettext("{name} (copy)").fill(&[("name", &self.display_name())]),
            credential: match self.credential {
                CredentialMode::Stored => CredentialMode::Ask,
                other => other,
            },
            secret: None,
            in_keyring: false,
            keyed_passwords: BTreeMap::new(),
            ..self.clone()
        })
    }

    /// How the location logs in, for the list's subtitle.
    pub fn credential_state(&self) -> CredentialState {
        match self.credential {
            CredentialMode::Ask => CredentialState::Asks,
            CredentialMode::Anonymous => CredentialState::Anonymous,
            CredentialMode::Environment => CredentialState::Environment,
            CredentialMode::Stored if self.secret.is_some() => CredentialState::EncryptedSettings,
            CredentialMode::Stored if self.in_keyring => CredentialState::Keyring,
            CredentialMode::Stored => match self.keyed_in_settings() {
                Some(true) => CredentialState::EncryptedSettings,
                Some(false) => CredentialState::Keyring,
                None => CredentialState::NotSaved,
            },
        }
    }

    /// Whether a password is saved somewhere for this location.
    pub fn has_saved_password(&self) -> bool {
        self.has_own_password() || !self.keyed_passwords.is_empty()
    }
}

/// How a saved location logs in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CredentialState {
    Asks,
    Anonymous,
    /// Credentials from the environment (cloud object stores).
    Environment,
    Keyring,
    EncryptedSettings,
    /// "Remember password" without a saved one yet: asks on the next connect.
    NotSaved,
}

impl CredentialState {
    /// The state as a message id: see [`CredentialState::translated`].
    pub fn description(self) -> &'static str {
        match self {
            Self::Asks => n_!("Asks for password"),
            Self::Anonymous => n_!("Anonymous"),
            Self::Environment => n_!("Credentials from the environment"),
            Self::Keyring => n_!("Password in keyring"),
            Self::EncryptedSettings => n_!("Password stored encrypted in settings"),
            Self::NotSaved => n_!("Asks for password (none saved yet)"),
        }
    }

    /// [`CredentialState::description`] in the user's language.
    #[must_use]
    pub fn translated(self) -> String {
        gettext(self.description())
    }
}

/// A new random location id: 128 bits as 32 lowercase hex digits.
pub fn new_location_id() -> Result<String, super::CredentialError> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| super::CredentialError::Random)?;
    let mut id = String::with_capacity(32);
    for byte in bytes {
        let _ = write!(id, "{byte:02x}");
    }
    Ok(id)
}

/// Gives every location a unique, non-empty id (hand-edited files may lack
/// one or repeat one). A location that gets a new id loses its sealed
/// password, which was bound to the old id. Returns whether anything changed.
pub fn ensure_location_ids(
    locations: &mut [NetworkLocation],
) -> Result<bool, super::CredentialError> {
    let mut seen = std::collections::BTreeSet::new();
    let mut changed = false;
    for location in locations {
        if location.id.is_empty() || !seen.insert(location.id.clone()) {
            location.id = new_location_id()?;
            location.secret = None;
            location.keyed_passwords.clear();
            seen.insert(location.id.clone());
            changed = true;
        }
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_uri_names_the_saved_user() {
        let mut location = NetworkLocation::new("Local", "sftp://localhost/").unwrap();
        assert_eq!(location.mount_uri(), "sftp://localhost/");
        location.username = Some(String::new());
        assert_eq!(location.mount_uri(), "sftp://localhost/");
        location.username = Some("other".to_owned());
        assert_eq!(location.mount_uri(), "sftp://other@localhost/");
        location.uri = "sftp://host:2222/home/me".to_owned();
        assert_eq!(location.mount_uri(), "sftp://other@host:2222/home/me");
        location.uri = "smb://nas".to_owned();
        location.username = Some("DOM;a b@c".to_owned());
        assert_eq!(location.mount_uri(), "smb://DOM;a%20b%40c@nas");
        location.uri = "sftp://[::1]/".to_owned();
        location.username = Some("other".to_owned());
        assert_eq!(location.mount_uri(), "sftp://other@[::1]/");
    }

    #[test]
    fn a_place_of_a_plugin_is_saved_without_its_password() {
        let mut location =
            NetworkLocation::new("Work", "lcmd-plugin://mail.org.example.mail/INBOX").unwrap();
        location.id = "5f".to_owned();
        location.settings =
            toml::from_str("server = 'mail.example.org'\nport = 993\ntls = true").unwrap();
        location
            .answers
            .insert("certificate 3f".to_owned(), "always".to_owned());
        assert_eq!(location.validate(), Ok(()));
        let uri = "lcmd-plugin://5f@mail.org.example.mail/INBOX";
        assert_eq!(location.mount_uri(), uri);
        let connection = location.plugin_connection().unwrap();
        assert_eq!(connection.id, "5f");
        assert_eq!(connection.scheme, "mail");
        assert_eq!(connection.settings["port"], 993);
        assert_eq!(connection.answers.len(), 1);
        let text = toml::to_string(&location).unwrap();
        assert_eq!(toml::from_str::<NetworkLocation>(&text).unwrap(), location);
        assert!(!format!("{location:?}").contains("mail.example.org"));
        // A copy is another connection.
        let copy = location.duplicate().unwrap();
        assert_ne!(copy.mount_uri(), uri);
        assert_eq!(copy.settings, location.settings);
        location.uri = "lcmd-plugin://mail/".to_owned();
        assert!(location.validate().is_err());
        assert!(location.plugin_connection().is_none());
        assert!(
            NetworkLocation::new("NAS", "sftp://nas/")
                .unwrap()
                .plugin_connection()
                .is_none()
        );
    }

    #[test]
    fn user_is_split_from_a_uri() {
        assert_eq!(
            split_uri_user("sftp://other@localhost/a/b"),
            (Some("other".to_owned()), "sftp://localhost/a/b".to_owned())
        );
        assert_eq!(
            split_uri_user("smb://DOM;a%20b%40c@nas"),
            (Some("DOM;a b@c".to_owned()), "smb://nas".to_owned())
        );
        assert_eq!(
            split_uri_user("sftp://localhost/a@b"),
            (None, "sftp://localhost/a@b".to_owned())
        );
        assert_eq!(
            uri_with_user("sftp://x@localhost/", "other"),
            "sftp://x@localhost/"
        );
        for user in ["plain", "a b@c:d/e", "DOM;x"] {
            let uri = uri_with_user("sftp://host/p", user);
            assert_eq!(
                split_uri_user(&uri),
                (Some(user.to_owned()), "sftp://host/p".to_owned())
            );
        }
    }

    #[test]
    fn server_addresses_parse_and_round_trip() {
        let address = ServerAddress::parse("sftp://example.org:2222/home/me").unwrap();
        assert_eq!(address.protocol, Protocol::Sftp);
        assert_eq!(address.host, "example.org");
        assert_eq!(address.port, Some(2222));
        assert_eq!(address.path, "/home/me");
        assert_eq!(address.to_uri(), "sftp://example.org:2222/home/me");
        assert_eq!(address.default_name(), "example.org/home/me");

        let spaced = ServerAddress {
            protocol: Protocol::Davs,
            host: "dav.example.org".to_owned(),
            port: None,
            path: "/My files/ü".to_owned(),
        };
        let uri = spaced.to_uri();
        assert_eq!(uri, "davs://dav.example.org/My%20files/%C3%BC");
        assert_eq!(ServerAddress::parse(&uri).unwrap(), spaced);

        let v6 = ServerAddress::parse("smb://[fe80::1]:445/share").unwrap();
        assert_eq!(v6.host, "fe80::1");
        assert_eq!(v6.to_uri(), "smb://[fe80::1]:445/share");
        assert_eq!(
            ServerAddress::parse("ftp://host").unwrap().to_uri(),
            "ftp://host/"
        );
    }

    #[test]
    fn server_uris_never_carry_secrets() {
        for (uri, problem) in [
            ("sftp://user:password@host/", UriProblem::Credentials),
            ("sftp://user@host/", UriProblem::Credentials),
            ("sftp://host/?password=x", UriProblem::QueryOrFragment),
            ("sftp://host/#secret", UriProblem::QueryOrFragment),
            ("file:///etc", UriProblem::UnsupportedScheme),
            ("http://host/", UriProblem::UnsupportedScheme),
            ("sftp://", UriProblem::MissingHost),
            ("sftp://host/\n", UriProblem::InvalidCharacters),
            ("sftp://host/a b", UriProblem::InvalidCharacters),
            ("sftp://host:0/", UriProblem::InvalidPort),
            ("sftp://host:99999/", UriProblem::InvalidPort),
            ("sftp://host:+22/", UriProblem::InvalidPort),
            ("sftp://ho%73t/", UriProblem::InvalidHost),
            ("sftp://host/%zz", UriProblem::InvalidPath),
            ("", UriProblem::Empty),
        ] {
            assert_eq!(ServerAddress::parse(uri), Err(problem), "{uri}");
            assert!(!valid_server_uri(uri));
        }
        for uri in [
            "sftp://example.org/a",
            "smb://host/share",
            "davs://host/",
            "ftps://host",
            "nfs://host/export",
            "afp://host/vol",
            "SFTP://host/",
        ] {
            assert!(valid_server_uri(uri), "{uri}");
        }
    }

    #[test]
    fn location_round_trips_and_redacts_the_sealed_secret_in_debug() {
        let mut location = NetworkLocation::new("Office", "sftp://office.example/").unwrap();
        assert_eq!(location.id.len(), 32);
        assert!(location.id.bytes().all(|byte| byte.is_ascii_hexdigit()));
        location.username = Some("me".to_owned());
        location.credential = CredentialMode::Stored;
        location.secret = Some("v1:c2VhbGVk".to_owned());
        let text = toml::to_string(&location).unwrap();
        let back: NetworkLocation = toml::from_str(&text).unwrap();
        assert_eq!(back, location);
        let debug = format!("{location:?}");
        assert!(!debug.contains("c2VhbGVk"), "{debug}");
        assert!(debug.contains("<sealed>"));

        let loose: NetworkLocation =
            toml::from_str("uri = \"ftp://h/\"\ncredential = \"bogus\"\nfuture = 1\n").unwrap();
        assert_eq!(loose.credential, CredentialMode::Ask);
        assert!(loose.extra.contains_key("future"));
        assert_eq!(loose.display_name(), "h");
    }

    #[test]
    fn duplicate_gets_a_new_id_and_no_password() {
        let mut location = NetworkLocation::new("NAS", "smb://nas/share").unwrap();
        location.credential = CredentialMode::Stored;
        location.secret = Some("v1:x".to_owned());
        let copy = location.duplicate().unwrap();
        assert_ne!(copy.id, location.id);
        assert_eq!(copy.name, "NAS (copy)");
        assert_eq!(copy.uri, location.uri);
        assert_eq!(copy.credential, CredentialMode::Ask);
        assert_eq!(copy.secret, None);
    }

    #[test]
    fn credential_state_describes_where_the_password_is() {
        let mut location = NetworkLocation::new("a", "sftp://a/").unwrap();
        assert_eq!(
            location.credential_state().description(),
            "Asks for password"
        );
        location.credential = CredentialMode::Anonymous;
        assert_eq!(location.credential_state(), CredentialState::Anonymous);
        location.credential = CredentialMode::Stored;
        assert_eq!(location.credential_state(), CredentialState::NotSaved);
        location.in_keyring = true;
        assert_eq!(
            location.credential_state().description(),
            "Password in keyring"
        );
        location.secret = Some("v1:x".to_owned());
        assert_eq!(
            location.credential_state().description(),
            "Password stored encrypted in settings"
        );
        let text = toml::to_string(&NetworkLocation::new("b", "sftp://b/").unwrap()).unwrap();
        assert!(!text.contains("in_keyring"), "{text}");
    }

    #[test]
    fn validation_reports_the_first_problem() {
        let mut location = NetworkLocation::new("", "sftp://host/").unwrap();
        assert_eq!(location.validate(), Err(LocationProblem::MissingName));
        location.name = "Host".to_owned();
        assert_eq!(location.validate(), Ok(()));
        location.uri = "sftp://me@host/".to_owned();
        assert_eq!(
            location.validate(),
            Err(LocationProblem::Uri(UriProblem::Credentials))
        );
        location.uri = "sftp://host/".to_owned();
        location.username = Some("a\nb".to_owned());
        assert_eq!(location.validate(), Err(LocationProblem::InvalidUsername));
    }

    #[test]
    fn missing_and_repeated_ids_are_replaced() {
        let first = NetworkLocation::new("a", "sftp://a/").unwrap();
        let mut repeated = first.clone();
        repeated.secret = Some("v1:bound-to-first".to_owned());
        let mut locations = vec![
            first.clone(),
            repeated,
            NetworkLocation {
                uri: "sftp://b/".to_owned(),
                ..NetworkLocation::default()
            },
        ];
        assert!(ensure_location_ids(&mut locations).unwrap());
        assert_eq!(locations[0].id, first.id);
        assert_ne!(locations[1].id, first.id);
        assert_eq!(locations[1].secret, None);
        assert_eq!(locations[2].id.len(), 32);
        assert!(!ensure_location_ids(&mut locations).unwrap());
    }

    #[test]
    fn storage_and_mode_choices_fall_back_to_their_defaults() {
        #[derive(Deserialize)]
        struct Wrapper {
            storage: CredentialStorage,
        }
        let wrapper: Wrapper = toml::from_str("storage = \"cloud\"").unwrap();
        assert_eq!(wrapper.storage, CredentialStorage::Automatic);
        for storage in [
            CredentialStorage::Automatic,
            CredentialStorage::Encrypted,
            CredentialStorage::Never,
        ] {
            let wrapper: Wrapper =
                toml::from_str(&format!("storage = \"{}\"", storage.as_str())).unwrap();
            assert_eq!(wrapper.storage, storage);
        }
    }

    #[test]
    fn every_name_encoding_is_a_code_page() {
        use crate::code_page::CodePage;
        let pages: Vec<_> = NAME_ENCODINGS
            .iter()
            .map(|(value, _)| name_code_page(value).unwrap())
            .collect();
        assert_eq!(pages.len(), CodePage::ALL.len() + CodePage::ANSI.len());
        for page in CodePage::ALL.into_iter().chain(CodePage::ANSI) {
            assert!(pages.contains(&page), "{page}");
        }
        for bad in ["", "auto", "cp", "cp1", "852"] {
            assert_eq!(name_code_page(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_ftp_settings_of_a_location_round_trip() {
        let address = ServerAddress::parse("ftpis://host:2990/pub").unwrap();
        assert_eq!(address.protocol, Protocol::Ftpis);
        assert_eq!(address.to_uri(), "ftpis://host:2990/pub");
        let mut location = NetworkLocation::new("Old server", &address.to_uri()).unwrap();
        location.trusted_certificate = Some("AB:CD".to_owned());
        location.name_encoding = Some("cp1250".to_owned());
        let text = toml::to_string(&location).unwrap();
        let read: NetworkLocation = toml::from_str(&text).unwrap();
        assert_eq!(read, location);
        let plain = toml::to_string(&NetworkLocation::default()).unwrap();
        assert!(!plain.contains("trusted_certificate"), "{plain}");
        assert!(!plain.contains("name_encoding"), "{plain}");
    }
}

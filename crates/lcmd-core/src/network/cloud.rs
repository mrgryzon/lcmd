//! Cloud object stores (Amazon S3 and S3-compatible servers, Azure Blob
//! Storage) and the hierarchical Azure services (Data Lake Storage, Azure
//! Files) as locations: the URI form, without any network code.
//!
//! - S3: `s3://bucket/key/prefix` (the bucket is the authority);
//! - Azure Blob: `azure://account/container/key/prefix` (`az://` is accepted
//!   as an alias and written back as `azure://`);
//! - Azure Data Lake Storage Gen2 (the dfs endpoint, real directories):
//!   `adls://account/filesystem/path`;
//! - Azure Files (file shares over the REST API, not SMB):
//!   `azfiles://account/share/path`.
//! - The account level, whose folders are the buckets, containers, file
//!   systems or shares: `s3:///` (the S3 account of the configured endpoint)
//!   and `azure://account/`, `adls://account/`, `azfiles://account/`.
//!
//! Keys are percent-encoded per `/`-separated segment. A URI never carries a
//! secret: user info, ports, queries and fragments are refused, like in
//! [`ServerAddress::parse`](super::ServerAddress::parse). Credentials, the
//! endpoint and the region belong to the saved location
//! ([`NetworkLocation`](super::NetworkLocation)) and the backend, never to the
//! URI.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::sync::{PoisonError, RwLock};

use serde::{Deserialize, Deserializer, Serialize};

use super::location::{percent_decode, split_host_port};
use super::{CredentialMode, NetworkLocation, UriProblem};
use crate::n_;

/// A cloud object store service.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CloudProvider {
    /// Amazon S3 and servers speaking its API (`MinIO`, Backblaze B2, Wasabi,
    /// Cloudflare R2, …).
    S3,
    /// Azure Blob Storage (and the Azurite emulator).
    Azure,
    /// Azure Data Lake Storage Gen2 (the dfs endpoint of an account with a
    /// hierarchical namespace): real directories, atomic renames.
    AzureDfs,
    /// Azure Files (file shares through the File REST API).
    AzureFiles,
}

impl CloudProvider {
    pub const ALL: [Self; 4] = [Self::S3, Self::Azure, Self::AzureDfs, Self::AzureFiles];

    /// The URI scheme lcmd writes.
    pub fn scheme(self) -> &'static str {
        match self {
            Self::S3 => "s3",
            Self::Azure => "azure",
            Self::AzureDfs => "adls",
            Self::AzureFiles => "azfiles",
        }
    }

    /// Every scheme the provider is reached by (the backend registers them all).
    pub fn schemes(self) -> &'static [&'static str] {
        match self {
            Self::S3 => &["s3"],
            Self::Azure => &["azure", "az"],
            Self::AzureDfs => &["adls"],
            Self::AzureFiles => &["azfiles"],
        }
    }

    /// The provider of a scheme, case-insensitively.
    pub fn from_scheme(scheme: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|provider| {
            provider
                .schemes()
                .iter()
                .any(|known| known.eq_ignore_ascii_case(scheme))
        })
    }

    /// The user-facing name of the service (a message id).
    pub fn label(self) -> &'static str {
        match self {
            Self::S3 => n_!("Amazon S3 (or compatible)"),
            Self::Azure => n_!("Azure Blob Storage"),
            Self::AzureDfs => n_!("Azure Data Lake Storage (dfs)"),
            Self::AzureFiles => n_!("Azure Files (file shares)"),
        }
    }

    /// The file-system label of one bucket or container (a message id, also the
    /// key of its plural in the operation policy).
    pub fn fs_label(self) -> &'static str {
        match self {
            Self::S3 => n_!("S3 bucket"),
            Self::Azure => n_!("Azure Blob container"),
            Self::AzureDfs => n_!("Azure Data Lake file system"),
            Self::AzureFiles => n_!("Azure Files share"),
        }
    }

    /// The file-system label of the account level, whose folders are the
    /// buckets or containers (a message id, also the key of its plural in the
    /// operation policy).
    pub fn account_label(self) -> &'static str {
        match self {
            Self::S3 => n_!("S3 account"),
            Self::Azure | Self::AzureDfs | Self::AzureFiles => n_!("Azure storage account"),
        }
    }

    /// The file-system kind (`s3`, `azure`, `adls`, `azfiles`).
    pub fn kind(self) -> &'static str {
        self.scheme()
    }

    /// Whether locations name a storage account (every Azure service).
    pub fn has_account(self) -> bool {
        self != Self::S3
    }

    /// Whether the service has real directories and is reached through its
    /// own REST client (Data Lake Storage and Azure Files), not through
    /// `object_store` key prefixes.
    pub fn is_hierarchical(self) -> bool {
        matches!(self, Self::AzureDfs | Self::AzureFiles)
    }
}

/// A parsed cloud location: one bucket (S3) or container (Azure) and a key
/// prefix in it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CloudUri {
    pub provider: CloudProvider,
    /// The storage account (Azure); empty for S3.
    pub account: String,
    /// The bucket (S3) or container (Azure); empty for the account level
    /// (then the key is empty too).
    pub container: String,
    /// The decoded object key or key prefix, without leading or trailing `/`;
    /// empty for the bucket or container itself.
    pub key: String,
}

impl CloudUri {
    /// Parses `s3://bucket/key` or `azure://account/container/key`. A trailing
    /// `/` is allowed (a folder); empty, `.` and `..` segments are not.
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
        let provider = CloudProvider::from_scheme(scheme).ok_or(UriProblem::UnsupportedScheme)?;
        if rest.contains(['?', '#']) {
            return Err(UriProblem::QueryOrFragment);
        }
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        if authority.contains('@') {
            return Err(UriProblem::Credentials);
        }
        if authority.contains(':') {
            return Err(UriProblem::InvalidHost);
        }
        let mut segments = split_segments(path)?;
        let (account, container) = match provider {
            CloudProvider::S3 => (String::new(), authority.to_owned()),
            CloudProvider::Azure | CloudProvider::AzureDfs | CloudProvider::AzureFiles => {
                if authority.is_empty() {
                    return Err(UriProblem::MissingHost);
                }
                // `azure://account/` is the account level.
                let container = if segments.is_empty() {
                    String::new()
                } else {
                    segments.remove(0)
                };
                (authority.to_owned(), container)
            }
        };
        let uri = Self {
            provider,
            account,
            container,
            key: segments.join("/"),
        };
        uri.validate()?;
        Ok(uri)
    }

    /// Checks the names (as entered in a form).
    pub fn validate(&self) -> Result<(), UriProblem> {
        if self.provider.has_account() {
            if self.account.is_empty() {
                return Err(UriProblem::MissingHost);
            }
            if !valid_account(&self.account) {
                return Err(UriProblem::InvalidAccount);
            }
        }
        if self.container.is_empty() {
            // The account level has no key.
            if self.key.is_empty() {
                return Ok(());
            }
            return Err(match self.provider {
                CloudProvider::S3 => UriProblem::MissingBucket,
                _ => UriProblem::MissingContainer,
            });
        }
        if !valid_container(&self.container) {
            return Err(match self.provider {
                CloudProvider::S3 => UriProblem::InvalidBucket,
                _ => UriProblem::InvalidContainer,
            });
        }
        if !self.key.is_empty() {
            split_segments(&encode_key(&self.key))?;
        }
        Ok(())
    }

    /// Parses a key prefix as typed in a form (`folder/sub`, with or without
    /// slashes around it) into `self.key`.
    pub fn with_typed_key(mut self, typed: &str) -> Result<Self, UriProblem> {
        let trimmed = typed.trim().trim_matches('/');
        if trimmed.chars().any(char::is_control) {
            return Err(UriProblem::InvalidCharacters);
        }
        if !trimmed.is_empty()
            && trimmed
                .split('/')
                .any(|segment| matches!(segment, "" | "." | ".."))
        {
            return Err(UriProblem::InvalidKey);
        }
        trimmed.clone_into(&mut self.key);
        Ok(self)
    }

    /// The bucket or container itself, or the account level (an empty key).
    pub fn is_root(&self) -> bool {
        self.key.is_empty()
    }

    /// The account level: the buckets or containers are its folders.
    pub fn is_account_root(&self) -> bool {
        self.container.is_empty()
    }

    /// The account level this location belongs to.
    #[must_use]
    pub fn account_root(&self) -> Self {
        Self {
            provider: self.provider,
            account: self.account.clone(),
            container: String::new(),
            key: String::new(),
        }
    }

    /// The URI of the bucket or container (`s3://bucket/`,
    /// `azure://account/container/`), or of the account level (`s3:///`,
    /// `azure://account/`).
    pub fn root_uri(&self) -> String {
        if self.container.is_empty() {
            return match self.provider {
                CloudProvider::S3 => "s3:///".to_owned(),
                provider => format!("{}://{}/", provider.scheme(), self.account),
            };
        }
        match self.provider {
            CloudProvider::S3 => format!("s3://{}/", self.container),
            provider => format!(
                "{}://{}/{}/",
                provider.scheme(),
                self.account,
                encode_segment(&self.container)
            ),
        }
    }

    /// The canonical URI: the root with a trailing `/`, anything else without.
    pub fn to_uri(&self) -> String {
        let mut uri = self.root_uri();
        uri.push_str(&encode_key(&self.key));
        uri
    }

    /// A child of this location (one plain name); at the account level, the
    /// bucket or container `name`.
    pub fn child(&self, name: &str) -> Option<Self> {
        if matches!(name, "" | "." | "..")
            || name.contains('/')
            || name.chars().any(char::is_control)
        {
            return None;
        }
        if self.container.is_empty() {
            return valid_container(name).then(|| Self {
                container: name.to_owned(),
                ..self.account_root()
            });
        }
        let mut child = self.clone();
        if !child.key.is_empty() {
            child.key.push('/');
        }
        child.key.push_str(name);
        Some(child)
    }

    /// The last name of the key; `None` for the root.
    pub fn name(&self) -> Option<&str> {
        (!self.key.is_empty()).then(|| self.key.rsplit('/').next().unwrap_or(&self.key))
    }

    /// The bucket or container a store client is made for: the scheme, the
    /// account and the container, as one comparable string (`s3://bucket`,
    /// `azure://account/container`).
    pub fn store_id(&self) -> String {
        self.root_uri().trim_end_matches('/').to_owned()
    }

    /// A short name for a new saved location: `bucket/prefix` or
    /// `account/container/prefix`.
    pub fn default_name(&self) -> String {
        if self.container.is_empty() {
            return match self.provider {
                CloudProvider::S3 => "S3".to_owned(),
                _ => self.account.clone(),
            };
        }
        let mut name = match self.provider {
            CloudProvider::S3 => self.container.clone(),
            _ => format!("{}/{}", self.account, self.container),
        };
        if !self.key.is_empty() {
            name.push('/');
            name.push_str(&self.key);
        }
        name
    }
}

/// Whether `uri` names a cloud object store location (any of its schemes).
pub fn is_cloud_uri(uri: &str) -> bool {
    uri.split_once("://")
        .is_some_and(|(scheme, _)| CloudProvider::from_scheme(scheme).is_some())
}

/// Whether `uri` is the root of a bucket or container, or the account level
/// (their parent, if any, is [`cloud_root_parent`]).
pub fn is_cloud_root(uri: &str) -> bool {
    CloudUri::parse(uri).is_ok_and(|parsed| parsed.is_root())
}

/// The parent of a cloud root: the account level for a bucket or container of
/// an account that was opened at the account level
/// ([`set_cloud_account_browsable`]); `None` otherwise (a connection to one
/// bucket or container ends at it) and for the account level itself.
pub fn cloud_root_parent(uri: &str) -> Option<String> {
    let parsed = CloudUri::parse(uri).ok()?;
    (parsed.is_root() && !parsed.is_account_root() && is_cloud_account_browsable(&parsed))
        .then(|| parsed.account_root().to_uri())
}

/// The accounts opened at the account level in this process (their account
/// root URIs). A connection to one bucket must not lead up to a listing its
/// credentials may not allow, so the bucket root has a parent only for these.
static BROWSABLE_ACCOUNTS: RwLock<BTreeSet<String>> = RwLock::new(BTreeSet::new());

/// Records whether the account of `uri` is browsed at the account level (the
/// cloud backend sets it when such a connection is configured).
pub fn set_cloud_account_browsable(uri: &CloudUri, browsable: bool) {
    let key = uri.account_root().to_uri();
    let mut accounts = BROWSABLE_ACCOUNTS
        .write()
        .unwrap_or_else(PoisonError::into_inner);
    if browsable {
        accounts.insert(key);
    } else {
        accounts.remove(&key);
    }
}

/// Whether the account of `uri` is browsed at the account level.
pub fn is_cloud_account_browsable(uri: &CloudUri) -> bool {
    BROWSABLE_ACCOUNTS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(&uri.account_root().to_uri())
}

/// Checks the name of a new bucket or container against the provider's naming
/// rules (existing ones are only checked loosely, see [`CloudUri::validate`]).
///
/// - S3: 3 to 63 lowercase letters, digits, dots and hyphens, starting and
///   ending with a letter or digit, no `..`, not an IP address, none of the
///   reserved prefixes and suffixes.
/// - Azure: 3 to 63 lowercase letters, digits and hyphens, starting and ending
///   with a letter or digit, no `--`.
pub fn check_new_container_name(provider: CloudProvider, name: &str) -> Result<(), UriProblem> {
    let bytes = name.as_bytes();
    let edge_ok = |byte: Option<&u8>| {
        byte.is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
    };
    let basic = (3..=63).contains(&bytes.len()) && edge_ok(bytes.first()) && edge_ok(bytes.last());
    match provider {
        CloudProvider::S3 => {
            let chars_ok = bytes.iter().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'-')
            });
            let ip_like = name.split('.').count() == 4
                && name
                    .split('.')
                    .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()));
            let reserved = ["xn--", "sthree-", "amzn-s3-demo-"]
                .iter()
                .any(|prefix| name.starts_with(prefix))
                || ["-s3alias", "--ol-s3", ".mrap", "--x-s3", "--table-s3"]
                    .iter()
                    .any(|suffix| name.ends_with(suffix));
            if basic && chars_ok && !name.contains("..") && !ip_like && !reserved {
                Ok(())
            } else {
                Err(UriProblem::InvalidNewBucket)
            }
        }
        // File systems and shares follow the rules of Blob containers.
        CloudProvider::Azure | CloudProvider::AzureDfs | CloudProvider::AzureFiles => {
            let chars_ok = bytes
                .iter()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-');
            if basic && chars_ok && !name.contains("--") {
                Ok(())
            } else {
                Err(UriProblem::InvalidNewContainer)
            }
        }
    }
}

fn split_segments(path: &str) -> Result<Vec<String>, UriProblem> {
    let path = path.strip_suffix('/').unwrap_or(path);
    if path.is_empty() {
        return Ok(Vec::new());
    }
    path.split('/')
        .map(|segment| {
            let decoded = percent_decode(segment).ok_or(UriProblem::InvalidPath)?;
            if matches!(decoded.as_str(), "" | "." | "..")
                || decoded.contains('/')
                || decoded.chars().any(char::is_control)
            {
                return Err(UriProblem::InvalidKey);
            }
            Ok(decoded)
        })
        .collect()
}

fn valid_account(account: &str) -> bool {
    (1..=64).contains(&account.len()) && account.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

fn valid_container(name: &str) -> bool {
    (1..=255).contains(&name.len())
        && !name.starts_with(['.', '-'])
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b'$'))
}

/// Percent-encodes one key segment (unreserved characters stay).
pub fn encode_segment(segment: &str) -> String {
    let mut encoded = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

fn encode_key(key: &str) -> String {
    key.split('/')
        .map(encode_segment)
        .collect::<Vec<_>>()
        .join("/")
}

/// Checks an endpoint as entered (`https://host[:port][/path]`, `http://` for
/// local test servers): no user info, query or fragment.
pub fn validate_endpoint(text: &str) -> Result<(), UriProblem> {
    if text
        .chars()
        .any(|character| character.is_control() || character.is_whitespace())
    {
        return Err(UriProblem::InvalidCharacters);
    }
    let (scheme, rest) = text
        .split_once("://")
        .ok_or(UriProblem::UnsupportedScheme)?;
    if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
        return Err(UriProblem::UnsupportedScheme);
    }
    if rest.contains(['?', '#']) {
        return Err(UriProblem::QueryOrFragment);
    }
    let authority = rest.split('/').next().unwrap_or(rest);
    if authority.contains('@') {
        return Err(UriProblem::Credentials);
    }
    split_host_port(authority).map(|_| ())
}

/// Checks a region name (`eu-central-1`, `auto`, …): letters, digits, `-`, `_`.
pub fn valid_region(region: &str) -> bool {
    (1..=64).contains(&region.len())
        && region
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

impl NetworkLocation {
    /// The parsed cloud URI when this is a cloud object store location.
    pub fn cloud(&self) -> Option<CloudUri> {
        CloudUri::parse(&self.uri).ok()
    }

    /// Whether the URI's scheme is a cloud object store's (even if the rest of
    /// the URI is broken).
    pub fn is_cloud(&self) -> bool {
        is_cloud_uri(&self.uri)
    }
}

/// How the session remembers the way to a cloud bucket, container or account
/// that was not saved as a location, so that a tab goes to the same server
/// after a restart. It holds no secret and no key id, only what says which
/// server is meant and how one signs in there.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct SessionCloudConnection {
    /// The root of the bucket or container, or of the account.
    pub address: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub path_style: bool,
    pub credential: CredentialMode,
    /// A value could not be kept or read: the server is not known, so the
    /// address must not be connected to by itself.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub damaged: bool,
}

impl SessionCloudConnection {
    /// What to remember of `location`; `None` when it is not a cloud location.
    /// An endpoint that is not fit to be written (user information, a query)
    /// is left out and the connection marked as damaged.
    #[must_use]
    pub fn of(location: &NetworkLocation) -> Option<Self> {
        let mut uri = location.cloud()?;
        uri.key.clear();
        let present = |text: &Option<String>| text.clone().filter(|text| !text.is_empty());
        let endpoint = present(&location.endpoint);
        let region = present(&location.region);
        let damaged = endpoint
            .as_deref()
            .is_some_and(|text| validate_endpoint(text).is_err())
            || region.as_deref().is_some_and(|text| !valid_region(text));
        Some(Self {
            address: uri.to_uri(),
            endpoint: endpoint.filter(|text| validate_endpoint(text).is_ok()),
            region: region.filter(|text| valid_region(text)),
            path_style: location.path_style,
            credential: match location.credential {
                CredentialMode::Anonymous => CredentialMode::Anonymous,
                CredentialMode::Environment => CredentialMode::Environment,
                CredentialMode::Ask | CredentialMode::Stored => CredentialMode::Ask,
            },
            damaged,
        })
    }

    /// The location to connect with; `None` when the server is not known.
    #[must_use]
    pub fn location(&self) -> Option<NetworkLocation> {
        (!self.damaged).then(|| NetworkLocation {
            uri: self.address.clone(),
            endpoint: self.endpoint.clone(),
            region: self.region.clone(),
            path_style: self.path_style,
            credential: self.credential,
            ..NetworkLocation::default()
        })
    }

    /// Whether `location` reaches the same server and signs in the same way.
    #[must_use]
    pub fn same_server(&self, location: &NetworkLocation) -> bool {
        Self::of(location).is_some_and(|other| {
            !self.damaged
                && self.endpoint == other.endpoint
                && self.region == other.region
                && self.path_style == other.path_style
                && self.credential == other.credential
        })
    }

    /// Reads one entry of a session file; `None` without a usable address.
    fn read(value: &toml::Value) -> Option<Self> {
        let table = value.as_table()?;
        let uri = CloudUri::parse(table.get("address")?.as_str()?).ok()?;
        if !uri.is_root() {
            return None;
        }
        let mut damaged = false;
        let mut text = |key: &str, valid: &dyn Fn(&str) -> bool| {
            let value = table.get(key)?;
            let text = value.as_str().filter(|text| valid(text));
            damaged |= text.is_none();
            text.map(str::to_owned)
        };
        let endpoint = text("endpoint", &|text| validate_endpoint(text).is_ok());
        let region = text("region", &valid_region);
        let mut flag = |key: &str| {
            let value = table.get(key)?;
            damaged |= value.as_bool().is_none();
            value.as_bool()
        };
        let path_style = flag("path_style").unwrap_or_default();
        let marked = flag("damaged").unwrap_or_default();
        Some(Self {
            address: uri.to_uri(),
            endpoint,
            region,
            path_style,
            // An unknown way to sign in asks.
            credential: table
                .get("credential")
                .and_then(|value| value.clone().try_into().ok())
                .unwrap_or_default(),
            damaged: damaged || marked,
        })
    }
}

/// The connections of a session file, keeping what can be read of a damaged
/// one: a bad value never makes the whole session unreadable.
pub(crate) fn read_session_connections<'de, D>(
    deserializer: D,
) -> Result<Vec<SessionCloudConnection>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = toml::Value::deserialize(deserializer)?;
    Ok(value
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .filter_map(SessionCloudConnection::read)
                .collect()
        })
        .unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_lake_and_files_uris_parse_and_round_trip() {
        let dfs = CloudUri::parse("adls://acct/fs/a%20b/c/").unwrap();
        assert_eq!(dfs.provider, CloudProvider::AzureDfs);
        assert_eq!(dfs.account, "acct");
        assert_eq!(dfs.container, "fs");
        assert_eq!(dfs.key, "a b/c");
        assert_eq!(dfs.to_uri(), "adls://acct/fs/a%20b/c");
        assert_eq!(dfs.store_id(), "adls://acct/fs");
        assert_eq!(dfs.default_name(), "acct/fs/a b/c");
        let share = CloudUri::parse("azfiles://acct/share/").unwrap();
        assert_eq!(share.provider, CloudProvider::AzureFiles);
        assert!(share.is_root() && !share.is_account_root());
        assert_eq!(share.account_root().to_uri(), "azfiles://acct/");
        assert_eq!(share.child("x").unwrap().to_uri(), "azfiles://acct/share/x");
        let account = CloudUri::parse("adls://acct/").unwrap();
        assert!(account.is_account_root());
        assert_eq!(account.child("fs2").unwrap().to_uri(), "adls://acct/fs2/");
        assert!(is_cloud_uri("azfiles://acct/s/"));
        for bad in [
            "adls:///fs",
            "azfiles://a:1/s",
            "adls://u@a/s",
            "adls://acct/s?x",
            "adls://acct/../x",
        ] {
            assert!(CloudUri::parse(bad).is_err(), "{bad}");
        }
        // The Blob alias does not leak to the new schemes.
        assert_eq!(CloudProvider::from_scheme("az"), Some(CloudProvider::Azure));
        assert_eq!(
            CloudProvider::from_scheme("ADLS"),
            Some(CloudProvider::AzureDfs)
        );
        for provider in [CloudProvider::AzureDfs, CloudProvider::AzureFiles] {
            assert!(provider.is_hierarchical() && provider.has_account());
            assert!(check_new_container_name(provider, "my-share1").is_ok());
            assert!(check_new_container_name(provider, "My_Share").is_err());
        }
        assert!(!CloudProvider::Azure.is_hierarchical());
    }

    #[test]
    fn s3_uris_parse_and_round_trip() {
        let uri = CloudUri::parse("s3://my-bucket/photos/2026/").unwrap();
        assert_eq!(uri.provider, CloudProvider::S3);
        assert_eq!(uri.container, "my-bucket");
        assert_eq!(uri.key, "photos/2026");
        assert_eq!(uri.to_uri(), "s3://my-bucket/photos/2026");
        assert_eq!(uri.root_uri(), "s3://my-bucket/");
        assert_eq!(uri.store_id(), "s3://my-bucket");
        assert_eq!(uri.name(), Some("2026"));
        assert_eq!(uri.default_name(), "my-bucket/photos/2026");

        let root = CloudUri::parse("S3://my-bucket").unwrap();
        assert!(root.is_root());
        assert_eq!(root.to_uri(), "s3://my-bucket/");
        assert!(is_cloud_root("s3://my-bucket/"));
        assert!(!is_cloud_root("s3://my-bucket/a"));

        let spaced = root.child("My files").unwrap().child("ü.txt").unwrap();
        assert_eq!(spaced.to_uri(), "s3://my-bucket/My%20files/%C3%BC.txt");
        assert_eq!(CloudUri::parse(&spaced.to_uri()).unwrap(), spaced);
        assert_eq!(root.child("a/b"), None);
        assert_eq!(root.child(".."), None);
    }

    #[test]
    fn azure_uris_need_a_container() {
        let uri = CloudUri::parse("azure://account1/data/logs/a.txt").unwrap();
        assert_eq!(uri.provider, CloudProvider::Azure);
        assert_eq!(uri.account, "account1");
        assert_eq!(uri.container, "data");
        assert_eq!(uri.key, "logs/a.txt");
        assert_eq!(uri.to_uri(), "azure://account1/data/logs/a.txt");
        let alias = CloudUri::parse("az://account1/data/").unwrap();
        assert_eq!(alias.to_uri(), "azure://account1/data/");
        assert!(alias.is_root());
        assert_eq!(alias.default_name(), "account1/data");
        assert_eq!(CloudUri::parse("azure://"), Err(UriProblem::MissingHost));
        assert_eq!(
            CloudUri::parse("azure://bad-account/c"),
            Err(UriProblem::InvalidAccount)
        );
    }

    #[test]
    fn cloud_uris_never_carry_secrets_or_broken_keys() {
        for (text, problem) in [
            ("s3://key:secret@bucket/", UriProblem::Credentials),
            ("s3://AKIA@bucket/", UriProblem::Credentials),
            (
                "s3://bucket/?X-Amz-Signature=x",
                UriProblem::QueryOrFragment,
            ),
            ("azure://acct/c/?sig=x", UriProblem::QueryOrFragment),
            ("s3://bucket/#x", UriProblem::QueryOrFragment),
            ("s3://bucket:443/", UriProblem::InvalidHost),
            ("s3:///a", UriProblem::MissingBucket),
            ("s3://bad/bucket name", UriProblem::InvalidCharacters),
            ("s3://-bucket/", UriProblem::InvalidBucket),
            ("s3://bucket/a//b", UriProblem::InvalidKey),
            ("s3://bucket/a/../b", UriProblem::InvalidKey),
            ("s3://bucket/a%2Fb", UriProblem::InvalidKey),
            ("s3://bucket/%zz", UriProblem::InvalidPath),
            ("sftp://host/", UriProblem::UnsupportedScheme),
            ("", UriProblem::Empty),
        ] {
            assert_eq!(CloudUri::parse(text), Err(problem), "{text}");
        }
        assert!(is_cloud_uri("AZ://x/y"));
        assert!(!is_cloud_uri("sftp://x/y"));
    }

    #[test]
    fn account_levels_list_buckets_and_containers() {
        for (text, canonical, child) in [
            ("s3://", "s3:///", "s3://photos/"),
            ("s3:///", "s3:///", "s3://photos/"),
            ("azure://acct1/", "azure://acct1/", "azure://acct1/photos/"),
            ("az://acct1", "azure://acct1/", "azure://acct1/photos/"),
        ] {
            let account = CloudUri::parse(text).unwrap();
            assert!(account.is_account_root() && account.is_root(), "{text}");
            assert_eq!(account.to_uri(), canonical);
            assert_eq!(CloudUri::parse(canonical).unwrap(), account);
            assert_eq!(account.name(), None);
            let bucket = account.child("photos").unwrap();
            assert_eq!(bucket.to_uri(), child);
            assert!(bucket.is_root() && !bucket.is_account_root());
            assert_eq!(bucket.account_root(), account);
            assert_eq!(account.child("bad name"), None);
            assert_eq!(account.child("-bad"), None);
            assert!(is_cloud_root(canonical));
            assert_eq!(cloud_root_parent(canonical), None);
        }
        assert_eq!(CloudUri::parse("s3:///").unwrap().default_name(), "S3");
        assert_eq!(
            CloudUri::parse("azure://acct1/").unwrap().default_name(),
            "acct1"
        );
        // A key needs a bucket.
        let mut keyed = CloudUri::parse("s3:///").unwrap();
        keyed.key = "a".to_owned();
        assert_eq!(keyed.validate(), Err(UriProblem::MissingBucket));
    }

    #[test]
    fn bucket_roots_lead_up_only_to_browsed_accounts() {
        // An account name no other test uses (the set is process-wide).
        let bucket = CloudUri::parse("azure://parenttest/data/").unwrap();
        assert_eq!(cloud_root_parent("azure://parenttest/data/"), None);
        set_cloud_account_browsable(&bucket, true);
        assert_eq!(
            cloud_root_parent("azure://parenttest/data/").as_deref(),
            Some("azure://parenttest/")
        );
        assert_eq!(cloud_root_parent("azure://parenttest/data/key"), None);
        set_cloud_account_browsable(&bucket, false);
        assert_eq!(cloud_root_parent("azure://parenttest/data/"), None);
    }

    #[test]
    fn new_bucket_and_container_names_follow_the_provider_rules() {
        for name in ["abc", "my-bucket.2026", "a1b", &"a".repeat(63)] {
            assert_eq!(
                check_new_container_name(CloudProvider::S3, name),
                Ok(()),
                "{name}"
            );
        }
        for name in [
            "ab",
            &"a".repeat(64),
            "My-bucket",
            "-abc",
            "abc-",
            "a..b",
            "192.168.1.1",
            "xn--abc",
            "abc-s3alias",
            "a_b",
            "a b",
        ] {
            assert_eq!(
                check_new_container_name(CloudProvider::S3, name),
                Err(UriProblem::InvalidNewBucket),
                "{name}"
            );
        }
        for name in ["abc", "my-container-1", "123"] {
            assert_eq!(
                check_new_container_name(CloudProvider::Azure, name),
                Ok(()),
                "{name}"
            );
        }
        for name in ["ab", "a--b", "a.b", "Abc", "abc-", "-abc", "a_b"] {
            assert_eq!(
                check_new_container_name(CloudProvider::Azure, name),
                Err(UriProblem::InvalidNewContainer),
                "{name}"
            );
        }
    }

    #[test]
    fn typed_keys_and_endpoints_are_checked() {
        let root = CloudUri::parse("s3://bucket").unwrap();
        assert_eq!(root.clone().with_typed_key("/a/b/").unwrap().key, "a/b");
        assert_eq!(root.clone().with_typed_key("").unwrap().key, "");
        assert_eq!(root.with_typed_key("a//b"), Err(UriProblem::InvalidKey));
        for endpoint in [
            "https://s3.eu-central-003.backblazeb2.com",
            "http://localhost:9000",
            "https://abc.r2.cloudflarestorage.com/",
            "http://[::1]:10000/devstoreaccount1",
        ] {
            assert_eq!(validate_endpoint(endpoint), Ok(()), "{endpoint}");
        }
        for (endpoint, problem) in [
            ("https://key:secret@host", UriProblem::Credentials),
            ("https://host/?token=x", UriProblem::QueryOrFragment),
            ("ftp://host", UriProblem::UnsupportedScheme),
            ("host:9000", UriProblem::UnsupportedScheme),
            ("https://", UriProblem::MissingHost),
            ("https://host:0", UriProblem::InvalidPort),
        ] {
            assert_eq!(validate_endpoint(endpoint), Err(problem), "{endpoint}");
        }
        assert!(valid_region("eu-central-1"));
        assert!(valid_region("auto"));
        assert!(!valid_region("eu central"));
        assert!(!valid_region(""));
    }

    #[test]
    fn cloud_locations_validate_and_keep_their_settings() {
        use crate::network::{CredentialMode, CredentialState, LocationProblem};
        let mut location = NetworkLocation::new("Backups", "s3://backups/daily").unwrap();
        location.endpoint = Some("http://localhost:9000".to_owned());
        location.region = Some("us-east-1".to_owned());
        location.path_style = true;
        location.username = Some("AKIAEXAMPLE".to_owned());
        location.credential = CredentialMode::Environment;
        assert_eq!(location.validate(), Ok(()));
        assert!(location.is_cloud());
        assert_eq!(location.cloud().unwrap().key, "daily");
        assert_eq!(location.credential_state(), CredentialState::Environment);
        let text = toml::to_string(&location).unwrap();
        assert!(text.contains("credential = \"environment\""), "{text}");
        assert!(text.contains("path_style = true"), "{text}");
        let back: NetworkLocation = toml::from_str(&text).unwrap();
        assert_eq!(back, location);

        location.endpoint = Some("https://id:secret@minio.example".to_owned());
        assert_eq!(
            location.validate(),
            Err(LocationProblem::Uri(UriProblem::InvalidEndpoint))
        );
        location.endpoint = None;
        location.region = Some("eu central".to_owned());
        assert_eq!(
            location.validate(),
            Err(LocationProblem::Uri(UriProblem::InvalidRegion))
        );
        location.region = None;
        location.uri = "s3://key:secret@backups/".to_owned();
        assert_eq!(
            location.validate(),
            Err(LocationProblem::Uri(UriProblem::Credentials))
        );
        let plain = NetworkLocation::new("x", "azure://acct/data/").unwrap();
        assert_eq!(plain.display_name(), "x");
        let unnamed = NetworkLocation {
            uri: "azure://acct/data/logs".to_owned(),
            ..NetworkLocation::default()
        };
        assert_eq!(unnamed.display_name(), "acct/data/logs");
        let text = toml::to_string(&plain).unwrap();
        assert!(
            !text.contains("endpoint") && !text.contains("path_style"),
            "{text}"
        );
    }

    fn minio(endpoint: &str) -> NetworkLocation {
        NetworkLocation {
            uri: "s3://photos/2026".to_owned(),
            username: Some("AKIDEXAMPLE".to_owned()),
            secret: Some("v1:sealed".to_owned()),
            endpoint: Some(endpoint.to_owned()),
            region: Some("eu-central-1".to_owned()),
            path_style: true,
            credential: CredentialMode::Stored,
            ..NetworkLocation::default()
        }
    }

    #[test]
    fn a_remembered_connection_holds_the_server_and_no_secret_or_key_id() {
        let location = minio("http://127.0.0.1:9000");
        let remembered = SessionCloudConnection::of(&location).unwrap();
        assert_eq!(remembered.address, "s3://photos/");
        assert_eq!(remembered.credential, CredentialMode::Ask);
        let again = remembered.location().unwrap();
        assert_eq!(again.endpoint, location.endpoint);
        assert_eq!(again.region, location.region);
        assert!(again.path_style);
        assert_eq!((again.username, again.secret), (None, None));
        assert!(remembered.same_server(&location));
        assert!(!remembered.same_server(&minio("http://127.0.0.1:9001")));
        for endpoint in [
            "http://user:password@127.0.0.1:9000",
            "https://example.com/?sig=token",
        ] {
            let damaged = SessionCloudConnection::of(&minio(endpoint)).unwrap();
            assert!(damaged.damaged && damaged.endpoint.is_none(), "{endpoint}");
            assert!(damaged.location().is_none());
        }
    }

    #[test]
    fn damaged_values_of_a_session_never_lead_to_another_server() {
        let read = |text: &str| {
            let table: toml::Table = toml::from_str(text).unwrap();
            SessionCloudConnection::read(&toml::Value::Table(table))
        };
        for bad in [
            "endpoint = 5",
            "endpoint = \"http://user@host\"",
            "endpoint = \"ftp://host\"",
            "region = \"a b\"",
            "path_style = \"yes\"",
            "damaged = true",
        ] {
            let entry = read(&format!("address = \"s3://photos/\"\n{bad}")).unwrap();
            assert!(entry.location().is_none(), "{bad}");
        }
        let unknown = read("address = \"s3://photos/\"\ncredential = \"magic\"").unwrap();
        assert_eq!(unknown.credential, CredentialMode::Ask);
        assert!(!unknown.damaged);
        for no_address in ["endpoint = \"http://h\"", "address = \"s3://a:1/\""] {
            assert_eq!(read(no_address), None, "{no_address}");
        }
    }
}

//! A small REST client for the requests `object_store` cannot make: the
//! account level (list, create and delete buckets and containers) and folder
//! markers (`key/` objects; `object_store` paths cannot end with `/`).
//!
//! The layer is generic: a [`Request`] (method, endpoint, decoded path
//! segments, query, headers, body) is signed by a [`Signer`] (AWS Signature
//! Version 4, Azure Shared Key, a shared access signature, a bearer token or
//! nothing) and sent by a [`Transport`] (one `reqwest` client with the
//! location's timeouts, retries of transient failures, and a size limit on
//! response bodies). The services ([`S3Service`], [`AzureService`]) build
//! requests on top and parse the XML answers with the strict, bounded parser
//! of [`xml`]; the services with real directories ([`DfsService`] for Azure
//! Data Lake Storage Gen2, [`FilesService`] for Azure Files, together
//! [`HierService`]) also answer in JSON, parsed with `serde_json` from the
//! bounded body.
//!
//! Secrets never reach an error text or a log: errors carry the status, the
//! service's error code and a redacted message only.

mod azure;
mod dfs;
#[cfg(test)]
pub(crate) mod fake;
mod files;
mod hier;
mod s3;
mod shared_key;
mod sigv4;
mod time;
pub(crate) mod xml;

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use bytes::Bytes;
use object_store::aws::AwsCredentialProvider;
use object_store::azure::{AzureCredential, AzureCredentialProvider};
use reqwest::Method;
use zeroize::Zeroizing;

pub(crate) use azure::AzureService;
pub(crate) use dfs::DfsService;
pub(crate) use files::FilesService;
pub(crate) use hier::{HierEntry, HierService};
pub(crate) use s3::S3Service;

use crate::config::Timeouts;

/// The largest response body read (listings of buckets and containers, error
/// documents). Larger answers are refused.
pub(crate) const MAX_BODY: usize = 8 * 1024 * 1024;

/// The most pages a listing follows (continuation tokens, markers).
pub(crate) const MAX_PAGES: usize = 1000;

/// Why a request failed. The texts are English and technical; the backend
/// turns them into sentences (see `crate::error::map_rest`).
#[derive(Debug)]
pub(crate) enum RestError {
    /// The service answered with an error status.
    Status {
        status: u16,
        /// The service's error code (`NoSuchBucket`, `ContainerNotFound`, …).
        code: Option<String>,
        /// The service's message, redacted.
        message: Option<String>,
    },
    /// No answer in time.
    Timeout,
    /// The connection failed (DNS, refused, TLS).
    Connect(String),
    /// The answer was larger than [`MAX_BODY`].
    TooLarge,
    /// The answer could not be understood.
    Invalid(String),
    /// The configuration cannot be used (an endpoint, a key).
    Config(String),
}

impl RestError {
    pub(crate) fn code(&self) -> Option<&str> {
        match self {
            Self::Status { code, .. } => code.as_deref(),
            _ => None,
        }
    }

    pub(crate) fn status(&self) -> Option<u16> {
        match self {
            Self::Status { status, .. } => Some(*status),
            _ => None,
        }
    }

    fn retryable(&self) -> bool {
        match self {
            Self::Status { status, .. } => matches!(status, 408 | 429 | 500 | 502 | 503 | 504),
            Self::Timeout | Self::Connect(_) => true,
            Self::TooLarge | Self::Invalid(_) | Self::Config(_) => false,
        }
    }
}

impl fmt::Display for RestError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Status {
                status,
                code,
                message,
            } => {
                write!(formatter, "HTTP {status}")?;
                if let Some(code) = code {
                    write!(formatter, " {code}")?;
                }
                if let Some(message) = message {
                    write!(formatter, ": {message}")?;
                }
                Ok(())
            }
            Self::Timeout => formatter.write_str("the request timed out"),
            Self::Connect(detail) => write!(formatter, "connection failed: {detail}"),
            Self::TooLarge => formatter.write_str("the answer is too large"),
            Self::Invalid(detail) => write!(formatter, "invalid answer: {detail}"),
            Self::Config(detail) => formatter.write_str(detail),
        }
    }
}

impl std::error::Error for RestError {}

/// Percent-encodes `text` for a URI path segment or a query component: every
/// byte but the unreserved characters (`A-Z a-z 0-9 - . _ ~`), as AWS
/// Signature Version 4 and Azure Storage expect.
pub(crate) fn encode(text: &str) -> String {
    use std::fmt::Write as _;
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

/// Decodes the `%XX` escapes of a path segment (`None` for broken escapes or
/// text that is not UTF-8).
fn decode_segment(segment: &str) -> Option<String> {
    let bytes = segment.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = segment.get(index + 1..index + 3)?;
            decoded.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

/// Where a service is: scheme, host, port and a base path (Azure emulators
/// put the account there).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Endpoint {
    pub(crate) https: bool,
    /// The host as written (an IPv6 address keeps its brackets).
    pub(crate) host: String,
    pub(crate) port: Option<u16>,
    /// Decoded segments of the base path.
    pub(crate) base: Vec<String>,
}

impl Endpoint {
    /// Parses `http[s]://host[:port][/path]` (as validated for saved
    /// locations: no user info, query or fragment).
    pub(crate) fn parse(text: &str) -> Result<Self, RestError> {
        let invalid = || RestError::Config("the endpoint is not valid".to_owned());
        let (scheme, rest) = text.trim().split_once("://").ok_or_else(invalid)?;
        let https = if scheme.eq_ignore_ascii_case("https") {
            true
        } else if scheme.eq_ignore_ascii_case("http") {
            false
        } else {
            return Err(invalid());
        };
        if rest.contains(['?', '#', '@'])
            || rest.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(invalid());
        }
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        let (host, port) = if let Some(inner) = authority.strip_prefix('[') {
            let (address, after) = inner.split_once(']').ok_or_else(invalid)?;
            let port = match after {
                "" => None,
                _ => Some(after.strip_prefix(':').ok_or_else(invalid)?),
            };
            (format!("[{address}]"), port)
        } else {
            match authority.split_once(':') {
                Some((host, port)) => (host.to_owned(), Some(port)),
                None => (authority.to_owned(), None),
            }
        };
        if host.is_empty() || host == "[]" {
            return Err(invalid());
        }
        let port = port
            .map(|port| {
                port.parse::<u16>()
                    .ok()
                    .filter(|port| *port != 0)
                    .ok_or_else(invalid)
            })
            .transpose()?;
        let base = path
            .split('/')
            .filter(|segment| !segment.is_empty())
            .map(|segment| decode_segment(segment).ok_or_else(invalid))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            https,
            host: host.to_ascii_lowercase(),
            port,
            base,
        })
    }

    /// The `Host` header: the host, and the port unless it is the scheme's
    /// default.
    pub(crate) fn host_header(&self) -> String {
        match self.port {
            Some(port) if port != if self.https { 443 } else { 80 } => {
                format!("{}:{port}", self.host)
            }
            _ => self.host.clone(),
        }
    }

    /// The same endpoint on the host `label.host` (S3 virtual-hosted buckets).
    pub(crate) fn with_host_label(&self, label: &str) -> Self {
        Self {
            host: format!("{label}.{}", self.host),
            ..self.clone()
        }
    }
}

/// One HTTP request before signing.
#[derive(Clone, Debug)]
pub(crate) struct Request {
    pub(crate) method: Method,
    pub(crate) endpoint: Endpoint,
    /// Decoded path segments after the endpoint's base path.
    pub(crate) path: Vec<String>,
    /// The path ends with `/` (folder markers).
    pub(crate) trailing_slash: bool,
    /// Decoded query pairs, in the order they are sent.
    pub(crate) query: Vec<(String, String)>,
    /// Headers with lowercase names (`host` is derived from the endpoint).
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Bytes,
    /// Whether a transient failure may be retried (the request is idempotent).
    pub(crate) retry: bool,
}

impl Request {
    pub(crate) fn new(method: Method, endpoint: &Endpoint) -> Self {
        Self {
            method,
            endpoint: endpoint.clone(),
            path: Vec::new(),
            trailing_slash: false,
            query: Vec::new(),
            headers: Vec::new(),
            body: Bytes::new(),
            retry: true,
        }
    }

    /// Appends one path segment (decoded; `/` inside is encoded).
    #[must_use]
    pub(crate) fn segment(mut self, segment: &str) -> Self {
        self.path.push(segment.to_owned());
        self
    }

    /// Appends the segments of an object key (`a/b/c`); a trailing `/` stays.
    #[must_use]
    pub(crate) fn key(mut self, key: &str) -> Self {
        let trimmed = key.strip_suffix('/');
        self.trailing_slash = trimmed.is_some();
        self.path.extend(
            trimmed
                .unwrap_or(key)
                .split('/')
                .filter(|segment| !segment.is_empty())
                .map(str::to_owned),
        );
        self
    }

    #[must_use]
    pub(crate) fn query(mut self, name: &str, value: &str) -> Self {
        self.query.push((name.to_owned(), value.to_owned()));
        self
    }

    #[must_use]
    pub(crate) fn header(mut self, name: &str, value: &str) -> Self {
        self.set_header(name, value);
        self
    }

    pub(crate) fn set_header(&mut self, name: &str, value: &str) {
        let name = name.to_ascii_lowercase();
        self.headers.retain(|(existing, _)| *existing != name);
        self.headers.push((name, value.to_owned()));
    }

    pub(crate) fn header_value(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(existing, _)| existing == name)
            .map(|(_, value)| value.as_str())
    }

    #[must_use]
    pub(crate) fn body(mut self, body: impl Into<Bytes>) -> Self {
        self.body = body.into();
        self
    }

    #[must_use]
    pub(crate) fn no_retry(mut self) -> Self {
        self.retry = false;
        self
    }

    /// The encoded path, from the root (`/` for none).
    pub(crate) fn encoded_path(&self) -> String {
        let mut path = String::new();
        for segment in self.endpoint.base.iter().chain(&self.path) {
            path.push('/');
            path.push_str(&encode(segment));
        }
        if path.is_empty() || self.trailing_slash {
            path.push('/');
        }
        path
    }

    /// The encoded query in sending order (no leading `?`).
    pub(crate) fn encoded_query(&self) -> String {
        self.query
            .iter()
            .map(|(name, value)| format!("{}={}", encode(name), encode(value)))
            .collect::<Vec<_>>()
            .join("&")
    }

    pub(crate) fn url(&self) -> String {
        let scheme = if self.endpoint.https { "https" } else { "http" };
        let mut url = format!(
            "{scheme}://{}{}",
            self.endpoint.host_header(),
            self.encoded_path()
        );
        if !self.query.is_empty() {
            url.push('?');
            url.push_str(&self.encoded_query());
        }
        url
    }
}

/// An answer with its whole (bounded) body.
#[derive(Debug)]
pub(crate) struct Response {
    pub(crate) status: u16,
    pub(crate) headers: reqwest::header::HeaderMap,
    pub(crate) body: Bytes,
}

impl Response {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }
}

/// AWS access keys.
#[derive(Clone)]
pub(crate) struct AwsKeys {
    pub(crate) key_id: String,
    pub(crate) secret: Zeroizing<String>,
    pub(crate) token: Option<Zeroizing<String>>,
}

/// Where AWS keys come from.
#[derive(Clone)]
pub(crate) enum AwsSource {
    Static(AwsKeys),
    /// The provider chain of the environment (`object_store`'s: variables,
    /// web identity, instance metadata…).
    Provider(AwsCredentialProvider),
}

/// How requests are authorized.
#[derive(Clone)]
pub(crate) enum Signer {
    /// Unsigned (public data).
    Anonymous,
    /// AWS Signature Version 4.
    SigV4 {
        region: String,
        service: &'static str,
        keys: AwsSource,
    },
    /// Azure Shared Key with the decoded account key.
    SharedKey {
        account: String,
        key: Arc<Zeroizing<Vec<u8>>>,
    },
    /// An Azure shared access signature (decoded query pairs).
    Sas(Arc<Vec<(String, String)>>),
    /// The Azure credential chain of the environment.
    AzureProvider(AzureCredentialProvider),
}

impl fmt::Debug for Signer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Anonymous => "Anonymous",
            Self::SigV4 { .. } => "SigV4",
            Self::SharedKey { .. } => "SharedKey",
            Self::Sas(_) => "Sas",
            Self::AzureProvider(_) => "AzureProvider",
        })
    }
}

impl Signer {
    /// Signs `request` for the time `now`.
    async fn sign(&self, request: &mut Request, now: SystemTime) -> Result<(), RestError> {
        match self {
            Self::Anonymous => Ok(()),
            Self::SigV4 {
                region,
                service,
                keys,
            } => {
                let keys = match keys {
                    AwsSource::Static(keys) => keys.clone(),
                    AwsSource::Provider(provider) => {
                        let credential = provider.get_credential().await.map_err(|error| {
                            RestError::Config(format!(
                                "no credentials in the environment: {}",
                                crate::error::redact(&error.to_string())
                            ))
                        })?;
                        AwsKeys {
                            key_id: credential.key_id.clone(),
                            secret: Zeroizing::new(credential.secret_key.clone()),
                            token: credential.token.clone().map(Zeroizing::new),
                        }
                    }
                };
                sigv4::sign(request, &keys, region, service, now);
                Ok(())
            }
            Self::SharedKey { account, key } => {
                shared_key::sign(request, account, key, now);
                Ok(())
            }
            Self::Sas(pairs) => {
                request.query.extend(pairs.iter().cloned());
                Ok(())
            }
            Self::AzureProvider(provider) => {
                let credential = provider.get_credential().await.map_err(|error| {
                    RestError::Config(format!(
                        "no credentials in the environment: {}",
                        crate::error::redact(&error.to_string())
                    ))
                })?;
                match credential.as_ref() {
                    AzureCredential::SASToken(pairs) => {
                        request.query.extend(pairs.iter().cloned());
                    }
                    AzureCredential::BearerToken(token) => {
                        request.set_header("x-ms-date", &time::http_date(now));
                        request.set_header("authorization", &format!("Bearer {token}"));
                    }
                    // The key of a provider cannot be read; keys in the
                    // environment are read directly (see `config`).
                    AzureCredential::AccessKey(_) => {
                        return Err(RestError::Config(
                            "this kind of credential from the environment is not supported"
                                .to_owned(),
                        ));
                    }
                }
                Ok(())
            }
        }
    }
}

/// Sends requests: one HTTP client with the location's timeouts.
#[derive(Debug)]
pub(crate) struct Transport {
    client: reqwest::Client,
    max_retries: u32,
    retry_timeout: Duration,
}

impl Transport {
    pub(crate) fn new(timeouts: &Timeouts) -> Result<Self, RestError> {
        crate::config::install_tls_provider();
        let client = reqwest::Client::builder()
            .connect_timeout(timeouts.connect)
            .timeout(timeouts.request)
            .user_agent(concat!("lcmd/", env!("CARGO_PKG_VERSION")))
            // Redirects would send the signature to another host.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| RestError::Config(crate::error::redact(&error.to_string())))?;
        Ok(Self {
            client,
            max_retries: 3,
            retry_timeout: timeouts.retries,
        })
    }

    /// Signs and sends `request`, retrying transient failures of idempotent
    /// requests. Statuses of 300 and above are errors (with the service's
    /// error code).
    pub(crate) async fn send(
        &self,
        request: &Request,
        signer: &Signer,
    ) -> Result<Response, RestError> {
        let started = Instant::now();
        let mut attempt = 0;
        loop {
            let result = self.send_once(request, signer).await;
            match result {
                Err(error)
                    if request.retry
                        && error.retryable()
                        && attempt < self.max_retries
                        && started.elapsed() < self.retry_timeout =>
                {
                    let delay = Duration::from_millis(200 << attempt);
                    tokio::time::sleep(delay).await;
                    attempt += 1;
                }
                other => return other,
            }
        }
    }

    async fn send_once(&self, request: &Request, signer: &Signer) -> Result<Response, RestError> {
        let mut outgoing = request.clone();
        // Azure refuses a PUT without a length, and an empty body may be sent
        // without one.
        if outgoing.body.is_empty()
            && matches!(outgoing.method, Method::PUT | Method::POST | Method::PATCH)
        {
            outgoing.set_header("content-length", "0");
        }
        signer.sign(&mut outgoing, SystemTime::now()).await?;
        let mut builder = self.client.request(outgoing.method.clone(), outgoing.url());
        for (name, value) in &outgoing.headers {
            if name != "host" {
                builder = builder.header(name, value);
            }
        }
        let mut response = builder
            .body(outgoing.body.clone())
            .send()
            .await
            .map_err(|error| transport_error(&error))?;
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        if response
            .content_length()
            .is_some_and(|length| length > MAX_BODY as u64)
        {
            return Err(RestError::TooLarge);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| transport_error(&error))?
        {
            if body.len() + chunk.len() > MAX_BODY {
                return Err(RestError::TooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        let response = Response {
            status,
            headers,
            body: Bytes::from(body),
        };
        if status >= 300 {
            return Err(status_error(&response));
        }
        Ok(response)
    }
}

fn transport_error(error: &reqwest::Error) -> RestError {
    if error.is_timeout() {
        return RestError::Timeout;
    }
    let mut text = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(inner) = source {
        let part = inner.to_string();
        if !text.contains(&part) {
            text.push_str(": ");
            text.push_str(&part);
        }
        source = inner.source();
    }
    let text = crate::error::redact(&text);
    if text.to_ascii_lowercase().contains("timed out") {
        RestError::Timeout
    } else {
        RestError::Connect(text)
    }
}

/// The error of an answer: the code from `x-ms-error-code` or the XML error
/// document (`<Error><Code>…</Code><Message>…</Message></Error>`).
fn status_error(response: &Response) -> RestError {
    let header_code = response.header("x-ms-error-code").map(str::to_owned);
    let (code, message) = if response.body.is_empty() {
        (None, None)
    } else {
        (
            xml::first_text(&response.body, &["Error", "Code"])
                .ok()
                .flatten(),
            xml::first_text(&response.body, &["Error", "Message"])
                .ok()
                .flatten(),
        )
    };
    let shorten = |text: String| -> String {
        let text = crate::error::redact(text.lines().next().unwrap_or_default());
        match text.char_indices().nth(200) {
            Some((index, _)) => format!("{}…", &text[..index]),
            None => text,
        }
    };
    RestError::Status {
        status: response.status,
        code: header_code.or(code).filter(|code| {
            code.len() <= 100 && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.')
        }),
        message: message.map(shorten),
    }
}

/// One account or endpoint: the buckets or containers, and folder markers in
/// them.
#[derive(Clone, Debug)]
pub(crate) enum Service {
    S3(Arc<S3Service>),
    Azure(Arc<AzureService>),
}

impl Service {
    pub(crate) async fn list_containers(self) -> Result<Vec<String>, RestError> {
        match self {
            Self::S3(service) => service.list_buckets().await,
            Self::Azure(service) => service.list_containers().await,
        }
    }

    pub(crate) async fn create_container(self, name: String) -> Result<(), RestError> {
        match self {
            Self::S3(service) => service.create_bucket(&name).await,
            Self::Azure(service) => service.create_container(&name).await,
        }
    }

    pub(crate) async fn delete_container(self, name: String) -> Result<(), RestError> {
        match self {
            Self::S3(service) => service.delete_bucket(&name).await,
            Self::Azure(service) => service.delete_container(&name).await,
        }
    }

    /// Writes the empty marker object `key/` of a folder.
    pub(crate) async fn put_marker(self, container: String, key: String) -> Result<(), RestError> {
        match self {
            Self::S3(service) => service.put_marker(&container, &key).await,
            Self::Azure(service) => service.put_marker(&container, &key).await,
        }
    }

    /// Whether the blob `key` is a directory of an account with a
    /// hierarchical namespace (never on S3).
    pub(crate) async fn directory_blob(
        self,
        container: String,
        key: String,
    ) -> Result<bool, RestError> {
        match self {
            Self::S3(_) => Ok(false),
            Self::Azure(service) => service.is_directory_blob(&container, &key).await,
        }
    }

    /// Whether the marker object `key/` exists.
    pub(crate) async fn marker_exists(
        self,
        container: String,
        key: String,
    ) -> Result<bool, RestError> {
        match self {
            Self::S3(service) => service.marker_exists(&container, &key).await,
            Self::Azure(service) => service.marker_exists(&container, &key).await,
        }
    }

    /// Deletes the marker objects `key/` of `keys` (missing ones count as
    /// deleted).
    pub(crate) async fn delete_markers(
        self,
        container: String,
        keys: Vec<String>,
    ) -> Result<(), RestError> {
        // The deepest folders first: a directory must be empty to go.
        let mut keys = keys;
        keys.sort_by_key(|key| std::cmp::Reverse(key.matches('/').count()));
        for key in keys {
            match &self {
                Self::S3(service) => service.delete_marker(&container, &key).await?,
                Self::Azure(service) => service.delete_marker(&container, &key).await?,
            }
        }
        Ok(())
    }
}

/// The key of a folder's marker object: `key/`.
pub(crate) fn marker_key(key: &str) -> String {
    format!("{}/", key.trim_end_matches('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoints_parse_with_ports_paths_and_ipv6() {
        let endpoint = Endpoint::parse("http://127.0.0.1:10000/devstoreaccount1/").unwrap();
        assert!(!endpoint.https);
        assert_eq!(endpoint.host_header(), "127.0.0.1:10000");
        assert_eq!(endpoint.base, ["devstoreaccount1"]);
        let ipv6 = Endpoint::parse("https://[::1]:443").unwrap();
        assert_eq!(ipv6.host_header(), "[::1]");
        let aws = Endpoint::parse("https://S3.eu-central-1.amazonaws.com").unwrap();
        assert_eq!(aws.host_header(), "s3.eu-central-1.amazonaws.com");
        assert_eq!(
            aws.with_host_label("photos").host_header(),
            "photos.s3.eu-central-1.amazonaws.com"
        );
        for bad in [
            "ftp://host",
            "host:9000",
            "https://",
            "https://user@host",
            "https://host/?x=1",
            "https://host:0",
            "https://host:99999",
            "https://[::1",
            "https://host/%zz",
        ] {
            assert!(Endpoint::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn requests_encode_paths_queries_and_markers() {
        let endpoint = Endpoint::parse("http://localhost:9000/base").unwrap();
        let request = Request::new(Method::PUT, &endpoint)
            .segment("bucket")
            .key("My files/ü/")
            .query("a b", "c&d");
        assert_eq!(request.encoded_path(), "/base/bucket/My%20files/%C3%BC/");
        assert_eq!(
            request.url(),
            "http://localhost:9000/base/bucket/My%20files/%C3%BC/?a%20b=c%26d"
        );
        let root = Request::new(Method::GET, &Endpoint::parse("https://h").unwrap());
        assert_eq!(root.url(), "https://h/");
        assert_eq!(marker_key("a/b"), "a/b/");
    }

    #[test]
    fn error_answers_keep_their_code_but_no_secrets() {
        let response = Response {
            status: 403,
            headers: reqwest::header::HeaderMap::new(),
            body: Bytes::from_static(
                b"<?xml version=\"1.0\"?><Error><Code>SignatureDoesNotMatch</Code><Message>Signature=abcdef sig=s3cr3t</Message></Error>",
            ),
        };
        let error = status_error(&response);
        assert_eq!(error.code(), Some("SignatureDoesNotMatch"));
        let text = error.to_string();
        assert!(
            !text.contains("abcdef") && !text.contains("s3cr3t"),
            "{text}"
        );
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("x-ms-error-code", "ContainerNotFound".parse().unwrap());
        let azure = status_error(&Response {
            status: 404,
            headers,
            body: Bytes::from_static(b"\xEF\xBB\xBF<garbage"),
        });
        assert_eq!(azure.code(), Some("ContainerNotFound"));
        assert_eq!(azure.status(), Some(404));
    }
}

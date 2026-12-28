//! How to reach one bucket or container (or a whole account), and building its
//! `object_store` client and its REST service (see [`crate::rest`]).

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use lcmd_core::network::{CloudProvider, CloudUri, CredentialMode, NetworkLocation, Secret};
use object_store::aws::{AmazonS3Builder, AmazonS3ConfigKey};
use object_store::azure::{AzureConfigKey, MicrosoftAzureBuilder};
use object_store::{BackoffConfig, ClientOptions, ObjectStore, RetryConfig};
use zeroize::Zeroizing;

use crate::rest::{
    AwsKeys, AwsSource, AzureService, DfsService, Endpoint, FilesService, HierService, RestError,
    S3Service, Service, Signer, Transport,
};

/// The region S3 clients use when none is configured.
pub const DEFAULT_REGION: &str = "us-east-1";

/// Network time limits of a store client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timeouts {
    /// Establishing a connection.
    pub connect: Duration,
    /// One whole request, including its body (a listing page, a part of an
    /// upload, a chunk of a download).
    pub request: Duration,
    /// All retries of one request together.
    pub retries: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(30),
            request: Duration::from_secs(120),
            retries: Duration::from_secs(60),
        }
    }
}

impl Timeouts {
    /// The defaults with the connection timeout of the settings
    /// (`network.connect_timeout_seconds`).
    pub fn with_connect_seconds(seconds: u32) -> Self {
        Self {
            connect: Duration::from_secs(u64::from(seconds.max(1))),
            ..Self::default()
        }
    }
}

/// How a client authenticates.
#[derive(Clone, Default)]
pub enum CloudCredentials {
    /// Unsigned requests (public buckets and containers).
    #[default]
    Anonymous,
    /// S3: access key id and secret access key. Azure: the account key, or a
    /// shared access signature (a secret that looks like `sv=…&sig=…`, with or
    /// without the leading `?`); `id` is unused.
    Keys { id: String, secret: Secret },
    /// The provider's environment variables and default credential chain
    /// (`AWS_ACCESS_KEY_ID`, `AWS_SESSION_TOKEN`, `AWS_WEB_IDENTITY_TOKEN_FILE`,
    /// instance metadata; `AZURE_STORAGE_ACCOUNT_KEY`, managed identity…).
    Environment,
}

impl fmt::Debug for CloudCredentials {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Anonymous => formatter.write_str("Anonymous"),
            Self::Keys { .. } => formatter
                .debug_struct("Keys")
                .field("id", &"<redacted>")
                .field("secret", &"<redacted>")
                .finish(),
            Self::Environment => formatter.write_str("Environment"),
        }
    }
}

/// Everything a client for one bucket or container needs besides its name.
#[derive(Clone, Debug, Default)]
pub struct CloudConfig {
    /// An S3-compatible server or an Azure emulator (`https://host[:port]`,
    /// `http://` allowed for local servers); `None` for the provider's own.
    pub endpoint: Option<String>,
    /// S3 region (`None`: [`DEFAULT_REGION`], or the environment's with
    /// [`CloudCredentials::Environment`]).
    pub region: Option<String>,
    /// S3: the bucket in the path instead of the host name.
    pub path_style: bool,
    pub credentials: CloudCredentials,
    pub timeouts: Timeouts,
}

impl CloudConfig {
    /// The configuration of a saved location. `secret` is its saved or entered
    /// secret; without one, a location that uses keys connects anonymously.
    pub fn from_location(
        location: &NetworkLocation,
        secret: Option<Secret>,
        timeouts: Timeouts,
    ) -> Self {
        let credentials = match (location.credential, secret) {
            (CredentialMode::Environment, _) => CloudCredentials::Environment,
            (CredentialMode::Anonymous, _) | (_, None) => CloudCredentials::Anonymous,
            (_, Some(secret)) => CloudCredentials::Keys {
                id: location.username.clone().unwrap_or_default(),
                secret,
            },
        };
        Self {
            endpoint: location.endpoint.clone().filter(|text| !text.is_empty()),
            region: location.region.clone().filter(|text| !text.is_empty()),
            path_style: location.path_style,
            credentials,
            timeouts,
        }
    }

    fn client_options(&self) -> ClientOptions {
        let allow_http = self.endpoint.as_deref().is_some_and(|endpoint| {
            endpoint
                .get(..7)
                .is_some_and(|scheme| scheme.eq_ignore_ascii_case("http://"))
        });
        ClientOptions::new()
            .with_connect_timeout(self.timeouts.connect)
            .with_timeout(self.timeouts.request)
            .with_allow_http(allow_http)
    }

    fn retry(&self) -> RetryConfig {
        RetryConfig {
            backoff: BackoffConfig::default(),
            max_retries: 3,
            retry_timeout: self.timeouts.retries,
        }
    }

    /// Builds the client of the bucket or container `root`. Builds only; no
    /// request is sent.
    pub(crate) fn build(
        &self,
        root: &CloudUri,
    ) -> Result<Arc<dyn ObjectStore>, object_store::Error> {
        install_tls_provider();
        match root.provider {
            CloudProvider::S3 => self.build_s3(root),
            CloudProvider::Azure => self.build_azure(root),
            // These services have their own REST client (`Self::hier_service`).
            CloudProvider::AzureDfs | CloudProvider::AzureFiles => {
                Err(object_store::Error::NotSupported {
                    source: "this service has no object store client".into(),
                })
            }
        }
    }

    fn build_s3(&self, root: &CloudUri) -> Result<Arc<dyn ObjectStore>, object_store::Error> {
        let bucket = &root.container;
        let mut builder = match self.credentials {
            CloudCredentials::Environment => AmazonS3Builder::from_env(),
            _ => AmazonS3Builder::new(),
        };
        builder = builder
            .with_bucket_name(bucket)
            .with_client_options(self.client_options())
            .with_retry(self.retry());
        if let Some(region) = &self.region {
            builder = builder.with_region(region);
        } else if !matches!(self.credentials, CloudCredentials::Environment) {
            builder = builder.with_region(DEFAULT_REGION);
        }
        // Host names cannot hold a bucket with dots under TLS.
        let virtual_hosted = !self.path_style_endpoint() && !bucket.contains('.');
        if let Some(endpoint) = &self.endpoint {
            let endpoint = endpoint.trim_end_matches('/');
            let endpoint = if virtual_hosted {
                bucket_host(endpoint, bucket)
            } else {
                endpoint.to_owned()
            };
            builder = builder.with_endpoint(endpoint);
        }
        builder = builder.with_virtual_hosted_style_request(virtual_hosted);
        match &self.credentials {
            CloudCredentials::Anonymous => builder = builder.with_skip_signature(true),
            CloudCredentials::Keys { id, secret } => {
                builder = builder
                    .with_access_key_id(id)
                    .with_secret_access_key(secret.expose());
            }
            CloudCredentials::Environment => {}
        }
        Ok(Arc::new(builder.build()?))
    }

    fn build_azure(&self, root: &CloudUri) -> Result<Arc<dyn ObjectStore>, object_store::Error> {
        let mut builder = match self.credentials {
            CloudCredentials::Environment => MicrosoftAzureBuilder::from_env(),
            _ => MicrosoftAzureBuilder::new(),
        };
        builder = builder
            .with_account(&root.account)
            .with_container_name(&root.container)
            .with_client_options(self.client_options())
            .with_retry(self.retry());
        if let Some(endpoint) = &self.endpoint {
            builder = builder.with_endpoint(endpoint.trim_end_matches('/').to_owned());
        }
        match &self.credentials {
            CloudCredentials::Anonymous => builder = builder.with_skip_signature(true),
            CloudCredentials::Keys { secret, .. } => {
                let text = secret.expose().trim();
                let query = text.strip_prefix('?').unwrap_or(text);
                if is_sas(query) {
                    builder = builder.with_sas_authorization(sas_pairs(query));
                } else {
                    builder = builder.with_access_key(text);
                }
            }
            CloudCredentials::Environment => {}
        }
        Ok(Arc::new(builder.build()?))
    }
}

/// A container name for `object_store` clients built only for their
/// credential provider (no request is ever sent through them).
const CREDENTIALS_ONLY: &str = "lcmd-credentials";

impl CloudConfig {
    /// Builds the REST service of the account of `uri` (the account level, and
    /// folder markers in its buckets or containers). Builds only; no request
    /// is sent.
    pub(crate) fn service(&self, uri: &CloudUri) -> Result<Service, RestError> {
        install_tls_provider();
        let transport = Arc::new(Transport::new(&self.timeouts)?);
        match uri.provider {
            CloudProvider::S3 => self.s3_service(transport),
            CloudProvider::Azure | CloudProvider::AzureDfs | CloudProvider::AzureFiles => {
                self.azure_service(transport, &uri.account)
            }
        }
    }

    /// Builds the REST service of the account of `uri` for Azure Data Lake
    /// Storage or Azure Files. Builds only; no request is sent.
    pub(crate) fn hier_service(&self, uri: &CloudUri) -> Result<HierService, RestError> {
        install_tls_provider();
        let transport = Arc::new(Transport::new(&self.timeouts)?);
        let signer = self.azure_signer(&uri.account)?;
        let endpoint = |default: fn(&str) -> Result<Endpoint, RestError>| match &self.endpoint {
            Some(endpoint) => Endpoint::parse(endpoint),
            None => default(&uri.account),
        };
        match uri.provider {
            CloudProvider::AzureDfs => Ok(HierService::Dfs(Arc::new(DfsService::new(
                transport,
                signer,
                endpoint(DfsService::default_endpoint)?,
            )))),
            CloudProvider::AzureFiles => Ok(HierService::Files(Arc::new(FilesService::new(
                transport,
                signer,
                endpoint(FilesService::default_endpoint)?,
            )))),
            CloudProvider::S3 | CloudProvider::Azure => Err(RestError::Config(
                "this service has no folders of its own".to_owned(),
            )),
        }
    }

    fn s3_service(&self, transport: Arc<Transport>) -> Result<Service, RestError> {
        let environment = matches!(self.credentials, CloudCredentials::Environment)
            .then(AmazonS3Builder::from_env);
        let from_environment = |key: AmazonS3ConfigKey| {
            environment
                .as_ref()
                .and_then(|builder| builder.get_config_value(&key))
                .filter(|value| !value.is_empty())
        };
        let region = self
            .region
            .clone()
            .or_else(|| from_environment(AmazonS3ConfigKey::Region))
            .unwrap_or_else(|| DEFAULT_REGION.to_owned());
        let endpoint = match self
            .endpoint
            .clone()
            .or_else(|| from_environment(AmazonS3ConfigKey::Endpoint))
        {
            Some(endpoint) => Endpoint::parse(&endpoint)?,
            None => S3Service::aws_endpoint(&region)?,
        };
        let keys = match &self.credentials {
            CloudCredentials::Anonymous => None,
            CloudCredentials::Keys { id, secret } => Some(AwsSource::Static(AwsKeys {
                key_id: id.clone(),
                secret: Zeroizing::new(secret.expose().to_owned()),
                token: None,
            })),
            CloudCredentials::Environment => {
                let store = AmazonS3Builder::from_env()
                    .with_bucket_name(CREDENTIALS_ONLY)
                    .with_region(&region)
                    .with_client_options(self.client_options())
                    .build()
                    .map_err(|error| RestError::Config(crate::error::redact(&error.to_string())))?;
                Some(AwsSource::Provider(store.credentials().clone()))
            }
        };
        let signer = keys.map_or(Signer::Anonymous, |keys| Signer::SigV4 {
            region: region.clone(),
            service: "s3",
            keys,
        });
        Ok(Service::S3(Arc::new(S3Service::new(
            transport,
            signer,
            endpoint,
            self.path_style_endpoint(),
            region,
        ))))
    }

    /// Path-style addressing: chosen, or forced by an endpoint that is an IP
    /// address (a bucket cannot be a label of an address).
    fn path_style_endpoint(&self) -> bool {
        self.path_style
            || self.endpoint.as_deref().is_some_and(|endpoint| {
                let host = endpoint
                    .split_once("://")
                    .map_or(endpoint, |(_, rest)| rest);
                let host = host.split('/').next().unwrap_or_default();
                let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
                let host = match host.strip_prefix('[') {
                    Some(inner) => inner.split(']').next().unwrap_or_default(),
                    None => host.split(':').next().unwrap_or_default(),
                };
                host.parse::<std::net::IpAddr>().is_ok()
            })
    }

    /// The signer of the account `account` from the credentials.
    fn azure_signer(&self, account: &str) -> Result<Signer, RestError> {
        Ok(match &self.credentials {
            CloudCredentials::Anonymous => Signer::Anonymous,
            CloudCredentials::Keys { secret, .. } => azure_signer(account, secret.expose())?,
            CloudCredentials::Environment => {
                let builder = MicrosoftAzureBuilder::from_env();
                let key = builder
                    .get_config_value(&AzureConfigKey::AccessKey)
                    .filter(|key| !key.is_empty());
                let sas = builder
                    .get_config_value(&AzureConfigKey::SasKey)
                    .filter(|sas| !sas.is_empty());
                if let Some(secret) = key.or(sas) {
                    azure_signer(account, &secret)?
                } else {
                    let store = builder
                        .with_account(account)
                        .with_container_name(CREDENTIALS_ONLY)
                        .with_client_options(self.client_options())
                        .build()
                        .map_err(|error| {
                            RestError::Config(crate::error::redact(&error.to_string()))
                        })?;
                    Signer::AzureProvider(store.credentials().clone())
                }
            }
        })
    }

    fn azure_service(
        &self,
        transport: Arc<Transport>,
        account: &str,
    ) -> Result<Service, RestError> {
        let endpoint = match &self.endpoint {
            Some(endpoint) => Endpoint::parse(endpoint)?,
            None => AzureService::default_endpoint(account)?,
        };
        let signer = self.azure_signer(account)?;
        Ok(Service::Azure(Arc::new(AzureService::new(
            transport, signer, endpoint,
        ))))
    }
}

/// The signer of an Azure secret: a shared access signature, or the account
/// key (base64).
fn azure_signer(account: &str, secret: &str) -> Result<Signer, RestError> {
    let text = secret.trim();
    let query = text.strip_prefix('?').unwrap_or(text);
    if is_sas(query) {
        return Ok(Signer::Sas(Arc::new(sas_pairs(query))));
    }
    let key = base64::engine::general_purpose::STANDARD
        .decode(text)
        .map_err(|_| RestError::Config("the account key is not valid base64".to_owned()))?;
    Ok(Signer::SharedKey {
        account: account.to_owned(),
        key: Arc::new(Zeroizing::new(key)),
    })
}

/// Makes ring the process's default rustls crypto provider (the HTTP client is
/// built without one, so that aws-lc-rs is not linked). Idempotent; a provider
/// installed earlier by anything else is kept.
// rustls 0.23.48 deprecates the ring provider only because ring has no
// post-quantum key exchange; ring was chosen over aws-lc-rs on purpose (no
// large C library to build), so key exchange is classical (X25519, P-256).
#[allow(deprecated)]
pub(crate) fn install_tls_provider() {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        // Fails only when another thread installed one first: that one is used.
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
}

/// `https://bucket.host:port/path` for `https://host:port/path`.
fn bucket_host(endpoint: &str, bucket: &str) -> String {
    match endpoint.split_once("://") {
        Some((scheme, rest)) => format!("{scheme}://{bucket}.{rest}"),
        None => format!("{bucket}.{endpoint}"),
    }
}

/// Whether an Azure secret is a shared access signature (a query string with a
/// signature) rather than an account key (base64).
fn is_sas(text: &str) -> bool {
    text.split('&')
        .any(|pair| pair.split_once('=').is_some_and(|(key, _)| key == "sig"))
}

fn sas_pairs(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(key, value)| (decode_query(key), decode_query(value)))
        .collect()
}

/// Decodes `%XX` escapes (and `+` as a space) of a query component; broken
/// escapes stay as they are.
fn decode_query(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' => {
                let hex = text.get(index + 1..index + 3);
                if let Some(value) = hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                    decoded.push(value);
                    index += 3;
                    continue;
                }
                decoded.push(b'%');
            }
            b'+' => decoded.push(b' '),
            byte => decoded.push(byte),
        }
        index += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn s3_and_azure_clients_build_on_ring_without_the_network() {
        let keys = |id: &str, secret: &str| CloudConfig {
            credentials: CloudCredentials::Keys {
                id: id.to_owned(),
                secret: Secret::new(secret),
            },
            ..CloudConfig::default()
        };
        let s3_keys = CloudConfig {
            endpoint: Some("https://minio.example:9000".to_owned()),
            region: Some("eu-central-1".to_owned()),
            path_style: true,
            ..keys("AKIDEXAMPLE", "not-a-real-secret")
        };
        // An Azure account key is base64.
        let azure_key = keys("", "bm90LWEtcmVhbC1hY2NvdW50LWtleQ==");
        let azure_sas = keys("", "sv=2024-01-01&sp=rl&sig=bm90LWEtc2lnbmF0dXJl");
        let cases = [
            ("s3://photos/", CloudConfig::default()),
            ("s3://photos/", s3_keys),
            ("azure://account/container/", CloudConfig::default()),
            ("azure://account/container/", azure_key),
            ("azure://account/container/", azure_sas),
        ];
        // Twice: installing the provider again must not panic.
        for _ in 0..2 {
            for (uri, config) in &cases {
                let root = CloudUri::parse(uri).unwrap();
                if let Err(error) = config.build(&root) {
                    panic!("{uri}: {error}");
                }
            }
        }
        assert!(rustls::crypto::CryptoProvider::get_default().is_some());
    }

    #[test]
    fn rest_services_build_for_every_credential_kind() {
        let keys = |id: &str, secret: &str| CloudConfig {
            credentials: CloudCredentials::Keys {
                id: id.to_owned(),
                secret: Secret::new(secret),
            },
            ..CloudConfig::default()
        };
        let s3 = CloudUri::parse("s3:///").unwrap();
        let azure = CloudUri::parse("azure://acct/").unwrap();
        for (uri, config) in [
            (&s3, CloudConfig::default()),
            (&s3, keys("AKIDEXAMPLE", "not-a-real-secret")),
            (&azure, CloudConfig::default()),
            (&azure, keys("", "bm90LWEtcmVhbC1hY2NvdW50LWtleQ==")),
            (&azure, keys("", "?sv=2024-01-01&sp=rl&sig=abc")),
        ] {
            assert!(config.service(uri).is_ok(), "{uri:?} {config:?}");
        }
        let error = keys("", "not base64!").service(&azure).unwrap_err();
        assert!(!error.to_string().contains("not base64!"), "{error}");
        let broken = CloudConfig {
            endpoint: Some("ftp://x".to_owned()),
            ..CloudConfig::default()
        };
        assert!(broken.service(&s3).is_err());
    }

    #[test]
    fn virtual_hosted_endpoints_get_the_bucket_in_the_host() {
        assert_eq!(
            bucket_host("https://s3.example.com:9000/base", "photos"),
            "https://photos.s3.example.com:9000/base"
        );
    }

    #[test]
    fn ip_address_endpoints_use_path_style() {
        let at = |endpoint: &str| CloudConfig {
            endpoint: Some(endpoint.to_owned()),
            ..CloudConfig::default()
        };
        for endpoint in [
            "http://127.0.0.1:9000",
            "https://10.0.0.5/s3",
            "http://[::1]:9000",
        ] {
            assert!(at(endpoint).path_style_endpoint(), "{endpoint}");
        }
        for endpoint in ["https://s3.example.com", "http://localhost:9000"] {
            assert!(!at(endpoint).path_style_endpoint(), "{endpoint}");
        }
    }

    #[test]
    fn azure_secrets_are_keys_or_signatures() {
        assert!(is_sas("sv=2024-01-01&ss=b&sig=abc%2Bdef"));
        assert!(!is_sas("bXlrZXk="));
        assert_eq!(
            sas_pairs("sv=2024&sig=abc%2Bdef"),
            [
                ("sv".to_owned(), "2024".to_owned()),
                ("sig".to_owned(), "abc+def".to_owned())
            ]
        );
    }

    #[test]
    fn locations_become_configurations_without_leaking_secrets() {
        let mut location = NetworkLocation::new("B", "s3://bucket/").unwrap();
        location.username = Some("AKIAEXAMPLE".to_owned());
        location.credential = CredentialMode::Stored;
        location.endpoint = Some("http://localhost:9000".to_owned());
        location.path_style = true;
        let config = CloudConfig::from_location(
            &location,
            Some(Secret::new("very-secret")),
            Timeouts::with_connect_seconds(5),
        );
        assert!(
            matches!(config.credentials, CloudCredentials::Keys { ref id, .. } if id == "AKIAEXAMPLE")
        );
        assert_eq!(config.timeouts.connect, Duration::from_secs(5));
        let debug = format!("{config:?}");
        assert!(!debug.contains("very-secret"), "{debug}");
        assert!(
            config
                .client_options()
                .get_config_value(&object_store::ClientConfigKey::AllowHttp)
                .is_some_and(|value| value == "true")
        );
        let root = CloudUri::parse("s3://bucket/").unwrap();
        assert!(config.build(&root).is_ok());

        location.credential = CredentialMode::Stored;
        let anonymous = CloudConfig::from_location(&location, None, Timeouts::default());
        assert!(matches!(anonymous.credentials, CloudCredentials::Anonymous));
        location.credential = CredentialMode::Environment;
        let environment = CloudConfig::from_location(&location, None, Timeouts::default());
        assert!(matches!(
            environment.credentials,
            CloudCredentials::Environment
        ));
    }
}

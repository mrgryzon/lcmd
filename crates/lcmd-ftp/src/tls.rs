//! TLS of the control and data connections (rustls on ring).
//!
//! Each control connection has a configuration of its own, which its data
//! connections share. Two things depend on it:
//!
//! **The same server.** The certificate of the control connection is checked
//! once (by the system, or against the fingerprint the user trusts); a data
//! connection must present the very same one, or continue the same session.
//! So nobody who guesses the port can hand over or take a file.
//!
//! **Session resumption.** vsftpd (`require_ssl_reuse`) and `ProFTPD` refuse a
//! data connection that does not resume the TLS session of its control
//! connection. A TLS 1.2 session can be resumed any number of times. In TLS
//! 1.3 a session is resumed with tickets, which rustls uses once each, as the
//! standard asks; the server decides when it sends new ones, and those two
//! send too few (measured: `ProFTPD` refuses every fifth transfer or so). So
//! **TLS 1.2 is asked for first** and TLS 1.3 only when the server
//! has no 1.2 (rustls only has suites with forward secrecy and authenticated
//! encryption in either). With TLS 1.3 a control connection that ran
//! out of tickets is replaced by a new one ([`TlsSession::used_up`]).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::SystemTime;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::{ClientSessionMemoryCache, ClientSessionStore, Resumption};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{
    AlertDescription, CertificateError, ClientConfig, DigitallySignedStruct, NamedGroup,
    SignatureScheme,
};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use x509_cert::certificate::{CertificateInner, Raw};
use x509_cert::der::Decode as _;
use x509_cert::ext::pkix::SubjectAltName;
use x509_cert::ext::pkix::name::GeneralName;

use crate::login::{CertificateInfo, CertificateProblem, Fingerprint};
use crate::reply::clean;

/// The names of a certificate that are shown.
const MAX_NAMES: usize = 50;

// rustls deprecates the ring provider only because ring has no post-quantum
// key exchange; ring was chosen over aws-lc-rs on purpose (see
// `install_tls_provider` in lcmd-cloud).
#[allow(deprecated)]
fn provider() -> Arc<CryptoProvider> {
    static PROVIDER: OnceLock<Arc<CryptoProvider>> = OnceLock::new();
    PROVIDER
        .get_or_init(|| Arc::new(rustls::crypto::ring::default_provider()))
        .clone()
}

/// The verification of the platform, or `None` when it cannot be used (a
/// system without any certificate authorities): then no certificate is
/// trusted without asking.
pub(crate) fn platform_verifier(
    extra_roots: Vec<CertificateDer<'static>>,
) -> Option<Arc<dyn ServerCertVerifier>> {
    let verifier =
        rustls_platform_verifier::Verifier::new_with_extra_roots(extra_roots, provider()).ok()?;
    Some(Arc::new(verifier))
}

fn fingerprint(certificate: &[u8]) -> Fingerprint {
    let digest = ring::digest::digest(&ring::digest::SHA256, certificate);
    let mut bytes = [0; 32];
    bytes.copy_from_slice(digest.as_ref());
    Fingerprint(bytes)
}

/// Why a handshake was refused by [`Verifier`].
#[derive(Clone, Debug)]
pub(crate) enum Rejected {
    /// The system does not trust it; the user may.
    Untrusted(Box<CertificateInfo>),
    Revoked,
    /// A data connection presented another certificate.
    Another,
}

struct Verifier {
    platform: Option<Arc<dyn ServerCertVerifier>>,
    trusted: Vec<Fingerprint>,
    /// The accepted certificate of the control connection.
    accepted: OnceLock<CertificateDer<'static>>,
    rejected: Mutex<Option<Rejected>>,
}

impl std::fmt::Debug for Verifier {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Verifier").finish_non_exhaustive()
    }
}

impl Verifier {
    fn reject(&self, reason: Rejected) -> rustls::Error {
        *self.rejected.lock().unwrap_or_else(PoisonError::into_inner) = Some(reason);
        CertificateError::ApplicationVerificationFailure.into()
    }

    fn accept(&self, certificate: &CertificateDer<'_>) -> ServerCertVerified {
        let _ = self.accepted.set(certificate.clone().into_owned());
        ServerCertVerified::assertion()
    }
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if let Some(accepted) = self.accepted.get() {
            return if accepted.as_ref() == end_entity.as_ref() {
                Ok(ServerCertVerified::assertion())
            } else {
                Err(self.reject(Rejected::Another))
            };
        }
        if self.trusted.contains(&fingerprint(end_entity)) {
            return Ok(self.accept(end_entity));
        }
        let verified = match &self.platform {
            Some(platform) => platform.verify_server_cert(
                end_entity,
                intermediates,
                server_name,
                ocsp_response,
                now,
            ),
            None => Err(CertificateError::UnknownIssuer.into()),
        };
        match verified {
            Ok(_) => Ok(self.accept(end_entity)),
            Err(rustls::Error::InvalidCertificate(CertificateError::Revoked)) => {
                Err(self.reject(Rejected::Revoked))
            }
            Err(error) => Err(self.reject(Rejected::Untrusted(Box::new(describe(
                end_entity,
                server_name,
                &error,
            ))))),
        }
    }

    // The server proves that it has the key of the certificate, whoever
    // decided to trust it.
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// What the certificate says and what is wrong with it.
fn describe(
    der: &CertificateDer<'_>,
    server_name: &ServerName<'_>,
    error: &rustls::Error,
) -> CertificateInfo {
    let mut info = CertificateInfo {
        fingerprint: fingerprint(der),
        subject: String::new(),
        issuer: String::new(),
        names: Vec::new(),
        not_before: None,
        not_after: None,
        problems: Vec::new(),
    };
    let mut self_signed = false;
    // The lenient profile: real certificates break small rules.
    if let Ok(certificate) = CertificateInner::<Raw>::from_der(der) {
        let body = certificate.tbs_certificate();
        self_signed = body.subject() == body.issuer();
        info.subject = clean(body.subject().to_string().as_bytes());
        info.issuer = clean(body.issuer().to_string().as_bytes());
        info.not_before = Some(body.validity().not_before.to_system_time());
        info.not_after = Some(body.validity().not_after.to_system_time());
        if let Ok(Some((_, SubjectAltName(names)))) = body.get_extension::<SubjectAltName>() {
            info.names = names.iter().take(MAX_NAMES).filter_map(host_name).collect();
        }
    }
    let now = SystemTime::now();
    match error {
        rustls::Error::InvalidCertificate(
            CertificateError::Expired
            | CertificateError::ExpiredContext { .. }
            | CertificateError::NotValidYet
            | CertificateError::NotValidYetContext { .. }
            | CertificateError::NotValidForName
            | CertificateError::NotValidForNameContext { .. },
        ) => {}
        // Also "a CA certificate used as the server's own", which is what a
        // self-signed one often is.
        _ if self_signed => info.problems.push(CertificateProblem::SelfSigned),
        rustls::Error::InvalidCertificate(CertificateError::UnknownIssuer) => {
            info.problems.push(CertificateProblem::UnknownIssuer);
        }
        other => info.problems.push(CertificateProblem::Other(clean(
            other.to_string().as_bytes(),
        ))),
    }
    // The system names the first problem it meets; these are checked here, so
    // that a certificate accepted in spite of one hides no other.
    if info.not_after.is_some_and(|end| end < now) {
        info.problems.push(CertificateProblem::Expired);
    }
    if info.not_before.is_some_and(|start| start > now) {
        info.problems.push(CertificateProblem::NotYetValid);
    }
    let right_host = rustls::server::ParsedCertificate::try_from(der)
        .and_then(|parsed| rustls::client::verify_server_name(&parsed, server_name));
    if right_host.is_err() {
        info.problems.push(CertificateProblem::WrongHost);
    }
    if info.problems.is_empty() {
        info.problems.push(CertificateProblem::Other(clean(
            error.to_string().as_bytes(),
        )));
    }
    info
}

fn host_name(name: &GeneralName) -> Option<String> {
    match name {
        GeneralName::DnsName(name) => Some(clean(name.as_str().as_bytes())),
        GeneralName::IpAddress(address) => {
            let bytes = address.as_bytes();
            <[u8; 4]>::try_from(bytes)
                .map(|four| std::net::IpAddr::from(four).to_string())
                .or_else(|_| {
                    <[u8; 16]>::try_from(bytes)
                        .map(|sixteen| std::net::IpAddr::from(sixteen).to_string())
                })
                .ok()
        }
        _ => None,
    }
}

/// The sessions of one control connection, counting its TLS 1.3 tickets.
struct Sessions {
    cache: ClientSessionMemoryCache,
    tickets: Mutex<usize>,
    /// The server gave a ticket.
    given: AtomicBool,
}

impl std::fmt::Debug for Sessions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Sessions").finish_non_exhaustive()
    }
}

impl Sessions {
    fn count(&self) -> std::sync::MutexGuard<'_, usize> {
        self.tickets.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The tickets rustls' cache keeps for a server.
const KEPT_TICKETS: usize = 8;

impl ClientSessionStore for Sessions {
    fn set_kx_hint(&self, server_name: ServerName<'static>, group: NamedGroup) {
        self.cache.set_kx_hint(server_name, group);
    }

    fn kx_hint(&self, server_name: &ServerName<'_>) -> Option<NamedGroup> {
        self.cache.kx_hint(server_name)
    }

    fn set_tls12_session(
        &self,
        server_name: ServerName<'static>,
        value: rustls::client::Tls12ClientSessionValue,
    ) {
        self.cache.set_tls12_session(server_name, value);
    }

    fn tls12_session(
        &self,
        server_name: &ServerName<'_>,
    ) -> Option<rustls::client::Tls12ClientSessionValue> {
        self.cache.tls12_session(server_name)
    }

    fn remove_tls12_session(&self, server_name: &ServerName<'static>) {
        self.cache.remove_tls12_session(server_name);
    }

    fn insert_tls13_ticket(
        &self,
        server_name: ServerName<'static>,
        value: rustls::client::Tls13ClientSessionValue,
    ) {
        self.cache.insert_tls13_ticket(server_name, value);
        self.given.store(true, Ordering::Release);
        let mut tickets = self.count();
        *tickets = (*tickets + 1).min(KEPT_TICKETS);
    }

    fn take_tls13_ticket(
        &self,
        server_name: &ServerName<'static>,
    ) -> Option<rustls::client::Tls13ClientSessionValue> {
        let ticket = self.cache.take_tls13_ticket(server_name);
        let mut tickets = self.count();
        *tickets = if ticket.is_some() {
            tickets.saturating_sub(1)
        } else {
            0
        };
        drop(tickets);
        ticket
    }
}

/// The version of TLS a connection asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Version {
    Tls12,
    Tls13,
}

/// Why a handshake failed.
#[derive(Debug)]
pub(crate) enum HandshakeError {
    Rejected(Rejected),
    /// The server has no TLS 1.2; try 1.3.
    OtherVersion(String),
    Failed(String),
}

/// The TLS of one control connection and its data connections.
#[derive(Debug)]
pub(crate) struct TlsSession {
    connector: Arc<ClientConfig>,
    verifier: Arc<Verifier>,
    sessions: Arc<Sessions>,
    name: ServerName<'static>,
    version: Version,
}

impl TlsSession {
    pub(crate) fn new(
        host: &str,
        version: Version,
        platform: Option<Arc<dyn ServerCertVerifier>>,
        trusted: Vec<Fingerprint>,
    ) -> Result<Self, String> {
        let name = ServerName::try_from(host.to_owned()).map_err(|error| error.to_string())?;
        let verifier = Arc::new(Verifier {
            platform,
            trusted,
            accepted: OnceLock::new(),
            rejected: Mutex::new(None),
        });
        let versions = match version {
            Version::Tls12 => [&rustls::version::TLS12],
            Version::Tls13 => [&rustls::version::TLS13],
        };
        let mut config = ClientConfig::builder_with_provider(provider())
            .with_protocol_versions(&versions)
            .map_err(|error| error.to_string())?
            .dangerous()
            .with_custom_certificate_verifier(verifier.clone())
            .with_no_client_auth();
        let sessions = Arc::new(Sessions {
            cache: ClientSessionMemoryCache::new(KEPT_TICKETS),
            tickets: Mutex::new(0),
            given: AtomicBool::new(false),
        });
        config.resumption = Resumption::store(sessions.clone());
        Ok(Self {
            connector: Arc::new(config),
            verifier,
            sessions,
            name,
            version,
        })
    }

    pub(crate) async fn handshake(
        &self,
        stream: TcpStream,
    ) -> Result<TlsStream<TcpStream>, HandshakeError> {
        let connector = tokio_rustls::TlsConnector::from(self.connector.clone());
        let error = match connector.connect(self.name.clone(), stream).await {
            Ok(stream) => return Ok(stream),
            Err(error) => error,
        };
        let rejected = self
            .verifier
            .rejected
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(rejected) = rejected {
            return Err(HandshakeError::Rejected(rejected));
        }
        let text = clean(error.to_string().as_bytes());
        let cause = error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<rustls::Error>());
        let other_version = matches!(
            cause,
            Some(
                rustls::Error::AlertReceived(
                    AlertDescription::ProtocolVersion
                        | AlertDescription::HandshakeFailure
                        | AlertDescription::InsufficientSecurity
                ) | rustls::Error::PeerIncompatible(_)
            )
        );
        Err(if other_version && self.version == Version::Tls12 {
            HandshakeError::OtherVersion(text)
        } else {
            HandshakeError::Failed(text)
        })
    }

    /// The session of the control connection cannot be resumed again (TLS 1.3
    /// without a ticket left): a server that insists on it would refuse the next
    /// data connection.
    pub(crate) fn used_up(&self) -> bool {
        self.version == Version::Tls13
            && self.sessions.given.load(Ordering::Acquire)
            && *self.sessions.count() == 0
    }
}

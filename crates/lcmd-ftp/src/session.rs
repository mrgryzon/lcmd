//! Making a connection: TCP, TLS, the certificate, the login and what the
//! server can do.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use lcmd_core::i18n::{Fill as _, gettext};
use lcmd_core::network::Secret;
use rustls::client::danger::ServerCertVerifier;
use tokio::net::TcpStream;
use tokio::time::timeout;

use crate::caps::Caps;
use crate::connection::{Conn, Limits};
use crate::error::Failure;
use crate::login::{Answer, ConnectError, Fingerprint, Login, Prompt, Prompter};
use crate::reply::{self, Reply};
use crate::stream::Stream;
use crate::tls::{HandshakeError, Rejected, TlsSession, Version};
use crate::uri::{ConnKey, Security};

/// How often a password is asked for.
const PASSWORD_ATTEMPTS: usize = 3;
/// What an anonymous login gives as its password (RFC 1635 asks for a mail
/// address; nobody is identified).
const ANONYMOUS_PASSWORD: &str = "anonymous@";

/// What the user gave in this process, and what was learned on the way.
#[derive(Debug, Default)]
pub(crate) struct Memory {
    pub(crate) password: Option<Secret>,
    pub(crate) trusted: Vec<Fingerprint>,
    /// The server has no TLS 1.2.
    pub(crate) tls13: bool,
}

pub(crate) struct Attempt<'a> {
    pub(crate) key: &'a ConnKey,
    pub(crate) login: &'a Login,
    pub(crate) memory: &'a Mutex<Memory>,
    pub(crate) prompter: Arc<dyn Prompter>,
    pub(crate) platform: Option<Arc<dyn ServerCertVerifier>>,
    pub(crate) caps: &'a Arc<Mutex<Caps>>,
    pub(crate) limits: Limits,
    /// Read `FEAT` again (else what is known about the server stays).
    pub(crate) learn: bool,
}

/// What the caller learns from a login.
#[derive(Clone, Debug)]
pub(crate) struct Session {
    pub(crate) user: String,
    /// The folder the login starts in, as the bytes of an address.
    pub(crate) home: Option<Vec<u8>>,
}

fn is_anonymous(user: &str) -> bool {
    user.eq_ignore_ascii_case("anonymous") || user.eq_ignore_ascii_case("ftp")
}

/// Asks the user on a thread that may block.
async fn ask(prompter: &Arc<dyn Prompter>, prompt: Prompt) -> Answer {
    let prompter = prompter.clone();
    tokio::task::spawn_blocking(move || prompter.ask(prompt))
        .await
        .unwrap_or(Answer::Cancel)
}

/// Why a connection was not established.
enum Stopped {
    Error(ConnectError),
    /// Try again with TLS 1.3.
    NoTls12,
    Untrusted(Box<crate::login::CertificateInfo>),
}

impl From<ConnectError> for Stopped {
    fn from(error: ConnectError) -> Self {
        Self::Error(error)
    }
}

impl Attempt<'_> {
    fn host(&self) -> String {
        self.key.display_host()
    }

    fn memory<T>(&self, use_it: impl FnOnce(&mut Memory) -> T) -> T {
        use_it(&mut self.memory.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// The error of a step before the login was done.
    fn failed(&self, conn: &Conn, failure: Failure) -> ConnectError {
        let host = self.host();
        if let Some(message) = &conn.closing {
            return ConnectError::TooManyConnections {
                host,
                message: message.clone(),
            };
        }
        match failure {
            Failure::TimedOut => ConnectError::TimedOut,
            Failure::Lost(_) => ConnectError::Closed { host },
            Failure::Connect(error) => error,
            Failure::Protocol(reason) | Failure::Other(_, reason) => {
                ConnectError::Protocol { host, reason }
            }
            Failure::Refused(reply) => ConnectError::Protocol {
                host,
                reason: reply.text(),
            },
            _ => ConnectError::Protocol {
                host,
                reason: gettext("an unexpected answer"),
            },
        }
    }

    async fn tcp(&self) -> Result<(TcpStream, SocketAddr), ConnectError> {
        let unreachable = |reason: String| ConnectError::Unreachable {
            host: self.host(),
            reason,
        };
        let port = self.key.port_or_default();
        let lookup = tokio::net::lookup_host((self.key.host.as_str(), port));
        // A lookup that takes too long has not reached the server either.
        let Ok(Ok(found)) = timeout(self.limits.connect, lookup).await else {
            return Err(unreachable(lcmd_core::network::name_lookup_failed()));
        };
        let addresses: Vec<SocketAddr> = found.collect();
        // Every address gets its share of the time, so that one that does not
        // answer (IPv6 without a route) leaves some for the next.
        let count = u32::try_from(addresses.len().clamp(1, 8)).unwrap_or(1);
        let share = (self.limits.connect / count).max(Duration::from_secs(1));
        let mut last = None;
        for address in addresses.into_iter().take(8) {
            match timeout(share, TcpStream::connect(address)).await {
                Ok(Ok(stream)) => return Ok((stream, address)),
                Ok(Err(error)) => last = Some(unreachable(error.to_string())),
                Err(_) => {
                    last.get_or_insert(ConnectError::TimedOut);
                }
            }
        }
        Err(last.unwrap_or_else(|| unreachable(gettext("the name has no address"))))
    }

    async fn secure(
        &self,
        tcp: TcpStream,
        version: Version,
    ) -> Result<(Stream, Arc<TlsSession>), Stopped> {
        let failed = |reason: String| ConnectError::Tls {
            host: self.host(),
            reason,
        };
        let mut trusted = self.memory(|memory| memory.trusted.clone());
        trusted.extend(self.login.trusted_certificate);
        let session = TlsSession::new(&self.key.host, version, self.platform.clone(), trusted)
            .map_err(failed)?;
        match timeout(self.limits.connect, session.handshake(tcp)).await {
            Ok(Ok(stream)) => Ok((Stream::Tls(Box::new(stream)), Arc::new(session))),
            Ok(Err(error)) => Err(match error {
                HandshakeError::OtherVersion(_) => Stopped::NoTls12,
                HandshakeError::Failed(reason) => failed(reason).into(),
                HandshakeError::Rejected(Rejected::Revoked) => {
                    ConnectError::CertificateRevoked { host: self.host() }.into()
                }
                HandshakeError::Rejected(Rejected::Untrusted(info)) => Stopped::Untrusted(info),
                HandshakeError::Rejected(Rejected::Another) => {
                    failed(gettext("the certificate was refused")).into()
                }
            }),
            Err(_) => Err(ConnectError::TimedOut.into()),
        }
    }

    /// Connects up to the point where the login starts: greeted, and
    /// encrypted if the address says so.
    async fn establish(&self) -> Result<Conn, Stopped> {
        let version = if self.memory(|memory| memory.tls13) {
            Version::Tls13
        } else {
            Version::Tls12
        };
        let (tcp, peer) = self.tcp().await?;
        let (stream, implicit) = if self.key.security == Security::Implicit {
            let (stream, session) = self.secure(tcp, version).await?;
            (stream, Some(session))
        } else {
            (Stream::Plain(tcp), None)
        };
        let mut conn = Conn::new(stream, peer, self.caps.clone(), self.limits);
        conn.tls = implicit;
        self.greeting(&mut conn).await?;
        if self.key.security != Security::Explicit {
            return Ok(conn);
        }
        let answer = conn
            .command("AUTH", Some(b"TLS"))
            .await
            .map_err(|failure| self.failed(&conn, failure))?;
        if answer.code != 234 {
            return Err(ConnectError::TlsNotOffered {
                host: self.host(),
                message: answer.text(),
            }
            .into());
        }
        // Somebody in between could have put replies here, to be taken for
        // the server's after TLS started.
        if conn.has_unread() {
            return Err(ConnectError::Tls {
                host: self.host(),
                reason: gettext("the server sent more than an answer before the encryption"),
            }
            .into());
        }
        let telnet = conn.telnet;
        let Stream::Plain(tcp) = conn.stream else {
            return Ok(conn);
        };
        let (stream, session) = self.secure(tcp, version).await?;
        let mut conn = Conn::new(stream, peer, self.caps.clone(), self.limits);
        conn.tls = Some(session);
        conn.telnet = telnet;
        Ok(conn)
    }

    async fn greeting(&self, conn: &mut Conn) -> Result<(), ConnectError> {
        loop {
            let greeting = conn
                .reply_within(self.limits.connect)
                .await
                .map_err(|failure| self.failed(conn, failure))?;
            // "120 Service ready in nnn minutes": the 220 follows.
            if greeting.is_preliminary() {
                continue;
            }
            if !greeting.is_ok() {
                return Err(ConnectError::TooManyConnections {
                    host: self.host(),
                    message: greeting.text(),
                });
            }
            conn.telnet = !greeting.says(&["vsftpd"]);
            return Ok(());
        }
    }

    /// [`Self::establish`], asking about the certificate where needed.
    async fn established(&self) -> Result<Conn, ConnectError> {
        loop {
            let info = match self.establish().await {
                Ok(conn) => return Ok(conn),
                Err(Stopped::Error(error)) => return Err(error),
                Err(Stopped::NoTls12) => {
                    self.memory(|memory| memory.tls13 = true);
                    continue;
                }
                Err(Stopped::Untrusted(info)) => info,
            };
            let changed_from = self.login.trusted_certificate;
            if !self.prompter.interactive() {
                return Err(ConnectError::CertificateUntrusted {
                    host: self.host(),
                    certificate: info,
                    changed_from,
                });
            }
            let fingerprint = info.fingerprint;
            let answer = ask(
                &self.prompter,
                Prompt::Certificate {
                    host: self.host(),
                    certificate: info,
                    changed_from,
                },
            )
            .await;
            if !matches!(answer, Answer::Trust) {
                return Err(ConnectError::CertificateRefused);
            }
            // Connected again: the server gave up on this connection.
            self.memory(|memory| {
                if !memory.trusted.contains(&fingerprint) {
                    memory.trusted.push(fingerprint);
                }
            });
        }
    }

    /// Sends the user and the password; the server's words when it refuses
    /// them.
    async fn authenticate(
        &self,
        conn: &mut Conn,
        user: &str,
        password: Option<&Secret>,
    ) -> Result<Result<(), Refusal>, ConnectError> {
        let sendable = |text: &str| !text.contains(['\r', '\n', '\0']);
        if !sendable(user) || password.is_some_and(|secret| !sendable(secret.expose())) {
            return Err(ConnectError::InvalidLogin);
        }
        let answer = conn
            .command("USER", Some(user.as_bytes()))
            .await
            .map_err(|failure| self.failed(conn, failure))?;
        let answer = match answer.code {
            331 => {
                let Some(password) = password else {
                    return Ok(Err(Refusal::PasswordNeeded));
                };
                conn.command("PASS", Some(password.expose().as_bytes()))
                    .await
                    .map_err(|failure| self.failed(conn, failure))?
            }
            _ => answer,
        };
        if answer.is_ok() {
            return Ok(Ok(()));
        }
        if matches!(answer.code, 332 | 532) {
            return Err(ConnectError::AccountNeeded { host: self.host() });
        }
        let mut message = answer.text();
        if let Some(password) = password.filter(|secret| !secret.is_empty()) {
            // Some servers repeat the command they did not like.
            message = message.replace(password.expose(), "***");
        }
        Ok(Err(Refusal::Refused(message)))
    }

    /// Connects and logs in.
    pub(crate) async fn connect(&self) -> Result<(Conn, Session), ConnectError> {
        let user = self
            .key
            .user
            .clone()
            .or_else(|| self.login.user.clone())
            .filter(|user| !user.is_empty())
            .unwrap_or_else(|| "anonymous".to_owned());
        let mut asked = 0;
        let mut password = self
            .memory(|memory| memory.password.clone())
            .or_else(|| self.login.password.clone());
        if password.is_none() && is_anonymous(&user) {
            password = Some(Secret::new(ANONYMOUS_PASSWORD));
        }
        let mut conn = loop {
            let mut conn = self.established().await?;
            let refused = match self
                .authenticate(&mut conn, &user, password.as_ref())
                .await?
            {
                Ok(()) => break conn,
                Err(refusal) => refusal,
            };
            let tls_offered = conn.tls.is_none() && self.offers_tls(&mut conn).await;
            conn.quit().await;
            let message = match refused {
                Refusal::PasswordNeeded => None,
                Refusal::Refused(message) => Some(message),
            };
            if self.prompter.interactive() && !is_anonymous(&user) && asked < PASSWORD_ATTEMPTS {
                asked += 1;
                let answer = ask(
                    &self.prompter,
                    Prompt::Password {
                        user: user.clone(),
                        host: self.host(),
                        retry: message.is_some(),
                        encrypted: self.key.security.is_encrypted(),
                        tls_offered,
                        message,
                    },
                )
                .await;
                match answer {
                    Answer::Secret(secret) => password = Some(secret),
                    _ => return Err(ConnectError::Cancelled),
                }
                continue;
            }
            return Err(match message {
                None => ConnectError::NeedsUser { host: self.host() },
                Some(message) => ConnectError::LoginRefused {
                    user,
                    host: self.host(),
                    message,
                    encrypted: self.key.security.is_encrypted(),
                    tls_offered,
                },
            });
        };
        if asked > 0 {
            self.memory(|memory| memory.password.clone_from(&password));
        }
        let home = self
            .prepare(&mut conn)
            .await
            .map_err(|failure| self.failed(&conn, failure))?;
        Ok((conn, Session { user, home }))
    }

    /// Whether an unencrypted connection could have been an encrypted one.
    async fn offers_tls(&self, conn: &mut Conn) -> bool {
        match conn.command("FEAT", None).await {
            Ok(reply) if reply.is_ok() => Caps::from_features(&reply).0.tls,
            _ => false,
        }
    }

    /// After the login: protected data connections, what the server can do,
    /// the encoding of names, binary transfers and the first folder.
    async fn prepare(&self, conn: &mut Conn) -> Result<Option<Vec<u8>>, Failure> {
        if conn.tls.is_some() {
            for (verb, argument) in [("PBSZ", &b"0"[..]), ("PROT", b"P")] {
                let answer = conn.command(verb, Some(argument)).await?;
                // Implicit TLS of old servers protects data without PBSZ.
                if !answer.is_ok() && verb == "PROT" {
                    return Err(ConnectError::DataNotEncrypted {
                        host: self.host(),
                        message: answer.text(),
                    }
                    .into());
                }
            }
        }
        let mut options = None;
        if self.learn {
            let features = conn.command("FEAT", None).await?;
            let mut caps = Caps::default();
            if features.is_ok() {
                (caps, options) = Caps::from_features(&features);
            }
            let system = conn.command("SYST", None).await?;
            if system.is_ok() {
                caps.system(&system);
            }
            conn.learn(|known| *known = caps);
        } else if conn.caps().mlst {
            // Facts are chosen per connection.
            let features = conn.command("FEAT", None).await?;
            if features.is_ok() {
                options = Caps::from_features(&features).1;
            }
        }
        if let Some(facts) = options {
            conn.command("OPTS", Some(format!("MLST {facts}").as_bytes()))
                .await?;
        }
        let utf8 = conn.caps().utf8;
        conn.names = self.login.encoding.names(utf8);
        if utf8 && self.login.encoding.wants_utf8() {
            // The answer does not matter: a server that offers UTF-8 and
            // refuses this one uses it anyway.
            conn.command("OPTS", Some(b"UTF8 ON")).await?;
        }
        let binary = conn.command("TYPE", Some(b"I")).await?;
        if !binary.is_ok() {
            return Err(Failure::Protocol(
                // Translators: {message} is the answer of an FTP server.
                gettext("no binary transfers: {message}").fill(&[("message", &binary.text())]),
            ));
        }
        let folder = conn.command("PWD", None).await?;
        Ok(home_of(&folder).map(|path| conn.names.of_server(&path)))
    }
}

/// The folder of a `257` reply, when it is an absolute path lcmd can open.
fn home_of(reply: &Reply) -> Option<Vec<u8>> {
    if reply.code != 257 {
        return None;
    }
    reply::quoted_path(reply.first()).filter(|path| path.starts_with(b"/") && !path.contains(&0))
}

/// Why a login did not go through.
enum Refusal {
    PasswordNeeded,
    Refused(String),
}

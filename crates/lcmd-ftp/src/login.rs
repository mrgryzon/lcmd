//! How a connection logs in: the settings of the location ([`Login`]), the
//! questions it may ask the user ([`Prompt`], answered by a [`Prompter`]),
//! and why it failed ([`ConnectError`]).

use std::fmt;
use std::time::SystemTime;

use lcmd_core::i18n::{Fill as _, gettext};
use lcmd_core::network::Secret;

use crate::encoding::NameEncoding;

/// The SHA-256 of a server's certificate (its DER form).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Fingerprint(pub [u8; 32]);

impl Fingerprint {
    /// Reads what [`Display`](fmt::Display) writes, for a stored one; case
    /// and colons do not matter.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let digits: Vec<u32> = text
            .chars()
            .filter(|c| *c != ':')
            .map(|c| c.to_digit(16))
            .collect::<Option<_>>()?;
        if digits.len() != 64 {
            return None;
        }
        let mut bytes = [0; 32];
        for (byte, pair) in bytes.iter_mut().zip(digits.chunks(2)) {
            *byte = u8::try_from(pair[0] * 16 + pair[1]).ok()?;
        }
        Some(Self(bytes))
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, byte) in self.0.iter().enumerate() {
            if index > 0 {
                formatter.write_str(":")?;
            }
            write!(formatter, "{byte:02X}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for Fingerprint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Fingerprint({self})")
    }
}

/// The login settings of a saved location (or of a typed address).
#[derive(Clone, Debug, Default)]
pub struct Login {
    /// The user name (the address's wins; with neither, the login is
    /// anonymous).
    pub user: Option<String>,
    /// A saved password, tried before asking.
    pub password: Option<Secret>,
    /// The certificate the user chose to trust for this host and port,
    /// although the system does not (see [`Answer::Trust`]).
    pub trusted_certificate: Option<Fingerprint>,
    /// The encoding of file names.
    pub encoding: NameEncoding,
}

/// Why the system does not trust a certificate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CertificateProblem {
    /// Signed with its own key: nobody vouches for it.
    SelfSigned,
    /// Signed by an authority the system does not know.
    UnknownIssuer,
    /// Made for other host names.
    WrongHost,
    Expired,
    NotYetValid,
    /// Anything else, in the words of the TLS library.
    Other(String),
}

impl CertificateProblem {
    /// A sentence for the user.
    #[must_use]
    pub fn translated(&self) -> String {
        match self {
            Self::SelfSigned => {
                gettext("The certificate is self-signed: no authority confirms whose it is.")
            }
            Self::UnknownIssuer => {
                gettext("The certificate was issued by an authority this system does not know.")
            }
            Self::WrongHost => gettext("The certificate was made for another host name."),
            Self::Expired => gettext("The certificate has expired."),
            Self::NotYetValid => gettext("The certificate is not valid yet."),
            // Translators: {reason} is a technical error message.
            Self::Other(reason) => gettext("The certificate could not be verified: {reason}")
                .fill(&[("reason", reason)]),
        }
    }
}

/// What a server's certificate says (all of it chosen by the server).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CertificateInfo {
    pub fingerprint: Fingerprint,
    /// The holder and the issuer (`CN=…,O=…`).
    pub subject: String,
    pub issuer: String,
    /// The host names and addresses it is made for.
    pub names: Vec<String>,
    pub not_before: Option<SystemTime>,
    pub not_after: Option<SystemTime>,
    /// Why it is not trusted; at least one reason.
    pub problems: Vec<CertificateProblem>,
}

/// A question the connection asks the user.
#[derive(Clone, Debug)]
pub enum Prompt {
    /// The system does not trust the server's certificate. Nothing secret was
    /// sent yet; refusing should be the default.
    Certificate {
        /// The server as shown (`host` or `host:port`).
        host: String,
        certificate: Box<CertificateInfo>,
        /// Another certificate was trusted for this server before (this
        /// one): the server got a new one, or somebody is in between.
        changed_from: Option<Fingerprint>,
    },
    /// The login password (`retry`: the last one was refused).
    Password {
        user: String,
        host: String,
        retry: bool,
        /// `false`: the password would cross the network unencrypted.
        encrypted: bool,
        /// The connection is not encrypted, but the server offers it.
        tls_offered: bool,
        /// The server's words about the refused password.
        message: Option<String>,
    },
}

/// The user's answer.
#[derive(Debug)]
pub enum Answer {
    /// Trust the certificate until lcmd ends. To trust it from now on, the
    /// [`Prompter`] stores its fingerprint as it answers, with the host and
    /// the port, for [`Login::trusted_certificate`] next time: the question
    /// does not come again, whether or not this login works.
    Trust,
    /// The password.
    Secret(Secret),
    /// Refused or cancelled: the connection stops.
    Cancel,
}

/// Answers [`Prompt`]s; called from a worker thread of the backend's
/// runtime, it may block until the user answered.
pub trait Prompter: Send + Sync {
    fn ask(&self, prompt: Prompt) -> Answer;

    /// Whether a user answers (`false`: the connection fails with
    /// [`ConnectError::NeedsUser`] or [`ConnectError::CertificateUntrusted`]
    /// instead of asking).
    fn interactive(&self) -> bool {
        true
    }
}

/// Answers nothing: a connection made without the user (another one for a
/// job, a reconnection) fails instead of asking.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoPrompter;

impl Prompter for NoPrompter {
    fn ask(&self, _prompt: Prompt) -> Answer {
        Answer::Cancel
    }

    fn interactive(&self) -> bool {
        false
    }
}

/// Why a connection could not be made. `message`s are the server's words,
/// cleaned and cut.
#[derive(Clone, Debug, thiserror::Error)]
pub enum ConnectError {
    #[error("{}", gettext("Connection cancelled."))]
    Cancelled,
    #[error("{}", gettext("Connection timed out."))]
    TimedOut,
    /// The address is not one of this client's.
    #[error("{}", gettext("Not an FTP address."))]
    NotAnAddress,
    /// The server could not be reached (name, network, refused).
    // Translators: {host} is a server, {reason} the system's error message.
    #[error("{}", gettext("Cannot reach {host}: {reason}").fill(&[("host", .host), ("reason", .reason)]))]
    Unreachable { host: String, reason: String },
    /// The server does not start TLS (`AUTH TLS` refused). The connection is
    /// never continued without it.
    // Translators: {host} is a server, {message} its answer.
    #[error("{}", gettext("{host} does not offer encryption (TLS); nothing was sent. The server said: {message}").fill(&[("host", .host), ("message", .message)]))]
    TlsNotOffered { host: String, message: String },
    /// The server would send files and listings unencrypted (`PBSZ 0` or
    /// `PROT P` refused).
    // Translators: {host} is a server, {message} its answer.
    #[error("{}", gettext("{host} does not encrypt files and folder listings. The server said: {message}").fill(&[("host", .host), ("message", .message)]))]
    DataNotEncrypted { host: String, message: String },
    /// The TLS handshake failed.
    // Translators: {host} is a server, {reason} a technical error message.
    #[error("{}", gettext("No encrypted connection to {host}: {reason}").fill(&[("host", .host), ("reason", .reason)]))]
    Tls { host: String, reason: String },
    /// The user refused the certificate.
    #[error("{}", gettext("The server's certificate was not trusted."))]
    CertificateRefused,
    /// An untrusted certificate while nobody can be asked.
    #[error("{}", self.untrusted_text())]
    CertificateUntrusted {
        host: String,
        certificate: Box<CertificateInfo>,
        /// See [`Prompt::Certificate`].
        changed_from: Option<Fingerprint>,
    },
    /// The certificate was revoked by its issuer; it cannot be accepted.
    // Translators: {host} is a server.
    #[error("{}", gettext("The certificate of {host} was revoked.").fill(&[("host", .host)]))]
    CertificateRevoked { host: String },
    /// The user or the password was not accepted.
    // Translators: {user} is a user name, {host} a server, {message} its answer.
    #[error("{}", gettext("The server refused the login of {user} to {host}: {message}").fill(&[("user", .user), ("host", .host), ("message", .message)]))]
    LoginRefused {
        user: String,
        host: String,
        message: String,
        /// The login went over TLS.
        encrypted: bool,
        /// The connection is not encrypted, but the server offers it: perhaps
        /// it lets nobody in without.
        tls_offered: bool,
    },
    /// The server wants an account besides user and password (`332`).
    // Translators: {host} is a server. An "account" here is a third thing some old FTP servers ask for besides the user name and the password.
    #[error("{}", gettext("{host} asks for an account besides the user name and the password, which lcmd does not support.").fill(&[("host", .host)]))]
    AccountNeeded { host: String },
    /// A login needs a password while nobody can be asked.
    // Translators: {host} is a server.
    #[error("{}", gettext("Logging in to {host} needs a password; connect again from Manage network locations or with Retry.").fill(&[("host", .host)]))]
    NeedsUser { host: String },
    /// The server has no room for another connection.
    // Translators: {host} is a server, {message} its answer.
    #[error("{}", gettext("{host} accepts no more connections now: {message}").fill(&[("host", .host), ("message", .message)]))]
    TooManyConnections { host: String, message: String },
    /// A line break or NUL in the user name or the password.
    #[error(
        "{}",
        gettext(
            "The user name or the password contains a character that FTP cannot send (a line break)."
        )
    )]
    InvalidLogin,
    /// The server closed the connection.
    // Translators: {host} is a server.
    #[error("{}", gettext("{host} closed the connection.").fill(&[("host", .host)]))]
    Closed { host: String },
    /// Something that is not FTP, or an answer that makes no sense.
    // Translators: {host} is a server, {reason} a technical error message.
    #[error("{}", gettext("{host} does not answer as an FTP server: {reason}").fill(&[("host", .host), ("reason", .reason)]))]
    Protocol { host: String, reason: String },
}

impl ConnectError {
    fn untrusted_text(&self) -> String {
        match self {
            Self::CertificateUntrusted {
                host,
                changed_from: Some(_),
                ..
            } => {
                // Translators: {host} is a server.
                gettext("The certificate of {host} has changed; connect from Manage network locations or the address bar to check it.")
                    .fill(&[("host", host)])
            }
            Self::CertificateUntrusted { host, .. } => {
                // Translators: {host} is a server.
                gettext("The certificate of {host} is not trusted; connect from Manage network locations or the address bar to check it.")
                    .fill(&[("host", host)])
            }
            _ => String::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprints_round_trip_as_text() {
        let mut bytes = [0; 32];
        bytes[0] = 0xAB;
        bytes[31] = 7;
        let fingerprint = Fingerprint(bytes);
        let text = fingerprint.to_string();
        assert!(text.starts_with("AB:00:") && text.ends_with(":07"));
        assert_eq!(Fingerprint::parse(&text), Some(fingerprint));
        assert_eq!(
            Fingerprint::parse(&text.to_lowercase().replace(':', "")),
            Some(fingerprint)
        );
        for bad in [
            "",
            "AB",
            &text[..text.len() - 1],
            &format!("{text}:00"),
            "zz",
        ] {
            assert_eq!(Fingerprint::parse(bad), None);
        }
    }

    #[test]
    fn secrets_are_not_in_debug_output() {
        let login = Login {
            password: Some(Secret::new("hunter2")),
            ..Login::default()
        };
        assert!(!format!("{login:?}").contains("hunter2"));
        assert!(!format!("{:?}", Answer::Secret(Secret::new("hunter2"))).contains("hunter2"));
    }
}

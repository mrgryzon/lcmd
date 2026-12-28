//! What goes wrong on a connection, and what the jobs make of it.

use std::io::{self, ErrorKind};

use lcmd_core::VfsError;
use lcmd_core::i18n::{Fill as _, gettext};

use crate::listing::BadListing;
use crate::login::ConnectError;
use crate::reply::Reply;

/// Why an operation on a connection failed.
#[derive(Debug)]
pub(crate) enum Failure {
    /// The connection is gone: tried once more on a new one.
    Lost(String),
    TimedOut,
    /// The server said no.
    Refused(Reply),
    /// The server answered what makes no sense.
    Protocol(String),
    /// Known without the server, or already in its final form.
    Vfs(VfsError),
    NotFound,
    PermissionDenied,
    /// The command or a part of it is not offered.
    Unsupported,
    Connect(ConnectError),
    Listing(BadListing),
    /// A sentence for the user and its kind.
    Other(ErrorKind, String),
}

impl From<ConnectError> for Failure {
    fn from(error: ConnectError) -> Self {
        Self::Connect(error)
    }
}

/// What a refusal is about, by its code and its words: `550` alone means
/// anything from "no such file" to "disk quota exceeded".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Meaning {
    NotFound,
    PermissionDenied,
    Exists,
    NotEmpty,
    Full,
    NotOffered,
    /// The words say nothing lcmd knows.
    Unclear,
}

pub(crate) fn meaning(reply: &Reply) -> Meaning {
    match reply.code {
        452 | 552 => return Meaning::Full,
        500 | 502 | 504 => return Meaning::NotOffered,
        530 | 532 => return Meaning::PermissionDenied,
        521 => return Meaning::Exists,
        _ => {}
    }
    if reply.says(&[
        "no space",
        "disk full",
        "quota",
        "insufficient disk",
        "not enough space",
    ]) {
        Meaning::Full
    } else if reply.says(&["not empty", "isn't empty"]) {
        Meaning::NotEmpty
    } else if reply.says(&["already exists", "file exists", "directory exists"]) {
        Meaning::Exists
    } else if reply.says(&[
        "no such file",
        "no such dir",
        "not found",
        "cannot find",
        "can't find",
        "does not exist",
        "doesn't exist",
        "not exist",
    ]) {
        Meaning::NotFound
    } else if reply.says(&[
        "permission",
        "access denied",
        "access is denied",
        "not allowed",
        "not permitted",
        "read-only",
        "privilege",
    ]) {
        Meaning::PermissionDenied
    } else {
        Meaning::Unclear
    }
}

impl Failure {
    /// The connection cannot be used any more.
    pub(crate) fn ends_the_connection(&self) -> bool {
        matches!(self, Self::Lost(_) | Self::TimedOut | Self::Protocol(_))
    }

    pub(crate) fn into_vfs(self, location: &str) -> VfsError {
        let io = |kind: ErrorKind, text: String| VfsError::Io {
            location: location.to_owned(),
            source: io::Error::new(kind, text),
        };
        match self {
            Self::Vfs(error) => error,
            Self::NotFound => VfsError::NotFound(location.to_owned()),
            Self::PermissionDenied => VfsError::PermissionDenied(location.to_owned()),
            Self::Unsupported => VfsError::Unsupported,
            Self::Lost(reason) => io(
                ErrorKind::ConnectionAborted,
                // Translators: {reason} is a technical error message.
                gettext("the connection to the server was lost: {reason}")
                    .fill(&[("reason", &reason)]),
            ),
            Self::TimedOut => io(
                ErrorKind::TimedOut,
                gettext("the FTP server did not answer in time"),
            ),
            Self::Protocol(reason) => io(
                ErrorKind::InvalidData,
                // Translators: {reason} is a technical error message.
                gettext("the server's answer is not understood: {reason}")
                    .fill(&[("reason", &reason)]),
            ),
            Self::Refused(reply) => match meaning(&reply) {
                Meaning::NotFound => VfsError::NotFound(location.to_owned()),
                Meaning::PermissionDenied => VfsError::PermissionDenied(location.to_owned()),
                Meaning::Exists => VfsError::already_exists(&location),
                Meaning::Full => io(ErrorKind::StorageFull, refusal(&reply)),
                Meaning::NotEmpty => io(ErrorKind::DirectoryNotEmpty, refusal(&reply)),
                Meaning::NotOffered => VfsError::Unsupported,
                Meaning::Unclear => io(ErrorKind::Other, refusal(&reply)),
            },
            Self::Listing(bad) => io(ErrorKind::InvalidData, listing_text(bad)),
            Self::Connect(error) => from_connect(location, &error),
            Self::Other(kind, text) => io(kind, text),
        }
    }
}

fn refusal(reply: &Reply) -> String {
    // Translators: {message} is the answer of an FTP server, usually in English.
    gettext("the server refused: {message}").fill(&[("message", &reply.text())])
}

fn listing_text(bad: BadListing) -> String {
    match bad {
        // Translators: {line} is a line an FTP server sent as part of a folder listing.
        BadListing::Line(line) => gettext(
            "the folder listing has a line lcmd does not understand, and a file could be missing: “{line}”",
        )
        .fill(&[("line", &line)]),
        // Translators: {name} is a name an FTP server listed.
        BadListing::Name(name) => {
            gettext("the server listed a name no file can have: “{name}”").fill(&[("name", &name)])
        }
        BadListing::TooBig => gettext("the folder has too many entries"),
    }
}

/// A connection that could not be made while opening `location` (not
/// interactively: the panel offers Retry, which connects with questions).
fn from_connect(location: &str, error: &ConnectError) -> VfsError {
    let kind = match error {
        ConnectError::Cancelled => return VfsError::Cancelled,
        ConnectError::TimedOut => ErrorKind::TimedOut,
        ConnectError::Unreachable { .. } => ErrorKind::ConnectionRefused,
        // Not `PermissionDenied`, which the jobs take for the file's.
        _ => ErrorKind::NotConnected,
    };
    VfsError::Io {
        location: location.to_owned(),
        source: io::Error::new(kind, error.to_string()),
    }
}

/// An I/O error for the reader and writer.
pub(crate) fn to_io(error: VfsError) -> io::Error {
    match error {
        VfsError::Io { source, .. } => source,
        VfsError::NotFound(_) => ErrorKind::NotFound.into(),
        VfsError::PermissionDenied(_) => ErrorKind::PermissionDenied.into(),
        // Not `Interrupted`: readers retry that.
        VfsError::Cancelled => io::Error::other(VfsError::Cancelled),
        VfsError::Unsupported => ErrorKind::Unsupported.into(),
        other => io::Error::other(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(code: u16, text: &str) -> VfsError {
        Failure::Refused(Reply {
            code,
            lines: vec![text.as_bytes().to_vec()],
        })
        .into_vfs("ftp://host/x")
    }

    #[test]
    fn refusals_become_errors_the_jobs_know() {
        for (code, text) in [
            (550, "x: No such file or directory"),
            (550, "The system cannot find the file specified."),
            (450, "File not found"),
        ] {
            assert!(
                matches!(refused(code, text), VfsError::NotFound(_)),
                "{text}"
            );
        }
        for (code, text) in [
            (550, "x: Permission denied"),
            (550, "Access is denied. "),
            (530, "Not logged in"),
        ] {
            assert!(
                matches!(refused(code, text), VfsError::PermissionDenied(_)),
                "{text}"
            );
        }
        for (code, text, kind) in [
            (452, "x", ErrorKind::StorageFull),
            (552, "x", ErrorKind::StorageFull),
            (
                451,
                "write: No space left on device",
                ErrorKind::StorageFull,
            ),
            (550, "x: Directory not empty", ErrorKind::DirectoryNotEmpty),
            (550, "x: File exists", ErrorKind::AlreadyExists),
            (550, "Failed to open file.", ErrorKind::Other),
            (426, "Failure reading network stream", ErrorKind::Other),
        ] {
            match refused(code, text) {
                VfsError::Io { source, .. } => assert_eq!(source.kind(), kind, "{text}"),
                other => panic!("{text}: {other}"),
            }
        }
        assert!(matches!(refused(502, "x"), VfsError::Unsupported));
    }
}

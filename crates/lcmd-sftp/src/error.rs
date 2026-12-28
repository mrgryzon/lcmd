//! SFTP and connection errors as [`VfsError`]s.

use std::io;

use lcmd_core::VfsError;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::protocol::StatusCode;

use crate::login::ConnectError;

/// Whether `error` means the connection is gone (then the operation is
/// tried once more on a new connection).
pub(crate) fn is_connection_lost(error: &SftpError) -> bool {
    match error {
        SftpError::Status(status) => matches!(
            status.status_code,
            StatusCode::NoConnection | StatusCode::ConnectionLost
        ),
        SftpError::IO(_) => true,
        SftpError::UnexpectedBehavior(message) => message.contains("session closed"),
        _ => false,
    }
}

/// The error of an SFTP request about `location`.
pub(crate) fn from_sftp(location: &str, error: SftpError) -> VfsError {
    match error {
        SftpError::Status(status) => match status.status_code {
            StatusCode::NoSuchFile => VfsError::NotFound(location.to_owned()),
            StatusCode::PermissionDenied => VfsError::PermissionDenied(location.to_owned()),
            StatusCode::OpUnsupported => VfsError::Unsupported,
            StatusCode::NoConnection | StatusCode::ConnectionLost => VfsError::Io {
                location: location.to_owned(),
                source: io::Error::new(io::ErrorKind::ConnectionAborted, status.error_message),
            },
            _ => {
                let message = if status.error_message.is_empty() {
                    status.status_code.to_string()
                } else {
                    status.error_message
                };
                VfsError::Io {
                    location: location.to_owned(),
                    source: io::Error::other(message),
                }
            }
        },
        SftpError::Timeout => VfsError::Io {
            location: location.to_owned(),
            source: io::Error::new(
                io::ErrorKind::TimedOut,
                lcmd_core::i18n::gettext("the SFTP server did not answer in time"),
            ),
        },
        // What the SFTP library says when the connection ends under a
        // request ("sender dropped") means nothing to a user.
        SftpError::UnexpectedBehavior(message)
            if message.contains("sender dropped") || message.contains("session closed") =>
        {
            VfsError::Io {
                location: location.to_owned(),
                source: io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    lcmd_core::i18n::gettext("the connection to the server was lost"),
                ),
            }
        }
        other => VfsError::Io {
            location: location.to_owned(),
            source: io::Error::new(io::ErrorKind::ConnectionAborted, other.to_string()),
        },
    }
}

/// A connection that could not be made while opening `location` (not
/// interactively: the panel offers Retry, which connects with questions).
pub(crate) fn from_connect(location: &str, error: &ConnectError) -> VfsError {
    let kind = match error {
        ConnectError::Cancelled => return VfsError::Cancelled,
        ConnectError::TimedOut => io::ErrorKind::TimedOut,
        ConnectError::Unreachable { .. } => io::ErrorKind::ConnectionRefused,
        ConnectError::LoginRefused { .. } => io::ErrorKind::PermissionDenied,
        _ => io::ErrorKind::NotConnected,
    };
    let source = match error {
        // The whole message: a warning, not an I/O error at an address.
        ConnectError::HostKeyChanged { .. } | ConnectError::HostKeyRevoked { .. } => {
            io::Error::new(kind, lcmd_core::error::Refused(error.to_string()))
        }
        _ => io::Error::new(kind, error.to_string()),
    };
    VfsError::Io {
        location: location.to_owned(),
        source,
    }
}

/// An I/O error for the reader and writer.
pub(crate) fn to_io(error: VfsError) -> io::Error {
    match error {
        VfsError::Io { source, .. } => source,
        VfsError::NotFound(_) => io::ErrorKind::NotFound.into(),
        VfsError::PermissionDenied(_) => io::ErrorKind::PermissionDenied.into(),
        // Not `Interrupted`: readers retry that.
        VfsError::Cancelled => io::Error::other(VfsError::Cancelled),
        other => io::Error::other(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_connection_that_ends_under_a_request_is_named_as_lost() {
        for reason in ["sender dropped", "session closed"] {
            let error = from_sftp(
                "sftp://host/f",
                SftpError::UnexpectedBehavior(reason.into()),
            );
            let text = error.to_string();
            assert!(
                text.contains("the connection to the server was lost"),
                "{text}"
            );
            assert!(!text.contains(reason), "{text}");
        }
    }
}

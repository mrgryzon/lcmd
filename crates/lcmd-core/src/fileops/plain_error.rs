//! One plain sentence for what a failed file operation or a typed path met,
//! for the errors whose technical text is long (`GVfs`, SSH, FTP, the system).
//! The technical text is kept and shown beside it; an error lcmd does not
//! know has no sentence and keeps its own.

use std::io::{self, ErrorKind};

use crate::VfsError;
use crate::error::{Explained, Refused, Unexplained, Unmounted, is_in_use, is_lost_share};
use crate::i18n::gettext;

/// The sentence for `error`, or `None` when its own text is the message: an
/// unknown error, or one that says in a sentence of its own what happened (a
/// refusal of a plugin or a warning about a host key, which must not be
/// hidden).
#[must_use]
pub fn sentence(error: &VfsError) -> Option<String> {
    match error {
        VfsError::NotFound(_) => Some(not_found()),
        VfsError::PermissionDenied(_) => Some(no_permission()),
        VfsError::Io { source, .. } => {
            if let Some(worded) = source
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<Worded>())
            {
                return Some(worded.sentence.clone());
            }
            if source
                .get_ref()
                .is_some_and(|inner| inner.is::<Refused>() || inner.is::<Explained>())
            {
                return None;
            }
            match source.kind() {
                // Inside an I/O error: a refused login or the like.
                ErrorKind::NotFound | ErrorKind::PermissionDenied => None,
                _ => of_io(source),
            }
        }
        _ => None,
    }
}

/// A system error whose own text is technical, with the sentence that stands
/// for it. The text of the error stays the technical one.
#[derive(Debug, thiserror::Error)]
#[error("{raw}")]
pub(crate) struct Worded {
    sentence: String,
    raw: String,
}

/// The error for a refusal of the Windows shell, the `HRESULT` `code` with the
/// shell's text `raw`: the codes of its copy engine (`0x8027xxxx`) and the
/// system's own get a sentence, any other code keeps its text alone.
#[must_use]
pub fn shell_refusal(code: u32, raw: String) -> io::Error {
    let sentence = match code {
        // COPYENGINE_E_ACCESS_DENIED_SRC and _DEST, _ACCESSDENIED_READONLY,
        // and E_ACCESSDENIED.
        0x8027_0021 | 0x8027_0022 | 0x8027_003F | 0x8007_0005 => no_permission(),
        // COPYENGINE_E_REQUIRES_ELEVATION.
        0x8027_0002 => gettext("You need administrator rights to do this."),
        // COPYENGINE_E_PATH_NOT_FOUND_SRC and _DEST, and the system's
        // "file not found" and "path not found".
        0x8027_0023 | 0x8027_0024 | 0x8007_0002 | 0x8007_0003 => not_found(),
        // COPYENGINE_E_NET_DISCONNECT_SRC and _DEST.
        0x8027_0025 | 0x8027_0026 => gettext("The connection was lost."),
        // COPYENGINE_E_PATH_TOO_DEEP_SRC and _DEST.
        0x8027_001D | 0x8027_001E => gettext("The path is too long."),
        // COPYENGINE_E_DIR_NOT_EMPTY.
        0x8027_003D => gettext("The folder is not empty."),
        // COPYENGINE_E_DISK_FULL and _DISK_FULL_CLEAN, and ERROR_DISK_FULL.
        0x8027_0032 | 0x8027_0033 | 0x8007_0070 => gettext("There is not enough free space."),
        // COPYENGINE_E_INTERNET_ITEM_*, and
        // ERROR_CLOUD_FILE_PROVIDER_NOT_RUNNING.
        0x8027_0042 | 0x8027_0045 | 0x8027_0046 | 0x8007_016A => {
            gettext("The cloud storage of this file is not available.")
        }
        // COPYENGINE_E_BLOCKED_BY_EDP_* and _BY_DLP_*.
        0x8027_0048 | 0x8027_004A | 0x8027_004C | 0x8027_004E | 0x8027_004F => {
            gettext("A policy of your organization does not allow this.")
        }
        // Every other failure of the copy engine.
        0x8027_0000..=0x8027_FFFF => gettext("Windows could not do this with the Recycle Bin."),
        _ => return io::Error::other(raw),
    };
    io::Error::other(Worded { sentence, raw })
}

/// The sentence for a system error met on a path typed by the user; `None`
/// when lcmd does not know it.
#[must_use]
pub fn path_sentence(error: &io::Error) -> Option<String> {
    match error.kind() {
        ErrorKind::NotFound | ErrorKind::NotADirectory => Some(not_found()),
        ErrorKind::PermissionDenied => Some(no_permission()),
        _ => of_io(error),
    }
}

fn not_found() -> String {
    gettext("The file or folder was not found.")
}

fn no_permission() -> String {
    gettext("You do not have permission to do this.")
}

fn is_unmounted(error: &io::Error) -> bool {
    matches!(error.get_ref(), Some(inner) if inner.is::<Unmounted>())
}

/// Whether the system could not get at the device itself: it was pulled out,
/// or it is damaged. The codes are the system's own, which the error's kind
/// does not tell apart.
fn is_failed_device(error: &io::Error) -> bool {
    let codes: &[i32] = if cfg!(windows) {
        // ERROR_NOT_READY, ERROR_CRC, ERROR_NO_SUCH_DEVICE, ERROR_IO_DEVICE
        // and ERROR_DEVICE_NOT_CONNECTED.
        &[21, 23, 433, 1117, 1167]
    } else {
        // EIO, ENXIO and ENODEV.
        &[5, 6, 19]
    };
    error
        .raw_os_error()
        .is_some_and(|code| codes.contains(&code))
}

fn of_io(error: &io::Error) -> Option<String> {
    if error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<Unexplained>())
        .is_some()
    {
        return Some(gettext(
            "The server could not do this and did not say why. Its disk may be full.",
        ));
    }
    Some(match error.kind() {
        ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset | ErrorKind::BrokenPipe => {
            gettext("The connection was lost.")
        }
        // The system's "not connected" and GIO's are a mount that died; a
        // backend's own says more in its text.
        ErrorKind::NotConnected if error.raw_os_error().is_some() || is_unmounted(error) => {
            gettext("The connection was lost.")
        }
        ErrorKind::TimedOut => gettext("There was no answer in time."),
        ErrorKind::ConnectionRefused => {
            gettext("The server refused the connection or cannot be reached.")
        }
        ErrorKind::HostUnreachable | ErrorKind::NetworkUnreachable | ErrorKind::NetworkDown => {
            gettext("The server cannot be reached.")
        }
        ErrorKind::StorageFull => gettext("There is not enough free space."),
        ErrorKind::QuotaExceeded => gettext("The disk quota is used up."),
        ErrorKind::FileTooLarge => gettext("The file is too large for this file system."),
        ErrorKind::ReadOnlyFilesystem => gettext("This location is read-only."),
        _ if is_in_use(error) => gettext("Another program is using this file or folder."),
        _ if is_lost_share(error) => gettext("The connection was lost."),
        _ if is_failed_device(error) => gettext(
            "The device could not be read or written. It may have been removed or be damaged.",
        ),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn io_error(kind: ErrorKind, text: &str) -> VfsError {
        VfsError::Io {
            location: "sftp://host/a".into(),
            source: io::Error::new(kind, text.to_owned()),
        }
    }

    #[test]
    fn the_common_failures_get_a_sentence() {
        for (kind, expected) in [
            (ErrorKind::ConnectionAborted, "The connection was lost."),
            (ErrorKind::ConnectionReset, "The connection was lost."),
            (ErrorKind::BrokenPipe, "The connection was lost."),
            (ErrorKind::TimedOut, "There was no answer in time."),
            (
                ErrorKind::ConnectionRefused,
                "The server refused the connection or cannot be reached.",
            ),
            (ErrorKind::HostUnreachable, "The server cannot be reached."),
            (ErrorKind::StorageFull, "There is not enough free space."),
            (ErrorKind::QuotaExceeded, "The disk quota is used up."),
            (ErrorKind::ReadOnlyFilesystem, "This location is read-only."),
        ] {
            assert_eq!(
                sentence(&io_error(kind, "g-io-error-quark: long")).as_deref(),
                Some(expected),
                "{kind:?}"
            );
        }
        assert_eq!(
            sentence(&VfsError::PermissionDenied("/a".into())).as_deref(),
            Some("You do not have permission to do this.")
        );
        assert_eq!(
            sentence(&VfsError::NotFound("/a".into())).as_deref(),
            Some("The file or folder was not found.")
        );
    }

    #[test]
    fn a_device_that_was_pulled_out_or_is_damaged_gets_a_sentence() {
        // Linux: EIO, ENXIO, ENODEV. Windows: not ready, a CRC error, no such
        // device, an I/O device error, not connected.
        let codes: &[i32] = if cfg!(windows) {
            &[21, 23, 433, 1117, 1167]
        } else {
            &[5, 6, 19]
        };
        for &code in codes {
            let error = VfsError::from_io(&"/a", io::Error::from_raw_os_error(code));
            assert_eq!(
                sentence(&error).as_deref(),
                Some(
                    "The device could not be read or written. It may have been removed or be damaged."
                ),
                "{code}"
            );
            // The system's text stays, for Details.
            assert!(error.to_string().contains("os error"), "{error}");
        }
        assert_eq!(sentence(&io_error(ErrorKind::Other, "os error 5")), None);
    }

    #[test]
    fn a_share_that_went_away_on_windows_is_a_lost_connection() {
        for code in [59, 64] {
            let error = VfsError::Io {
                location: r"\\host\share\a".into(),
                source: io::Error::from_raw_os_error(code),
            };
            assert_eq!(error.is_connection_error(), cfg!(windows), "{code}");
            assert_eq!(
                sentence(&error).as_deref() == Some("The connection was lost."),
                cfg!(windows),
                "{code}"
            );
        }
    }

    #[test]
    fn a_file_another_program_has_open_on_windows_is_not_a_missing_permission() {
        for code in [32, 33] {
            let error = VfsError::from_io(&r"C:\a.txt", io::Error::from_raw_os_error(code));
            let text = error.to_string();
            assert_eq!(
                sentence(&error).as_deref()
                    == Some("Another program is using this file or folder."),
                cfg!(windows),
                "{code}"
            );
            assert_eq!(
                text == r"“C:\a.txt” is in use by another program.",
                cfg!(windows),
                "{text}"
            );
            let source = io::Error::from_raw_os_error(code);
            assert!(crate::error::is_in_use_for(&source, true));
            assert!(!crate::error::is_in_use_for(&source, false));
        }
        let denied = io::Error::from_raw_os_error(5);
        assert!(!crate::error::is_in_use_for(&denied, true));
    }

    #[test]
    fn a_refusal_of_the_windows_shell_gets_a_sentence_and_keeps_its_text() {
        let raw = "windows error: a: access denied to the source (0x80270021)";
        for (code, expected) in [
            (0x8027_0021, "You do not have permission to do this."),
            (0x8007_0005, "You do not have permission to do this."),
            (0x8027_0023, "The file or folder was not found."),
            (
                0x8027_0045,
                "The cloud storage of this file is not available.",
            ),
            (
                0x8027_0035,
                "Windows could not do this with the Recycle Bin.",
            ),
        ] {
            let error = VfsError::from_io(&"a", shell_refusal(code, raw.to_owned()));
            assert_eq!(sentence(&error).as_deref(), Some(expected), "{code:#x}");
            assert!(error.to_string().ends_with(raw), "{error}");
        }
        let unknown = VfsError::from_io(&"a", shell_refusal(0x8000_4005, raw.to_owned()));
        assert_eq!(sentence(&unknown), None);
        assert!(unknown.to_string().ends_with(raw));
    }

    #[test]
    fn unknown_errors_and_complete_sentences_keep_their_text() {
        assert_eq!(sentence(&io_error(ErrorKind::Other, "odd")), None);
        assert_eq!(sentence(&io_error(ErrorKind::InvalidData, "odd")), None);
        // A backend's own "not connected" says why (certificate, login).
        assert_eq!(sentence(&io_error(ErrorKind::NotConnected, "why")), None);
        // A refused login, not a file without permission.
        assert_eq!(
            sentence(&io_error(ErrorKind::PermissionDenied, "login refused")),
            None
        );
        let warning = VfsError::Io {
            location: "sftp://host".into(),
            source: io::Error::new(
                ErrorKind::ConnectionRefused,
                Refused("The host key changed".into()),
            ),
        };
        assert_eq!(sentence(&warning), None);
        assert_eq!(sentence(&VfsError::Unsupported), None);
    }
}

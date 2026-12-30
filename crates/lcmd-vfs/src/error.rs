use std::io;

use crate::i18n::{Fill, gettext};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum VfsError {
    #[error("{}", crate::i18n::gettext("location not found: {path}").fill(&[("path", .0)]))]
    NotFound(String),
    #[error("{}", crate::i18n::gettext("permission denied: {path}").fill(&[("path", .0)]))]
    PermissionDenied(String),
    #[error("{}", crate::i18n::gettext("operation cancelled"))]
    Cancelled,
    #[error("{}", crate::i18n::gettext("unsupported VFS operation"))]
    Unsupported,
    #[error("{}", crate::i18n::gettext("invalid archive at {location}: {reason}").fill(&[("location", .location), ("reason", .reason)]))]
    InvalidArchive {
        location: String,
        reason: String,
        /// Why a volume or an image cannot be browsed, in detail, when it is
        /// that ([`VfsError::diagnosis`]).
        diagnosis: Option<std::sync::Arc<crate::diagnosis::VolumeDiagnosis>>,
    },
    /// An unpack needs more space than the volume of its destination has
    /// free (`needed` and `available` in bytes).
    // Translators: {destination} is a folder; {needed} and {free} are sizes such as "7.2 GiB".
    #[error("{}", crate::i18n::gettext("Not enough free space on {destination}: {needed} needed, {free} free").fill(&[("destination", .location), ("needed", &crate::units::format_size(*.needed)), ("free", &crate::units::format_size(*.available))]))]
    NoSpace {
        location: String,
        needed: u64,
        available: u64,
    },
    /// An archive tool (7-Zip) that the format needs is not installed; the message is the
    /// complete user-facing sentence (not an "invalid archive" error: the archive is fine).
    #[error("{0}")]
    ToolMissing(String),
    #[error("{}", crate::i18n::gettext("archive index invariant failed: {reason}").fill(&[("reason", &crate::i18n::gettext(.0))]))]
    ArchiveIndexInvariant(&'static str),
    /// The operation policy refused the operation ((`lcmd_core::policy`)); the message is
    /// the denial's user-facing reason.
    #[error("{0}")]
    Denied(crate::denial::Denial),
    #[error("lock poisoned: {0}")]
    LockPoisoned(&'static str),
    /// An encrypted archive needs a password, or the one it was given is wrong
    /// ([`PasswordError`]).
    #[error(transparent)]
    Password(PasswordError),
    /// A folder to delete holds read-only folders of the user
    /// ((`ReadOnlyFolders::Ask` of `lcmd_core`)); nothing was removed.
    #[error(transparent)]
    ReadOnlyFolders(ReadOnlyFoldersError),
    /// Something is mounted at this folder, which is the folder to delete or is in
    /// it: deleting never enters it.
    // Translators: a folder cannot be deleted, as a disk or another folder is mounted at {folder}, inside it or in its place.
    #[error("{}", crate::i18n::gettext("Something is mounted at “{folder}”. Unmount it first, so that nothing on it is deleted.").fill(&[("folder", &.0.display())]))]
    Mounted(std::path::PathBuf),
    /// The elevation helper cannot do the operation: it stopped, authentication
    /// failed, or it refused the request (`lcmd_core::elevate::helper`).
    #[error(transparent)]
    Helper(HelperError),
    #[error("{}", io_text(.location, .source))]
    Io {
        location: String,
        #[source]
        source: io::Error,
    },
}

/// Windows reports a share that went away with numbers that have no kind:
/// an unexpected network error, and a network name that is gone.
#[must_use]
pub fn is_lost_share(error: &io::Error) -> bool {
    cfg!(windows) && matches!(error.raw_os_error(), Some(59 | 64))
}

/// Whether Windows refused because another program has the file open or has
/// locked a part of it.
#[must_use]
pub fn is_in_use(error: &io::Error) -> bool {
    is_in_use_for(error, cfg!(windows))
}

/// [`is_in_use`] on Windows or elsewhere, where the numbers mean other things.
#[must_use]
pub fn is_in_use_for(error: &io::Error, windows: bool) -> bool {
    const SHARING_VIOLATION: i32 = 32;
    const LOCK_VIOLATION: i32 = 33;
    windows
        && matches!(
            error.raw_os_error(),
            Some(SHARING_VIOLATION | LOCK_VIOLATION)
        )
}

impl VfsError {
    /// Whether this says that there is no connection, so that nothing was
    /// even asked of the server.
    #[must_use]
    pub fn is_not_connected(&self) -> bool {
        use io::ErrorKind as Kind;
        let Self::Io { source, .. } = self else {
            return false;
        };
        // EHOSTDOWN of a mounted share has no kind of its own.
        (cfg!(target_os = "linux") && source.raw_os_error() == Some(112))
            || matches!(
                source.kind(),
                Kind::NotConnected
                    | Kind::ConnectionRefused
                    | Kind::HostUnreachable
                    | Kind::NetworkUnreachable
                    | Kind::NetworkDown
            )
    }

    /// Whether this is about the connection to a server, not about one file.
    #[must_use]
    pub fn is_connection_error(&self) -> bool {
        use io::ErrorKind as Kind;
        self.is_not_connected()
            || matches!(self, Self::Io { source, .. } if is_lost_share(source))
            || matches!(self, Self::Io { source, .. } if matches!(
                source.kind(),
                Kind::ConnectionReset
                    | Kind::ConnectionAborted
                    | Kind::BrokenPipe
                    | Kind::TimedOut
            ))
    }
}

fn io_text(location: &str, source: &io::Error) -> String {
    if source
        .get_ref()
        .is_some_and(<dyn std::error::Error + Send + Sync>::is::<Refused>)
    {
        return source.to_string();
    }
    if is_in_use(source) {
        // Translators: another program has the file {path} open, so it cannot be changed.
        return gettext("“{path}” is in use by another program.").fill(&[("path", &location)]);
    }
    gettext("I/O error at {location}: {error}").fill(&[("location", &location), ("error", &source)])
}

/// What a plugin says when it will not do something: the whole message of the
/// I/O error that carries it, without the location.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error("{0}")]
pub struct Refused(pub String);

/// The technical text of an I/O error of the kind "not connected" that means
/// only that the mount of a server is gone.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error("{0}")]
pub struct Unmounted(pub String);

/// A server that was never connected, because someone has to sign in first.
/// Unlike [`Unmounted`] no connection was lost: the text says what happened.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error("{0}")]
pub struct NotSignedIn(pub String);

/// The technical text of a failure for which a server, or the program that
/// talks to it, gives no reason.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error("{0}")]
pub struct Unexplained(pub String);

/// An encrypted archive needs a password (`wrong` is false), or the password it was
/// given is wrong. `archive` is the archive the password belongs to: a local archive
/// file, or a member of another archive for an archive inside an archive. The
/// message never contains a password.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub struct PasswordError {
    pub archive: crate::Location,
    pub wrong: bool,
}

impl PasswordError {
    /// What to say of a refused password of `archive`: the formats of archive
    /// files cannot tell it from damage to the archive, so the message names
    /// both. An encrypted volume or folder checks its key.
    #[must_use]
    pub fn refused(archive: &crate::Location) -> String {
        use crate::i18n::gettext;
        if may_be_damage(archive) {
            // Translators: an archive did not open with the password typed.
            gettext("Wrong password, or the archive is damaged")
        } else {
            gettext("Wrong password")
        }
    }
}

/// Whether the name of `archive` is that of a 7z, RAR or ZIP archive (or one
/// in several parts, or one behind a program).
fn may_be_damage(archive: &crate::Location) -> bool {
    let Some(name) = crate::location::location_name(archive) else {
        return false;
    };
    let name = name.to_string_lossy().to_ascii_lowercase();
    // The number of a part: "x.7z.001", "x.zip.002".
    let name = name
        .rsplit_once('.')
        .filter(|(_, part)| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
        .map_or(name.as_str(), |(stem, _)| stem);
    let Some((_, suffix)) = name.rsplit_once('.') else {
        return false;
    };
    matches!(
        suffix,
        "7z" | "rar" | "zip" | "zipx" | "jar" | "cbz" | "cbr" | "cb7" | "exe"
    ) || (suffix.len() == 3
        && suffix.starts_with('r')
        && suffix[1..].bytes().all(|b| b.is_ascii_digit()))
}

impl std::fmt::Display for PasswordError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use crate::i18n::{Fill, gettext};
        let archive = self.archive.to_string();
        let text = if self.wrong && may_be_damage(&self.archive) {
            // Translators: an encrypted archive did not open with the password; {archive} is its path.
            gettext("Wrong password for {archive}, or it is damaged")
        } else if self.wrong {
            // Translators: an encrypted archive refused the password; {archive} is its path.
            gettext("Wrong password for {archive}")
        } else {
            // Translators: an encrypted archive needs a password; {archive} is its path.
            gettext("{archive} needs a password")
        };
        formatter.write_str(&text.fill(&[("archive", &archive)]))
    }
}

/// A file encrypted with Windows' Encrypting File System (EFS, on an NTFS
/// volume of a disk image) needs the certificate (with its private key) of
/// a user it is encrypted for, and no certificate the user gave in this
/// session fits. `users` are the users the file names (empty when it names
/// none). Carried through readers inside an I/O error
/// ([`CertificateNeeded::into_io`], [`CertificateNeeded::of_io`]).
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub struct CertificateNeeded {
    pub users: Vec<String>,
}

impl std::fmt::Display for CertificateNeeded {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use crate::i18n::{Fill, gettext};
        let text = if self.users.is_empty() {
            gettext(
                "This file is encrypted (EFS); the certificate it is encrypted for, with its private key, is needed to read it",
            )
        } else {
            // Translators: {users} names the Windows users a file encrypted
            // with EFS is encrypted for, separated by commas.
            gettext(
                "This file is encrypted (EFS) for {users}; a certificate of theirs, with its private key, is needed to read it",
            )
            .fill(&[("users", &self.users.join(", "))])
        };
        formatter.write_str(&text)
    }
}

impl CertificateNeeded {
    /// The certificate error `error` carries, if any.
    pub fn of_io(error: &io::Error) -> Option<&Self> {
        error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<Self>())
    }

    /// The error as an I/O error (for readers), recognisable with
    /// [`CertificateNeeded::of_io`] and [`VfsError::certificate`].
    pub fn into_io(self) -> io::Error {
        io::Error::other(self)
    }
}

/// The folder `location` holds read-only folders of the user (`folder` is the
/// first one found, maybe `location` itself), which deleting it would have to make
/// writable first.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub struct ReadOnlyFoldersError {
    pub location: crate::Location,
    pub folder: std::path::PathBuf,
}

impl ReadOnlyFoldersError {
    /// The name of the folder to delete, for messages.
    #[must_use]
    pub fn name(&self) -> String {
        crate::location::location_name(&self.location).map_or_else(
            || self.location.to_string(),
            |name| name.to_string_lossy().into_owned(),
        )
    }
}

impl std::fmt::Display for ReadOnlyFoldersError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use crate::i18n::{Fill, gettext};
        // Translators: a folder to delete holds folders without write permission; {name} is its name.
        let text = gettext("“{name}” contains read-only folders");
        formatter.write_str(&text.fill(&[("name", &self.name())]))
    }
}

impl PasswordError {
    pub fn required(archive: &crate::Location) -> Self {
        Self {
            archive: archive.clone(),
            wrong: false,
        }
    }

    pub fn wrong(archive: &crate::Location) -> Self {
        Self {
            archive: archive.clone(),
            wrong: true,
        }
    }

    /// The password error `error` carries, if any (see [`PasswordError::into_io`]).
    pub fn of_io(error: &io::Error) -> Option<&Self> {
        error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<Self>())
    }

    /// The error as an I/O error (for readers), recognisable with
    /// [`PasswordError::of_io`] and turned back into [`VfsError::Password`] by
    /// [`VfsError::from_io`].
    pub fn into_io(self) -> io::Error {
        io::Error::other(self)
    }
}

/// The sentence a backend gave for an error whose kind lcmd acts on (not
/// found, permission denied, not supported), inside an I/O error of that kind.
/// [`VfsError::from_io`] keeps such an error as it is.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error("{sentence}")]
pub struct Explained {
    pub sentence: String,
    /// The setting of the connection that is at fault, when the backend says so.
    pub field: Option<String>,
}

impl Explained {
    /// The I/O error of `kind` that says `sentence`.
    pub fn into_io(sentence: impl Into<String>, kind: io::ErrorKind) -> io::Error {
        Self::at_field(sentence, kind, None)
    }

    /// [`Self::into_io`] with [`Self::field`].
    pub fn at_field(
        sentence: impl Into<String>,
        kind: io::ErrorKind,
        field: Option<String>,
    ) -> io::Error {
        let sentence = sentence.into();
        io::Error::new(kind, Self { sentence, field })
    }
}

impl VfsError {
    /// Whether there is nothing at the location (also an I/O error of that kind).
    #[must_use]
    pub fn is_not_found(&self) -> bool {
        match self {
            Self::NotFound(_) => true,
            Self::Io { source, .. } => source.kind() == io::ErrorKind::NotFound,
            _ => false,
        }
    }

    /// Whether the backend cannot do this (also an I/O error of that kind).
    #[must_use]
    pub fn is_unsupported(&self) -> bool {
        match self {
            Self::Unsupported => true,
            Self::Io { source, .. } => source.kind() == io::ErrorKind::Unsupported,
            _ => false,
        }
    }

    /// Whether the location could not be read or changed for lack of
    /// permission (also an I/O error of that kind).
    #[must_use]
    pub fn is_permission_denied(&self) -> bool {
        match self {
            Self::PermissionDenied(_) => true,
            Self::Io { source, .. } => source.kind() == io::ErrorKind::PermissionDenied,
            _ => false,
        }
    }

    /// Whether it is only that the server of the location is not connected:
    /// its mount is gone, was never made, or waits for a sign-in.
    #[must_use]
    pub fn is_unconnected(&self) -> bool {
        matches!(self, Self::Io { source, .. }
            if source.get_ref().is_some_and(|inner| inner.is::<Unmounted>() || inner.is::<NotSignedIn>()))
    }

    /// The detailed diagnosis of a volume or disk image that cannot be browsed
    /// this error carries, if any.
    #[must_use]
    pub fn diagnosis(&self) -> Option<&std::sync::Arc<crate::diagnosis::VolumeDiagnosis>> {
        match self {
            Self::InvalidArchive { diagnosis, .. } => diagnosis.as_ref(),
            _ => None,
        }
    }

    /// The password error this error is or carries (also inside an I/O error).
    #[must_use]
    pub fn password(&self) -> Option<&PasswordError> {
        match self {
            Self::Password(error) => Some(error),
            Self::Io { source, .. } => PasswordError::of_io(source),
            _ => None,
        }
    }

    /// The certificate error this error carries (inside an I/O error), if
    /// any: an EFS file that needs a certificate.
    #[must_use]
    pub fn certificate(&self) -> Option<&CertificateNeeded> {
        match self {
            Self::Io { source, .. } => CertificateNeeded::of_io(source),
            _ => None,
        }
    }

    /// The error of creating something that exists already.
    pub fn already_exists(location: &impl ToString) -> Self {
        Self::Io {
            location: location.to_string(),
            source: io::ErrorKind::AlreadyExists.into(),
        }
    }

    /// Whether the error says the name is taken ([`VfsError::already_exists`]).
    #[must_use]
    pub fn is_already_exists(&self) -> bool {
        matches!(self, Self::Io { source, .. } if source.kind() == io::ErrorKind::AlreadyExists)
    }

    pub fn from_io(location: &impl ToString, error: io::Error) -> Self {
        if let Some(password) = PasswordError::of_io(&error) {
            return Self::Password(password.clone());
        }
        let explained = error
            .get_ref()
            .is_some_and(<dyn std::error::Error + Send + Sync>::is::<Explained>);
        if explained || CertificateNeeded::of_io(&error).is_some() {
            return Self::Io {
                location: location.to_string(),
                source: error,
            };
        }
        match error.kind() {
            io::ErrorKind::NotFound => Self::NotFound(location.to_string()),
            io::ErrorKind::PermissionDenied => Self::PermissionDenied(location.to_string()),
            _ => Self::Io {
                location: location.to_string(),
                source: error,
            },
        }
    }
}

/// Why the helper cannot do what was asked, beyond the file operation's own
/// errors.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum HelperError {
    /// The helper is not running any more (it exited or was killed).
    #[error("{}", gettext("The administrator helper has stopped"))]
    Exited,
    /// The user dismissed the authentication dialog.
    #[error("{}", gettext("Authentication was cancelled"))]
    AuthenticationCancelled,
    /// Authentication failed or the user may not act as administrator.
    #[error("{}", gettext("You are not authorized to act as administrator"))]
    NotAuthorized,
    /// The helper program could not be started.
    // Translators: {error} is the system's reason, such as "No such file or directory".
    #[error("{}", gettext("The administrator helper could not be started: {error}").fill(&[("error", .0)]))]
    Start(String),
    /// The helper speaks another protocol version (from another build of lcmd).
    #[error(
        "{}",
        gettext("The administrator helper is from another version of lcmd")
    )]
    Version { helper: u32, expected: u32 },
    /// The helper sent something that is not a valid response.
    // Translators: {reason} is a technical detail.
    #[error("{}", gettext("The administrator helper sent an invalid response: {reason}").fill(&[("reason", .0)]))]
    Protocol(String),
    /// The helper refused a request as invalid; nothing was done.
    // Translators: {reason} is a technical detail, such as "the path is not absolute".
    #[error("{}", gettext("The administrator helper refused the request: {reason}").fill(&[("reason", .0)]))]
    Refused(String),
    /// The helper would have listed, read, written or changed something through
    /// this link, which another user may have put there and which leads to what
    /// is not that user's; nothing was done.
    // Translators: {link} is the path of a symbolic link. Shown when a folder is opened or files are copied or changed through it in administrator mode.
    #[error("{}", gettext("“{link}” is a symbolic link that another user controls, and it leads to something that is not that user's. It is not followed in administrator mode; go to where it leads instead.").fill(&[("link", .0)]))]
    ForeignLink(String),
    /// This name of a file may have been made by another user who has no right to
    /// the file (Linux allows that only without `fs.protected_hardlinks`);
    /// nothing was done.
    // Translators: {file} is the path of a file with several names (hard links). Shown when it would be read or changed in administrator mode.
    #[error("{}", gettext("“{file}” may be a hard link that another user made to a file that is not theirs. It is not read or changed in administrator mode; use the file's other name instead.").fill(&[("file", .0)]))]
    ForeignHardLink(String),
    /// The helper has too many requests or open files at once.
    #[error("{}", gettext("The administrator helper is busy; try again"))]
    Busy,
}

#[cfg(test)]
mod password_tests {
    use super::PasswordError;
    use crate::Location;

    #[test]
    fn a_refused_password_of_an_archive_file_may_mean_damage() {
        let text = |name: &str| PasswordError::refused(&Location::local(format!("/x/{name}")));
        for name in [
            "a.7z",
            "a.RAR",
            "a.r01",
            "a.zip.001",
            "a.7z.012",
            "setup.exe",
            "a.cbz",
        ] {
            assert_eq!(
                text(name),
                "Wrong password, or the archive is damaged",
                "{name}"
            );
        }
        for name in ["disk.qcow2", "disk.vdi", "volume.img", "7z"] {
            assert_eq!(text(name), "Wrong password", "{name}");
        }
    }
}

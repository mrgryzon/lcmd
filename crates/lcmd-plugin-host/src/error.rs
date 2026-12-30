//! What can go wrong with a plugin, as sentences for the user that name it.

use std::fmt;
use std::io;

use lcmd_plugin_protocol::{ErrorCode, ErrorReply, ManifestError};
use lcmd_vfs::VfsError;
use lcmd_vfs::error::Explained;
use lcmd_vfs::i18n::{Fill, gettext};

use crate::text;

/// A failed request, or a plugin that cannot be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginError {
    /// The name of the plugin, or its id when the name is not known.
    pub plugin: String,
    pub problem: Problem,
    /// The last lines the plugin wrote to standard error, for a details view;
    /// only when its process failed.
    pub output: String,
}

/// What went wrong.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// No plugin has this id.
    Unknown,
    /// The user has not turned it on.
    TurnedOff,
    /// Its manifest is broken (or its program missing or outside its folder).
    Manifest(String),
    /// It has no program for this system.
    OtherSystem,
    /// This interpreter is not installed.
    NoInterpreter(&'static str),
    /// The system could not start it.
    Start(String),
    /// Its answer to the handshake does not fit.
    Handshake(String),
    /// It broke the protocol and was ended.
    Protocol(String),
    /// Its process ended while it was needed, with this exit code.
    Ended(Option<i32>),
    /// It was silent for too long.
    TimedOut,
    /// It had to be ended because another request did not react to cancelling.
    Killed,
    /// It failed too often in a row (the last time like this); it is started
    /// again after [`crate::PluginHost::retry`].
    GaveUp(Box<Problem>),
    /// The request was cancelled.
    Cancelled,
    /// lcmd stopped the plugin.
    Stopped,
    /// The request is longer than the protocol allows.
    TooLong,
    /// The plugin answered with an error (its message already made safe to show).
    Reply(ErrorReply),
}

impl From<ManifestError> for Problem {
    fn from(error: ManifestError) -> Self {
        // The parser quotes the file.
        Self::Manifest(text::clean(&error.to_string()))
    }
}

impl PluginError {
    pub(crate) fn new(plugin: &str, problem: Problem) -> Self {
        Self {
            plugin: plugin.to_owned(),
            problem,
            output: String::new(),
        }
    }

    /// The answer of the plugin named `plugin` as an error; its message is made
    /// safe to show.
    pub fn reply(plugin: &str, reply: &ErrorReply) -> Self {
        let problem = if reply.code == ErrorCode::Cancelled {
            Problem::Cancelled
        } else {
            let mut safe = ErrorReply::new(reply.code, text::clean(&reply.message));
            safe.field = reply.field.as_deref().map(text::clean);
            Problem::Reply(safe)
        };
        Self::new(plugin, problem)
    }

    /// Whether the request was cancelled (not a failure to report).
    pub fn is_cancelled(&self) -> bool {
        self.problem == Problem::Cancelled
    }

    /// The code the plugin answered with, if it answered.
    pub fn code(&self) -> Option<ErrorCode> {
        match &self.problem {
            Problem::Reply(reply) => Some(reply.code),
            _ => None,
        }
    }

    /// The field of a connection form the plugin named as being at fault.
    pub fn field(&self) -> Option<&str> {
        match &self.problem {
            Problem::Reply(reply) => reply.field.as_deref(),
            _ => None,
        }
    }

    /// The error of a file operation on `location`. The password codes stay an
    /// I/O error that carries this one: only the caller knows whose password it
    /// is.
    ///
    /// Errors of a kind lcmd acts on keep the plugin's sentence, if it gave
    /// one, as an I/O error of that kind ([`Explained`]).
    pub fn into_vfs(self, location: &impl ToString) -> VfsError {
        let kind = match &self.problem {
            Problem::Cancelled => return VfsError::Cancelled,
            Problem::TimedOut => io::ErrorKind::TimedOut,
            Problem::Reply(reply) => match reply.code {
                ErrorCode::NotFound if reply.message.is_empty() => {
                    return VfsError::NotFound(location.to_string());
                }
                ErrorCode::PermissionDenied if reply.message.is_empty() => {
                    return VfsError::PermissionDenied(location.to_string());
                }
                ErrorCode::AlreadyExists if reply.message.is_empty() => {
                    return VfsError::already_exists(location);
                }
                ErrorCode::NotFound => return self.explained(location, io::ErrorKind::NotFound),
                ErrorCode::PermissionDenied => {
                    return self.explained(location, io::ErrorKind::PermissionDenied);
                }
                ErrorCode::AlreadyExists => {
                    return self.explained(location, io::ErrorKind::AlreadyExists);
                }
                ErrorCode::Unsupported if reply.message.is_empty() => return VfsError::Unsupported,
                ErrorCode::Unsupported => {
                    return self.explained(location, io::ErrorKind::Unsupported);
                }
                ErrorCode::InvalidData => io::ErrorKind::InvalidData,
                ErrorCode::NoSpace => io::ErrorKind::StorageFull,
                _ => io::ErrorKind::Other,
            },
            _ => io::ErrorKind::Other,
        };
        VfsError::Io {
            location: location.to_string(),
            source: io::Error::new(kind, self),
        }
    }
}

impl PluginError {
    fn explained(&self, location: &impl ToString, kind: io::ErrorKind) -> VfsError {
        VfsError::Io {
            location: location.to_string(),
            source: Explained::at_field(self.to_string(), kind, self.field().map(str::to_owned)),
        }
    }
}

impl fmt::Display for PluginError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let plugin = self.plugin.as_str();
        let named = |message: String| message.fill(&[("plugin", &plugin)]);
        let with_reason = |message: String, reason: &str| {
            message.fill(&[("plugin", &plugin), ("reason", &reason)])
        };
        let text = match &self.problem {
            // Translators: {plugin} is the identifier of a plugin, in all these messages its name.
            Problem::Unknown => named(gettext("The plugin “{plugin}” is not installed")),
            Problem::TurnedOff => named(gettext("The plugin “{plugin}” is turned off")),
            Problem::Manifest(reason) => {
                // Translators: {reason} is a technical reason, in English.
                with_reason(
                    gettext("The plugin “{plugin}” cannot be used: {reason}"),
                    reason,
                )
            }
            Problem::OtherSystem => named(gettext(
                "The plugin “{plugin}” does not support this system",
            )),
            Problem::NoInterpreter(program) => {
                // Translators: {program} is a program such as python3.
                gettext("The plugin “{plugin}” needs {program}, which was not found")
                    .fill(&[("plugin", &plugin), ("program", program)])
            }
            Problem::Start(reason) => {
                // Translators: {reason} comes from the system.
                with_reason(
                    gettext("The plugin “{plugin}” could not be started: {reason}"),
                    reason,
                )
            }
            Problem::Handshake(reason) => with_reason(
                // Translators: the manifest describes the plugin; {reason} is technical, in English.
                gettext("The plugin “{plugin}” does not match its manifest: {reason}"),
                reason,
            ),
            Problem::Protocol(reason) => with_reason(
                // Translators: {reason} is technical, in English.
                gettext("The plugin “{plugin}” sent something lcmd does not understand: {reason}"),
                reason,
            ),
            Problem::Ended(Some(code)) => {
                // Translators: {code} is the exit code of the program.
                gettext("The plugin “{plugin}” ended unexpectedly (exit code {code})")
                    .fill(&[("plugin", &plugin), ("code", code)])
            }
            Problem::Ended(None) => named(gettext("The plugin “{plugin}” ended unexpectedly")),
            Problem::TimedOut => named(gettext("The plugin “{plugin}” did not answer in time")),
            Problem::Killed => named(gettext(
                "The plugin “{plugin}” was ended because it did not react to cancelling",
            )),
            Problem::GaveUp(last) => {
                let last = Self::new(plugin, (**last).clone()).to_string();
                // Translators: {error} is a whole sentence, the last error of the plugin.
                gettext(
                    "The plugin “{plugin}” failed several times and is not started again. {error}",
                )
                .fill(&[("plugin", &plugin), ("error", &last)])
            }
            Problem::Cancelled => gettext("operation cancelled"),
            Problem::Stopped => named(gettext("The plugin “{plugin}” was stopped")),
            Problem::TooLong => named(gettext("The request to the plugin “{plugin}” is too long")),
            Problem::Reply(reply) if reply.message.is_empty() => {
                // Translators: {code} is an error code of the plugin protocol, such as not_found.
                gettext("The plugin “{plugin}” reported an error: {code}")
                    .fill(&[("plugin", &plugin), ("code", &reply.code.as_str())])
            }
            // Translators: {reason} is a sentence from the plugin.
            Problem::Reply(reply) => {
                with_reason(gettext("Plugin “{plugin}”: {reason}"), &reply.message)
            }
        };
        formatter.write_str(&text)
    }
}

impl std::error::Error for PluginError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_message_names_the_plugin() {
        for problem in [
            Problem::Unknown,
            Problem::TurnedOff,
            Problem::Manifest("r".into()),
            Problem::OtherSystem,
            Problem::NoInterpreter("python3"),
            Problem::Start("r".into()),
            Problem::Handshake("r".into()),
            Problem::Protocol("r".into()),
            Problem::Ended(Some(3)),
            Problem::Ended(None),
            Problem::TimedOut,
            Problem::Killed,
            Problem::GaveUp(Box::new(Problem::TimedOut)),
            Problem::Stopped,
            Problem::TooLong,
            Problem::Reply(ErrorReply::new(ErrorCode::Io, "")),
            Problem::Reply(ErrorReply::new(ErrorCode::Io, "broken")),
        ] {
            let text = PluginError::new("Notes", problem.clone()).to_string();
            assert!(text.contains("“Notes”"), "{problem:?}: {text}");
            assert!(!text.contains('{'), "{text}");
        }
    }

    #[test]
    fn replies_become_file_errors() {
        let error = |code| PluginError::reply("Notes", &ErrorReply::new(code, "a\u{1b}[1mb"));
        // The kind stays, and the sentence with it, also through an I/O error.
        for (code, kind) in [
            (ErrorCode::NotFound, io::ErrorKind::NotFound),
            (ErrorCode::PermissionDenied, io::ErrorKind::PermissionDenied),
            (ErrorCode::AlreadyExists, io::ErrorKind::AlreadyExists),
            (ErrorCode::Unsupported, io::ErrorKind::Unsupported),
        ] {
            let VfsError::Io { source, .. } = error(code).into_vfs(&"/x") else {
                panic!("not an I/O error");
            };
            assert_eq!(source.kind(), kind);
            let VfsError::Io { source, .. } = VfsError::from_io(&"/y", source) else {
                panic!("the sentence is lost");
            };
            assert_eq!(source.to_string(), "Plugin “Notes”: ab");
        }
        let silent = PluginError::reply("Notes", &ErrorReply::new(ErrorCode::NotFound, ""));
        assert!(matches!(
            silent.into_vfs(&"/x"),
            VfsError::NotFound(path) if path == "/x"
        ));
        assert!(matches!(
            error(ErrorCode::Cancelled).into_vfs(&"/x"),
            VfsError::Cancelled
        ));
        assert!(error(ErrorCode::NotFound).into_vfs(&"/x").is_not_found());
        assert!(
            error(ErrorCode::AlreadyExists)
                .into_vfs(&"/x")
                .is_already_exists()
        );
        let VfsError::Io { source, .. } = error(ErrorCode::InvalidData).into_vfs(&"/x") else {
            panic!("not an I/O error");
        };
        assert_eq!(source.kind(), io::ErrorKind::InvalidData);
        assert_eq!(source.to_string(), "Plugin “Notes”: ab");
    }
}

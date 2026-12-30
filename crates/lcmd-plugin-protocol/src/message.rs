//! The JSON messages, and the parameters and results of the methods.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

/// A message about the request whose id is in the frame header.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    /// Opens a request.
    Request {
        method: String,
        #[serde(default)]
        params: Value,
        /// In requests of a plugin: the request of lcmd it needs this for.
        #[serde(default, rename = "for", skip_serializing_if = "Option::is_none")]
        parent: Option<u32>,
    },
    /// A part of the answer.
    Partial { result: Value },
    /// The answer.
    Result {
        #[serde(default)]
        result: Value,
    },
    /// The request failed.
    Error(ErrorReply),
    /// How far the work is.
    Progress(Progress),
    /// The answer is no longer needed.
    Cancel {},
    /// The reader of a data stream allows this many bytes more.
    Credit { bytes: u32 },
}

impl Message {
    /// Parses the payload of a message frame.
    pub fn from_bytes(payload: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(payload)
    }

    /// The payload of a message frame (its length is not checked).
    pub fn to_bytes(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(self)
    }
}

/// Why a request failed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorReply {
    pub code: ErrorCode,
    #[serde(default)]
    pub message: String,
    /// The `key` of the field of a connection form that is at fault.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
}

impl ErrorReply {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            field: None,
        }
    }

    /// The answer to a cancelled request.
    pub fn cancelled() -> Self {
        Self::new(ErrorCode::Cancelled, "cancelled")
    }
}

impl fmt::Display for ErrorReply {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} ({})", self.message, self.code.as_str())
    }
}

impl std::error::Error for ErrorReply {}

/// So that plugins can pass on what a reader of a [`Source`] fails with: an
/// [`ErrorReply`] inside is taken out again.
impl From<std::io::Error> for ErrorReply {
    fn from(error: std::io::Error) -> Self {
        use std::io::ErrorKind;
        if let Some(reply) = error.get_ref().and_then(|inner| inner.downcast_ref()) {
            return Self::clone(reply);
        }
        let code = match error.kind() {
            ErrorKind::InvalidData | ErrorKind::UnexpectedEof => ErrorCode::InvalidData,
            ErrorKind::NotFound => ErrorCode::NotFound,
            ErrorKind::PermissionDenied => ErrorCode::PermissionDenied,
            ErrorKind::StorageFull => ErrorCode::NoSpace,
            _ => ErrorCode::Io,
        };
        Self::new(code, error.to_string())
    }
}

macro_rules! error_codes {
    ($($(#[$doc:meta])* $variant:ident = $name:literal,)*) => {
        /// The fixed list of error codes.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum ErrorCode {
            $($(#[$doc])* $variant,)*
        }

        impl ErrorCode {
            /// Every code.
            pub const ALL: &[Self] = &[$(Self::$variant,)*];

            /// The code in a message.
            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $name,)*
                }
            }
        }
    };
}

error_codes! {
    /// The method does not exist.
    UnknownMethod = "unknown_method",
    /// The parameters are wrong.
    InvalidParams = "invalid_params",
    /// The method exists but cannot do this.
    Unsupported = "unsupported",
    /// None of the offered protocol versions is spoken.
    UnsupportedVersion = "unsupported_version",
    /// Stopped by a cancel message or by the user.
    Cancelled = "cancelled",
    /// The file, folder or member does not exist.
    NotFound = "not_found",
    /// The name is taken.
    AlreadyExists = "already_exists",
    /// Access was refused.
    PermissionDenied = "permission_denied",
    /// A password is needed and none could be had.
    PasswordRequired = "password_required",
    /// The password was refused.
    WrongPassword = "wrong_password",
    /// The user has to be asked, which is not possible during this request.
    QuestionRequired = "question_required",
    /// The file is damaged or not of the expected format.
    InvalidData = "invalid_data",
    /// No room left at the target.
    NoSpace = "no_space",
    /// A server or device cannot be reached.
    Unavailable = "unavailable",
    /// Too many requests at once.
    Busy = "busy",
    /// Reading or writing failed in another way.
    Io = "io",
    /// Anything else; also every code not in this list.
    Internal = "internal",
}

impl Serialize for ErrorCode {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ErrorCode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        Ok(Self::ALL
            .iter()
            .copied()
            .find(|code| code.as_str() == name)
            .unwrap_or(Self::Internal))
    }
}

/// How far the work is, in units of the plugin's choice.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Progress {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// The names of the methods.
pub mod method {
    /// lcmd to plugin: the handshake ([`super::Hello`], [`super::HelloReply`]).
    pub const HELLO: &str = "hello";
    /// lcmd to plugin: returns its parameters.
    pub const ECHO: &str = "echo";
    /// lcmd to plugin: sends test data ([`super::StreamParams`]).
    pub const STREAM: &str = "stream";
    /// Plugin to lcmd: asks for a password ([`super::PasswordParams`],
    /// [`super::PasswordReply`]).
    pub const PASSWORD: &str = "password";
    /// Plugin to lcmd: shows a form ([`crate::form::FormParams`],
    /// [`crate::form::FormReply`]).
    pub const FORM: &str = "form";
    /// Plugin to lcmd: asks the user to choose ([`super::AskParams`],
    /// [`super::AskReply`]).
    pub const ASK: &str = "ask";
    /// Plugin to lcmd: reads a part of a source ([`super::ReadParams`],
    /// [`super::ReadReply`] and an output stream).
    pub const READ: &str = "read";
}

/// Parameters of `hello`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub protocols: Vec<u32>,
    pub language: String,
    pub lcmd_version: String,
    pub plugin_id: String,
    /// What lcmd offers beyond version 1 as it was first, such as
    /// [`crate::form::FEATURE`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub features: Vec<String>,
}

/// Result of `hello`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloReply {
    pub protocol: u32,
    pub id: String,
    pub version: String,
    #[serde(default)]
    pub provides: Vec<String>,
}

/// Parameters and result of `stream`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamParams {
    pub size: u64,
}

/// Byte number `index` of the output of `stream`.
pub fn stream_byte(index: u64) -> u8 {
    // Always below 251.
    u8::try_from(index % 251).unwrap_or(0)
}

/// Parameters of `password`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PasswordParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default)]
    pub wrong: bool,
    /// Which password, when a place needs several.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// The `secret` field of the connection form.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    /// The `secret` field of `[settings]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setting: Option<String>,
    /// [`PasswordParams::OF_FOLDER`]: that of the folder of a command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub of: Option<String>,
}

impl PasswordParams {
    /// The only value of `of`.
    pub const OF_FOLDER: &str = "folder";
}

/// Parameters of `ask`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskParams {
    /// What the answer depends on.
    pub key: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    pub choices: Vec<AskChoice>,
}

/// An answer to choose in `ask`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskChoice {
    pub id: String,
    pub label: String,
    /// The same question gets this answer again without asking.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub remember: bool,
}

/// Result of `ask`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskReply {
    /// The id of an [`AskChoice`].
    pub choice: String,
}

/// Result of `password`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PasswordReply {
    pub password: String,
}

impl fmt::Debug for PasswordReply {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("PasswordReply(<redacted>)")
    }
}

/// A file lcmd holds, as methods name it to a plugin.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    pub id: u32,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// Only for a local file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// Parameters of `read`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadParams {
    pub source: u32,
    pub offset: u64,
    pub length: u64,
}

/// Result of `read`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadReply {
    pub length: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(value: &Value) -> Result<Message, serde_json::Error> {
        Message::from_bytes(value.to_string().as_bytes())
    }

    #[test]
    fn unknown_members_are_ignored_and_unknown_types_refused() {
        assert_eq!(
            parse(&json!({"type": "credit", "bytes": 5, "later": [1]})).unwrap(),
            Message::Credit { bytes: 5 }
        );
        assert_eq!(
            parse(&json!({"type": "cancel", "why": "x"})).unwrap(),
            Message::Cancel {}
        );
        assert!(parse(&json!({"type": "hug"})).is_err());
        assert!(parse(&json!({"method": "echo"})).is_err());
        assert!(parse(&json!({"type": "request"})).is_err());
        assert!(parse(&json!({"type": "credit", "bytes": -1})).is_err());
    }

    #[test]
    fn optional_members_have_defaults() {
        assert_eq!(
            parse(&json!({"type": "result"})).unwrap(),
            Message::Result {
                result: Value::Null
            }
        );
        assert_eq!(
            parse(&json!({"type": "progress"})).unwrap(),
            Message::Progress(Progress::default())
        );
        let request = parse(&json!({"type": "request", "method": "read", "for": 3})).unwrap();
        assert!(matches!(
            request,
            Message::Request {
                parent: Some(3),
                ..
            }
        ));
    }

    #[test]
    fn error_codes_survive_and_unknown_ones_are_internal() {
        for &code in ErrorCode::ALL {
            let bytes = Message::Error(ErrorReply::new(code, "x"))
                .to_bytes()
                .unwrap();
            assert_eq!(
                Message::from_bytes(&bytes).unwrap(),
                Message::Error(ErrorReply::new(code, "x"))
            );
        }
        assert_eq!(
            parse(&json!({"type": "error", "code": "tired", "message": "m"})).unwrap(),
            Message::Error(ErrorReply::new(ErrorCode::Internal, "m"))
        );
    }

    #[test]
    fn a_password_is_not_printed() {
        let reply = PasswordReply {
            password: "secret".into(),
        };
        assert!(!format!("{reply:?}").contains("secret"));
    }
}

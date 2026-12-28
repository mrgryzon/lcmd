//! Archive types: the table of the manifest, and the parameters and results of
//! the `archive.` methods.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::archive_write::{RawWriting, Writing};
use crate::manifest::{ManifestError, ensure, is_valid_id, is_valid_name, name_in};
use crate::message::{ErrorCode, ErrorReply, Source};

/// The `kind` of an archive type in `provides`.
pub const KIND: &str = "archive";

/// Whether the plugin can list a file ([`CheckParams`], [`CheckReply`]).
pub const CHECK: &str = "archive.check";
/// Lists an archive ([`ListParams`], [`Members`] in partial results).
pub const LIST: &str = "archive.list";
/// Sends one member ([`MemberParams`]).
pub const READ: &str = "archive.read";
/// Sends members of an ordered type in one pass ([`ExtractParams`],
/// [`Part`] in partial results).
pub const EXTRACT: &str = "archive.extract";

/// How much of the start of a file lcmd looks at and sends with `archive.check`.
pub const HEAD_BYTES: usize = 2048;
/// The same for its end.
pub const TAIL_BYTES: usize = 512;
/// The longest `id` of a member, in bytes.
pub const MAX_MEMBER_ID: usize = 1024;

const MAX_TYPE: usize = 32;
const MAX_ITEMS: usize = 64;
const MAX_LABELS: usize = 200;

/// A checked table of `provides` with the kind `archive`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveType {
    /// The stable name.
    pub name: String,
    pub label: String,
    /// The label in other languages, by language tag.
    pub labels: BTreeMap<String, String>,
    /// Lower case, with the dot.
    pub suffixes: Vec<String>,
    pub mime_types: Vec<String>,
    pub signatures: Vec<Signature>,
    /// Ask with `archive.check` before listing.
    pub check: bool,
    /// The plugin needs a file with a path.
    pub local_path: bool,
    /// Members are read in order only.
    pub ordered: bool,
    /// What it can write.
    pub writing: Writing,
}

/// Bytes at a fixed place of a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signature {
    /// Below 0: from the end.
    pub offset: i64,
    pub bytes: Vec<u8>,
}

impl Signature {
    /// Whether the file with these first and last bytes has the signature.
    pub fn matches(&self, head: &[u8], tail: &[u8]) -> bool {
        let at = usize::try_from(self.offset.unsigned_abs()).ok();
        let (bytes, start) = if self.offset < 0 {
            (tail, at.and_then(|at| tail.len().checked_sub(at)))
        } else {
            (head, at)
        };
        start
            .and_then(|start| bytes.get(start..))
            .is_some_and(|rest| rest.starts_with(&self.bytes))
    }
}

#[derive(Deserialize)]
struct RawType {
    #[serde(rename = "type")]
    name: String,
    label: String,
    #[serde(default)]
    labels: BTreeMap<String, String>,
    #[serde(default)]
    suffixes: Vec<String>,
    #[serde(default)]
    mime_types: Vec<String>,
    #[serde(default)]
    signatures: Vec<RawSignature>,
    #[serde(default)]
    check: bool,
    #[serde(default)]
    local_path: bool,
    #[serde(default)]
    ordered: bool,
    #[serde(flatten)]
    writing: RawWriting,
}

#[derive(Deserialize)]
pub(crate) struct RawSignature {
    #[serde(default)]
    offset: i64,
    bytes: String,
}

impl ArchiveType {
    /// Checks the keys of a table of `provides`.
    pub fn from_details(details: &toml::Table) -> Result<Self, ManifestError> {
        let raw: RawType = details
            .clone()
            .try_into()
            .map_err(|error: toml::de::Error| ManifestError::Syntax(error.message().to_owned()))?;
        ensure(
            is_valid_id(&raw.name) && raw.name.len() <= MAX_TYPE,
            "type",
            "not a valid name of a type",
        )?;
        ensure(
            is_valid_name(&raw.label)
                && raw.labels.len() <= MAX_LABELS
                && raw.labels.values().all(|label| is_valid_name(label)),
            "label",
            "empty, too long, too many or with control characters",
        )?;
        ensure(
            raw.suffixes.len() <= MAX_ITEMS && raw.suffixes.iter().all(|suffix| is_suffix(suffix)),
            "suffixes",
            "too many, or one is not a dot and lower case characters",
        )?;
        ensure(
            raw.mime_types.len() <= MAX_ITEMS && raw.mime_types.iter().all(|name| is_mime(name)),
            "mime_types",
            "too many, or one is not a MIME type in lower case",
        )?;
        ensure(raw.signatures.len() <= MAX_ITEMS, "signatures", "too many")?;
        let signatures = raw
            .signatures
            .iter()
            .map(RawSignature::check)
            .collect::<Option<Vec<_>>>()
            .ok_or(ManifestError::Invalid {
                key: "signatures",
                reason: "not 2 to 64 bytes in hexadecimal digits near the start or end",
            })?;
        ensure(
            !(raw.suffixes.is_empty() && raw.mime_types.is_empty() && signatures.is_empty()),
            "provides",
            "an archive type needs suffixes, mime_types or signatures",
        )?;
        let writing = raw.writing.check(!raw.suffixes.is_empty())?;
        Ok(Self {
            name: raw.name,
            label: raw.label,
            labels: raw.labels,
            suffixes: raw.suffixes,
            mime_types: raw.mime_types,
            signatures,
            check: raw.check,
            local_path: raw.local_path,
            ordered: raw.ordered,
            writing,
        })
    }

    /// The label in `language`, or the general one.
    pub fn label_in(&self, language: &str) -> &str {
        name_in(&self.labels, language).unwrap_or(&self.label)
    }
}

impl RawSignature {
    pub(crate) fn check(&self) -> Option<Signature> {
        let digits: Vec<u8> = self
            .bytes
            .chars()
            .filter(|c| *c != ' ')
            .map(|c| c.to_digit(16).and_then(|digit| u8::try_from(digit).ok()))
            .collect::<Option<_>>()?;
        if !digits.len().is_multiple_of(2) {
            return None;
        }
        let bytes: Vec<u8> = digits
            .chunks(2)
            .map(|pair| pair.iter().fold(0, |byte, digit| byte << 4 | digit))
            .collect();
        let length = i64::try_from(bytes.len()).ok()?;
        let fits = if self.offset < 0 {
            self.offset >= -i64::try_from(TAIL_BYTES).ok()?
                && length <= self.offset.checked_neg()?
        } else {
            self.offset.checked_add(length)? <= i64::try_from(HEAD_BYTES).ok()?
        };
        ((2..=64).contains(&length) && fits).then_some(Signature {
            offset: self.offset,
            bytes,
        })
    }
}

pub(crate) fn is_suffix(suffix: &str) -> bool {
    (2..=32).contains(&suffix.len())
        && suffix.starts_with('.')
        && !suffix
            .chars()
            .any(|c| c.is_control() || c.is_ascii_uppercase() || matches!(c, '/' | '\\'))
}

pub(crate) fn is_mime(name: &str) -> bool {
    name.len() <= 128
        && name.split_once('/').is_some_and(|(kind, rest)| {
            [kind, rest].iter().all(|part| {
                !part.is_empty()
                    && part.bytes().all(|byte| {
                        byte.is_ascii_lowercase()
                            || byte.is_ascii_digit()
                            || b"-+._".contains(&byte)
                    })
            })
        })
}

/// Parameters of `archive.check`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckParams {
    #[serde(rename = "type")]
    pub kind: String,
    pub source: Source,
    /// Base64.
    pub head: String,
    /// Base64.
    pub tail: String,
}

/// Result of `archive.check`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckReply {
    #[serde(rename = "match")]
    pub matches: bool,
}

/// Parameters of `archive.list`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListParams {
    #[serde(rename = "type")]
    pub kind: String,
    pub source: Source,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
}

/// A partial result of `archive.list`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Members {
    pub members: Vec<Member>,
}

/// A member of an archive. Build one with [`Member::file`], [`Member::folder`]
/// or [`Member::link`] and struct update syntax.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Member {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Base64, for names that are not UTF-8.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_base64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub folder: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub deferred: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub packed: Option<u64>,
    /// Seconds since 1970.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accessed: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attributes: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crc32: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encrypted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // what serde calls
fn is_false(value: &bool) -> bool {
    !value
}

impl Member {
    /// A file of `size` bytes that requests name `id`.
    pub fn file(name: &str, id: impl fmt::Display, size: u64) -> Self {
        Self {
            name: Some(name.to_owned()),
            id: Some(id.to_string()),
            size: Some(size),
            ..Self::default()
        }
    }

    pub fn folder(name: &str) -> Self {
        Self {
            name: Some(name.to_owned()),
            folder: true,
            ..Self::default()
        }
    }

    /// A folder listed by a request of its own, which names it `id`.
    pub fn deferred(name: &str, id: impl fmt::Display) -> Self {
        Self {
            id: Some(id.to_string()),
            deferred: true,
            ..Self::folder(name)
        }
    }

    pub fn link(name: &str, target: &str) -> Self {
        Self {
            name: Some(name.to_owned()),
            link: Some(target.to_owned()),
            ..Self::default()
        }
    }
}

/// Parameters of `archive.read`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberParams {
    #[serde(rename = "type")]
    pub kind: String,
    pub source: Source,
    pub member: String,
}

/// Parameters of `archive.extract`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractParams {
    #[serde(rename = "type")]
    pub kind: String,
    pub source: Source,
    /// `None`: every file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub members: Option<Vec<String>>,
}

/// A partial result of `archive.extract`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Part {
    /// The data of this member follows.
    Begin(String),
    /// Its data is complete and right.
    Done(String),
    /// It could not be read; others may follow.
    Failed(String, ErrorReply),
}

/// [`Part`] as JSON.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct RawPart {
    #[serde(skip_serializing_if = "Option::is_none")]
    begin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    done: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    failed: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<ErrorCode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
}

impl Part {
    /// Parses a partial result; `None` when it is none of these.
    pub fn from_value(value: Value) -> Option<Self> {
        let raw: RawPart = serde_json::from_value(value).ok()?;
        match (raw.begin, raw.done, raw.failed) {
            (Some(id), None, None) => Some(Self::Begin(id)),
            (None, Some(id), None) => Some(Self::Done(id)),
            (None, None, Some(id)) => Some(Self::Failed(
                id,
                ErrorReply::new(
                    raw.code.unwrap_or(ErrorCode::Internal),
                    raw.message.unwrap_or_default(),
                ),
            )),
            _ => None,
        }
    }

    pub fn to_value(&self) -> Value {
        let mut raw = RawPart::default();
        match self.clone() {
            Self::Begin(id) => raw.begin = Some(id),
            Self::Done(id) => raw.done = Some(id),
            Self::Failed(id, reply) => {
                raw.failed = Some(id);
                raw.code = Some(reply.code);
                raw.message = Some(reply.message);
            }
        }
        // Texts only: this cannot fail.
        serde_json::to_value(raw).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<ArchiveType, ManifestError> {
        ArchiveType::from_details(&toml::from_str(text).unwrap())
    }

    #[test]
    fn bad_types_are_refused() {
        const GOOD: &str = "type = 'mail'\nlabel = 'Mail'\nsuffixes = ['.eml']\n\
            mime_types = ['message/rfc822']\nsignatures = [{ offset = -4, bytes = 'aB cd' }]\n";
        let good = parse(GOOD).unwrap();
        assert_eq!(good.signatures[0].bytes, [0xab, 0xcd]);
        assert!(!good.check && !good.local_path && !good.ordered);
        for (from, to, key) in [
            ("'mail'", "'Mail'", "type"),
            ("'mail'", "''", "type"),
            ("'Mail'", "\"a\\nb\"", "label"),
            ("'.eml'", "'eml'", "suffixes"),
            ("'.eml'", "'.'", "suffixes"),
            ("'.eml'", "'.EML'", "suffixes"),
            ("'.eml'", "'./x'", "suffixes"),
            ("message/rfc822", "message", "mime_types"),
            ("message/rfc822", "Message/x", "mime_types"),
            ("aB cd", "aB c", "signatures"),
            ("aB cd", "xx yy", "signatures"),
            ("aB cd", "ab", "signatures"),
            ("aB cd", "ab cd ef 01 02", "signatures"),
            ("-4", "-513", "signatures"),
            ("-4", "2047", "signatures"),
            ("-4", "9223372036854775807", "signatures"),
            ("-4", "-9223372036854775808", "signatures"),
        ] {
            assert!(GOOD.contains(from), "{from}");
            match parse(&GOOD.replacen(from, to, 1)) {
                Err(ManifestError::Invalid { key: found, .. }) => assert_eq!(found, key, "{to}"),
                other => panic!("{to}: {other:?}"),
            }
        }
        assert!(parse("type = 'x'\nlabel = 'X'").is_err());
        assert!(parse("label = 'X'\nsuffixes = ['.x']").is_err());
    }

    #[test]
    fn signatures_count_from_both_ends() {
        let at = |offset, bytes: &[u8]| Signature {
            offset,
            bytes: bytes.to_vec(),
        };
        assert!(at(1, b"bc").matches(b"abcd", b""));
        assert!(!at(3, b"de").matches(b"abcd", b""));
        assert!(!at(9, b"de").matches(b"abcd", b""));
        assert!(at(-2, b"yz").matches(b"", b"xyz"));
        assert!(at(-3, b"xy").matches(b"", b"xyz"));
        assert!(!at(-4, b"xy").matches(b"", b"xyz"));
    }

    #[test]
    fn a_part_is_one_thing_only() {
        use serde_json::json;
        assert!(Part::from_value(json!({"begin": "a", "done": "a"})).is_none());
        assert!(Part::from_value(json!({})).is_none());
        assert!(Part::from_value(json!("begin")).is_none());
        assert_eq!(
            Part::from_value(json!({"failed": "a"})),
            Some(Part::Failed(
                "a".into(),
                ErrorReply::new(ErrorCode::Internal, "")
            ))
        );
    }
}

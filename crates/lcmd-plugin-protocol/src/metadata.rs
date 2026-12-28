//! Metadata providers: the table of the manifest (`kind = "metadata"`), and the
//! parameters and result of `metadata.read`.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::manifest::{ManifestError, ensure, is_valid_name, name_in};
use crate::message::Source;

/// The `kind` of a metadata provider in `provides`.
pub const KIND: &str = "metadata";

/// Reads fields of one file ([`ReadParams`], [`ReadReply`]).
pub const READ: &str = "metadata.read";

/// The most fields one table may list.
pub const MAX_FIELDS: usize = 200;
/// The longest text value lcmd keeps, in characters.
pub const MAX_TEXT: usize = 1024;

const MAX_ID: usize = 32;
const MAX_FIELD_ID: usize = 64;
const MAX_UNIT: usize = 20;
const MAX_ITEMS: usize = 64;
const MAX_LABELS: usize = 200;

/// What the values of a field are.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldType {
    Text,
    Number,
    /// A number of bytes.
    Size,
    /// Seconds since 1970-01-01 UTC.
    Date,
    /// Seconds.
    Duration,
    Bool,
}

/// How many requests of a table lcmd sends at a time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Requests {
    One,
    #[default]
    Many,
}

/// One field of a provider.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Field {
    pub id: String,
    pub label: String,
    /// The label in other languages, by language tag.
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(rename = "type")]
    pub kind: FieldType,
    /// Shown after a number.
    #[serde(default)]
    pub unit: Option<String>,
}

impl Field {
    /// The label in `language`, or the general one.
    pub fn label_in(&self, language: &str) -> &str {
        name_in(&self.labels, language).unwrap_or(&self.label)
    }
}

/// A checked table of `provides` with the kind `metadata`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetadataType {
    /// The stable name.
    pub id: String,
    pub name: String,
    /// The name in other languages, by language tag.
    pub names: BTreeMap<String, String>,
    /// Lower case, with the dot.
    pub suffixes: Vec<String>,
    /// MIME types in lower case.
    pub mime_types: Vec<String>,
    /// Every file.
    pub all: bool,
    /// Folders too.
    pub folders: bool,
    pub requests: Requests,
    pub fields: Vec<Field>,
}

#[derive(Deserialize)]
struct RawType {
    id: String,
    name: String,
    #[serde(default)]
    names: BTreeMap<String, String>,
    #[serde(default)]
    suffixes: Vec<String>,
    #[serde(default)]
    mime_types: Vec<String>,
    #[serde(default)]
    all: bool,
    #[serde(default)]
    folders: bool,
    #[serde(default)]
    requests: Requests,
    #[serde(default)]
    fields: Vec<Field>,
}

/// Whether `id` can be part of a property key `plugin.<plugin>.<id>.<field>`:
/// no dots, so the key can be taken apart from the right.
pub fn is_key_part(id: &str, max: usize) -> bool {
    !id.is_empty()
        && id.len() <= max
        && id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_".contains(&byte))
}

fn labels_are_valid(labels: &BTreeMap<String, String>) -> bool {
    labels.len() <= MAX_LABELS && labels.values().all(|label| is_valid_name(label))
}

impl MetadataType {
    /// Checks the keys of a table of `provides`.
    pub fn from_details(details: &toml::Table) -> Result<Self, ManifestError> {
        let raw: RawType = details
            .clone()
            .try_into()
            .map_err(|error: toml::de::Error| ManifestError::Syntax(error.message().to_owned()))?;
        ensure(
            is_key_part(&raw.id, MAX_ID),
            "id",
            "only a-z, 0-9, \"-\" and \"_\", at most 32",
        )?;
        ensure(
            is_valid_name(&raw.name) && labels_are_valid(&raw.names),
            "name",
            "empty, too long, too many or with control characters",
        )?;
        ensure(
            raw.suffixes.len() <= MAX_ITEMS
                && raw
                    .suffixes
                    .iter()
                    .all(|suffix| crate::archive::is_suffix(suffix)),
            "suffixes",
            "too many, or one is not a dot and lower case characters",
        )?;
        ensure(
            raw.mime_types.len() <= MAX_ITEMS
                && raw
                    .mime_types
                    .iter()
                    .all(|mime| crate::archive::is_mime(mime)),
            "mime_types",
            "too many, or one is not a MIME type in lower case",
        )?;
        ensure(
            raw.all || !(raw.suffixes.is_empty() && raw.mime_types.is_empty()),
            "provides",
            "a metadata provider needs suffixes, mime_types or all = true",
        )?;
        ensure(
            (1..=MAX_FIELDS).contains(&raw.fields.len()),
            "fields",
            "none, or more than 200",
        )?;
        let mut ids = BTreeSet::new();
        for field in &raw.fields {
            ensure(
                is_key_part(&field.id, MAX_FIELD_ID) && ids.insert(field.id.as_str()),
                "fields",
                "an id is not of a-z, 0-9, \"-\" and \"_\" or is used twice",
            )?;
            ensure(
                is_valid_name(&field.label) && labels_are_valid(&field.labels),
                "fields",
                "a label is empty, too long or with control characters",
            )?;
            ensure(
                field.unit.as_deref().is_none_or(|unit| {
                    !unit.trim().is_empty()
                        && unit.chars().count() <= MAX_UNIT
                        && !unit.chars().any(char::is_control)
                }),
                "fields",
                "a unit is empty, too long or with control characters",
            )?;
        }
        Ok(Self {
            id: raw.id,
            name: raw.name,
            names: raw.names,
            suffixes: raw.suffixes,
            mime_types: raw.mime_types,
            all: raw.all,
            folders: raw.folders,
            requests: raw.requests,
            fields: raw.fields,
        })
    }

    /// The name in `language`, or the general one.
    pub fn name_in(&self, language: &str) -> &str {
        name_in(&self.names, language).unwrap_or(&self.name)
    }
}

/// Parameters of [`READ`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReadParams {
    /// The id of the table of the manifest.
    pub id: String,
    pub source: Source,
    /// Seconds since 1970, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified: Option<f64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub folder: bool,
    /// The ids of the wanted fields.
    pub fields: Vec<String>,
}

/// The result of [`READ`]. A field that is missing has no value.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ReadReply {
    #[serde(default)]
    pub values: serde_json::Map<String, Value>,
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;

    const GOOD: &str = r#"
        id = "text"
        name = "Text files"
        suffixes = [".txt"]
        mime_types = ["text/plain"]
        [[fields]]
        id = "lines"
        label = "Lines"
        type = "number"
        unit = "lines"
        [[fields]]
        id = "when"
        label = "When"
        type = "date"
    "#;

    fn parse(text: &str) -> Result<MetadataType, ManifestError> {
        MetadataType::from_details(&toml::from_str(text).unwrap())
    }

    #[test]
    fn a_table_is_read() {
        let found = parse(GOOD).unwrap();
        assert_eq!(found.fields.len(), 2);
        assert_eq!(found.fields[0].kind, FieldType::Number);
        assert_eq!(found.requests, Requests::Many);
        assert!(!found.all && !found.folders);
    }

    #[test]
    fn bad_tables_are_refused() {
        for (from, to) in [
            ("\"text\"", "\"a.b\""),
            ("\"Text files\"", "\"\""),
            ("\".txt\"", "\"txt\""),
            ("\"text/plain\"", "\"Text\""),
            ("\"lines\"\n", "\"a b\"\n"),
            ("\"when\"", "\"lines\""),
            ("\"date\"", "\"colour\""),
            ("unit = \"lines\"", "unit = \"a\\u0007\""),
        ] {
            assert!(GOOD.contains(from), "{from}");
            assert!(parse(&GOOD.replacen(from, to, 1)).is_err(), "{to}");
        }
        let none = GOOD
            .replace("suffixes = [\".txt\"]", "")
            .replace("mime_types = [\"text/plain\"]", "");
        assert!(parse(&none).is_err());
        assert!(parse(&format!("all = true\n{none}")).is_ok());
        assert!(parse("id = \"a\"\nname = \"A\"\nall = true").is_err());
    }

    #[test]
    fn at_most_two_hundred_fields() {
        let fields = |count: usize| {
            let mut text = "id = \"a\"\nname = \"A\"\nall = true\n".to_owned();
            for index in 0..count {
                let _ = write!(
                    text,
                    "[[fields]]\nid = \"f{index}\"\nlabel = \"F\"\ntype = \"text\"\n"
                );
            }
            text
        };
        assert!(parse(&fields(MAX_FIELDS)).is_ok());
        assert!(parse(&fields(MAX_FIELDS + 1)).is_err());
    }
}

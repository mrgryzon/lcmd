//! Commands ("Commands" in `docs/PLUGIN_PROTOCOL.md`): the table of `provides`,
//! the parameters of `command.run` and its result.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::filesystem::is_valid_entry_name;
use crate::manifest::{ManifestError, ensure, is_valid_id, is_valid_name, name_in};

/// The kind of `provides`.
pub const KIND: &str = "command";
/// lcmd to plugin: runs a command ([`RunParams`], [`RunReply`]).
pub const RUN: &str = "command.run";

/// The most items lcmd names in one request.
pub const MAX_ITEMS: usize = 10_000;
/// The longest `message` of a result, in characters.
pub const MAX_MESSAGE_TEXT: usize = 500;
/// The longest `text` of a result, in bytes.
pub const MAX_RESULT_TEXT: usize = 256 * 1024;
/// The most folders in `refresh`.
pub const MAX_REFRESH: usize = 16;
/// The most names in `select`.
pub const MAX_SELECT: usize = 1000;
/// The longest path in a result, in bytes.
pub const MAX_RESULT_PATH: usize = 32 * 1024;

const MAX_COMMAND_ID: usize = 32;
const MAX_TEXTS: usize = 200;
const MAX_DESCRIPTION: usize = 500;
const MAX_ICON: usize = 100;
const MAX_FILTERS: usize = 64;
const MAX_SHORTCUT: usize = 64;

/// What a command needs marked or focused.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Target {
    /// One or more files.
    Files,
    /// One or more folders.
    Folders,
    /// One or more files or folders.
    #[default]
    Any,
    /// Nothing.
    None,
}

/// A command of the manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandSpec {
    /// Stable between versions; comes back in the request.
    pub id: String,
    pub title: String,
    pub titles: BTreeMap<String, String>,
    pub description: Option<String>,
    pub descriptions: BTreeMap<String, String>,
    /// A symbolic icon name.
    pub icon: Option<String>,
    pub target: Target,
    /// Only for [`Target::Files`]; lower case, with the dot.
    pub suffixes: Vec<String>,
    /// Only for [`Target::Files`].
    pub mime_types: Vec<String>,
    /// Needs local files.
    pub local: bool,
    /// A shortcut the plugin proposes, in GTK syntax. lcmd never takes it by
    /// itself.
    pub shortcut: Option<String>,
}

#[derive(Deserialize)]
struct RawCommand {
    id: String,
    title: String,
    #[serde(default)]
    titles: BTreeMap<String, String>,
    description: Option<String>,
    #[serde(default)]
    descriptions: BTreeMap<String, String>,
    icon: Option<String>,
    #[serde(default, rename = "for")]
    target: Target,
    #[serde(default)]
    suffixes: Vec<String>,
    #[serde(default)]
    mime_types: Vec<String>,
    #[serde(default)]
    local: bool,
    shortcut: Option<String>,
}

fn is_description(text: &str) -> bool {
    !text.trim().is_empty()
        && text.chars().count() <= MAX_DESCRIPTION
        && !text.chars().any(char::is_control)
}

impl CommandSpec {
    /// Checks the keys of a table of `provides`.
    pub fn from_details(details: &toml::Table) -> Result<Self, ManifestError> {
        let raw: RawCommand = details
            .clone()
            .try_into()
            .map_err(|error: toml::de::Error| ManifestError::Syntax(error.message().to_owned()))?;
        // No dot: the id of the command in lcmd ends with it, after that of the
        // plugin, which may have some.
        ensure(
            is_valid_id(&raw.id) && raw.id.len() <= MAX_COMMAND_ID && !raw.id.contains('.'),
            "id",
            "not a valid id of a command",
        )?;
        ensure(
            is_valid_name(&raw.title)
                && raw.titles.len() <= MAX_TEXTS
                && raw.titles.values().all(|title| is_valid_name(title)),
            "title",
            "empty, too long, too many or with control characters",
        )?;
        ensure(
            raw.description.as_deref().is_none_or(is_description)
                && raw.descriptions.len() <= MAX_TEXTS
                && raw.descriptions.values().all(|text| is_description(text)),
            "description",
            "empty, too long, too many or with control characters",
        )?;
        ensure(
            raw.icon.as_deref().is_none_or(|icon| {
                icon.len() <= MAX_ICON
                    && icon.ends_with("-symbolic")
                    && icon
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"-._".contains(&byte))
            }),
            "icon",
            "not the name of a symbolic icon",
        )?;
        ensure(
            raw.suffixes.len() <= MAX_FILTERS
                && raw
                    .suffixes
                    .iter()
                    .all(|suffix| crate::archive::is_suffix(suffix)),
            "suffixes",
            "too many, or one is not a dot and lower case characters",
        )?;
        ensure(
            raw.mime_types.len() <= MAX_FILTERS
                && raw
                    .mime_types
                    .iter()
                    .all(|name| crate::archive::is_mime(name)),
            "mime_types",
            "too many, or one is not a MIME type in lower case",
        )?;
        ensure(
            (raw.suffixes.is_empty() && raw.mime_types.is_empty()) || raw.target == Target::Files,
            "suffixes",
            "suffixes and mime_types need for = \"files\"",
        )?;
        ensure(
            raw.shortcut.as_deref().is_none_or(|keys| {
                !keys.is_empty()
                    && keys.len() <= MAX_SHORTCUT
                    && keys.bytes().all(|byte| byte.is_ascii_graphic())
            }),
            "shortcut",
            "not a shortcut such as <Control><Alt>m",
        )?;
        Ok(Self {
            id: raw.id,
            title: raw.title,
            titles: raw.titles,
            description: raw.description,
            descriptions: raw.descriptions,
            icon: raw.icon,
            target: raw.target,
            suffixes: raw.suffixes,
            mime_types: raw.mime_types,
            local: raw.local,
            shortcut: raw.shortcut,
        })
    }

    /// The title in `language`, or the general one.
    pub fn title_in(&self, language: &str) -> &str {
        name_in(&self.titles, language).unwrap_or(&self.title)
    }

    /// The description in `language`, or the general one.
    pub fn description_in(&self, language: &str) -> Option<&str> {
        name_in(&self.descriptions, language).or(self.description.as_deref())
    }
}

/// A folder or file of a place of the plugin itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaceRef {
    pub scheme: String,
    /// The id of the connection, when the file system has a form.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<String>,
    /// `/`, or `/` before each name.
    pub path: String,
    /// The settings of the connection; only in the parameters of `command.run`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<BTreeMap<String, Value>>,
}

/// A folder of a panel.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
    /// Its own name, for texts.
    pub name: String,
    /// Only for a local folder whose path is Unicode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Only for a folder of a place of this plugin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<PlaceRef>,
}

/// A marked or focused file or folder.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub name: String,
    #[serde(default)]
    pub folder: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// Seconds since 1970-01-01 UTC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified: Option<f64>,
    /// Only for a local file or folder whose path is Unicode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The id of a [source](crate::message::Source), for a file without a path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<u32>,
}

/// Parameters of `command.run`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunParams {
    /// The `id` of the manifest.
    pub command: String,
    pub folder: Folder,
    pub items: Vec<Item>,
    pub other_folder: Folder,
    /// The language of lcmd, such as `en` or `pt_BR`.
    pub language: String,
}

/// A folder a result names: a local path or a place of the plugin.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderRef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<PlaceRef>,
}

/// Result of `command.run`. Everything is optional.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunReply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refresh: Vec<FolderRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open: Option<FolderRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub select: Vec<String>,
}

impl FolderRef {
    /// Exactly one of `path` and `place`, each well formed. Whether the path is
    /// absolute and the scheme the plugin's is for lcmd to say.
    fn check(&self) -> Result<(), &'static str> {
        match (&self.path, &self.place) {
            (Some(path), None) => {
                if path.is_empty() || path.len() > MAX_RESULT_PATH || path.contains('\0') {
                    return Err("a path is empty, too long or has a null character");
                }
            }
            (None, Some(place)) => {
                let names = place
                    .path
                    .strip_prefix('/')
                    .ok_or("the path of a place does not start with \"/\"")?;
                if place.path.len() > MAX_RESULT_PATH
                    || !(names.is_empty() || names.split('/').all(is_valid_entry_name))
                {
                    return Err("the path of a place is not valid");
                }
            }
            _ => return Err("a folder needs \"path\" or \"place\""),
        }
        Ok(())
    }
}

impl RunReply {
    /// Reads a result (`null` is an empty one) and checks its limits.
    pub fn from_value(value: serde_json::Value) -> Result<Self, &'static str> {
        if value.is_null() {
            return Ok(Self::default());
        }
        let reply: Self = serde_json::from_value(value).map_err(|_| "a result of another shape")?;
        reply.check()?;
        Ok(reply)
    }

    fn check(&self) -> Result<(), &'static str> {
        if self
            .message
            .as_ref()
            .is_some_and(|text| text.chars().count() > MAX_MESSAGE_TEXT)
        {
            return Err("the message is too long");
        }
        if self
            .text
            .as_ref()
            .is_some_and(|text| text.len() > MAX_RESULT_TEXT)
        {
            return Err("the text is too long");
        }
        if self.refresh.len() > MAX_REFRESH {
            return Err("too many folders to read again");
        }
        for folder in self.refresh.iter().chain(&self.open) {
            folder.check()?;
        }
        if self.select.len() > MAX_SELECT {
            return Err("too many names to select");
        }
        if !self.select.iter().all(|name| is_valid_entry_name(name)) {
            return Err("a name to select is not a file name");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const GOOD: &str = "id = 'count-lines'\ntitle = 'Count lines'\ntitles = { pl = 'Policz' }\n\
         for = 'files'\nsuffixes = ['.txt']\nmime_types = ['text/plain']\n\
         icon = 'edit-copy-symbolic'\nshortcut = '<Alt><Shift>l'\nlocal = true\n";

    #[test]
    fn a_command_is_read() {
        let spec = CommandSpec::from_details(&toml::from_str(GOOD).unwrap()).unwrap();
        assert_eq!(spec.target, Target::Files);
        assert_eq!(spec.title_in("pl_PL"), "Policz");
        assert_eq!(spec.title_in("de"), "Count lines");
        assert!(spec.local);
        let plain = CommandSpec::from_details(&toml::from_str("id='a'\ntitle='A'").unwrap());
        assert_eq!(plain.unwrap().target, Target::Any);
    }

    #[test]
    fn bad_commands_are_refused() {
        let long = "x".repeat(101);
        let many = format!("suffixes = [{}]", "'.a',".repeat(65));
        for (from, to, key) in [
            ("'count-lines'", "'a.b'", "id"),
            ("'count-lines'", "'A'", "id"),
            (
                "'count-lines'",
                "'a234567890123456789012345678901234'",
                "id",
            ),
            ("'Count lines'", "''", "title"),
            ("'Count lines'", "\"a\\u0007\"", "title"),
            ("'Count lines'", &format!("'{long}'"), "title"),
            ("'Policz'", "''", "title"),
            ("'edit-copy-symbolic'", "'edit-copy'", "icon"),
            ("'edit-copy-symbolic'", "'../x-symbolic'", "icon"),
            ("'.txt'", "'txt'", "suffixes"),
            ("suffixes = ['.txt']", &many, "suffixes"),
            ("'text/plain'", "'text'", "mime_types"),
            ("'files'", "'any'", "suffixes"),
            ("'<Alt><Shift>l'", "'Alt Shift l'", "shortcut"),
            ("'<Alt><Shift>l'", &format!("'{long}'"), "shortcut"),
        ] {
            assert!(GOOD.contains(from), "{from}");
            let text = GOOD.replacen(from, to, 1);
            match CommandSpec::from_details(&toml::from_str(&text).unwrap()) {
                Err(ManifestError::Invalid { key: found, .. }) => assert_eq!(found, key, "{to}"),
                other => panic!("{to}: {other:?}"),
            }
        }
        let text = GOOD.replacen("'files'", "'links'", 1);
        assert!(CommandSpec::from_details(&toml::from_str(&text).unwrap()).is_err());
    }

    #[test]
    fn results_are_limited() {
        let read = RunReply::from_value;
        assert_eq!(read(Value::Null).unwrap(), RunReply::default());
        assert!(read(json!({"later": 1, "open": {"path": "/x"}})).is_ok());
        let place = |path: &str| json!({"open": {"place": {"scheme": "s", "path": path}}});
        assert!(read(place("/")).is_ok());
        assert!(read(place("/a/b")).is_ok());
        for bad in [
            json!("text"),
            json!({"message": 1}),
            json!({"message": "x".repeat(MAX_MESSAGE_TEXT + 1)}),
            json!({"text": "x".repeat(MAX_RESULT_TEXT + 1)}),
            json!({"refresh": vec![json!({"path": "/a"}); MAX_REFRESH + 1]}),
            json!({"refresh": [{}]}),
            json!({"open": {"path": ""}}),
            json!({"open": {"path": "a\u{0}"}}),
            json!({"open": {"path": "x".repeat(MAX_RESULT_PATH + 1)}}),
            json!({"open": {"path": "/a", "place": {"scheme": "s", "path": "/"}}}),
            place(""),
            place("a"),
            place("/a//b"),
            place("/.."),
            json!({"select": vec!["a"; MAX_SELECT + 1]}),
            json!({"select": ["a/b"]}),
            json!({"select": [".."]}),
            json!({"select": [""]}),
        ] {
            assert!(read(bad.clone()).is_err(), "{bad}");
        }
    }
}

//! File systems: the table of the manifest, and the parameters and results of
//! the `filesystem.` methods.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::form::{
    FieldSpec, Form, Group, MAX_CHOICES, check_settings, ensure_labels, is_plain_text,
};
use crate::manifest::{ManifestError, ensure, name_in};

pub use crate::form::{Choice, Field, FieldKind, SettingProblem, TextHint};

/// The `kind` of a file system in `provides`.
pub const KIND: &str = "filesystem";

/// Connects, with questions to the user ([`Place`]).
pub const CONNECT: &str = "filesystem.connect";
/// Lists a folder ([`PathParams`], [`Entries`] in partial results,
/// [`ListReply`]).
pub const LIST: &str = "filesystem.list";
/// Describes one entry ([`PathParams`], [`Entry`]).
pub const STAT: &str = "filesystem.stat";
/// Sends a file ([`ReadParams`], [`Length`]).
pub const READ: &str = "filesystem.read";
/// Takes a file ([`WriteParams`], [`Length`]).
pub const WRITE: &str = "filesystem.write";
/// Creates a folder ([`PathParams`]).
pub const CREATE_FOLDER: &str = "filesystem.create_folder";
/// Deletes a file or an empty folder ([`RemoveParams`]).
pub const REMOVE: &str = "filesystem.remove";
/// Renames or moves ([`TargetParams`]).
pub const RENAME: &str = "filesystem.rename";
/// Copies a file ([`TargetParams`]).
pub const COPY: &str = "filesystem.copy";
/// Sets the time or the mode ([`SetParams`]).
pub const SET: &str = "filesystem.set";
/// The room that is left ([`PathParams`], [`Space`]).
pub const SPACE: &str = "filesystem.space";

/// Every method.
pub const METHODS: &[&str] = &[
    CONNECT,
    LIST,
    STAT,
    READ,
    WRITE,
    CREATE_FOLDER,
    REMOVE,
    RENAME,
    COPY,
    SET,
    SPACE,
];

/// The longest name of an entry, in bytes.
pub const MAX_NAME: usize = 1024;

const MAX_SCHEME: usize = 32;
const MAX_LABELS: usize = 200;
/// The longest `remove_note`, in characters.
pub const MAX_NOTE: usize = 300;

macro_rules! abilities {
    ($($(#[$doc:meta])* $variant:ident = $name:literal,)*) => {
        /// What a file system can do besides listing and reading: the words of
        /// `can`.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum Ability {
            $($(#[$doc])* $variant,)*
        }

        impl Ability {
            /// Every ability.
            pub const ALL: &[Self] = &[$(Self::$variant,)*];

            /// The word in a manifest.
            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $name,)*
                }
            }
        }
    };
}

abilities! {
    /// Create and replace files.
    Write = "write",
    /// An unfinished write leaves the old file.
    AtomicWrite = "atomic_write",
    /// Write at the end of a file.
    Append = "append",
    /// Read a part of a file.
    Ranges = "ranges",
    CreateFolder = "create_folder",
    /// Delete files and links.
    Remove = "remove",
    /// Delete empty folders.
    RemoveFolder = "remove_folder",
    /// Rename within a folder.
    Rename = "rename",
    /// Rename into another folder.
    Move = "move",
    /// Copy a file without lcmd.
    Copy = "copy",
    SetModified = "set_modified",
    SetMode = "set_mode",
    /// Say how much room is left.
    Space = "space",
}

/// The abilities these words name; unknown words are ignored.
pub fn abilities<'a>(words: impl IntoIterator<Item = &'a String>) -> BTreeSet<Ability> {
    words
        .into_iter()
        .filter_map(|word| {
            Ability::ALL
                .iter()
                .copied()
                .find(|ability| ability.as_str() == word)
        })
        .collect()
}

/// How many requests a file system gets at a time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Requests {
    #[default]
    One,
    OnePerConnection,
    Many,
}

/// A checked table of `provides` with the kind `filesystem`.
#[derive(Clone, Debug, PartialEq)]
pub struct FileSystemType {
    /// The stable name.
    pub scheme: String,
    pub label: String,
    /// The label in other languages, by language tag.
    pub labels: BTreeMap<String, String>,
    pub can: BTreeSet<Ability>,
    pub requests: Requests,
    pub ignores_case: bool,
    /// Contents go through files with a path.
    pub local_path: bool,
    /// The form of a connection; empty: the plugin has one place.
    pub fields: Vec<Field>,
    /// The groups of the form.
    pub groups: Vec<Group>,
    /// What deleting means here, when not that files are gone for good.
    pub remove_note: Option<String>,
    /// The note in other languages, by language tag.
    pub remove_notes: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct RawType {
    scheme: String,
    label: String,
    #[serde(default)]
    labels: BTreeMap<String, String>,
    #[serde(default)]
    can: Vec<String>,
    #[serde(default)]
    requests: Requests,
    #[serde(default)]
    ignores_case: bool,
    #[serde(default)]
    local_path: bool,
    #[serde(default)]
    fields: Vec<FieldSpec>,
    #[serde(default)]
    groups: Vec<Group>,
    remove_note: Option<String>,
    #[serde(default)]
    remove_notes: BTreeMap<String, String>,
}

/// Whether `scheme` may name a file system in a manifest (and in a URI, where a
/// dot follows it).
pub fn is_valid_scheme(scheme: &str) -> bool {
    scheme.len() <= MAX_SCHEME
        && scheme.starts_with(|first: char| first.is_ascii_lowercase())
        && scheme
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// Whether `name` may name an entry.
pub fn is_valid_entry_name(name: &str) -> bool {
    (1..=MAX_NAME).contains(&name.len())
        && name != "."
        && name != ".."
        && !name.contains(['/', '\0'])
}

/// `name` with everything replaced that [`is_valid_entry_name`] refuses, and
/// control characters; always the same for the same name.
pub fn safe_name(name: &str) -> String {
    let mut safe: String = name
        .chars()
        .map(|c| if c == '/' || c.is_control() { '_' } else { c })
        .collect();
    while safe.len() > MAX_NAME {
        safe.pop();
    }
    if safe.is_empty() || safe == "." || safe == ".." {
        safe = safe.replace('.', "_");
        safe.push('_');
    }
    safe
}

impl FileSystemType {
    /// Checks the keys of a table of `provides`.
    pub fn from_details(details: &toml::Table) -> Result<Self, ManifestError> {
        let raw: RawType = details
            .clone()
            .try_into()
            .map_err(|error: toml::de::Error| ManifestError::Syntax(error.message().to_owned()))?;
        ensure(
            is_valid_scheme(&raw.scheme),
            "scheme",
            "not a letter and up to 31 lower case letters, digits and \"-\"",
        )?;
        ensure_labels(&raw.label, &raw.labels)?;
        let can = abilities(&raw.can);
        ensure(
            !can.contains(&Ability::Write)
                || can.contains(&Ability::Rename)
                || can.contains(&Ability::AtomicWrite),
            "can",
            "\"write\" needs \"rename\" or \"atomic_write\"",
        )?;
        ensure(
            !can.contains(&Ability::RemoveFolder) || can.contains(&Ability::Remove),
            "can",
            "\"remove_folder\" needs \"remove\"",
        )?;
        ensure(
            raw.remove_note.is_none() || can.contains(&Ability::Remove),
            "remove_note",
            "needs \"remove\"",
        )?;
        ensure(
            raw.remove_note.iter().all(|note| is_valid_note(note))
                && raw.remove_notes.len() <= MAX_LABELS
                && raw.remove_notes.values().all(|note| is_valid_note(note))
                && (raw.remove_note.is_some() || raw.remove_notes.is_empty()),
            "remove_note",
            "empty, too long, with control characters, or only translations",
        )?;
        let Form { fields, groups } = Form::check(raw.fields, raw.groups, MAX_CHOICES)?;
        Ok(Self {
            scheme: raw.scheme,
            label: raw.label,
            labels: raw.labels,
            can,
            requests: raw.requests,
            ignores_case: raw.ignores_case,
            local_path: raw.local_path,
            fields,
            groups,
            remove_note: raw.remove_note,
            remove_notes: raw.remove_notes,
        })
    }

    /// The `remove_note` in `language`, or the general one.
    pub fn remove_note_in(&self, language: &str) -> Option<&str> {
        let note = self.remove_note.as_deref()?;
        Some(name_in(&self.remove_notes, language).unwrap_or(note))
    }

    /// The label in `language`, or the general one.
    pub fn label_in(&self, language: &str) -> &str {
        name_in(&self.labels, language).unwrap_or(&self.label)
    }

    /// The settings to send for the values the user gave
    /// ([`check_settings`](crate::form::check_settings)).
    pub fn settings(
        &self,
        given: &BTreeMap<String, Value>,
    ) -> Result<BTreeMap<String, Value>, (&Field, SettingProblem)> {
        check_settings(&self.fields, given)
    }
}

/// Plain text of one line: nothing that changes how the text around it looks.
fn is_valid_note(note: &str) -> bool {
    is_plain_text(note, MAX_NOTE)
}

#[allow(clippy::trivially_copy_pass_by_ref)] // what serde calls
fn is_false(value: &bool) -> bool {
    !value
}

#[allow(clippy::trivially_copy_pass_by_ref)] // what serde calls
fn is_zero(value: &u64) -> bool {
    *value == 0
}

/// Which place a request is about: part of all parameters, and all of those of
/// `filesystem.connect`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Place {
    pub scheme: String,
    /// `None` when the file system has no fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<Connection>,
}

/// A saved connection.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Connection {
    pub id: String,
    #[serde(default)]
    pub settings: BTreeMap<String, Value>,
}

/// Parameters of the methods that need nothing but a path.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PathParams {
    #[serde(flatten)]
    pub place: Place,
    pub path: String,
}

/// A partial result of `filesystem.list`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Entries {
    pub entries: Vec<Entry>,
}

/// An entry of a folder. Build one with [`Entry::file`], [`Entry::folder`] or
/// [`Entry::link`] and struct update syntax.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub folder: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// The size is only about right.
    #[serde(default, skip_serializing_if = "is_false")]
    pub estimated: bool,
    /// Seconds since 1970.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attributes: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub broken: bool,
}

impl Entry {
    pub fn file(name: &str, size: u64) -> Self {
        Self {
            name: name.to_owned(),
            size: Some(size),
            ..Self::default()
        }
    }

    pub fn folder(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            folder: true,
            ..Self::default()
        }
    }

    pub fn link(name: &str, target: &str) -> Self {
        Self {
            name: name.to_owned(),
            link: Some(target.to_owned()),
            ..Self::default()
        }
    }
}

/// Result of `filesystem.list` (which may also be `null`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListReply {
    /// Less than the manifest says is possible here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can: Option<Vec<String>>,
}

/// Parameters of `filesystem.read`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReadParams {
    #[serde(flatten)]
    pub place: Place,
    pub path: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub offset: u64,
    /// `None`: to the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub length: Option<u64>,
    /// Where to put the file instead of sending it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_path: Option<String>,
}

/// Parameters of `filesystem.write`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WriteParams {
    #[serde(flatten)]
    pub place: Place,
    pub path: String,
    /// `Some`: keep this many bytes and write after them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
    /// The file must not exist.
    #[serde(default, skip_serializing_if = "is_false")]
    pub new: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// The contents, instead of the input stream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_path: Option<String>,
}

/// Result of `filesystem.read` and `filesystem.write`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Length {
    pub length: u64,
}

/// Parameters of `filesystem.remove`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RemoveParams {
    #[serde(flatten)]
    pub place: Place,
    pub path: String,
    /// It is a folder (not a link to one).
    #[serde(default, skip_serializing_if = "is_false")]
    pub folder: bool,
}

/// Parameters of `filesystem.rename` and `filesystem.copy`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TargetParams {
    #[serde(flatten)]
    pub place: Place,
    pub path: String,
    pub to: String,
}

/// Parameters of `filesystem.set`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SetParams {
    #[serde(flatten)]
    pub place: Place,
    pub path: String,
    /// Seconds since 1970.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<u32>,
}

/// Result of `filesystem.space`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Space {
    pub available: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const GOOD: &str = "scheme = 'mail-1'\nlabel = 'Mail'\ncan = ['write', 'rename', 'fly']\n\
        [[fields]]\nkey = 'server'\ntype = 'text'\nlabel = 'Server'\nrequired = true\n\
        [[fields]]\nkey = 'port'\ntype = 'number'\nlabel = 'Port'\ndefault = 993\nmin = 1\nmax = 65535\n\
        [[fields]]\nkey = 'mode'\ntype = 'choice'\nlabel = 'Mode'\nchoices = [{ value = 'a', label = 'A' }]\n\
        [[fields]]\nkey = 'all'\ntype = 'bool'\nlabel = 'All'\n\
        [[fields]]\nkey = 'password'\ntype = 'secret'\nlabel = 'Password'\n";

    fn parse(text: &str) -> Result<FileSystemType, ManifestError> {
        FileSystemType::from_details(&toml::from_str(text).unwrap())
    }

    #[test]
    fn bad_types_are_refused() {
        let good = parse(GOOD).unwrap();
        assert_eq!(good.requests, Requests::One);
        assert_eq!(
            good.can.into_iter().collect::<Vec<_>>(),
            [Ability::Write, Ability::Rename]
        );
        for (from, to, key) in [
            ("'mail-1'", "'Mail'", "scheme"),
            ("'mail-1'", "'1mail'", "scheme"),
            ("'mail-1'", "'a.b'", "scheme"),
            ("'mail-1'", "''", "scheme"),
            ("'Mail'", "''", "label"),
            ("'rename', ", "", "can"),
            ("'server'", "'port'", "key"),
            ("'server'", "'Server'", "key"),
            ("'text'", "'date'", "type"),
            ("default = 993", "default = 0", "default"),
            ("default = 993", "default = 'x'", "default"),
            ("min = 1\n", "min = 70000\n", "min"),
            ("'number'", "'text'", "min"),
            ("choices = [{ value = 'a', label = 'A' }]", "", "choices"),
            ("{ value = 'a', label = 'A' }", "", "choices"),
            ("'bool'", "'bool'\nchoices = []", "choices"),
            ("'secret'", "'secret'\ndefault = 'x'", "default"),
        ] {
            assert!(GOOD.contains(from), "{from}");
            match parse(&GOOD.replacen(from, to, 1)) {
                Err(ManifestError::Invalid { key: found, .. }) => assert_eq!(found, key, "{to}"),
                other => panic!("{to}: {other:?}"),
            }
        }
        assert!(parse("scheme = 'x'\nlabel = 'X'\nrequests = 'two'").is_err());
    }

    #[test]
    fn what_deleting_means_is_short_plain_text() {
        let with = |more: &str| parse(&format!("scheme = 'x'\nlabel = 'X'\n{more}"));
        let good = with(
            "can = ['remove', 'remove_folder']\nremove_note = 'Only <marked>.'\n\
             remove_notes = { pl = 'Tylko oznaczone.' }",
        )
        .unwrap();
        assert_eq!(good.remove_note_in("de"), Some("Only <marked>."));
        assert_eq!(good.remove_note_in("pl"), Some("Tylko oznaczone."));
        let long = format!(
            "can = ['remove']\nremove_note = '{}'",
            "a".repeat(MAX_NOTE + 1)
        );
        for (text, key) in [
            ("can = ['remove_folder']", "can"),
            ("remove_note = 'x'", "remove_note"),
            ("can = ['remove']\nremove_note = ''", "remove_note"),
            (
                "can = ['remove']\nremove_note = \"two\\nlines\"",
                "remove_note",
            ),
            (
                "can = ['remove']\nremove_note = \"a\\u202Eb\"",
                "remove_note",
            ),
            (long.as_str(), "remove_note"),
            (
                "can = ['remove']\nremove_notes = { pl = 'x' }",
                "remove_note",
            ),
        ] {
            match with(text) {
                Err(ManifestError::Invalid { key: found, .. }) => assert_eq!(found, key, "{text}"),
                other => panic!("{text}: {other:?}"),
            }
        }
    }

    #[test]
    fn settings_are_checked_and_never_hold_the_secret() {
        let spec = parse(GOOD).unwrap();
        let settings = |value: Value| {
            let given: BTreeMap<String, Value> = serde_json::from_value(value).unwrap();
            spec.settings(&given)
                .map(|settings| json!(settings))
                .map_err(|(field, problem)| (field.key.clone(), problem))
        };
        assert_eq!(
            settings(json!({"server": "x", "password": "secret", "other": 1, "mode": ""})),
            Ok(json!({"server": "x", "port": 993, "all": false}))
        );
        for (given, key, problem) in [
            (json!({}), "server", SettingProblem::Missing),
            (json!({"server": ""}), "server", SettingProblem::Missing),
            (json!({"server": 1}), "server", SettingProblem::Invalid),
            (json!({"server": "a\nb"}), "server", SettingProblem::Invalid),
            (
                json!({"server": "x", "port": 0}),
                "port",
                SettingProblem::Invalid,
            ),
            (
                json!({"server": "x", "mode": "b"}),
                "mode",
                SettingProblem::Invalid,
            ),
            (
                json!({"server": "x", "all": "yes"}),
                "all",
                SettingProblem::Invalid,
            ),
        ] {
            assert_eq!(settings(given), Err((key.to_owned(), problem)));
        }
    }

    #[test]
    fn safe_names_are_valid() {
        for name in ["", ".", "..", "a/b", "a\0b", "a\r\n b", &"ż".repeat(2000)] {
            let safe = safe_name(name);
            assert!(is_valid_entry_name(&safe), "{name:?} became {safe:?}");
            assert!(!safe.chars().any(char::is_control));
        }
        assert_eq!(safe_name("Re: a/b\t.eml"), "Re: a_b_.eml");
        assert_eq!(safe_name("...x"), "...x");
    }
}

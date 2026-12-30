//! `plugin.toml`: what a plugin is and how it is started. The file is
//! untrusted: every value is checked here, except that the program exists
//! inside the plugin's folder, which whoever starts it checks.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::Deserialize;

use crate::PROTOCOL_VERSION;
use crate::archive::{self, ArchiveType};
use crate::command::{self, CommandSpec};
use crate::filesystem::{self, FileSystemType};
use crate::form::{Form, FormSpec};
use crate::metadata::{self, MetadataType};
use crate::viewer::{self, ViewerType};

/// The name of the manifest in the plugin's folder.
pub const FILE_NAME: &str = "plugin.toml";
/// The longest manifest, in bytes.
pub const MAX_MANIFEST: usize = 64 * 1024;

const MAX_ID: usize = 64;
const MAX_NAME: usize = 100;
const MAX_VERSION: usize = 32;
const MAX_NAMES: usize = 200;
const MAX_DESCRIPTION: usize = 500;
const MAX_PATH: usize = 512;
const MAX_ARGS: usize = 32;
const MAX_ARG: usize = 1024;
const MAX_PROVIDES: usize = 64;

/// A checked manifest.
#[derive(Clone, Debug, PartialEq)]
pub struct Manifest {
    /// Safe as the name of a folder on every system.
    pub id: String,
    pub name: String,
    pub version: String,
    /// The name in other languages, by language tag.
    pub names: BTreeMap<String, String>,
    /// Who wrote it, when the manifest says.
    pub author: Option<String>,
    /// What it does, in a sentence or two.
    pub description: Option<String>,
    /// The description in other languages, by language tag.
    pub descriptions: BTreeMap<String, String>,
    program: Option<Program>,
    linux: Option<Program>,
    windows: Option<Program>,
    pub provides: Vec<Provides>,
    /// `[settings]`: the settings page; empty without it.
    pub settings: Form,
}

/// The program of a plugin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Program {
    pub interpreter: Option<Interpreter>,
    /// Relative, with `/`; it cannot name anything outside the plugin's folder
    /// except through a symbolic link.
    pub file: String,
    pub args: Vec<String>,
}

/// The interpreters a manifest may name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interpreter {
    Python3,
}

impl Interpreter {
    /// The name in a manifest.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Python3 => "python3",
        }
    }
}

/// One thing a plugin adds to lcmd.
#[derive(Clone, Debug, PartialEq)]
pub struct Provides {
    /// `archive`, `viewer`, … or a kind this version does not know.
    pub kind: String,
    /// The other keys, which belong to the kind: checked for `archive`
    /// ([`Manifest::archive_types`]), `filesystem` ([`Manifest::file_systems`]) and
    /// `metadata` ([`Manifest::metadata_types`]),
    /// otherwise as they are.
    pub details: toml::Table,
}

/// What is wrong with a manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ManifestError {
    TooLong,
    /// Not UTF-8, not TOML, or a key is missing or of the wrong type.
    Syntax(String),
    /// It speaks another protocol version.
    Protocol(u32),
    /// The value of a key breaks a rule.
    Invalid {
        key: &'static str,
        reason: &'static str,
    },
}

impl fmt::Display for ManifestError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLong => write!(formatter, "longer than {MAX_MANIFEST} bytes"),
            Self::Syntax(error) => formatter.write_str(error),
            Self::Protocol(version) => write!(
                formatter,
                "protocol {version} is not supported (only {PROTOCOL_VERSION})"
            ),
            Self::Invalid { key, reason } => write!(formatter, "{key}: {reason}"),
        }
    }
}

impl std::error::Error for ManifestError {}

#[derive(Deserialize)]
struct RawManifest {
    id: String,
    name: String,
    version: String,
    protocol: u32,
    #[serde(default)]
    names: BTreeMap<String, String>,
    author: Option<String>,
    description: Option<String>,
    #[serde(default)]
    descriptions: BTreeMap<String, String>,
    program: RawPrograms,
    #[serde(default)]
    provides: Vec<RawProvides>,
    settings: Option<FormSpec>,
}

#[derive(Deserialize)]
struct RawPrograms {
    file: Option<String>,
    interpreter: Option<String>,
    args: Option<Vec<String>>,
    linux: Option<RawProgram>,
    windows: Option<RawProgram>,
}

#[derive(Deserialize)]
struct RawProgram {
    file: String,
    interpreter: Option<String>,
    #[serde(default)]
    args: Vec<String>,
}

#[derive(Deserialize)]
struct RawProvides {
    kind: String,
    #[serde(flatten)]
    details: toml::Table,
}

impl Manifest {
    /// Parses and checks a manifest.
    pub fn parse(bytes: &[u8]) -> Result<Self, ManifestError> {
        if bytes.len() > MAX_MANIFEST {
            return Err(ManifestError::TooLong);
        }
        let text =
            std::str::from_utf8(bytes).map_err(|error| ManifestError::Syntax(error.to_string()))?;
        // The version first: another one may have other keys.
        let table: toml::Table = toml::from_str(text).map_err(|error| syntax(&error))?;
        if let Some(version) = table.get("protocol").and_then(toml::Value::as_integer)
            && version != i64::from(PROTOCOL_VERSION)
        {
            return Err(ManifestError::Protocol(
                u32::try_from(version).unwrap_or(u32::MAX),
            ));
        }
        let raw: RawManifest = toml::from_str(text).map_err(|error| syntax(&error))?;
        raw.check()
    }

    /// The program for the system lcmd runs on; `None` when the plugin does not
    /// support it.
    pub fn program(&self) -> Option<&Program> {
        self.program_on(cfg!(windows))
    }

    /// The program on Windows, or elsewhere.
    pub fn program_on(&self, windows: bool) -> Option<&Program> {
        let own = if windows { &self.windows } else { &self.linux };
        own.as_ref().or(self.program.as_ref())
    }

    /// The name in `language` (`pl`, `pt_BR`, `de_AT.UTF-8`), or the general one.
    pub fn name_in(&self, language: &str) -> &str {
        name_in(&self.names, language).unwrap_or(&self.name)
    }

    /// The description in `language`, or the general one.
    pub fn description_in(&self, language: &str) -> Option<&str> {
        name_in(&self.descriptions, language).or(self.description.as_deref())
    }

    /// The kinds of [`Manifest::provides`], sorted, each once.
    pub fn kinds(&self) -> Vec<&str> {
        let mut kinds: Vec<&str> = self
            .provides
            .iter()
            .map(|item| item.kind.as_str())
            .collect();
        kinds.sort_unstable();
        kinds.dedup();
        kinds
    }

    /// The archive types of [`Manifest::provides`].
    pub fn archive_types(&self) -> Vec<ArchiveType> {
        self.provides
            .iter()
            .filter(|item| item.kind == archive::KIND)
            // Checked in `parse`.
            .filter_map(|item| ArchiveType::from_details(&item.details).ok())
            .collect()
    }

    /// The metadata providers of [`Manifest::provides`].
    pub fn metadata_types(&self) -> Vec<MetadataType> {
        self.provides
            .iter()
            .filter(|item| item.kind == metadata::KIND)
            // Checked in `parse`.
            .filter_map(|item| MetadataType::from_details(&item.details).ok())
            .collect()
    }

    /// The commands of [`Manifest::provides`].
    pub fn commands(&self) -> Vec<CommandSpec> {
        self.provides
            .iter()
            .filter(|item| item.kind == command::KIND)
            // Checked in `parse`.
            .filter_map(|item| CommandSpec::from_details(&item.details).ok())
            .collect()
    }

    /// The viewer providers of [`Manifest::provides`].
    pub fn viewer_types(&self) -> Vec<ViewerType> {
        self.provides
            .iter()
            .filter(|item| item.kind == viewer::KIND)
            // Checked in `parse`.
            .filter_map(|item| ViewerType::from_details(&item.details).ok())
            .collect()
    }

    /// The file systems of [`Manifest::provides`].
    pub fn file_systems(&self) -> Vec<FileSystemType> {
        self.provides
            .iter()
            .filter(|item| item.kind == filesystem::KIND)
            // Checked in `parse`.
            .filter_map(|item| FileSystemType::from_details(&item.details).ok())
            .collect()
    }
}

/// The text for `language` (`pl`, `pt_BR`, `de_AT.UTF-8`) of texts by language
/// tag.
pub(crate) fn name_in<'a>(names: &'a BTreeMap<String, String>, language: &str) -> Option<&'a str> {
    let wanted = language
        .split(['.', '@'])
        .next()
        .unwrap_or_default()
        .replace('_', "-");
    let find = |tag: &str| {
        names
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(tag))
            .map(|(_, name)| name.as_str())
    };
    find(&wanted).or_else(|| find(wanted.split('-').next().unwrap_or_default()))
}

fn syntax(error: &toml::de::Error) -> ManifestError {
    ManifestError::Syntax(error.message().to_owned())
}

pub(crate) fn ensure(
    ok: bool,
    key: &'static str,
    reason: &'static str,
) -> Result<(), ManifestError> {
    if ok {
        Ok(())
    } else {
        Err(ManifestError::Invalid { key, reason })
    }
}

impl RawManifest {
    /// The optional texts about the plugin.
    fn check_texts(&self) -> Result<(), ManifestError> {
        ensure(
            self.author.as_deref().is_none_or(is_valid_name),
            "author",
            "empty, too long or with control characters",
        )?;
        ensure(
            self.description.as_deref().is_none_or(is_valid_description),
            "description",
            "empty, too long or with control characters",
        )?;
        ensure(
            self.descriptions.len() <= MAX_NAMES
                && self
                    .descriptions
                    .values()
                    .all(|text| is_valid_description(text)),
            "descriptions",
            "too many, or a text is empty, too long or has control characters",
        )?;
        Ok(())
    }

    fn check(self) -> Result<Manifest, ManifestError> {
        if self.protocol != PROTOCOL_VERSION {
            return Err(ManifestError::Protocol(self.protocol));
        }
        ensure(is_valid_id(&self.id), "id", "not a valid plugin id")?;
        ensure(
            is_valid_name(&self.name),
            "name",
            "empty, too long or with control characters",
        )?;
        ensure(
            (1..=MAX_VERSION).contains(&self.version.len())
                && self
                    .version
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b".+-".contains(&byte)),
            "version",
            "only letters, digits, \".\", \"+\" and \"-\" are allowed",
        )?;
        ensure(self.names.len() <= MAX_NAMES, "names", "too many")?;
        for (tag, name) in &self.names {
            ensure(
                (2..=35).contains(&tag.len())
                    && tag
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'),
                "names",
                "a key is not a language tag",
            )?;
            ensure(
                is_valid_name(name),
                "names",
                "a name is empty, too long or has control characters",
            )?;
        }
        self.check_texts()?;
        let raw = self.program;
        ensure(
            raw.file.is_some() || (raw.interpreter.is_none() && raw.args.is_none()),
            "program",
            "\"file\" is missing",
        )?;
        let program = raw
            .file
            .map(|file| {
                RawProgram {
                    file,
                    interpreter: raw.interpreter,
                    args: raw.args.unwrap_or_default(),
                }
                .check()
            })
            .transpose()?;
        let linux = raw.linux.map(RawProgram::check).transpose()?;
        let windows = raw.windows.map(RawProgram::check).transpose()?;
        ensure(
            program.is_some() || linux.is_some() || windows.is_some(),
            "program",
            "\"file\" is missing",
        )?;
        let provides = check_provides(self.provides)?;
        let settings = self
            .settings
            .map(FormSpec::check)
            .transpose()?
            .unwrap_or_default();
        Ok(Manifest {
            id: self.id,
            name: self.name,
            version: self.version,
            names: self.names,
            author: self.author,
            description: self.description,
            descriptions: self.descriptions,
            program,
            linux,
            windows,
            provides,
            settings,
        })
    }
}

/// Checks the tables of `provides`, those of kinds lcmd knows in detail.
fn check_provides(items: Vec<RawProvides>) -> Result<Vec<Provides>, ManifestError> {
    ensure(items.len() <= MAX_PROVIDES, "provides", "too many")?;
    let mut types = BTreeSet::new();
    let mut schemes = BTreeSet::new();
    let mut tables = BTreeSet::new();
    let mut commands = BTreeSet::new();
    let mut viewers = BTreeSet::new();
    items
        .into_iter()
        .map(|item| {
            ensure(is_valid_id(&item.kind), "provides", "a kind is not valid")?;
            if item.kind == archive::KIND {
                let found = ArchiveType::from_details(&item.details)?;
                ensure(types.insert(found.name), "type", "used twice")?;
            }
            if item.kind == filesystem::KIND {
                let found = FileSystemType::from_details(&item.details)?;
                ensure(schemes.insert(found.scheme), "scheme", "used twice")?;
            }
            if item.kind == metadata::KIND {
                let found = MetadataType::from_details(&item.details)?;
                ensure(tables.insert(found.id), "id", "used twice")?;
            }
            if item.kind == command::KIND {
                let found = CommandSpec::from_details(&item.details)?;
                ensure(
                    commands.insert(found.id),
                    "id",
                    "a command id is used twice",
                )?;
            }
            if item.kind == viewer::KIND {
                let found = ViewerType::from_details(&item.details)?;
                ensure(viewers.insert(found.id), "id", "used twice")?;
            }
            Ok(Provides {
                kind: item.kind,
                details: item.details,
            })
        })
        .collect()
}

impl RawProgram {
    fn check(self) -> Result<Program, ManifestError> {
        let interpreter = match self.interpreter.as_deref() {
            None => None,
            Some("python3") => Some(Interpreter::Python3),
            Some(_) => {
                return Err(ManifestError::Invalid {
                    key: "interpreter",
                    reason: "only \"python3\" is allowed",
                });
            }
        };
        ensure(
            is_inner_path(&self.file),
            "file",
            "not a relative path inside the plugin's folder",
        )?;
        let lower = self.file.to_ascii_lowercase();
        ensure(
            ![".bat", ".cmd"]
                .iter()
                .any(|suffix| lower.ends_with(suffix)),
            "file",
            "batch files are not allowed",
        )?;
        ensure(
            self.args.len() <= MAX_ARGS
                && self
                    .args
                    .iter()
                    .all(|arg| arg.len() <= MAX_ARG && !arg.contains('\0')),
            "args",
            "too many, too long or with a null character",
        )?;
        Ok(Program {
            interpreter,
            file: self.file,
            args: self.args,
        })
    }
}

pub(crate) fn is_valid_name(name: &str) -> bool {
    !name.trim().is_empty()
        && name.chars().count() <= MAX_NAME
        && !name.chars().any(char::is_control)
}

fn is_valid_description(text: &str) -> bool {
    !text.trim().is_empty()
        && text.chars().count() <= MAX_DESCRIPTION
        && !text.chars().any(char::is_control)
}

/// Whether Windows takes `name` (one part of a path) for a device.
fn is_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end();
    let stem = stem.to_ascii_lowercase();
    if ["con", "prn", "aux", "nul", "conin$", "conout$"].contains(&stem.as_str()) {
        return true;
    }
    stem.strip_prefix("com")
        .or_else(|| stem.strip_prefix("lpt"))
        .is_some_and(|rest| {
            let mut chars = rest.chars();
            matches!(chars.next(), Some('0'..='9' | '¹' | '²' | '³')) && chars.next().is_none()
        })
}

/// Whether `id` may be the id of a plugin (and so the name of its folder).
pub fn is_valid_id(id: &str) -> bool {
    (1..=MAX_ID).contains(&id.len())
        && id.starts_with(|first: char| first.is_ascii_lowercase() || first.is_ascii_digit())
        && !id.ends_with('.')
        && !id.contains("..")
        && id.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_.".contains(&byte)
        })
        && !is_device_name(id)
}

/// Whether `path` is relative and stays inside its folder on every system.
fn is_inner_path(path: &str) -> bool {
    (1..=MAX_PATH).contains(&path.len())
        && !path
            .chars()
            .any(|c| c.is_control() || matches!(c, '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        && path
            .split('/')
            .all(|part| !part.is_empty() && !part.ends_with(['.', ' ']) && !is_device_name(part))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"
        id = "org.example.notes"
        name = "Notes"
        version = "1.2.0"
        protocol = 1
        future = true
        [names]
        pl = "Notatki"
        pt-BR = "Notas"
        [program]
        interpreter = "python3"
        file = "lib/notes.py"
        args = ["--quiet"]
        [program.windows]
        file = "bin/notes.exe"
        [[provides]]
        kind = "later"
        [[provides]]
        kind = "archive"
        type = "x"
        label = "X"
        suffixes = [".x"]
        [[provides]]
        kind = "archive"
        type = "y"
        label = "Y"
        mime_types = ["application/x-y"]
        [[provides]]
        kind = "filesystem"
        scheme = "s"
        label = "S"
        [[provides.fields]]
        key = "server"
        type = "text"
        label = "Server"
        [[provides]]
        kind = "filesystem"
        scheme = "t"
        label = "T"
    "#;

    #[test]
    fn a_complete_manifest_is_read() {
        let manifest = Manifest::parse(GOOD.as_bytes()).unwrap();
        assert_eq!(manifest.id, "org.example.notes");
        assert_eq!(manifest.kinds(), ["archive", "filesystem", "later"]);
        assert!(manifest.provides[1].details.contains_key("suffixes"));
        assert!(!manifest.provides[1].details.contains_key("kind"));
        let types = manifest.archive_types();
        assert_eq!(types.len(), 2);
        assert_eq!(types[1].name, "y");
        let places = manifest.file_systems();
        assert_eq!(places.len(), 2);
        assert_eq!(places[0].fields[0].key, "server");
        let unix = manifest.program_on(false).unwrap();
        assert_eq!(unix.interpreter, Some(Interpreter::Python3));
        assert_eq!(unix.args, ["--quiet"]);
        let windows = manifest.program_on(true).unwrap();
        assert_eq!(windows.interpreter, None);
        assert_eq!(windows.file, "bin/notes.exe");
        assert_eq!(manifest.name_in("pl_PL.UTF-8"), "Notatki");
        assert_eq!(manifest.name_in("pt_BR"), "Notas");
        assert_eq!(manifest.name_in("pt"), "Notes");
        assert_eq!(manifest.name_in(""), "Notes");
    }

    #[test]
    fn bad_values_are_refused() {
        for (from, to, key) in [
            ("org.example.notes", "Org.Example", "id"),
            ("org.example.notes", "../x", "id"),
            ("org.example.notes", "a..b", "id"),
            ("org.example.notes", "nul.x", "id"),
            ("org.example.notes", "com1", "id"),
            ("org.example.notes", "", "id"),
            ("\"Notes\"", "\"a\\u0007b\"", "name"),
            ("1.2.0", "1 2", "version"),
            ("pl =", "\"p l\" =", "names"),
            ("\"python3\"", "\"bash\"", "interpreter"),
            ("lib/notes.py", "../notes.py", "file"),
            ("lib/notes.py", "/bin/sh", "file"),
            ("lib/notes.py", "C:/x.exe", "file"),
            ("lib/notes.py", "lib//x", "file"),
            ("lib/notes.py", "./x", "file"),
            ("lib/notes.py", "", "file"),
            ("lib/notes.py", "run.BAT", "file"),
            ("bin/notes.exe", "bin/nul", "file"),
            ("--quiet", "a\\u0000b", "args"),
            ("\"later\"", "\"Meta data\"", "provides"),
            ("\".x\"", "\"x\"", "suffixes"),
            ("\"y\"", "\"x\"", "type"),
            ("\"t\"", "\"s\"", "scheme"),
        ] {
            assert!(GOOD.contains(from), "{from}");
            match Manifest::parse(GOOD.replacen(from, to, 1).as_bytes()) {
                Err(ManifestError::Invalid { key: found, .. }) => assert_eq!(found, key, "{to}"),
                other => panic!("{to}: {other:?}"),
            }
        }
        // A backslash in a literal string, so that it arrives.
        let text = GOOD.replacen("\"lib/notes.py\"", r"'..\notes.py'", 1);
        assert!(Manifest::parse(text.as_bytes()).is_err());
    }

    #[test]
    fn another_protocol_missing_keys_and_long_files_are_named() {
        let text = "protocol = 2\nsomething = \"else\"";
        assert_eq!(
            Manifest::parse(text.as_bytes()),
            Err(ManifestError::Protocol(2))
        );
        assert!(matches!(
            Manifest::parse(b"id = \"x\""),
            Err(ManifestError::Syntax(_))
        ));
        assert!(matches!(
            Manifest::parse(b"\xff\xfe"),
            Err(ManifestError::Syntax(_))
        ));
        assert_eq!(
            Manifest::parse(&vec![b'#'; MAX_MANIFEST + 1]),
            Err(ManifestError::TooLong)
        );
        let no_file = GOOD.replacen("file = \"lib/notes.py\"", "", 1);
        assert!(Manifest::parse(no_file.as_bytes()).is_err());
    }
}

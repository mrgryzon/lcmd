//! Writing archives: what a type can (`can`, `encrypts` and `levels` in the
//! manifest), and the parameters and changes of `archive.write`.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::manifest::{ManifestError, ensure};
use crate::message::Source;

/// Writes an archive anew ([`WriteParams`], and a [`Change`] in each line of
/// the input stream).
pub const WRITE: &str = "archive.write";

/// The highest number of a level.
pub const MAX_LEVEL: u32 = 1000;

const MAX_WORDS: usize = 64;

/// What a type can write: the words of `can`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Ability {
    /// Make a new archive.
    Create,
    /// Add files and folders to an archive, and replace files.
    Add,
    /// Delete members.
    Delete,
    /// Rename and move members inside the archive.
    Rename,
    /// Store symbolic links, in what the other words allow.
    Links,
}

impl Ability {
    /// Every ability.
    pub const ALL: &[Self] = &[
        Self::Create,
        Self::Add,
        Self::Delete,
        Self::Rename,
        Self::Links,
    ];

    /// The word in a manifest.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Add => "add",
            Self::Delete => "delete",
            Self::Rename => "rename",
            Self::Links => "links",
        }
    }
}

/// The levels of compression to choose from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Levels {
    pub min: u32,
    pub max: u32,
    pub default: u32,
}

/// What the manifest says about writing a type.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Writing {
    /// Empty: read-only.
    pub can: BTreeSet<Ability>,
    /// Takes a password for what it writes.
    pub encrypts: bool,
    pub levels: Option<Levels>,
}

impl Writing {
    pub fn can(&self, ability: Ability) -> bool {
        self.can.contains(&ability)
    }

    /// Whether an archive that exists can be changed.
    pub fn changes(&self) -> bool {
        [Ability::Add, Ability::Delete, Ability::Rename]
            .iter()
            .any(|ability| self.can(*ability))
    }
}

/// The keys of the manifest.
#[derive(Deserialize)]
pub(crate) struct RawWriting {
    #[serde(default)]
    can: Vec<String>,
    #[serde(default)]
    encrypts: bool,
    #[serde(default)]
    levels: Option<[u32; 3]>,
}

impl RawWriting {
    /// `named`: the type has a suffix to name new archives with.
    pub(crate) fn check(&self, named: bool) -> Result<Writing, ManifestError> {
        ensure(self.can.len() <= MAX_WORDS, "can", "too many words")?;
        // Unknown words are for a later lcmd.
        let can: BTreeSet<Ability> = Ability::ALL
            .iter()
            .copied()
            .filter(|ability| self.can.iter().any(|word| word == ability.as_str()))
            .collect();
        ensure(
            named || !can.contains(&Ability::Create),
            "can",
            "a type that can create archives needs suffixes",
        )?;
        let levels = self
            .levels
            .map(|[min, max, default]| Levels { min, max, default });
        ensure(
            levels.is_none_or(|levels| {
                levels.min < levels.max
                    && (levels.min..=levels.max).contains(&levels.default)
                    && levels.max <= MAX_LEVEL
            }),
            "levels",
            "not the lowest, the highest and the default level",
        )?;
        Ok(Writing {
            can,
            encrypts: self.encrypts,
            levels,
        })
    }
}

/// Parameters of `archive.write`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteParams {
    #[serde(rename = "type")]
    pub kind: String,
    /// The archive to change, always with a `path`; `None`: a new one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
    /// The path of the file to write, which does not exist yet.
    pub output: String,
    /// The number of changes in the input stream.
    pub changes: u64,
    /// The bytes of all files to add.
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<u32>,
    /// Encrypt what is added, with the password the plugin asks for.
    #[serde(default, skip_serializing_if = "is_false")]
    pub encrypt: bool,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // what serde calls
fn is_false(value: &bool) -> bool {
    !value
}

/// A line of the input stream of `archive.write`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "change", rename_all = "lowercase")]
pub enum Change {
    Delete(Target),
    Rename(Renaming),
    Add(Addition),
}

/// A member that is in the archive.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub name: String,
    /// The `id` it was listed with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub folder: bool,
}

/// A member that gets another name.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Renaming {
    #[serde(flatten)]
    pub target: Target,
    /// The whole new name.
    pub to: String,
}

/// A member to add: a file (with `path` and `size`), a folder or a link.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Addition {
    pub name: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub folder: bool,
    /// The target of a symbolic link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// The file with the data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// Seconds since 1970.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<u32>,
    /// A member with this name is in the archive and goes.
    #[serde(default, skip_serializing_if = "is_false")]
    pub replace: bool,
    /// The `id` that one was listed with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

#[cfg(test)]
mod tests {
    use crate::archive::ArchiveType;

    use super::*;

    fn parse(keys: &str) -> Result<Writing, ManifestError> {
        let table =
            format!("type = 'x'\nlabel = 'X'\nmime_types = ['a/b']\nsuffixes = ['.x']\n{keys}");
        ArchiveType::from_details(&toml::from_str(&table).unwrap()).map(|spec| spec.writing)
    }

    #[test]
    fn a_type_writes_only_what_it_says() {
        assert_eq!(parse("").unwrap(), Writing::default());
        let writing = parse("can = ['add', 'fold', 'create']\nlevels = [0, 9, 5]").unwrap();
        assert!(writing.can(Ability::Add) && writing.can(Ability::Create));
        assert!(!writing.can(Ability::Delete) && writing.changes() && !writing.encrypts);
        assert_eq!(writing.levels.unwrap().default, 5);
        assert!(!parse("can = ['create', 'links']").unwrap().changes());
        for levels in ["[5, 5, 5]", "[9, 0, 5]", "[1, 9, 0]", "[0, 1001, 5]"] {
            let error = parse(&format!("levels = {levels}")).unwrap_err();
            assert!(matches!(
                error,
                ManifestError::Invalid { key: "levels", .. }
            ));
        }
        for bad in ["levels = [1, 2]", "levels = [-1, 2, 0]", "can = 'add'"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        let many = format!("can = [{}]", "'x',".repeat(65));
        assert!(parse(&many).is_err());
    }

    #[test]
    fn a_new_archive_needs_a_suffix() {
        let table = "type = 'x'\nlabel = 'X'\nmime_types = ['a/b']\ncan = ['create']";
        assert!(ArchiveType::from_details(&toml::from_str(table).unwrap()).is_err());
    }
}

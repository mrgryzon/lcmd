//! The settings of archive browsing (`[archives]` of the configuration file),
//! which the readers consult: limits, and the code page of old ZIP names. The
//! settings file and its schema are in `lcmd-core`, which re-exports these types.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::code_page::CodePage;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ArchivesConfig {
    pub enabled: bool,
    /// Enter on an archive browses it (otherwise it opens in the default application).
    pub enter_to_browse: bool,
    /// Enter on a file inside an archive asks before extracting it to a
    /// temporary folder and opening it.
    pub confirm_open: bool,
    /// Thumbnails of images inside archives and disk images (Thumbnails view).
    pub thumbnails: bool,
    pub max_preview_bytes: u64,
    /// Optional cap on one member while browsing, in bytes; 0 (the default)
    /// sets none. See [`ArchivesConfig::entry_cap`].
    pub max_entry_bytes: u64,
    /// Optional cap on all members of an archive together while browsing, in
    /// bytes; 0 (the default) sets none. See [`ArchivesConfig::total_cap`].
    pub max_total_bytes: u64,
    /// What a member may unpack to relative to its compressed size (or to the
    /// archive size), and all members together relative to the archive size.
    pub max_compression_ratio: u64,
    pub max_entries: usize,
    pub max_nested_depth: usize,
    /// The code page of ZIP member names stored without the UTF-8 flag (old
    /// archives made by DOS and Windows tools), and of RAR member names 7-Zip
    /// lists as stored bytes (RAR 2.x and older, see [`crate::rar`]).
    /// The key keeps its name for compatibility. See
    /// [`ArchivesConfig::zip_code_page`].
    pub zip_name_encoding: ZipNameEncoding,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl Default for ArchivesConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            enter_to_browse: true,
            confirm_open: true,
            thumbnails: true,
            max_preview_bytes: 10 * 1024 * 1024,
            max_entry_bytes: 0,
            max_total_bytes: 0,
            max_compression_ratio: 1000,
            max_entries: 1_000_000,
            max_nested_depth: 8,
            zip_name_encoding: ZipNameEncoding::Auto,
            extra: BTreeMap::new(),
        }
    }
}

impl ArchivesConfig {
    /// The user's cap on the size of one member while browsing (`max_entry_bytes`),
    /// `None` when it is 0: then only the compression ratio bounds a member.
    #[must_use]
    pub fn entry_cap(&self) -> Option<u64> {
        (self.max_entry_bytes != 0).then_some(self.max_entry_bytes)
    }

    /// The user's cap on all members of an archive together while browsing
    /// (`max_total_bytes`), `None` when it is 0: then only the compression
    /// ratio against the archive size bounds the total.
    #[must_use]
    pub fn total_cap(&self) -> Option<u64> {
        (self.max_total_bytes != 0).then_some(self.max_total_bytes)
    }

    /// The code page ZIP member names without the UTF-8 flag are decoded
    /// with: the configured one, or for [`ZipNameEncoding::Auto`] the one DOS
    /// used with the interface language ([`CodePage::for_language`]; 437
    /// before the application set the language, as in core tests).
    #[must_use]
    pub fn zip_code_page(&self) -> CodePage {
        self.zip_name_encoding.code_page().unwrap_or_else(|| {
            crate::i18n::language().map_or(CodePage::Cp437, CodePage::for_language)
        })
    }
}

/// `archives.zip_name_encoding`: `auto` or a DOS code page (`cp437`,
/// `cp852`, …). Unknown values in the file fall back to
/// [`ZipNameEncoding::Auto`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZipNameEncoding {
    Cp437,
    Cp737,
    Cp775,
    Cp850,
    Cp852,
    Cp855,
    Cp857,
    Cp860,
    Cp861,
    Cp862,
    Cp863,
    Cp865,
    Cp866,
    Cp869,
    /// From the interface language. Also the fallback for unknown values.
    #[default]
    #[serde(other)]
    Auto,
}

impl ZipNameEncoding {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Cp437 => "cp437",
            Self::Cp737 => "cp737",
            Self::Cp775 => "cp775",
            Self::Cp850 => "cp850",
            Self::Cp852 => "cp852",
            Self::Cp855 => "cp855",
            Self::Cp857 => "cp857",
            Self::Cp860 => "cp860",
            Self::Cp861 => "cp861",
            Self::Cp862 => "cp862",
            Self::Cp863 => "cp863",
            Self::Cp865 => "cp865",
            Self::Cp866 => "cp866",
            Self::Cp869 => "cp869",
        }
    }

    /// The fixed code page; `None` for [`Self::Auto`].
    #[must_use]
    pub fn code_page(self) -> Option<CodePage> {
        Some(match self {
            Self::Auto => return None,
            Self::Cp437 => CodePage::Cp437,
            Self::Cp737 => CodePage::Cp737,
            Self::Cp775 => CodePage::Cp775,
            Self::Cp850 => CodePage::Cp850,
            Self::Cp852 => CodePage::Cp852,
            Self::Cp855 => CodePage::Cp855,
            Self::Cp857 => CodePage::Cp857,
            Self::Cp860 => CodePage::Cp860,
            Self::Cp861 => CodePage::Cp861,
            Self::Cp862 => CodePage::Cp862,
            Self::Cp863 => CodePage::Cp863,
            Self::Cp865 => CodePage::Cp865,
            Self::Cp866 => CodePage::Cp866,
            Self::Cp869 => CodePage::Cp869,
        })
    }
}

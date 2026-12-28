//! What each pack format can really do, how the dialog options map onto the
//! available writers, and the validation done before a pack job starts.
//!
//! Writers: `zip` (deflate, also encrypted with AES-256 or `ZipCrypto`), `flate2`,
//! `bzip2`, `liblzma` and `zstd` for tar streams, and the external `7z` tool for
//! 7z archives. Passwords reach `7z` only through its standard input.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::archive::{PackFormat, PackOptions};
use crate::i18n::gettext;
use crate::n_;
use crate::vfs::FsKind;
use crate::vfs::archive::ArchiveVfs;
use crate::vfs::archive::rewritable::Writing;

pub use lcmd_vfs::secret::{Password, wipe};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Encryption {
    #[default]
    None,
    /// Legacy zip encryption; weak and breakable with known plaintext.
    ZipCrypto,
    Aes256,
    /// Whatever the archive type of a plugin does with a password.
    Own,
}

impl Encryption {
    /// A message id: translate it with `gettext` where it is shown.
    pub fn label(self) -> &'static str {
        match self {
            Self::None => n_!("None"),
            Self::ZipCrypto => n_!("ZipCrypto (weak)"),
            Self::Aes256 => "AES-256",
            // Translators: a choice of encryption for a new archive, next to "None": it gets a password.
            Self::Own => n_!("With a password"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LevelPreset {
    /// A message id: translate it with `gettext` where it is shown.
    pub name: &'static str,
    pub level: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LevelSpec {
    pub min: u32,
    pub max: u32,
    pub default: u32,
    pub presets: &'static [LevelPreset],
}

impl LevelSpec {
    pub fn clamp(&self, level: u32) -> u32 {
        level.clamp(self.min, self.max)
    }
}

const fn preset(name: &'static str, level: u32) -> LevelPreset {
    LevelPreset { name, level }
}

const ZIP_LEVELS: LevelSpec = LevelSpec {
    min: 0,
    max: 9,
    default: 6,
    presets: &[
        preset(n_!("Store (no compression)"), 0),
        preset(n_!("Fastest"), 1),
        preset(n_!("Normal"), 6),
        preset(n_!("Maximum"), 9),
    ],
};
const GZIP_LEVELS: LevelSpec = LevelSpec {
    min: 1,
    max: 9,
    default: 6,
    presets: &[
        preset(n_!("Fastest"), 1),
        preset(n_!("Normal"), 6),
        preset(n_!("Best"), 9),
    ],
};
const BZIP2_LEVELS: LevelSpec = LevelSpec {
    min: 1,
    max: 9,
    default: 9,
    presets: &[
        preset(n_!("Fastest"), 1),
        preset(n_!("Normal"), 6),
        preset(n_!("Best"), 9),
    ],
};
const XZ_LEVELS: LevelSpec = LevelSpec {
    min: 0,
    max: 9,
    default: 6,
    presets: &[
        preset(n_!("Fastest"), 0),
        preset(n_!("Fast"), 3),
        preset(n_!("Normal"), 6),
        preset(n_!("Best"), 9),
    ],
};
const ZSTD_LEVELS: LevelSpec = LevelSpec {
    min: 1,
    max: 22,
    default: 3,
    presets: &[
        preset(n_!("Fastest"), 1),
        preset(n_!("Normal"), 3),
        preset(n_!("High"), 9),
        preset(n_!("Maximum"), 19),
        preset(n_!("Ultra (22, slow, much memory)"), 22),
    ],
};
const SEVEN_ZIP_LEVELS: LevelSpec = LevelSpec {
    min: 0,
    max: 9,
    default: 5,
    presets: &[
        preset(n_!("Store (no compression)"), 0),
        preset(n_!("Fastest"), 1),
        preset(n_!("Fast"), 3),
        preset(n_!("Normal"), 5),
        preset(n_!("Maximum"), 7),
        preset(n_!("Ultra"), 9),
    ],
};

/// The options a format supports. The dialog shows exactly these.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FormatCaps {
    pub level: Option<LevelSpec>,
    /// xz "extreme" modifier.
    pub extreme: bool,
    /// Offered encryption methods; always starts with `None`.
    pub encryption: &'static [Encryption],
    pub encrypt_names: bool,
    pub solid: bool,
    pub multithread: bool,
    pub volumes: bool,
}

const NO_ENCRYPTION: &[Encryption] = &[Encryption::None];
const ZIP_ENCRYPTION: &[Encryption] =
    &[Encryption::None, Encryption::ZipCrypto, Encryption::Aes256];
const SEVEN_ZIP_ENCRYPTION: &[Encryption] = &[Encryption::None, Encryption::Aes256];
const PLUGIN_ENCRYPTION: &[Encryption] = &[Encryption::None, Encryption::Own];

impl From<&Writing> for FormatCaps {
    /// What the manifest of a plugin says about an archive type.
    fn from(writing: &Writing) -> Self {
        Self {
            level: writing.levels.map(|levels| LevelSpec {
                min: levels.min,
                max: levels.max,
                default: levels.default,
                // What the levels mean only the plugin knows.
                presets: &[],
            }),
            extreme: false,
            encryption: if writing.encrypts {
                PLUGIN_ENCRYPTION
            } else {
                NO_ENCRYPTION
            },
            encrypt_names: false,
            solid: false,
            multithread: false,
            volumes: false,
        }
    }
}

/// Who writes a [`PackType`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PackWriter {
    BuiltIn(PackFormat),
    /// The archive type of a plugin.
    Plugin(FsKind),
}

/// One choice of archive type in the Pack dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackType {
    /// Its key in the configuration.
    pub id: String,
    /// Ready to be shown.
    pub label: String,
    /// With its dot; empty for an archive type of a plugin that goes by the
    /// content only.
    pub suffix: String,
    pub caps: FormatCaps,
    pub writer: PackWriter,
}

impl PackType {
    fn built_in(format: PackFormat, have_7z: bool) -> Self {
        Self {
            id: format.id().to_owned(),
            label: gettext(format.label()),
            suffix: format.suffix().to_owned(),
            caps: format.caps(have_7z),
            writer: PackWriter::BuiltIn(format),
        }
    }

    /// The types that can be created now, in display order: the built-in ones
    /// ([`PackFormat::creatable`]), then those of the plugins in use.
    pub fn creatable(have_7z: bool, archives: &ArchiveVfs) -> Vec<Self> {
        let built_in = PackFormat::creatable(have_7z)
            .into_iter()
            .map(|format| Self::built_in(format, have_7z));
        let plugins = archives.creators().map(|(format, writing)| Self {
            id: format.kind().to_string(),
            label: format.label().into_owned(),
            suffix: format
                .suffixes()
                .iter()
                .next()
                .unwrap_or_default()
                .to_owned(),
            caps: writing.into(),
            writer: PackWriter::Plugin(format.kind()),
        });
        built_in.chain(plugins).collect()
    }

    /// How many bytes at the end of `name` say that it is an archive of this
    /// type: its suffix or a common short form of it, in any case. `None` when
    /// the name says nothing of the kind.
    #[must_use]
    pub fn ending_of(&self, name: &str) -> Option<usize> {
        let short: &[&str] = match self.writer {
            PackWriter::BuiltIn(PackFormat::TarGz) => &[".tgz"],
            PackWriter::BuiltIn(PackFormat::TarBz2) => &[".tbz2", ".tbz"],
            PackWriter::BuiltIn(PackFormat::TarXz) => &[".txz"],
            PackWriter::BuiltIn(PackFormat::TarZst) => &[".tzst"],
            _ => &[],
        };
        let name = name.to_ascii_lowercase();
        std::iter::once(self.suffix.as_str())
            .chain(short.iter().copied())
            .filter(|ending| !ending.is_empty() && name.ends_with(&ending.to_ascii_lowercase()))
            .map(str::len)
            .max()
    }

    /// The type of `types` whose ending `name` has, as its place in `types`
    /// and the length of the ending; the longest one, so that "x.tar.gz" is
    /// no "gz".
    #[must_use]
    pub fn named_by(types: &[Self], name: &str) -> Option<(usize, usize)> {
        types
            .iter()
            .enumerate()
            .filter_map(|(index, kind)| Some((index, kind.ending_of(name)?)))
            // The first of equals: built-in formats come before plugins.
            .rev()
            .max_by_key(|&(_, length)| length)
    }
}

impl PackFormat {
    /// Formats the dialog may offer, in display order.
    pub fn creatable(have_7z: bool) -> Vec<Self> {
        let mut formats = vec![Self::Zip];
        if have_7z {
            formats.push(Self::SevenZip);
        }
        formats.extend([
            Self::TarGz,
            Self::TarBz2,
            Self::TarXz,
            Self::TarZst,
            Self::Tar,
        ]);
        formats
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Zip => "zip",
            Self::Tar => "tar",
            Self::TarGz => "tar.gz",
            Self::TarBz2 => "tar.bz2",
            Self::TarXz => "tar.xz",
            Self::TarZst => "tar.zst",
            Self::SevenZip => "7z",
            Self::Rar => "rar",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        [
            Self::Zip,
            Self::Tar,
            Self::TarGz,
            Self::TarBz2,
            Self::TarXz,
            Self::TarZst,
            Self::SevenZip,
        ]
        .into_iter()
        .find(|format| format.id() == id)
    }

    /// A message id: translate it with `gettext` where it is shown.
    pub fn label(self) -> &'static str {
        match self {
            Self::Zip => "zip",
            Self::Tar => n_!("tar (no compression)"),
            Self::TarGz => "tar.gz",
            Self::TarBz2 => "tar.bz2",
            Self::TarXz => "tar.xz",
            Self::TarZst => "tar.zst",
            Self::SevenZip => "7z",
            Self::Rar => "rar",
        }
    }

    pub fn suffix(self) -> &'static str {
        match self {
            Self::Zip => ".zip",
            Self::Tar => ".tar",
            Self::TarGz => ".tar.gz",
            Self::TarBz2 => ".tar.bz2",
            Self::TarXz => ".tar.xz",
            Self::TarZst => ".tar.zst",
            Self::SevenZip => ".7z",
            Self::Rar => ".rar",
        }
    }

    pub fn caps(self, have_7z: bool) -> FormatCaps {
        let plain = FormatCaps {
            level: None,
            extreme: false,
            encryption: NO_ENCRYPTION,
            encrypt_names: false,
            solid: false,
            multithread: false,
            volumes: false,
        };
        // Every format the caps describe is written without 7z except 7z
        // itself, which `creatable` offers only when 7z is installed.
        let _ = have_7z;
        match self {
            Self::Zip => FormatCaps {
                level: Some(ZIP_LEVELS),
                encryption: ZIP_ENCRYPTION,
                ..plain
            },
            Self::TarGz => FormatCaps {
                level: Some(GZIP_LEVELS),
                ..plain
            },
            Self::TarBz2 => FormatCaps {
                level: Some(BZIP2_LEVELS),
                ..plain
            },
            Self::TarXz => FormatCaps {
                level: Some(XZ_LEVELS),
                extreme: true,
                ..plain
            },
            Self::TarZst => FormatCaps {
                level: Some(ZSTD_LEVELS),
                ..plain
            },
            Self::SevenZip => FormatCaps {
                level: Some(SEVEN_ZIP_LEVELS),
                encryption: SEVEN_ZIP_ENCRYPTION,
                encrypt_names: true,
                solid: true,
                multithread: true,
                volumes: true,
                ..plain
            },
            Self::Tar | Self::Rar => plain,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PackOptionsError {
    NotCreatable,
    PasswordRequired,
    EncryptionUnsupported,
    NeedsSevenZip,
    NamesUnsupported,
    NamesNeedEncryption,
    VolumesUnsupported,
    VolumeTooSmall,
}

impl std::fmt::Display for PackOptionsError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&match self {
            Self::NotCreatable => gettext("This archive format cannot be created."),
            Self::PasswordRequired => gettext("Enter a password for the encrypted archive."),
            Self::EncryptionUnsupported => gettext("This format does not support that encryption."),
            Self::NeedsSevenZip => {
                gettext("This option needs the 7z program, which was not found.")
            }
            Self::NamesUnsupported => gettext("Only 7z archives can encrypt file names."),
            Self::NamesNeedEncryption => {
                gettext("File names can only be encrypted with a password.")
            }
            Self::VolumesUnsupported => gettext("Only 7z archives can be split into volumes."),
            Self::VolumeTooSmall => gettext("Volumes must be at least 64 KiB."),
        })
    }
}

impl std::error::Error for PackOptionsError {}

/// Problems with the password fields of the dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasswordIssue {
    Empty,
    Mismatch,
}

impl std::fmt::Display for PasswordIssue {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&match self {
            Self::Empty => gettext("Enter a password, or turn encryption off."),
            Self::Mismatch => gettext("The passwords do not match."),
        })
    }
}

/// Checks password and confirmation fields; nothing to check without encryption.
pub fn check_password_fields(
    encryption: Encryption,
    password: &str,
    confirm: &str,
) -> Result<(), PasswordIssue> {
    if encryption == Encryption::None {
        return Ok(());
    }
    if password.is_empty() {
        return Err(PasswordIssue::Empty);
    }
    if password != confirm {
        return Err(PasswordIssue::Mismatch);
    }
    Ok(())
}

pub const MIN_VOLUME_BYTES: u64 = 64 * 1024;

impl Default for PackOptions {
    fn default() -> Self {
        Self {
            format: PackFormat::Zip,
            compression_level: 6,
            extreme: false,
            encryption: Encryption::None,
            password: None,
            encrypt_names: false,
            solid: true,
            multithread: true,
            volume_size: None,
        }
    }
}

impl PackOptions {
    /// Options with the format's default level.
    pub fn for_format(format: PackFormat) -> Self {
        Self {
            format,
            compression_level: format.caps(true).level.map_or(0, |spec| spec.default),
            ..Self::default()
        }
    }

    /// Whether the external `7z` program writes this archive (7z archives; zip
    /// archives, also encrypted ones, are written by the `zip` crate).
    pub fn uses_seven_zip(&self) -> bool {
        self.format == PackFormat::SevenZip
    }

    /// The level clamped into the range of the format.
    pub fn effective_level(&self) -> u32 {
        self.format
            .caps(true)
            .level
            .map_or(self.compression_level, |spec| {
                spec.clamp(self.compression_level)
            })
    }

    pub fn validate(&self, have_7z: bool) -> Result<(), PackOptionsError> {
        if self.format == PackFormat::Rar {
            return Err(PackOptionsError::NotCreatable);
        }
        let caps = self.format.caps(true);
        if self.encryption != Encryption::None {
            if !caps.encryption.contains(&self.encryption) {
                return Err(PackOptionsError::EncryptionUnsupported);
            }
            if self.password.as_ref().is_none_or(Password::is_empty) {
                return Err(PackOptionsError::PasswordRequired);
            }
        }
        if self.encrypt_names {
            if !caps.encrypt_names {
                return Err(PackOptionsError::NamesUnsupported);
            }
            if self.encryption == Encryption::None {
                return Err(PackOptionsError::NamesNeedEncryption);
            }
        }
        if let Some(size) = self.volume_size {
            if !caps.volumes {
                return Err(PackOptionsError::VolumesUnsupported);
            }
            if size < MIN_VOLUME_BYTES {
                return Err(PackOptionsError::VolumeTooSmall);
            }
        }
        if self.uses_seven_zip() && !have_7z {
            return Err(PackOptionsError::NeedsSevenZip);
        }
        Ok(())
    }

    /// Arguments for `7z a` up to and including the archive path and `--`.
    /// The password is never part of them: it is sent on standard input after
    /// the bare `-p` switch.
    pub fn seven_zip_arguments(&self, archive: &Path) -> Vec<OsString> {
        let mut arguments: Vec<OsString> = vec!["a".into()];
        let level = self.effective_level();
        arguments.push("-t7z".into());
        arguments.push(format!("-mx={level}").into());
        arguments.push(format!("-ms={}", on_off(self.solid)).into());
        arguments.push(format!("-mmt={}", on_off(self.multithread)).into());
        if self.encrypt_names && self.encryption != Encryption::None {
            arguments.push("-mhe=on".into());
        }
        if let Some(size) = self.volume_size {
            arguments.push(format!("-v{size}b").into());
        }
        if self.encryption != Encryption::None {
            arguments.push("-p".into());
        }
        arguments.push("-snl".into());
        arguments.push(archive.as_os_str().to_os_string());
        arguments.push("--".into());
        arguments
    }

    /// Bytes to feed to `7z`'s standard input (password and its confirmation).
    pub fn seven_zip_input(&self) -> Option<Vec<u8>> {
        if self.encryption == Encryption::None {
            return None;
        }
        let password = self.password.as_ref()?;
        let mut input = Vec::with_capacity(password.as_bytes().len() * 2 + 2);
        for _ in 0..2 {
            input.extend_from_slice(password.as_bytes());
            input.push(b'\n');
        }
        Some(input)
    }
}

fn on_off(value: bool) -> &'static str {
    if value { "on" } else { "off" }
}

/// Last used options of one format, as stored in the configuration. The
/// password is never stored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PackFormatPrefs {
    pub level: Option<u32>,
    pub extreme: bool,
    pub encryption: Encryption,
    pub encrypt_names: bool,
    pub solid: bool,
    pub multithread: bool,
    /// Volume size in MiB; 0 means a single file.
    pub volume_mib: u32,
}

impl Default for PackFormatPrefs {
    fn default() -> Self {
        Self {
            level: None,
            extreme: false,
            encryption: Encryption::None,
            encrypt_names: false,
            solid: true,
            multithread: true,
            volume_mib: 0,
        }
    }
}

/// The `[pack]` configuration table: last used format and per-format options.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PackConfig {
    pub format: String,
    pub formats: BTreeMap<String, PackFormatPrefs>,
}

impl Default for PackConfig {
    fn default() -> Self {
        Self {
            format: PackFormat::Zip.id().to_owned(),
            formats: BTreeMap::new(),
        }
    }
}

impl PackConfig {
    /// The index in `available` of the type used last, or of the first (ZIP)
    /// when that is not there: no 7-Zip now, or a plugin that is not in use.
    pub fn last_type(&self, available: &[PackType]) -> usize {
        available
            .iter()
            .position(|kind| kind.id == self.format)
            .unwrap_or(0)
    }

    /// The stored options for the type `id`, made valid for what it supports.
    pub fn sanitized_prefs(&self, id: &str, caps: &FormatCaps) -> PackFormatPrefs {
        let mut prefs = self.formats.get(id).cloned().unwrap_or_default();
        prefs.level = caps
            .level
            .map(|spec| spec.clamp(prefs.level.unwrap_or(spec.default)));
        prefs.extreme &= caps.extreme;
        if !caps.encryption.contains(&prefs.encryption) {
            prefs.encryption = Encryption::None;
        }
        prefs.encrypt_names &= caps.encrypt_names && prefs.encryption != Encryption::None;
        if !caps.volumes {
            prefs.volume_mib = 0;
        }
        prefs
    }

    pub fn remember(&mut self, id: &str, prefs: PackFormatPrefs) {
        id.clone_into(&mut self.format);
        self.formats.insert(id.to_owned(), prefs);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encrypted(format: PackFormat, encryption: Encryption) -> PackOptions {
        PackOptions {
            format,
            encryption,
            password: Some(Password::new("pw")),
            ..PackOptions::for_format(format)
        }
    }

    #[test]
    fn level_ranges_per_format() {
        let range = |format: PackFormat| {
            let spec = format.caps(true).level.unwrap();
            (spec.min, spec.max, spec.default)
        };
        assert_eq!(range(PackFormat::Zip), (0, 9, 6));
        assert_eq!(range(PackFormat::TarGz), (1, 9, 6));
        assert_eq!(range(PackFormat::TarBz2), (1, 9, 9));
        assert_eq!(range(PackFormat::TarXz), (0, 9, 6));
        assert_eq!(range(PackFormat::TarZst), (1, 22, 3));
        assert_eq!(range(PackFormat::SevenZip), (0, 9, 5));
        assert!(PackFormat::Tar.caps(true).level.is_none());
        for format in PackFormat::creatable(true) {
            if let Some(spec) = format.caps(true).level {
                assert!(
                    spec.presets
                        .iter()
                        .all(|p| (spec.min..=spec.max).contains(&p.level))
                );
                assert!((spec.min..=spec.max).contains(&spec.default));
            }
        }
    }

    #[test]
    fn caps_show_only_supported_options() {
        let zip = PackFormat::Zip.caps(true);
        assert_eq!(zip.encryption, ZIP_ENCRYPTION);
        assert!(!zip.encrypt_names && !zip.solid && !zip.volumes && !zip.extreme);
        // Encrypted zip archives are written without 7z.
        assert_eq!(PackFormat::Zip.caps(false).encryption, ZIP_ENCRYPTION);
        let seven = PackFormat::SevenZip.caps(true);
        assert_eq!(seven.encryption, SEVEN_ZIP_ENCRYPTION);
        assert!(seven.encrypt_names && seven.solid && seven.multithread && seven.volumes);
        assert!(PackFormat::TarXz.caps(true).extreme);
        assert_eq!(PackFormat::TarGz.caps(true).encryption, NO_ENCRYPTION);
        assert!(PackFormat::Rar.caps(true).level.is_none());
    }

    #[test]
    fn creatable_formats_follow_seven_zip() {
        assert!(PackFormat::creatable(true).contains(&PackFormat::SevenZip));
        assert!(!PackFormat::creatable(false).contains(&PackFormat::SevenZip));
        assert!(!PackFormat::creatable(true).contains(&PackFormat::Rar));
        for format in PackFormat::creatable(true) {
            assert_eq!(PackFormat::from_id(format.id()), Some(format));
        }
    }

    #[test]
    fn validation_rules() {
        assert_eq!(PackOptions::default().validate(false), Ok(()));
        assert_eq!(
            encrypted(PackFormat::Zip, Encryption::Aes256).validate(true),
            Ok(())
        );
        // Encrypted zip archives are written by the zip crate, without 7z.
        assert_eq!(
            encrypted(PackFormat::Zip, Encryption::Aes256).validate(false),
            Ok(())
        );
        assert_eq!(
            encrypted(PackFormat::SevenZip, Encryption::Aes256).validate(false),
            Err(PackOptionsError::NeedsSevenZip)
        );
        let mut options = encrypted(PackFormat::SevenZip, Encryption::Aes256);
        options.password = Some(Password::new(""));
        assert_eq!(
            options.validate(true),
            Err(PackOptionsError::PasswordRequired)
        );
        options.password = None;
        assert_eq!(
            options.validate(true),
            Err(PackOptionsError::PasswordRequired)
        );
        assert_eq!(
            encrypted(PackFormat::SevenZip, Encryption::ZipCrypto).validate(true),
            Err(PackOptionsError::EncryptionUnsupported)
        );
        assert_eq!(
            encrypted(PackFormat::TarGz, Encryption::Aes256).validate(true),
            Err(PackOptionsError::EncryptionUnsupported)
        );
        let mut names = PackOptions::for_format(PackFormat::SevenZip);
        names.encrypt_names = true;
        assert_eq!(
            names.validate(true),
            Err(PackOptionsError::NamesNeedEncryption)
        );
        let mut names = encrypted(PackFormat::Zip, Encryption::Aes256);
        names.encrypt_names = true;
        assert_eq!(
            names.validate(true),
            Err(PackOptionsError::NamesUnsupported)
        );
        let mut volumes = PackOptions::for_format(PackFormat::Zip);
        volumes.volume_size = Some(MIN_VOLUME_BYTES);
        assert_eq!(
            volumes.validate(true),
            Err(PackOptionsError::VolumesUnsupported)
        );
        let mut volumes = PackOptions::for_format(PackFormat::SevenZip);
        volumes.volume_size = Some(10);
        assert_eq!(
            volumes.validate(true),
            Err(PackOptionsError::VolumeTooSmall)
        );
        volumes.volume_size = Some(MIN_VOLUME_BYTES);
        assert_eq!(volumes.validate(true), Ok(()));
        assert_eq!(
            PackOptions::for_format(PackFormat::Rar).validate(true),
            Err(PackOptionsError::NotCreatable)
        );
    }

    #[test]
    fn password_fields() {
        assert_eq!(check_password_fields(Encryption::None, "", "x"), Ok(()));
        assert_eq!(
            check_password_fields(Encryption::Aes256, "", ""),
            Err(PasswordIssue::Empty)
        );
        assert_eq!(
            check_password_fields(Encryption::ZipCrypto, "a", "b"),
            Err(PasswordIssue::Mismatch)
        );
        assert_eq!(check_password_fields(Encryption::Aes256, "a", "a"), Ok(()));
    }

    #[test]
    fn seven_zip_arguments_never_contain_the_password() {
        let mut options = encrypted(PackFormat::SevenZip, Encryption::Aes256);
        options.password = Some(Password::new("hunter2-secret"));
        options.encrypt_names = true;
        options.solid = false;
        options.multithread = false;
        options.compression_level = 7;
        options.volume_size = Some(1_048_576);
        let arguments: Vec<String> = options
            .seven_zip_arguments(Path::new("/tmp/out.7z"))
            .iter()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            arguments,
            [
                "a",
                "-t7z",
                "-mx=7",
                "-ms=off",
                "-mmt=off",
                "-mhe=on",
                "-v1048576b",
                "-p",
                "-snl",
                "/tmp/out.7z",
                "--"
            ]
        );
        assert!(
            !arguments
                .iter()
                .any(|argument| argument.contains("hunter2"))
        );
        assert_eq!(
            options.seven_zip_input().unwrap(),
            b"hunter2-secret\nhunter2-secret\n"
        );
        assert!(!format!("{options:?}").contains("hunter2"));
    }

    #[test]
    fn zip_arguments_and_backend_choice() {
        let plain = PackOptions::for_format(PackFormat::Zip);
        assert!(!plain.uses_seven_zip());
        assert!(plain.seven_zip_input().is_none());
        // Encrypted zip archives no longer need 7z.
        assert!(!encrypted(PackFormat::Zip, Encryption::Aes256).uses_seven_zip());
        assert!(!encrypted(PackFormat::Zip, Encryption::ZipCrypto).uses_seven_zip());
        assert!(PackOptions::for_format(PackFormat::SevenZip).uses_seven_zip());
        assert!(!PackOptions::for_format(PackFormat::TarXz).uses_seven_zip());
    }

    #[test]
    fn effective_level_is_clamped() {
        let mut options = PackOptions::for_format(PackFormat::TarGz);
        options.compression_level = 0;
        assert_eq!(options.effective_level(), 1);
        options.format = PackFormat::TarZst;
        options.compression_level = 99;
        assert_eq!(options.effective_level(), 22);
    }

    #[test]
    fn password_is_redacted_and_wiped() {
        let mut bytes = b"secret".to_vec();
        wipe(&mut bytes);
        assert_eq!(bytes, [0; 6]);
        assert_eq!(
            format!("{:?}", Password::new("secret")),
            "Password(<redacted>)"
        );
    }

    #[test]
    fn config_round_trip_never_stores_passwords_and_is_sanitized() {
        let mut config = PackConfig::default();
        config.remember(
            PackFormat::SevenZip.id(),
            PackFormatPrefs {
                level: Some(9),
                encryption: Encryption::Aes256,
                encrypt_names: true,
                volume_mib: 5,
                ..PackFormatPrefs::default()
            },
        );
        let text = toml::to_string(&config).unwrap();
        assert!(!text.to_lowercase().contains("password"), "{text}");
        let back: PackConfig = toml::from_str(&text).unwrap();
        assert_eq!(back, config);
        let archives = ArchiveVfs::default();
        let last = |config: &PackConfig, have_7z| {
            let types = PackType::creatable(have_7z, &archives);
            types[config.last_type(&types)].writer.clone()
        };
        assert_eq!(last(&back, true), PackWriter::BuiltIn(PackFormat::SevenZip));
        assert_eq!(last(&back, false), PackWriter::BuiltIn(PackFormat::Zip));
        // Without 7z, zip keeps its encryption (written by the zip crate).
        let mut zip = PackConfig::default();
        zip.remember(
            PackFormat::Zip.id(),
            PackFormatPrefs {
                level: Some(40),
                encryption: Encryption::Aes256,
                extreme: true,
                volume_mib: 3,
                ..PackFormatPrefs::default()
            },
        );
        let clean = zip.sanitized_prefs("zip", &PackFormat::Zip.caps(false));
        assert_eq!(clean.encryption, Encryption::Aes256);
        assert_eq!(clean.level, Some(9));
        assert!(!clean.extreme);
        assert_eq!(clean.volume_mib, 0);
        assert_eq!(
            zip.sanitized_prefs("zip", &PackFormat::Zip.caps(true))
                .encryption,
            Encryption::Aes256
        );
        let garbage: PackConfig = toml::from_str("format = \"rar\"\n").unwrap();
        assert_eq!(last(&garbage, true), PackWriter::BuiltIn(PackFormat::Zip));
    }

    /// The caps of plugin types come from the manifest and bound what was stored.
    #[test]
    fn plugin_types_offer_what_their_manifest_says() {
        let mut writing = Writing::default();
        let caps = FormatCaps::from(&writing);
        assert_eq!(caps, PackFormat::Tar.caps(true));
        writing.encrypts = true;
        writing.levels = Some(crate::vfs::archive::rewritable::Levels {
            min: 1,
            max: 30,
            default: 7,
        });
        let caps = FormatCaps::from(&writing);
        let mut config = PackConfig::default();
        let id = "archive/plugin/a/b";
        let prefs = config.sanitized_prefs(id, &caps);
        assert_eq!((prefs.level, prefs.encryption), (Some(7), Encryption::None));
        config.remember(
            id,
            PackFormatPrefs {
                level: Some(99),
                encryption: Encryption::Own,
                ..PackFormatPrefs::default()
            },
        );
        let config: PackConfig = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
        let prefs = config.sanitized_prefs(id, &caps);
        assert_eq!((prefs.level, prefs.encryption), (Some(30), Encryption::Own));
        // Another version of the plugin can do less.
        let prefs = config.sanitized_prefs(id, &PackFormat::Tar.caps(true));
        assert_eq!((prefs.level, prefs.encryption), (None, Encryption::None));
        // No built-in format takes it.
        assert_eq!(
            encrypted(PackFormat::Zip, Encryption::Own).validate(true),
            Err(PackOptionsError::EncryptionUnsupported)
        );
    }

    #[test]
    fn a_name_says_which_type_it_is() {
        fn said<'a>(types: &'a [PackType], name: &'a str) -> Option<(&'a str, &'a str)> {
            PackType::named_by(types, name)
                .map(|(index, length)| (types[index].id.as_str(), &name[name.len() - length..]))
        }
        let types = PackType::creatable(true, &ArchiveVfs::default());
        let named = |name: &'static str| said(&types, name);
        assert_eq!(named("/a/x.tar.gz"), Some(("tar.gz", ".tar.gz")));
        assert_eq!(named("x.TGZ"), Some(("tar.gz", ".TGZ")));
        assert_eq!(named("x.tar"), Some(("tar", ".tar")));
        assert_eq!(named("x.tbz2"), Some(("tar.bz2", ".tbz2")));
        assert_eq!(named("x.7z"), Some(("7z", ".7z")));
        assert_eq!(named("x.gz"), None);
        assert_eq!(named("x.rar"), None);
        assert_eq!(named("zip"), None);
    }
}

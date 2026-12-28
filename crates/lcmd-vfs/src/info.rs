//! What a file system is and can do: [`FsInfo`] = kind + capabilities + traits +
//! declared properties + read-only reason.
//!
//! A backend answers [`Vfs::info`](crate::Vfs::info) per location (a local path may
//! sit on a read-only or case-insensitive mount, an archive format decides what can be
//! written). Callers decide what is allowed from the `FsInfo`, never from the
//! `Location` variant.

use crate::i18n::Fill;
use std::borrow::Cow;
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use crate::i18n::{gettext, ngettext};
use crate::n_;
use crate::property::PropertyDescriptor;
use crate::vfs::VfsCaps;

/// A stable identifier of a file-system kind: `local`, `memory`, `branch`, and later
/// `archive/zip`, `gvfs/sftp`, `s3`. The part before `/` is the family.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FsKind(Cow<'static, str>);

impl FsKind {
    pub const LOCAL: Self = Self::from_static("local");
    pub const MEMORY: Self = Self::from_static("memory");
    pub const BRANCH: Self = Self::from_static("branch");
    /// The trash bin ([`crate::trash`]).
    pub const TRASH: Self = Self::from_static("app/trash");
    /// A backend that does not describe itself (the [`FsInfo::basic`] default).
    pub const UNKNOWN: Self = Self::from_static("unknown");
    /// No backend handles the location (an unknown URI scheme, a virtual folder that
    /// is gone); see [`crate::vfs::UnsupportedVfs`].
    pub const UNSUPPORTED: Self = Self::from_static("unsupported");

    pub const fn from_static(id: &'static str) -> Self {
        Self(Cow::Borrowed(id))
    }

    pub fn new(id: impl Into<Cow<'static, str>>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// `archive` for `archive/zip`; the whole id when it has no `/`.
    pub fn family(&self) -> &str {
        self.0.split_once('/').map_or(&self.0, |(family, _)| family)
    }
}

impl fmt::Debug for FsKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&*self.0, formatter)
    }
}

impl fmt::Display for FsKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Why a file system (or a location on it) cannot be modified.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReadOnlyReason {
    /// The format cannot be written in place (most archive formats).
    Format,
    /// The volume is mounted read-only.
    Mount,
    /// The user lacks write permission.
    Permission,
    /// The backend does not implement modifications (virtual listings, views).
    Backend,
    /// A disk image whose format can be written in place lies inside another
    /// archive; only images that are local files are changed.
    Nested,
    /// The file system in a disk image is not safe to change (not cleanly
    /// unmounted, differing FAT copies, cross-linked files): it needs checking
    /// with a repair tool first.
    NeedsCheck,
    /// This part of a disk image cannot be changed, for the reason given (a
    /// message id, sentence case): its container or file system cannot be
    /// written yet, it is the partition list, or the image has snapshots.
    Image(&'static str),
}

impl ReadOnlyReason {
    /// A short, user-facing explanation (sentence case). The text is a message id:
    /// show [`ReadOnlyReason::translated`] or pass it through `gettext`.
    pub fn description(self) -> &'static str {
        match self {
            Self::Format => n_!("This format cannot be modified"),
            Self::Mount => n_!("The volume is mounted read-only"),
            Self::Permission => n_!("You do not have permission to modify this location"),
            Self::Backend => n_!("This location cannot be modified"),
            Self::Nested => n_!("Disk images inside archives cannot be modified"),
            Self::NeedsCheck => n_!("The file system needs checking; run fsck.fat on the image"),
            Self::Image(reason) => reason,
        }
    }

    /// [`ReadOnlyReason::description`] in the user's language.
    #[must_use]
    pub fn translated(self) -> String {
        gettext(self.description())
    }
}

/// How names that differ only in case are treated.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum CaseSensitivity {
    /// `a` and `A` are different names (POSIX file systems, object stores).
    #[default]
    Sensitive,
    /// Names are matched and stored without case (e.g. FAT short names).
    Insensitive,
    /// Matched without case, stored as given (NTFS, APFS default, exFAT).
    InsensitivePreserving,
}

impl CaseSensitivity {
    /// Whether two names refer to the same entry. Case folding is Unicode
    /// lowercasing, an approximation of what case-insensitive file systems do.
    pub fn same_name(self, left: &str, right: &str) -> bool {
        match self {
            Self::Sensitive => left == right,
            Self::Insensitive | Self::InsensitivePreserving => {
                left == right || left.to_lowercase() == right.to_lowercase()
            }
        }
    }
}

/// How paths are written on the file system.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum PathStyle {
    /// `/`-separated native paths.
    #[default]
    Posix,
    /// `\`-separated paths with drive letters or UNC prefixes.
    Windows,
    /// URIs (`GVfs`).
    Uri,
    /// Flat object keys where `/` is only a naming convention (S3, Azure Blob).
    ObjectKey,
}

/// Whether directories exist on their own.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum DirectoryModel {
    /// Directories are real entries (they can be empty, have metadata).
    #[default]
    Real,
    /// Directories are key prefixes; an empty directory does not exist (object stores).
    Emulated,
}

/// What makes an entry hidden.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum HiddenModel {
    /// Names starting with `.`.
    #[default]
    DotPrefix,
    /// The hidden attribute (Windows, FAT).
    Attribute,
    /// Either of the above.
    Both,
    /// Nothing is hidden.
    None,
}

/// Which permission metadata the file system keeps.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum PermissionModel {
    /// Unix mode bits, owner and group.
    #[default]
    Posix,
    /// Windows attribute bits (read-only, hidden, system, archive).
    WindowsAttributes,
    /// No permission metadata.
    None,
}

/// The maximum length of one name (path component).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum NameLength {
    /// Bytes of the encoded name (POSIX `NAME_MAX`).
    Bytes(usize),
    /// UTF-16 code units (Windows, NTFS, exFAT).
    Utf16Units(usize),
}

/// Device names Windows reserves regardless of extension (`CON`, `nul.txt`, …).
pub const WINDOWS_RESERVED_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Characters Windows does not allow in names (besides control characters).
pub const WINDOWS_FORBIDDEN_CHARS: &str = "<>:\"/\\|?*";

/// Why a name is not valid on a file system.
#[derive(Clone, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum NameProblem {
    #[error("{}", crate::i18n::gettext("The name is empty"))]
    Empty,
    #[error("{}", crate::i18n::gettext("“.” and “..” are not valid names"))]
    DotName,
    #[error("{}", self.too_long_text())]
    TooLong { max: usize, unit: &'static str },
    #[error("{}", crate::i18n::gettext("The name contains a character that is not allowed: {character}").fill(&[("character", &format!("{:?}", .0))]))]
    ForbiddenChar(char),
    #[error("{}", crate::i18n::gettext("“{name}” is a reserved name").fill(&[("name", .0)]))]
    Reserved(String),
    #[error("{}", crate::i18n::gettext("The name ends with a dot or a space"))]
    TrailingDotOrSpace,
    #[error("{}", crate::i18n::gettext("The name is not valid Unicode"))]
    NotUnicode,
}

impl NameProblem {
    /// The "too long" sentence with the limit and its unit.
    fn too_long_text(&self) -> String {
        let Self::TooLong { max, unit } = self else {
            return String::new();
        };
        let count = u64::try_from(*max).unwrap_or(u64::MAX);
        match *unit {
            "bytes" => ngettext(
                "The name is too long (at most 1 byte)",
                "The name is too long (at most {n} bytes)",
                count,
            ),
            "characters" => ngettext(
                "The name is too long (at most 1 character)",
                "The name is too long (at most {n} characters)",
                count,
            ),
            other => format!("The name is too long (at most {max} {other})"),
        }
    }
}

/// Rules a name (one path component) must follow on a file system.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct NameRules {
    /// `None`: no limit known.
    pub max_length: Option<NameLength>,
    /// Characters that may not appear in a name.
    pub forbidden_chars: Cow<'static, str>,
    /// Characters U+0000–U+001F may not appear.
    pub forbid_control_chars: bool,
    /// Names that may not be used, compared case-insensitively with the part before
    /// the first dot (trailing spaces ignored), as Windows does.
    pub reserved_names: Cow<'static, [&'static str]>,
    /// Names may not end with `.` or a space.
    pub forbid_trailing_dot_or_space: bool,
}

impl Default for NameRules {
    fn default() -> Self {
        Self::posix()
    }
}

impl NameRules {
    /// POSIX: anything but `/` and NUL, at most 255 bytes.
    pub fn posix() -> Self {
        Self {
            max_length: Some(NameLength::Bytes(255)),
            forbidden_chars: Cow::Borrowed("/\0"),
            forbid_control_chars: false,
            reserved_names: Cow::Borrowed(&[]),
            forbid_trailing_dot_or_space: false,
        }
    }

    /// Win32 (NTFS, FAT, SMB shares seen from Windows): 255 UTF-16 units, no
    /// `<>:"/\|?*` or control characters, no device names, no trailing dot or space.
    pub fn windows() -> Self {
        Self {
            max_length: Some(NameLength::Utf16Units(255)),
            forbidden_chars: Cow::Borrowed(WINDOWS_FORBIDDEN_CHARS),
            forbid_control_chars: true,
            reserved_names: Cow::Borrowed(WINDOWS_RESERVED_NAMES),
            forbid_trailing_dot_or_space: true,
        }
    }

    /// Only `/` and NUL are excluded and there is no length limit (virtual listings).
    pub fn permissive() -> Self {
        Self {
            max_length: None,
            ..Self::posix()
        }
    }

    /// Checks one name (not a path).
    pub fn validate(&self, name: &str) -> Result<(), NameProblem> {
        if name.is_empty() {
            return Err(NameProblem::Empty);
        }
        if name == "." || name == ".." {
            return Err(NameProblem::DotName);
        }
        match self.max_length {
            Some(NameLength::Bytes(max)) if name.len() > max => {
                return Err(NameProblem::TooLong { max, unit: "bytes" });
            }
            Some(NameLength::Utf16Units(max)) if name.encode_utf16().count() > max => {
                return Err(NameProblem::TooLong {
                    max,
                    unit: "characters",
                });
            }
            _ => {}
        }
        if let Some(forbidden) = name.chars().find(|ch| {
            self.forbidden_chars.contains(*ch) || self.forbid_control_chars && u32::from(*ch) < 0x20
        }) {
            return Err(NameProblem::ForbiddenChar(forbidden));
        }
        if self.forbid_trailing_dot_or_space && name.ends_with(['.', ' ']) {
            return Err(NameProblem::TrailingDotOrSpace);
        }
        if !self.reserved_names.is_empty() {
            let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
            if let Some(reserved) = self
                .reserved_names
                .iter()
                .find(|reserved| reserved.eq_ignore_ascii_case(stem))
            {
                return Err(NameProblem::Reserved((*reserved).to_owned()));
            }
        }
        Ok(())
    }

    /// Like [`validate`](Self::validate) for names that may not be UTF-8. A non-UTF-8
    /// name is invalid where lengths count UTF-16 units (it cannot be represented);
    /// elsewhere only its byte length and ASCII forbidden characters are checked.
    pub fn validate_os(&self, name: &std::ffi::OsStr) -> Result<(), NameProblem> {
        if let Some(name) = name.to_str() {
            return self.validate(name);
        }
        if matches!(self.max_length, Some(NameLength::Utf16Units(_))) {
            return Err(NameProblem::NotUnicode);
        }
        let bytes = name.as_encoded_bytes();
        if let Some(NameLength::Bytes(max)) = self.max_length
            && bytes.len() > max
        {
            return Err(NameProblem::TooLong { max, unit: "bytes" });
        }
        if let Some(byte) = bytes.iter().find(|byte| {
            byte.is_ascii()
                && (self.forbidden_chars.contains(char::from(**byte))
                    || self.forbid_control_chars && **byte < 0x20)
        }) {
            return Err(NameProblem::ForbiddenChar(char::from(*byte)));
        }
        Ok(())
    }
}

/// Behavioural traits of a file system that operations must respect.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FsTraits {
    pub case: CaseSensitivity,
    pub path_style: PathStyle,
    pub names: NameRules,
    pub directories: DirectoryModel,
    pub hidden: HiddenModel,
    pub permissions: PermissionModel,
    /// Granularity of stored modification times (1 ns on ext4, 100 ns on NTFS, 2 s on
    /// FAT and in ZIP archives); comparisons should treat closer times as equal.
    pub mtime_resolution: Duration,
    /// The largest file the file system can store (`None`: no relevant limit).
    pub max_file_size: Option<u64>,
}

impl Default for FsTraits {
    fn default() -> Self {
        Self::posix()
    }
}

impl FsTraits {
    /// A POSIX file system (ext4, btrfs, XFS): case-sensitive, dot-prefix hidden,
    /// Unix permissions, nanosecond times.
    pub fn posix() -> Self {
        Self {
            case: CaseSensitivity::Sensitive,
            path_style: PathStyle::Posix,
            names: NameRules::posix(),
            directories: DirectoryModel::Real,
            hidden: HiddenModel::DotPrefix,
            permissions: PermissionModel::Posix,
            mtime_resolution: Duration::from_nanos(1),
            max_file_size: None,
        }
    }

    /// A Windows volume (NTFS): case-insensitive but preserving, Win32 name rules,
    /// attribute-hidden, attribute permissions, 100 ns times.
    pub fn windows() -> Self {
        Self {
            case: CaseSensitivity::InsensitivePreserving,
            path_style: PathStyle::Windows,
            names: NameRules::windows(),
            directories: DirectoryModel::Real,
            hidden: HiddenModel::Attribute,
            permissions: PermissionModel::WindowsAttributes,
            mtime_resolution: Duration::from_nanos(100),
            max_file_size: None,
        }
    }
}

/// Everything callers need to know about the file system at a location.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FsInfo {
    pub kind: FsKind,
    /// User-facing name in sentence case ("Local file system", "ZIP archive").
    pub label: Cow<'static, str>,
    pub caps: VfsCaps,
    pub traits: FsTraits,
    /// Properties entries of this file system may carry beyond the fixed `Entry`
    /// fields: standard keys without a field (`accessed`, `unix.inode`, …) and
    /// backend-specific keys (`archive.method`, …). Every key in an entry's extra
    /// properties must be declared here or be standard.
    pub properties: Arc<[PropertyDescriptor]>,
    /// Set when nothing at the location can be modified, with the reason.
    pub read_only: Option<ReadOnlyReason>,
}

/// 1980-01-01 00:00:00 UTC in seconds since 1970: the first day a FAT date
/// can name.
const FAT_EPOCH: u64 = 315_532_800;

/// Whether `time` can be the lowest time a FAT file system stores: midnight of
/// 1980-01-01 in local time, with FAT's 2 s steps. An earlier time is stored as
/// that one. The time zone that was applied is not known (the zone of the
/// machine, with or without summer time, `tz=UTC`, another machine that wrote
/// the file), so every offset from UTC in use (-12 h to +14 h, in quarter
/// hours) counts.
pub fn fat_floor(time: SystemTime) -> bool {
    const GRAIN: u64 = 2;
    const QUARTER: u64 = 15 * 60;
    let Ok(since) = time.duration_since(SystemTime::UNIX_EPOCH) else {
        return false;
    };
    let seconds = since.as_secs();
    (FAT_EPOCH - 14 * 3600 - GRAIN..=FAT_EPOCH + 12 * 3600 + GRAIN).contains(&seconds)
        && (seconds + GRAIN) % QUARTER <= 2 * GRAIN
}

/// Whether two modification times count as the same because one side is on a
/// FAT file system (`fat`, left and right), has its lowest time
/// ([`fat_floor`]) and the other side's is not later: the older date could not
/// be written there.
pub fn same_below_fat_floor(
    left: Option<SystemTime>,
    right: Option<SystemTime>,
    fat: [bool; 2],
    tolerance: Duration,
) -> bool {
    let (Some(left), Some(right)) = (left, right) else {
        return false;
    };
    let below = |floor: SystemTime, other: SystemTime| {
        fat_floor(floor)
            && other
                .duration_since(floor)
                .map_or(true, |later| later <= tolerance)
    };
    (fat[0] && below(left, right)) || (fat[1] && below(right, left))
}

impl FsInfo {
    /// The info of a backend that only reports capabilities: unknown kind, POSIX-like
    /// traits (POSIX permissions only with [`VfsCaps::PERMISSIONS`]), no declared
    /// properties, read-only ([`ReadOnlyReason::Backend`]) without [`VfsCaps::WRITE`].
    pub fn basic(caps: VfsCaps) -> Self {
        let mut traits = FsTraits::posix();
        if !caps.contains(VfsCaps::PERMISSIONS) {
            traits.permissions = PermissionModel::None;
        }
        Self {
            kind: FsKind::UNKNOWN,
            label: Cow::Borrowed(n_!("File system")),
            caps,
            traits,
            properties: crate::property::no_descriptors(),
            read_only: (!caps.contains(VfsCaps::WRITE)).then_some(ReadOnlyReason::Backend),
        }
    }

    /// Whether every capability in `required` is available.
    pub fn allows(&self, required: VfsCaps) -> bool {
        self.caps.contains(required)
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only.is_some()
    }

    /// The descriptor of a property this file system declares.
    pub fn property(&self, key: &str) -> Option<&PropertyDescriptor> {
        self.properties
            .iter()
            .find(|descriptor| descriptor.key.as_str() == key)
    }

    /// Whether `key` is standard or declared by this file system.
    pub fn knows_property(&self, key: &str) -> bool {
        crate::property::is_standard(key) || self.property(key).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posix_rules_allow_almost_anything() {
        let rules = NameRules::posix();
        for name in ["CON", "a:b", "trailing.", "x?*", "tab\there", "ünïcode"] {
            assert_eq!(rules.validate(name), Ok(()), "{name}");
        }
        assert_eq!(rules.validate(""), Err(NameProblem::Empty));
        assert_eq!(rules.validate(".."), Err(NameProblem::DotName));
        assert_eq!(rules.validate("a/b"), Err(NameProblem::ForbiddenChar('/')));
        assert_eq!(
            rules.validate("a\0b"),
            Err(NameProblem::ForbiddenChar('\0'))
        );
        assert_eq!(rules.validate(&"x".repeat(255)), Ok(()));
        // 128 two-byte characters: 256 bytes.
        assert!(matches!(
            rules.validate(&"é".repeat(128)),
            Err(NameProblem::TooLong { max: 255, .. })
        ));
        assert_eq!(NameRules::permissive().validate(&"x".repeat(1000)), Ok(()));
    }

    #[test]
    fn windows_rules_reject_reserved_forbidden_and_trailing() {
        let rules = NameRules::windows();
        for reserved in ["CON", "con", "Nul.txt", "com1.tar.gz", "LPT9", "aux .txt"] {
            assert!(
                matches!(rules.validate(reserved), Err(NameProblem::Reserved(_))),
                "{reserved}"
            );
        }
        for allowed in ["CONSOLE", "nul_", "COM10", "x.con", "report.txt", ".hidden"] {
            assert_eq!(rules.validate(allowed), Ok(()), "{allowed}");
        }
        for (name, ch) in [
            ("a<b", '<'),
            ("a:b", ':'),
            ("a\\b", '\\'),
            ("a\u{1}", '\u{1}'),
        ] {
            assert_eq!(rules.validate(name), Err(NameProblem::ForbiddenChar(ch)));
        }
        assert_eq!(
            rules.validate("name."),
            Err(NameProblem::TrailingDotOrSpace)
        );
        assert_eq!(
            rules.validate("name "),
            Err(NameProblem::TrailingDotOrSpace)
        );
        // 128 two-byte characters are 128 UTF-16 units: fine on Windows.
        assert_eq!(rules.validate(&"é".repeat(128)), Ok(()));
        assert!(matches!(
            rules.validate(&"é".repeat(256)),
            Err(NameProblem::TooLong { max: 255, .. })
        ));
        assert_eq!(
            NameProblem::Reserved("CON".into()).to_string(),
            "“CON” is a reserved name"
        );
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_names_are_checked_by_bytes() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let name = OsStr::from_bytes(b"caf\xe9");
        assert_eq!(NameRules::posix().validate_os(name), Ok(()));
        assert_eq!(
            NameRules::windows().validate_os(name),
            Err(NameProblem::NotUnicode)
        );
        assert_eq!(
            NameRules::posix().validate_os(OsStr::from_bytes(b"a/\xe9")),
            Err(NameProblem::ForbiddenChar('/'))
        );
        assert_eq!(
            NameRules::windows().validate_os(OsStr::new("CON")),
            Err(NameProblem::Reserved("CON".into()))
        );
    }

    #[test]
    fn case_sensitivity_compares_names() {
        assert!(!CaseSensitivity::Sensitive.same_name("a.TXT", "a.txt"));
        assert!(CaseSensitivity::InsensitivePreserving.same_name("Ä.TXT", "ä.txt"));
        assert!(CaseSensitivity::Insensitive.same_name("x", "X"));
    }

    #[test]
    fn basic_info_follows_capabilities() {
        let read_only = FsInfo::basic(VfsCaps::READ);
        assert_eq!(read_only.kind, FsKind::UNKNOWN);
        assert_eq!(read_only.read_only, Some(ReadOnlyReason::Backend));
        assert_eq!(read_only.traits.permissions, PermissionModel::None);
        assert!(read_only.allows(VfsCaps::READ));
        assert!(!read_only.allows(VfsCaps::READ | VfsCaps::WRITE));
        assert!(read_only.properties.is_empty());

        let writable = FsInfo::basic(VfsCaps::READ | VfsCaps::WRITE | VfsCaps::PERMISSIONS);
        assert!(!writable.is_read_only());
        assert_eq!(writable.traits.permissions, PermissionModel::Posix);
        assert!(writable.knows_property("size"));
        assert!(!writable.knows_property("archive.method"));
    }

    #[test]
    fn kinds_have_families() {
        assert_eq!(FsKind::new("archive/zip").family(), "archive");
        assert_eq!(FsKind::LOCAL.family(), "local");
        assert_eq!(FsKind::LOCAL.to_string(), "local");
        assert_ne!(ReadOnlyReason::Format.description(), "");
    }
}

#[cfg(test)]
mod fat_date_tests {
    use super::*;

    #[test]
    fn the_lowest_fat_time_is_midnight_of_1980_in_some_time_zone() {
        let at = |seconds: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
        let hour = 3600;
        for seconds in [
            FAT_EPOCH,
            FAT_EPOCH - hour,
            FAT_EPOCH + 5 * hour,
            FAT_EPOCH - 14 * hour,
            FAT_EPOCH + 12 * hour,
            FAT_EPOCH - 5 * hour - 30 * 60,
            FAT_EPOCH - 2,
            FAT_EPOCH + 2,
        ] {
            assert!(fat_floor(at(seconds)), "{seconds}");
        }
        for seconds in [
            0,
            FAT_EPOCH - 15 * hour,
            FAT_EPOCH + 13 * hour,
            FAT_EPOCH + 60,
            FAT_EPOCH + 24 * hour,
        ] {
            assert!(!fat_floor(at(seconds)), "{seconds}");
        }
    }

    #[test]
    fn fat_volumes_and_images_are_told_by_their_info() {
        let mut info = FsInfo::basic(VfsCaps::READ);
        for label in ["vfat", "msdos", "exfat"] {
            info.label = Cow::Owned(format!("Local file system ({label})"));
            assert!(info.has_fat_dates(), "{label}");
        }
        info.label = Cow::Borrowed("Local file system (ext4)");
        assert!(!info.has_fat_dates());
        info.kind = FsKind::from_static("archive/fat");
        assert!(info.has_fat_dates());
    }
}

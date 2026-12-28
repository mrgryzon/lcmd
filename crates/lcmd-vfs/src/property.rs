//! Typed, namespaced entry properties.
//!
//! Every value a file system can report about an entry is a property with a dotted
//! [`PropertyKey`]. The keys of the standard catalogue ([`standard`]) are the same on
//! every file system: [`Entry::property`](crate::Entry::property) answers them from
//! the fixed `Entry` fields (normalising Unix and Windows conventions, e.g. `hidden`),
//! or from the entry's extra [`Properties`] for standard keys without a field
//! (`accessed`, `unix.inode`, …). Backend-specific keys live in a reserved namespace
//! and are declared by the backend in [`FsInfo::properties`](crate::FsInfo).
//!
//! Namespaces (the part of a key before the first `.`):
//!
//! | Namespace | Owner |
//! |---|---|
//! | none (`name`, `size`, `modified`, …) | standard keys, any file system |
//! | `link.*` | symbolic links (standard) |
//! | `unix.*` | POSIX `stat` data (standard) |
//! | `win.*` | Windows file attributes (standard) |
//! | `archive.*` | archive members (compression method, CRC, …) |
//! | `gvfs.*` | GIO/GVfs file attributes |
//! | `s3.*`, `azure.*` | cloud object stores (reserved) |
//! | `plugin.*` | fields of metadata plugins (`plugin.<plugin>.<provider>.<field>`) |
//! | `app.*` | virtual file systems of app features (search results, …) |
//!
//! New namespaces must be added to [`RESERVED_NAMESPACES`] and documented here.

use std::borrow::{Borrow, Cow};
use std::cmp::Ordering;
use std::fmt;
use std::sync::{Arc, LazyLock};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::i18n::gettext;
use crate::n_;

/// Namespaces reserved for standard and backend properties.
pub const RESERVED_NAMESPACES: &[&str] = &[
    "link", "unix", "win", "archive", "gvfs", "s3", "azure", "app", "plugin",
];

/// A namespaced, dotted property key such as `size`, `unix.mode` or `archive.method`.
///
/// Keys compare, hash and sort as their string. Static keys do not allocate.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PropertyKey(Cow<'static, str>);

impl PropertyKey {
    /// A key from a string literal; usable in `const` and `static` items.
    pub const fn from_static(key: &'static str) -> Self {
        Self(Cow::Borrowed(key))
    }

    /// A key built at run time (e.g. a `GVfs` attribute name).
    pub fn new(key: impl Into<Cow<'static, str>>) -> Self {
        Self(key.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The namespace (the part before the first `.`), or `None` for top-level keys.
    pub fn namespace(&self) -> Option<&str> {
        self.0.split_once('.').map(|(namespace, _)| namespace)
    }
}

impl std::ops::Deref for PropertyKey {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl Borrow<str> for PropertyKey {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for PropertyKey {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for PropertyKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&*self.0, formatter)
    }
}

impl fmt::Display for PropertyKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl From<&'static str> for PropertyKey {
    fn from(key: &'static str) -> Self {
        Self::from_static(key)
    }
}

impl From<String> for PropertyKey {
    fn from(key: String) -> Self {
        Self(Cow::Owned(key))
    }
}

/// Standard property keys. All of them are described in [`standard`].
pub mod keys {
    /// File name (text, lossy for non-UTF-8 names).
    pub const NAME: &str = "name";
    /// Extension as shown in the Ext column: the part after the last dot; absent for
    /// directories, dotfiles and names without one.
    pub const EXT: &str = "ext";
    pub const SIZE: &str = "size";
    pub const MODIFIED: &str = "modified";
    pub const CREATED: &str = "created";
    pub const ACCESSED: &str = "accessed";
    /// `file`, `directory`, `symlink` or `special`.
    pub const KIND: &str = "kind";
    pub const CONTENT_TYPE: &str = "content_type";
    pub const LINK_TARGET: &str = "link.target";
    pub const LINK_BROKEN: &str = "link.broken";
    /// Hidden by the file system's convention (dot prefix and/or hidden attribute).
    pub const HIDDEN: &str = "hidden";
    /// Read-only (no write permission or the read-only attribute).
    pub const READONLY: &str = "readonly";
    pub const UNIX_MODE: &str = "unix.mode";
    pub const UNIX_UID: &str = "unix.uid";
    pub const UNIX_GID: &str = "unix.gid";
    pub const UNIX_INODE: &str = "unix.inode";
    pub const UNIX_NLINK: &str = "unix.nlink";
    pub const UNIX_DEV: &str = "unix.dev";
    /// Disk space allocated to the file in bytes (`st_blocks * 512`); differs from
    /// `size` for sparse, compressed or inline-stored files and block rounding.
    pub const UNIX_ALLOCATED: &str = "unix.allocated";
    /// Status change time (`st_ctime`).
    pub const UNIX_CTIME: &str = "unix.ctime";
    pub const WIN_ATTRIBUTES: &str = "win.attributes";
    pub const WIN_ARCHIVE: &str = "win.archive";
    pub const WIN_SYSTEM: &str = "win.system";
    pub const WIN_HIDDEN: &str = "win.hidden";
    pub const WIN_READONLY: &str = "win.readonly";
    pub const WIN_COMPRESSED: &str = "win.compressed";
    pub const WIN_ENCRYPTED: &str = "win.encrypted";
}

/// Windows `FILE_ATTRIBUTE_*` bits used by the `win.*` properties.
pub mod win_attr {
    pub const READONLY: u32 = 0x1;
    pub const HIDDEN: u32 = 0x2;
    pub const SYSTEM: u32 = 0x4;
    pub const DIRECTORY: u32 = 0x10;
    pub const ARCHIVE: u32 = 0x20;
    pub const COMPRESSED: u32 = 0x800;
    /// The content is not stored locally (tape, or a cloud placeholder).
    pub const OFFLINE: u32 = 0x1000;
    pub const ENCRYPTED: u32 = 0x4000;
    /// Opening the file downloads it (a cloud placeholder, e.g. `OneDrive`).
    pub const RECALL_ON_OPEN: u32 = 0x4_0000;
    /// Reading the data downloads it (a cloud placeholder, e.g. `OneDrive`).
    pub const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;

    /// Whether reading the content of a file with these attributes may
    /// download it first (`OneDrive` and other cloud placeholders, offline
    /// files): code that merely lists files must not open them.
    #[must_use]
    pub const fn needs_recall(flags: u32) -> bool {
        flags & (OFFLINE | RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS) != 0
    }
}

/// The type of a property's values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PropertyType {
    Bool,
    Int,
    UInt,
    /// A byte count, displayed with binary units.
    Size,
    Time,
    Text,
    /// A Unix `st_mode` (file type and permission bits).
    Mode,
    /// Windows-style `FILE_ATTRIBUTE_*` bits (also used by FAT, SMB and ZIP).
    Attributes,
}

/// A typed property value.
///
/// Values have a total order ([`PropertyValue::compare`], also `Ord`): numbers
/// (`Int`, `UInt`, `Size`) compare numerically with each other, other types compare
/// within their type, and different types sort by a fixed type rank.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PropertyValue {
    Bool(bool),
    Int(i64),
    UInt(u64),
    Size(u64),
    Time(SystemTime),
    Text(Arc<str>),
    Mode(u32),
    Attributes(u32),
}

impl PropertyValue {
    pub fn text(value: impl Into<Arc<str>>) -> Self {
        Self::Text(value.into())
    }

    pub fn ty(&self) -> PropertyType {
        match self {
            Self::Bool(_) => PropertyType::Bool,
            Self::Int(_) => PropertyType::Int,
            Self::UInt(_) => PropertyType::UInt,
            Self::Size(_) => PropertyType::Size,
            Self::Time(_) => PropertyType::Time,
            Self::Text(_) => PropertyType::Text,
            Self::Mode(_) => PropertyType::Mode,
            Self::Attributes(_) => PropertyType::Attributes,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(*value),
            _ => None,
        }
    }

    /// The value of a numeric, mode or attributes property as `i128`.
    pub fn as_number(&self) -> Option<i128> {
        match self {
            Self::Int(value) => Some(i128::from(*value)),
            Self::UInt(value) | Self::Size(value) => Some(i128::from(*value)),
            Self::Mode(value) | Self::Attributes(value) => Some(i128::from(*value)),
            _ => None,
        }
    }

    pub fn as_time(&self) -> Option<SystemTime> {
        match self {
            Self::Time(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text(value) => Some(value),
            _ => None,
        }
    }

    /// Type rank and, for numbers, a sub-rank that breaks ties between types.
    fn rank(&self) -> (u8, u8) {
        match self {
            Self::Bool(_) => (0, 0),
            Self::Int(_) => (1, 0),
            Self::UInt(_) => (1, 1),
            Self::Size(_) => (1, 2),
            Self::Time(_) => (2, 0),
            Self::Text(_) => (3, 0),
            Self::Mode(_) => (4, 0),
            Self::Attributes(_) => (5, 0),
        }
    }

    /// Total order for sorting; consistent with `==`.
    pub fn compare(&self, other: &Self) -> Ordering {
        let (rank, sub_rank) = self.rank();
        let (other_rank, other_sub_rank) = other.rank();
        let by_value = match (self, other) {
            (Self::Bool(left), Self::Bool(right)) => left.cmp(right),
            (Self::Time(left), Self::Time(right)) => left.cmp(right),
            (Self::Text(left), Self::Text(right)) => left.cmp(right),
            (Self::Mode(left), Self::Mode(right))
            | (Self::Attributes(left), Self::Attributes(right)) => left.cmp(right),
            _ if rank == 1 && other_rank == 1 => self.as_number().cmp(&other.as_number()),
            _ => rank.cmp(&other_rank),
        };
        by_value.then(sub_rank.cmp(&other_sub_rank))
    }

    /// Default display text. Sizes use binary units ([`crate::format_size`]), times are
    /// UTC `YYYY-MM-DD HH:MM:SS` (the app may format them in local time instead), modes
    /// are `ls`-style (`drwxr-xr-x`) and attributes are letters (`RHSDACE`).
    pub fn display(&self) -> String {
        match self {
            Self::Bool(value) => gettext(if *value { n_!("yes") } else { n_!("no") }),
            Self::Int(value) => value.to_string(),
            Self::UInt(value) => value.to_string(),
            Self::Size(value) => crate::units::format_size(*value),
            Self::Time(value) => format_utc(*value),
            Self::Text(value) => value.to_string(),
            Self::Mode(value) => format_mode(*value),
            Self::Attributes(value) => format_attributes(*value),
        }
    }
}

impl PartialOrd for PropertyValue {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for PropertyValue {
    fn cmp(&self, other: &Self) -> Ordering {
        self.compare(other)
    }
}

impl fmt::Display for PropertyValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.display())
    }
}

fn format_utc(time: SystemTime) -> String {
    let seconds: i64 = match time.duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_secs()).unwrap_or(i64::MAX),
        Err(before) => {
            let before = before.duration();
            let whole = i64::try_from(before.as_secs()).unwrap_or(i64::MAX);
            // Round towards negative infinity so the time of day stays in 0..86400.
            -whole - i64::from(before.subsec_nanos() > 0)
        }
    };
    let days = seconds.div_euclid(86_400);
    let day_seconds = seconds.rem_euclid(86_400);
    let (year, month, day) = crate::time::civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}",
        day_seconds / 3600,
        day_seconds % 3600 / 60,
        day_seconds % 60
    )
}

pub fn format_mode(mode: u32) -> String {
    let kind = match mode & 0o170_000 {
        0o040_000 => 'd',
        0o120_000 => 'l',
        0o020_000 => 'c',
        0o060_000 => 'b',
        0o010_000 => 'p',
        0o140_000 => 's',
        _ => '-',
    };
    let mut text = String::with_capacity(10);
    text.push(kind);
    for (shift, special, set_char) in [(6, 0o4000, 's'), (3, 0o2000, 's'), (0, 0o1000, 't')] {
        let bits = (mode >> shift) & 0o7;
        text.push(if bits & 0o4 != 0 { 'r' } else { '-' });
        text.push(if bits & 0o2 != 0 { 'w' } else { '-' });
        let execute = bits & 0o1 != 0;
        text.push(match (mode & special != 0, execute) {
            (true, true) => set_char,
            (true, false) => set_char.to_ascii_uppercase(),
            (false, true) => 'x',
            (false, false) => '-',
        });
    }
    text
}

pub fn format_attributes(attributes: u32) -> String {
    [
        (win_attr::READONLY, 'R'),
        (win_attr::HIDDEN, 'H'),
        (win_attr::SYSTEM, 'S'),
        (win_attr::DIRECTORY, 'D'),
        (win_attr::ARCHIVE, 'A'),
        (win_attr::COMPRESSED, 'C'),
        (win_attr::ENCRYPTED, 'E'),
    ]
    .into_iter()
    .filter(|(bit, _)| attributes & bit != 0)
    .map(|(_, letter)| letter)
    .collect()
}

/// Describes a property: its key, user-facing label (sentence case), type and an
/// optional longer description.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PropertyDescriptor {
    pub key: PropertyKey,
    pub label: Cow<'static, str>,
    pub ty: PropertyType,
    pub description: Cow<'static, str>,
}

impl PropertyDescriptor {
    pub const fn new_static(
        key: &'static str,
        label: &'static str,
        ty: PropertyType,
        description: &'static str,
    ) -> Self {
        Self {
            key: PropertyKey::from_static(key),
            label: Cow::Borrowed(label),
            ty,
            description: Cow::Borrowed(description),
        }
    }
}

macro_rules! descriptors {
    ($($key:ident, $label:expr, $ty:ident, $description:expr;)*) => {
        &[$(PropertyDescriptor::new_static(keys::$key, $label, PropertyType::$ty, $description),)*]
    };
}

static STANDARD: &[PropertyDescriptor] = descriptors![
    NAME, n_!("Name"), Text, n_!("File name");
    EXT, n_!("Extension"), Text, n_!("Part of the name after the last dot");
    SIZE, n_!("Size"), Size, n_!("Size in bytes");
    MODIFIED, n_!("Modified"), Time, n_!("Last modification time");
    CREATED, n_!("Created"), Time, n_!("Creation (birth) time");
    ACCESSED, n_!("Accessed"), Time, n_!("Last access time");
    KIND, n_!("Kind"), Text, n_!("file, directory, symlink or special");
    CONTENT_TYPE, n_!("Content type"), Text, n_!("MIME type reported by the file system");
    LINK_TARGET, n_!("Link target"), Text, n_!("Target of a symbolic link");
    LINK_BROKEN, n_!("Broken link"), Bool, n_!("The symbolic link does not resolve");
    HIDDEN, n_!("Hidden"), Bool, n_!("Hidden by the file system's convention");
    READONLY, n_!("Read-only"), Bool, n_!("Not writable");
    UNIX_MODE, n_!("Permissions"), Mode, n_!("Unix file type and permission bits");
    UNIX_UID, n_!("Owner ID"), UInt, n_!("Numeric user ID of the owner");
    UNIX_GID, n_!("Group ID"), UInt, n_!("Numeric group ID");
    UNIX_INODE, n_!("Inode"), UInt, n_!("Inode number");
    UNIX_NLINK, n_!("Hard links"), UInt, n_!("Number of hard links");
    UNIX_DEV, n_!("Device"), UInt, n_!("ID of the device holding the file");
    UNIX_ALLOCATED, n_!("Allocated size"), Size, n_!("Disk space allocated to the file");
    UNIX_CTIME, n_!("Status changed"), Time, n_!("Last status change time");
    WIN_ATTRIBUTES, n_!("Attributes"), Attributes, n_!("Windows file attributes");
    WIN_ARCHIVE, n_!("Archive attribute"), Bool, n_!("Windows archive attribute");
    WIN_SYSTEM, n_!("System attribute"), Bool, n_!("Windows system attribute");
    WIN_HIDDEN, n_!("Hidden attribute"), Bool, n_!("Windows hidden attribute");
    WIN_READONLY, n_!("Read-only attribute"), Bool, n_!("Windows read-only attribute");
    WIN_COMPRESSED, n_!("Compressed"), Bool, n_!("Compressed by the file system");
    WIN_ENCRYPTED, n_!("Encrypted"), Bool, n_!("Encrypted by the file system");
];

/// The standard property catalogue, valid on every file system.
pub fn standard() -> &'static [PropertyDescriptor] {
    STANDARD
}

/// The standard descriptor for `key`, if it is a standard key.
pub fn standard_descriptor(key: &str) -> Option<&'static PropertyDescriptor> {
    STANDARD
        .iter()
        .find(|descriptor| descriptor.key.as_str() == key)
}

pub fn is_standard(key: &str) -> bool {
    standard_descriptor(key).is_some()
}

/// A shared, empty descriptor list (no allocation per use).
pub fn no_descriptors() -> Arc<[PropertyDescriptor]> {
    static EMPTY: LazyLock<Arc<[PropertyDescriptor]>> = LazyLock::new(|| Arc::from([]));
    EMPTY.clone()
}

/// Descriptors for the given standard keys, in that order. Unknown keys are skipped.
pub fn standard_subset(keys: &[&str]) -> Arc<[PropertyDescriptor]> {
    keys.iter()
        .filter_map(|key| standard_descriptor(key).cloned())
        .collect()
}

/// An immutable, cheaply clonable set of properties sorted by key.
///
/// The empty set does not allocate; a non-empty set is one `Arc` allocation shared by
/// all clones.
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct Properties(Option<Arc<[(PropertyKey, PropertyValue)]>>);

impl Properties {
    pub const fn empty() -> Self {
        Self(None)
    }

    /// Builds a set from `pairs` in a single allocation when the keys are unique.
    /// Pairs are sorted by key; for duplicate keys the last pair wins.
    pub fn new<const N: usize>(pairs: [(PropertyKey, PropertyValue); N]) -> Self {
        if N == 0 {
            return Self(None);
        }
        Self::from_arc(Arc::from(pairs))
    }

    fn from_arc(mut pairs: Arc<[(PropertyKey, PropertyValue)]>) -> Self {
        if pairs.is_empty() {
            return Self(None);
        }
        if let Some(slice) = Arc::get_mut(&mut pairs) {
            // Stable, so equal keys keep their order and "last wins" holds below.
            slice.sort_by(|left, right| left.0.cmp(&right.0));
        }
        if pairs.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            let mut unique: Vec<(PropertyKey, PropertyValue)> = Vec::with_capacity(pairs.len());
            for pair in pairs.iter() {
                match unique.last_mut() {
                    Some(last) if last.0 == pair.0 => *last = pair.clone(),
                    _ => unique.push(pair.clone()),
                }
            }
            pairs = Arc::from(unique);
        }
        Self(Some(pairs))
    }

    pub fn len(&self) -> usize {
        self.0.as_ref().map_or(0, |pairs| pairs.len())
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_none()
    }

    pub fn get(&self, key: &str) -> Option<&PropertyValue> {
        let pairs = self.0.as_ref()?;
        pairs
            .binary_search_by(|(candidate, _)| candidate.as_str().cmp(key))
            .ok()
            .map(|index| &pairs[index].1)
    }

    pub fn contains(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// The pairs in key order.
    pub fn iter(&self) -> impl Iterator<Item = (&PropertyKey, &PropertyValue)> {
        self.0
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|(key, value)| (key, value))
    }

    pub fn keys(&self) -> impl Iterator<Item = &PropertyKey> {
        self.iter().map(|(key, _)| key)
    }
}

impl FromIterator<(PropertyKey, PropertyValue)> for Properties {
    fn from_iter<T: IntoIterator<Item = (PropertyKey, PropertyValue)>>(iter: T) -> Self {
        let pairs: Arc<[(PropertyKey, PropertyValue)]> = iter.into_iter().collect();
        Self::from_arc(pairs)
    }
}

impl fmt::Debug for Properties {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_map().entries(self.iter()).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn keys_have_namespaces_and_compare_as_strings() {
        let key = PropertyKey::from_static("unix.mode");
        assert_eq!(key.namespace(), Some("unix"));
        assert_eq!(PropertyKey::from_static("size").namespace(), None);
        assert_eq!(key, PropertyKey::new(String::from("unix.mode")));
        assert!(PropertyKey::from("a.b") < PropertyKey::from("b"));
        assert_eq!(&*key, "unix.mode");
    }

    #[test]
    fn standard_catalogue_is_unique_and_uses_reserved_namespaces() {
        let mut seen = std::collections::HashSet::new();
        for descriptor in standard() {
            assert!(seen.insert(descriptor.key.as_str()), "{}", descriptor.key);
            if let Some(namespace) = descriptor.key.namespace() {
                assert!(RESERVED_NAMESPACES.contains(&namespace), "{namespace}");
            }
            assert!(!descriptor.label.is_empty());
        }
        assert_eq!(
            standard_descriptor(keys::SIZE).map(|d| d.ty),
            Some(PropertyType::Size)
        );
        assert!(is_standard(keys::UNIX_INODE));
        assert!(!is_standard("archive.method"));
        let subset = standard_subset(&[keys::ACCESSED, "nope", keys::UNIX_DEV]);
        assert_eq!(subset.len(), 2);
        assert_eq!(subset[1].key.as_str(), keys::UNIX_DEV);
    }

    #[test]
    fn values_order_numbers_across_types_and_others_by_rank() {
        use PropertyValue as V;
        let mut values = vec![
            V::text("b"),
            V::Size(10),
            V::Int(-5),
            V::UInt(10),
            V::Bool(true),
            V::Time(UNIX_EPOCH),
            V::text("a"),
            V::Bool(false),
            V::Attributes(1),
            V::Mode(0o644),
        ];
        values.sort();
        assert_eq!(
            values,
            vec![
                V::Bool(false),
                V::Bool(true),
                V::Int(-5),
                V::UInt(10),
                V::Size(10),
                V::Time(UNIX_EPOCH),
                V::text("a"),
                V::text("b"),
                V::Mode(0o644),
                V::Attributes(1),
            ]
        );
        assert_eq!(V::UInt(3).compare(&V::Size(2)), Ordering::Greater);
        assert_eq!(V::Int(2).compare(&V::Int(2)), Ordering::Equal);
        assert_ne!(V::UInt(2).compare(&V::Size(2)), Ordering::Equal);
        assert_eq!(V::Int(-1).compare(&V::UInt(0)), Ordering::Less);
    }

    #[test]
    fn values_display_default_text() {
        use PropertyValue as V;
        assert_eq!(V::Bool(true).display(), "yes");
        assert_eq!(V::Int(-3).display(), "-3");
        assert_eq!(V::Size(2048).display(), "2.00 KiB");
        assert_eq!(V::Size(12).display(), "12 B");
        assert_eq!(
            V::Time(UNIX_EPOCH + Duration::from_secs(1_700_000_000)).display(),
            "2023-11-14 22:13:20"
        );
        assert_eq!(
            V::Time(UNIX_EPOCH - Duration::from_millis(500)).display(),
            "1969-12-31 23:59:59"
        );
        assert_eq!(V::Mode(0o100_644).display(), "-rw-r--r--");
        assert_eq!(V::Mode(0o040_755).display(), "drwxr-xr-x");
        assert_eq!(V::Mode(0o104_755).display(), "-rwsr-xr-x");
        assert_eq!(V::Mode(0o041_777).display(), "drwxrwxrwt");
        assert_eq!(V::Mode(0o120_777).display(), "lrwxrwxrwx");
        assert_eq!(V::Attributes(0x23).display(), "RHA");
        assert_eq!(V::text("x").to_string(), "x");
    }

    #[test]
    fn properties_sort_dedup_and_look_up() {
        let empty = Properties::default();
        assert!(empty.is_empty());
        assert_eq!(empty.len(), 0);
        assert_eq!(empty.get("x"), None);
        assert_eq!(Properties::new([]), empty);

        let properties = Properties::new([
            ("z.last".into(), PropertyValue::UInt(1)),
            ("a.first".into(), PropertyValue::UInt(2)),
            ("m.dup".into(), PropertyValue::UInt(3)),
            ("m.dup".into(), PropertyValue::UInt(4)),
        ]);
        assert_eq!(properties.len(), 3);
        assert_eq!(
            properties
                .keys()
                .map(PropertyKey::as_str)
                .collect::<Vec<_>>(),
            ["a.first", "m.dup", "z.last"]
        );
        assert_eq!(properties.get("m.dup"), Some(&PropertyValue::UInt(4)));
        assert_eq!(properties.get("z.last"), Some(&PropertyValue::UInt(1)));
        assert!(!properties.contains("missing"));
        let clone = properties.clone();
        assert_eq!(clone, properties);

        let collected: Properties = [("b".into(), PropertyValue::Bool(true))]
            .into_iter()
            .collect();
        assert_eq!(collected.get("b"), Some(&PropertyValue::Bool(true)));
        let none: Properties = std::iter::empty().collect();
        assert!(none.is_empty());
    }
}

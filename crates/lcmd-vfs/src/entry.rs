use std::ffi::OsString;
use std::sync::Arc;
use std::time::SystemTime;

use crate::Location;
use crate::property::{Properties, PropertyValue, keys, win_attr};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Attrs {
    pub unix_mode: Option<u32>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub readonly: bool,
    pub hidden: bool,
    pub windows_flags: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    /// A symbolic link. `broken` links (missing target, loops, unreadable target) stay
    /// file-like; `to_dir` is true only when following the link ends at a directory.
    Symlink {
        target: OsString,
        broken: bool,
        to_dir: bool,
    },
    Special,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: OsString,
    pub location: Location,
    pub kind: EntryKind,
    pub size: Option<u64>,
    pub modified: Option<SystemTime>,
    pub created: Option<SystemTime>,
    pub attrs: Attrs,
    pub content_type: Option<String>,
    /// Properties without a field here (`accessed`, `unix.inode`, backend keys such as
    /// `archive.method`); empty by default. Read them through [`Entry::property`].
    pub extra: Properties,
}

/// The extension shown in the Ext column: the part after the last dot, `None` for
/// directories (and links to them), dotfiles and names without one.
pub fn extension(name: &str, dir_like: bool) -> Option<&str> {
    if dir_like {
        return None;
    }
    std::path::Path::new(name)
        .extension()
        .and_then(std::ffi::OsStr::to_str)
}

fn text(value: &std::ffi::OsStr) -> PropertyValue {
    PropertyValue::text(value.to_string_lossy())
}

impl Entry {
    pub fn key(&self) -> EntryKey {
        EntryKey {
            location: self.location.clone(),
            name: self.name.clone(),
        }
    }

    /// Whether `key` is this entry's key, without building one.
    pub fn has_key(&self, key: &EntryKey) -> bool {
        self.name == key.name && self.location == key.location
    }

    pub fn is_dir(&self) -> bool {
        matches!(self.kind, EntryKind::Dir)
    }

    pub fn is_link(&self) -> bool {
        matches!(self.kind, EntryKind::Symlink { .. })
    }

    pub fn is_broken_link(&self) -> bool {
        matches!(self.kind, EntryKind::Symlink { broken: true, .. })
    }

    /// Whether reading this entry's content may download it first: a cloud
    /// placeholder (`OneDrive` and the like) or an offline file. Listing needs
    /// none of it, so previews and per-file icons must skip such entries.
    #[must_use]
    pub fn needs_recall(&self) -> bool {
        win_attr::needs_recall(self.attrs.windows_flags)
    }

    /// The value of property `key` (see [`crate::property`]): standard keys from the
    /// fields, normalised across platforms (`hidden` and `readonly` combine the
    /// Unix-style flags with the Windows attributes; `win.*` keys exist only when
    /// Windows attributes are known, i.e. non-zero), anything else from
    /// [`Entry::extra`]. A standard key whose field is empty falls back to the extras,
    /// so a backend can report a value without setting the field (archives report the
    /// stored `unix.mode` this way: the field would make copies apply it). `None` when
    /// the entry has no such value.
    pub fn property(&self, key: &str) -> Option<PropertyValue> {
        let flags = self.attrs.windows_flags;
        let win_flag = |bit: u32| (flags != 0).then_some(PropertyValue::Bool(flags & bit != 0));
        let from_field = match key {
            keys::NAME => Some(text(&self.name)),
            keys::EXT => {
                let name = self.name.to_string_lossy();
                extension(&name, self.is_dir_like()).map(PropertyValue::text)
            }
            keys::SIZE => self.size.map(PropertyValue::Size),
            keys::MODIFIED => self.modified.map(PropertyValue::Time),
            keys::CREATED => self.created.map(PropertyValue::Time),
            keys::KIND => Some(PropertyValue::text(match self.kind {
                EntryKind::File => "file",
                EntryKind::Dir => "directory",
                EntryKind::Symlink { .. } => "symlink",
                EntryKind::Special => "special",
            })),
            keys::CONTENT_TYPE => self.content_type.as_deref().map(PropertyValue::text),
            keys::LINK_TARGET => match &self.kind {
                EntryKind::Symlink { target, .. } => Some(text(target)),
                _ => None,
            },
            keys::LINK_BROKEN => match self.kind {
                EntryKind::Symlink { broken, .. } => Some(PropertyValue::Bool(broken)),
                _ => None,
            },
            keys::HIDDEN => Some(PropertyValue::Bool(
                self.attrs.hidden || flags & win_attr::HIDDEN != 0,
            )),
            keys::READONLY => Some(PropertyValue::Bool(
                self.attrs.readonly || flags & win_attr::READONLY != 0,
            )),
            keys::UNIX_MODE => self.attrs.unix_mode.map(PropertyValue::Mode),
            keys::UNIX_UID => self.attrs.uid.map(|uid| PropertyValue::UInt(uid.into())),
            keys::UNIX_GID => self.attrs.gid.map(|gid| PropertyValue::UInt(gid.into())),
            keys::WIN_ATTRIBUTES => (flags != 0).then_some(PropertyValue::Attributes(flags)),
            keys::WIN_ARCHIVE => win_flag(win_attr::ARCHIVE),
            keys::WIN_SYSTEM => win_flag(win_attr::SYSTEM),
            keys::WIN_HIDDEN => win_flag(win_attr::HIDDEN),
            keys::WIN_READONLY => win_flag(win_attr::READONLY),
            keys::WIN_COMPRESSED => win_flag(win_attr::COMPRESSED),
            keys::WIN_ENCRYPTED => win_flag(win_attr::ENCRYPTED),
            _ => return self.extra.get(key).cloned(),
        };
        from_field.or_else(|| self.extra.get(key).cloned())
    }

    /// A real directory or a symlink that resolves to one. Used for display, sorting and
    /// navigation; file operations keep using [`Entry::is_dir`] so links are never followed.
    pub fn is_dir_like(&self) -> bool {
        matches!(
            self.kind,
            EntryKind::Dir
                | EntryKind::Symlink {
                    to_dir: true,
                    broken: false,
                    ..
                }
        )
    }
}

/// Identifies an entry by its location and name.
///
/// Equality and hashing look at the name first (the hash at the name only): a
/// listing holds one name once, except in branch views, and comparing or
/// hashing the path of the location is what dominated the work with 100,000
/// entries (see docs/PERFORMANCE.md).
#[derive(Clone, Debug, Eq)]
pub struct EntryKey {
    pub location: Location,
    pub name: OsString,
}

impl PartialEq for EntryKey {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name && self.location == other.location
    }
}

impl std::hash::Hash for EntryKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        // Equal keys have equal names, so this agrees with `PartialEq`.
        self.name.hash(state);
    }
}

#[derive(Clone, Debug)]
pub struct Listing {
    pub location: Location,
    pub entries: Vec<Arc<Entry>>,
    pub generation: u64,
    pub complete: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::property::PropertyKey;
    use std::time::{Duration, UNIX_EPOCH};

    fn entry(name: &str, kind: EntryKind) -> Entry {
        Entry {
            name: name.into(),
            location: Location::local(format!("/dir/{name}")),
            kind,
            size: Some(1234),
            modified: Some(UNIX_EPOCH + Duration::from_secs(10)),
            created: None,
            attrs: Attrs {
                unix_mode: Some(0o100_644),
                uid: Some(1000),
                gid: Some(100),
                ..Attrs::default()
            },
            content_type: Some("text/plain".into()),
            extra: Properties::default(),
        }
    }

    #[test]
    fn standard_keys_come_from_fields() {
        let file = entry("report.tar.gz", EntryKind::File);
        let get = |key| file.property(key);
        assert_eq!(get(keys::NAME), Some(PropertyValue::text("report.tar.gz")));
        assert_eq!(get(keys::EXT), Some(PropertyValue::text("gz")));
        assert_eq!(get(keys::SIZE), Some(PropertyValue::Size(1234)));
        assert_eq!(
            get(keys::MODIFIED),
            Some(PropertyValue::Time(UNIX_EPOCH + Duration::from_secs(10)))
        );
        assert_eq!(get(keys::CREATED), None);
        assert_eq!(get(keys::KIND), Some(PropertyValue::text("file")));
        assert_eq!(
            get(keys::CONTENT_TYPE),
            Some(PropertyValue::text("text/plain"))
        );
        assert_eq!(get(keys::UNIX_MODE), Some(PropertyValue::Mode(0o100_644)));
        assert_eq!(get(keys::UNIX_UID), Some(PropertyValue::UInt(1000)));
        assert_eq!(get(keys::UNIX_GID), Some(PropertyValue::UInt(100)));
        assert_eq!(get(keys::HIDDEN), Some(PropertyValue::Bool(false)));
        assert_eq!(get(keys::READONLY), Some(PropertyValue::Bool(false)));
        assert_eq!(get(keys::LINK_TARGET), None);
        assert_eq!(get(keys::LINK_BROKEN), None);
        // No Windows attributes known: no win.* values.
        assert_eq!(get(keys::WIN_ATTRIBUTES), None);
        assert_eq!(get(keys::WIN_HIDDEN), None);
        assert_eq!(get(keys::ACCESSED), None);
        assert_eq!(get("archive.method"), None);
    }

    #[test]
    fn extension_matches_the_ext_column() {
        assert_eq!(extension("a.txt", false), Some("txt"));
        assert_eq!(extension("a.txt", true), None);
        assert_eq!(extension(".bashrc", false), None);
        assert_eq!(extension("noext", false), None);
        assert_eq!(extension("trailing.", false), Some(""));
        let dir = entry("folder.d", EntryKind::Dir);
        assert_eq!(dir.property(keys::EXT), None);
        assert_eq!(
            dir.property(keys::KIND),
            Some(PropertyValue::text("directory"))
        );
        let dir_link = entry(
            "link.d",
            EntryKind::Symlink {
                target: "folder.d".into(),
                broken: false,
                to_dir: true,
            },
        );
        assert_eq!(dir_link.property(keys::EXT), None);
    }

    #[test]
    fn links_expose_target_and_broken_state() {
        let link = entry(
            "link",
            EntryKind::Symlink {
                target: "../missing".into(),
                broken: true,
                to_dir: false,
            },
        );
        assert_eq!(
            link.property(keys::KIND),
            Some(PropertyValue::text("symlink"))
        );
        assert_eq!(
            link.property(keys::LINK_TARGET),
            Some(PropertyValue::text("../missing"))
        );
        assert_eq!(
            link.property(keys::LINK_BROKEN),
            Some(PropertyValue::Bool(true))
        );
    }

    #[test]
    fn cloud_placeholders_and_offline_files_need_a_recall() {
        let mut file = entry("report.docx", EntryKind::File);
        assert!(!file.needs_recall());
        for flags in [
            win_attr::RECALL_ON_DATA_ACCESS,
            win_attr::RECALL_ON_OPEN | win_attr::ARCHIVE,
            win_attr::OFFLINE,
        ] {
            file.attrs.windows_flags = flags;
            assert!(file.needs_recall(), "{flags:#x}");
        }
        file.attrs.windows_flags = win_attr::HIDDEN | win_attr::SYSTEM | win_attr::ARCHIVE;
        assert!(!file.needs_recall());
    }

    #[test]
    fn hidden_and_readonly_are_normalised_across_platforms() {
        let mut unix = entry(".profile", EntryKind::File);
        unix.attrs.hidden = true;
        unix.attrs.readonly = true;
        assert_eq!(unix.property(keys::HIDDEN), Some(PropertyValue::Bool(true)));
        assert_eq!(
            unix.property(keys::READONLY),
            Some(PropertyValue::Bool(true))
        );

        let mut windows = entry("desktop.ini", EntryKind::File);
        windows.attrs.windows_flags = win_attr::HIDDEN | win_attr::SYSTEM | win_attr::READONLY;
        assert_eq!(
            windows.property(keys::HIDDEN),
            Some(PropertyValue::Bool(true))
        );
        assert_eq!(
            windows.property(keys::READONLY),
            Some(PropertyValue::Bool(true))
        );
        assert_eq!(
            windows.property(keys::WIN_ATTRIBUTES),
            Some(PropertyValue::Attributes(0x7))
        );
        assert_eq!(
            windows.property(keys::WIN_SYSTEM),
            Some(PropertyValue::Bool(true))
        );
        assert_eq!(
            windows.property(keys::WIN_ARCHIVE),
            Some(PropertyValue::Bool(false))
        );
        assert_eq!(
            windows.property(keys::WIN_ENCRYPTED),
            Some(PropertyValue::Bool(false))
        );
    }

    #[test]
    fn other_keys_come_from_extras() {
        let mut file = entry("a", EntryKind::File);
        file.extra = Properties::new([
            (
                PropertyKey::from_static(keys::UNIX_INODE),
                PropertyValue::UInt(42),
            ),
            ("archive.method".into(), PropertyValue::text("deflate")),
            // A standard key with a field always comes from the field.
            (PropertyKey::from_static(keys::SIZE), PropertyValue::Size(1)),
        ]);
        assert_eq!(
            file.property(keys::UNIX_INODE),
            Some(PropertyValue::UInt(42))
        );
        assert_eq!(
            file.property("archive.method"),
            Some(PropertyValue::text("deflate"))
        );
        assert_eq!(file.property(keys::SIZE), Some(PropertyValue::Size(1234)));
        let mut other = file.clone();
        assert_eq!(other, file);
        other.extra = Properties::default();
        assert_ne!(other, file);
    }

    #[test]
    fn empty_fields_fall_back_to_extras() {
        let mut member = entry("a", EntryKind::File);
        member.attrs.unix_mode = None;
        member.attrs.uid = None;
        member.extra = Properties::new([
            (
                PropertyKey::from_static(keys::UNIX_MODE),
                PropertyValue::Mode(0o100_600),
            ),
            (
                PropertyKey::from_static(keys::UNIX_UID),
                PropertyValue::UInt(5_000_000_000),
            ),
            (
                PropertyKey::from_static(keys::UNIX_GID),
                PropertyValue::UInt(7),
            ),
        ]);
        assert_eq!(
            member.property(keys::UNIX_MODE),
            Some(PropertyValue::Mode(0o100_600))
        );
        assert_eq!(
            member.property(keys::UNIX_UID),
            Some(PropertyValue::UInt(5_000_000_000))
        );
        // A set field still wins over the extras.
        assert_eq!(
            member.property(keys::UNIX_GID),
            Some(PropertyValue::UInt(100))
        );
        assert_eq!(member.property(keys::CREATED), None);
    }
}

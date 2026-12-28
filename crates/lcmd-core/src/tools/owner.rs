//! The Owner column: where the name of the owner of an entry comes from.
//!
//! A backend may give the name itself (the user name stored in an archive,
//! `owner::user` of `GVfs`, the owner of Data Lake Storage). Without one it is
//! the numeric id of the owner: of a file of this computer it is looked up in
//! its accounts ([`crate::perms::accounts`]), of any other file (archive, disk
//! image, remote place) it belongs to another system and is shown as a number.
//! An entry without an id (a file system that would make one up, Windows) has
//! no owner.
//!
//! Looking a name up may block, so this module never does it: the caller asks
//! [`OwnerSource::account`] which ids it needs and hands the answers back as
//! [`AccountNames`].

use std::collections::HashMap;

use crate::property::{PropertyValue, keys};
use crate::{Entry, Location};

/// The id of the built-in column.
pub const COLUMN_ID: &str = "owner";

/// The property keys under which backends give the name of the owner.
pub const NAME_KEYS: [&str; 3] = ["archive.user", "gvfs.owner", "adls.owner"];

/// The accounts of this computer looked up so far, by user id; `None` for an
/// id without a name.
pub type AccountNames = HashMap<u32, Option<String>>;

/// Where the owner shown for an entry comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OwnerSource {
    /// The name the backend gave.
    Name(String),
    /// A user of this computer, whose name is to be looked up.
    Account(u32),
    /// A user of another system: only the number.
    Number(u32),
    /// The entry has no owner.
    Unknown,
}

impl OwnerSource {
    /// The source of the owner of `entry`.
    #[must_use]
    pub fn of(entry: &Entry) -> Self {
        for key in NAME_KEYS {
            if let Some(PropertyValue::Text(name)) = entry.extra.get(key) {
                // The name comes from the file or server: it stays on one line.
                let name: String = name.chars().filter(|c| !c.is_control()).collect();
                if !name.trim().is_empty() {
                    return Self::Name(name);
                }
            }
        }
        let uid = match entry.property(keys::UNIX_UID) {
            Some(PropertyValue::UInt(uid)) => u32::try_from(uid).ok(),
            _ => None,
        };
        match uid {
            Some(uid) if has_local_accounts(&entry.location) => Self::Account(uid),
            Some(uid) => Self::Number(uid),
            None => Self::Unknown,
        }
    }

    /// The id to look up in the accounts of this computer, if any.
    #[must_use]
    pub fn account(&self) -> Option<u32> {
        match self {
            Self::Account(uid) => Some(*uid),
            _ => None,
        }
    }

    /// The cell of the column: empty without an owner, and until the name of
    /// an account has been looked up.
    #[must_use]
    pub fn text(&self, names: &AccountNames) -> String {
        match self {
            Self::Name(name) => name.clone(),
            Self::Account(uid) => match names.get(uid) {
                Some(Some(name)) => name.clone(),
                Some(None) => uid.to_string(),
                None => String::new(),
            },
            Self::Number(uid) => uid.to_string(),
            Self::Unknown => String::new(),
        }
    }

    /// The order of the column: names first (ignoring case), then numbers
    /// (also the accounts not looked up yet), then entries without an owner.
    pub(crate) fn sort_key(&self, names: &AccountNames) -> (u8, String, u32) {
        let by_name = |name: &str| (0, name.to_lowercase(), 0);
        match self {
            Self::Name(name) => by_name(name),
            Self::Account(uid) => match names.get(uid) {
                Some(Some(name)) => by_name(name),
                _ => (1, String::new(), *uid),
            },
            Self::Number(uid) => (1, String::new(), *uid),
            Self::Unknown => (2, String::new(), 0),
        }
    }
}

/// Whether the user ids at `location` are those of this computer: local files,
/// also when opened with administrator rights or lying in the Trash.
#[must_use]
pub fn has_local_accounts(location: &Location) -> bool {
    match location {
        Location::Local(_) => true,
        Location::Remote { uri } => {
            crate::elevate::is_admin_uri(uri) || crate::trash::is_trash(location)
        }
        Location::Archive { .. } | Location::Virtual { .. } => false,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::location::ArchivePath;
    use crate::{Attrs, EntryKind, Properties, PropertyKey, SortKey, SortSpec};

    fn entry(name: &str, location: Location, uid: Option<u32>, user: Option<&str>) -> Entry {
        let extra: Properties = user
            .map(|user| {
                (
                    PropertyKey::from_static("archive.user"),
                    PropertyValue::text(user),
                )
            })
            .into_iter()
            .collect();
        Entry {
            name: name.into(),
            location,
            kind: EntryKind::File,
            size: Some(1),
            modified: None,
            created: None,
            attrs: Attrs {
                uid,
                ..Attrs::default()
            },
            content_type: None,
            extra,
        }
    }

    fn local() -> Location {
        Location::local("/tmp/x")
    }

    fn member() -> Location {
        Location::Archive {
            container: Box::new(Location::local("/tmp/a.tar")),
            inner: ArchivePath("x".into()),
        }
    }

    fn remote(uri: &str) -> Location {
        Location::Remote { uri: uri.into() }
    }

    fn names() -> AccountNames {
        [(1000, Some("Zoe".to_owned())), (1001, None)].into()
    }

    #[test]
    fn the_name_of_the_backend_comes_first_then_the_account_then_the_number() {
        let cases = [
            (local(), Some(1000), None, "Zoe"),
            (local(), Some(1001), None, "1001"),
            (local(), Some(1002), None, ""),
            (local(), None, None, ""),
            (local(), Some(1000), Some("given"), "given"),
            (local(), Some(1000), Some(" "), "Zoe"),
            (member(), Some(1000), None, "1000"),
            (member(), Some(1000), Some("tar\nuser"), "taruser"),
            (member(), None, None, ""),
            (remote("sftp://host/x"), Some(1000), None, "1000"),
            (remote("admin:///etc/x"), Some(1000), None, "Zoe"),
        ];
        for (location, uid, user, expected) in cases {
            let entry = entry("x", location.clone(), uid, user);
            assert_eq!(
                OwnerSource::of(&entry).text(&names()),
                expected,
                "{location} {uid:?} {user:?}"
            );
        }
    }

    #[test]
    fn only_accounts_of_this_computer_are_looked_up() {
        let of = |location, user| OwnerSource::of(&entry("x", location, Some(5), user)).account();
        assert_eq!(of(local(), None), Some(5));
        assert_eq!(of(local(), Some("given")), None);
        assert_eq!(of(member(), None), None);
        assert_eq!(of(remote("sftp://host/x"), None), None);
    }

    #[test]
    fn a_number_stored_as_a_property_counts() {
        // Archives report the id as a property, not in the field.
        let mut member = entry("x", member(), None, None);
        member.extra = [(
            PropertyKey::from_static(keys::UNIX_UID),
            PropertyValue::UInt(7),
        )]
        .into_iter()
        .collect();
        assert_eq!(OwnerSource::of(&member), OwnerSource::Number(7));
    }

    #[test]
    fn sorts_by_name_then_number_then_nothing_with_ties_by_name() {
        let mut entries: Vec<Arc<Entry>> = [
            ("none-b", None, None),
            ("seven", Some(7), None),
            ("zoe-b", Some(1000), None),
            ("amy", Some(3), Some("amy")),
            ("none-a", None, None),
            ("nameless", Some(1001), None),
            ("zoe-a", Some(1000), None),
        ]
        .into_iter()
        .map(|(name, uid, user)| Arc::new(entry(name, local(), uid, user)))
        .collect();
        let mut spec = SortSpec {
            key: SortKey::Owner,
            ..SortSpec::default()
        };
        let order = |entries: &[Arc<Entry>]| -> Vec<String> {
            entries
                .iter()
                .map(|entry| entry.name.to_string_lossy().into_owned())
                .collect()
        };
        spec.sort_with_owners(&mut entries, &names());
        assert_eq!(
            order(&entries),
            [
                "amy", "zoe-a", "zoe-b", "seven", "nameless", "none-a", "none-b"
            ]
        );
        spec.ascending = false;
        spec.sort_with_owners(&mut entries, &names());
        assert_eq!(
            order(&entries),
            [
                "none-b", "none-a", "nameless", "seven", "zoe-b", "zoe-a", "amy"
            ]
        );
    }

    #[test]
    fn the_sort_key_round_trips() {
        let spec = SortSpec {
            key: SortKey::Owner,
            ..SortSpec::default()
        };
        let text = toml::to_string(&spec).unwrap();
        assert!(text.contains("key = \"owner\""), "{text}");
        assert_eq!(toml::from_str::<SortSpec>(&text).unwrap(), spec);
    }
}

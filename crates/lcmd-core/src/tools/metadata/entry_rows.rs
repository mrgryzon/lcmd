//! What a directory entry says about itself beyond name, size and dates:
//! permissions, owner, link target and the properties a backend adds (archive
//! members: packed size, method, CRC, …). The metadata view shows them for
//! files and folders that are not on the local disk, where no file can be
//! opened for `stat`.

use std::borrow::Cow;

use crate::Entry;
use crate::property::{PropertyValue, keys, standard};
use crate::vfs::archive::archive_properties;

/// One row: `label` is a message to translate (an unknown backend key stays as
/// it is).
#[derive(Clone, Debug, PartialEq)]
pub struct EntryRow {
    pub key: String,
    pub label: Cow<'static, str>,
    pub value: PropertyValue,
}

/// Keys the "File" group of the metadata view shows itself.
const SHOWN_ELSEWHERE: &[&str] = &[
    keys::NAME,
    keys::EXT,
    keys::SIZE,
    keys::MODIFIED,
    keys::CREATED,
    keys::ACCESSED,
    keys::KIND,
    keys::CONTENT_TYPE,
];

/// The standard properties the entry has, then the archive properties, then
/// any other property of the entry, in a stable order. Flags that are off and
/// the ones shown elsewhere are left out.
pub fn entry_rows(entry: &Entry) -> Vec<EntryRow> {
    let mut rows = Vec::new();
    let mut seen: Vec<&str> = Vec::new();
    let known = standard().iter().chain(archive_properties());
    for descriptor in known {
        let key = descriptor.key.as_str();
        seen.push(key);
        if SHOWN_ELSEWHERE.contains(&key) {
            continue;
        }
        let Some(value) = entry.property(key) else {
            continue;
        };
        if matches!(key, keys::HIDDEN | keys::READONLY | keys::LINK_BROKEN)
            && value == PropertyValue::Bool(false)
        {
            continue;
        }
        rows.push(EntryRow {
            key: key.to_owned(),
            label: descriptor.label.clone(),
            value,
        });
    }
    for (key, value) in entry.extra.iter() {
        if !seen.contains(&key.as_str()) {
            rows.push(EntryRow {
                key: key.as_str().to_owned(),
                label: Cow::Owned(key.as_str().to_owned()),
                value: value.clone(),
            });
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::property::{Properties, PropertyKey};
    use crate::{EntryKind, Location};

    fn member() -> Entry {
        Entry {
            name: "a.txt".into(),
            location: Location::local("/x/a.txt"),
            kind: EntryKind::File,
            size: Some(10),
            modified: None,
            created: None,
            attrs: crate::entry::Attrs {
                unix_mode: Some(0o100_640),
                uid: Some(1000),
                ..Default::default()
            },
            content_type: None,
            extra: Properties::new([
                (
                    PropertyKey::from("archive.method"),
                    PropertyValue::text("deflate"),
                ),
                (
                    PropertyKey::from("archive.compressed_size"),
                    PropertyValue::Size(7),
                ),
                (PropertyKey::from("tar.odd"), PropertyValue::text("x")),
            ]),
        }
    }

    #[test]
    fn rows_list_attributes_archive_properties_and_unknown_keys() {
        let rows = entry_rows(&member());
        let keys: Vec<&str> = rows.iter().map(|row| row.key.as_str()).collect();
        assert!(keys.contains(&"unix.mode"));
        assert!(keys.contains(&"unix.uid"));
        assert!(keys.contains(&"archive.method"));
        assert!(keys.contains(&"archive.compressed_size"));
        assert_eq!(keys.last(), Some(&"tar.odd"));
        // Shown by the File group, and flags that are off: not here.
        for hidden in ["name", "size", "modified", "kind", "hidden", "readonly"] {
            assert!(!keys.contains(&hidden), "{hidden}");
        }
        let method = rows.iter().find(|row| row.key == "archive.method");
        assert_eq!(method.map(|row| row.label.as_ref()), Some("Method"));
    }
}

use std::collections::HashSet;

use crate::EntryKey;

#[derive(Clone, Debug, Default)]
pub struct MarkSet {
    entries: HashSet<EntryKey>,
}

impl MarkSet {
    pub fn contains(&self, key: &EntryKey) -> bool {
        self.entries.contains(key)
    }

    pub fn toggle(&mut self, key: EntryKey) -> bool {
        if self.entries.remove(&key) {
            false
        } else {
            self.entries.insert(key);
            true
        }
    }

    pub fn set(&mut self, key: EntryKey, marked: bool) {
        if marked {
            self.entries.insert(key);
        } else {
            self.entries.remove(&key);
        }
    }

    /// How many of `entries` are marked and the bytes of the marked files. A
    /// folder adds nothing: its listed size says nothing about what is in it.
    pub fn summary(&self, entries: &[std::sync::Arc<crate::Entry>]) -> (usize, u64) {
        if self.entries.is_empty() {
            return (0, 0);
        }
        // Only entries whose name is marked somewhere need a key (a clone of
        // the location and the name) for the exact lookup.
        let names: HashSet<&std::ffi::OsStr> = self
            .entries
            .iter()
            .map(|key| key.name.as_os_str())
            .collect();
        entries
            .iter()
            .filter(|entry| names.contains(entry.name.as_os_str()))
            .filter(|entry| self.contains(&entry.key()))
            .fold((0, 0_u64), |(count, size), entry| {
                let own = if entry.is_dir() { None } else { entry.size };
                (count + 1, size.saturating_add(own.unwrap_or(0)))
            })
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&EntryKey) -> bool) {
        self.entries.retain(|key| keep(key));
    }

    pub fn iter(&self) -> impl Iterator<Item = &EntryKey> {
        self.entries.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Attrs, Entry, EntryKind, Location};
    use std::sync::Arc;

    #[test]
    fn a_marked_folder_adds_no_size_of_its_own() {
        let entry = |name: &str, kind| {
            Arc::new(Entry {
                name: name.into(),
                location: Location::local(format!("/marks/{name}")),
                kind,
                size: Some(4096),
                modified: None,
                created: None,
                attrs: Attrs::default(),
                content_type: None,
                extra: crate::Properties::default(),
            })
        };
        let entries = vec![entry("dir", EntryKind::Dir), entry("file", EntryKind::File)];
        let mut marks = MarkSet::default();
        for entry in &entries {
            marks.set(entry.key(), true);
        }
        assert_eq!(marks.summary(&entries), (2, 4096));
    }

    proptest::proptest! {
        #[test]
        fn summary_counts_only_current_marked_entries(sizes in proptest::collection::vec(proptest::option::of(0_u64..100_000), 0..50)) {
            let entries: Vec<_> = sizes.iter().enumerate().map(|(index, size)| Arc::new(Entry {
                name: index.to_string().into(), location: Location::local(format!("/marks/{index}")),
                kind: EntryKind::File, size: *size, modified: None, created: None,
                attrs: Attrs::default(), content_type: None, extra: crate::Properties::default(),
            })).collect();
            let mut marks = MarkSet::default();
            for entry in entries.iter().step_by(2) { marks.set(entry.key(), true); }
            let expected: u64 = sizes.iter().step_by(2).flatten().sum();
            proptest::prop_assert_eq!(marks.summary(&entries), (entries.len().div_ceil(2), expected));
            if let Some(first) = entries.first() {
                marks.toggle(first.key());
                proptest::prop_assert!(!marks.contains(&first.key()));
            }
        }
    }
}

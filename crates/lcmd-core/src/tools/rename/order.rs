//! Ordering helpers for the item list of a rename: the counter follows the order of
//! the entries given to the plan.

use std::cmp::Ordering;
use std::ffi::OsStr;

use crate::Entry;
use crate::name_order::NameOrder;

/// What to sort the items by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrderKey {
    /// Name in natural order (`file2` before `file10`), as the panels order
    /// names ([`crate::name_order`]).
    Name,
    /// Extension, then name.
    Extension,
    /// Modification time (creation time when there is none); items without a time
    /// come first.
    Modified,
    /// Size; items without one count as 0.
    Size,
}

fn extension_of(entry: &Entry) -> String {
    std::path::Path::new(&entry.name)
        .extension()
        .map(OsStr::to_string_lossy)
        .map(std::borrow::Cow::into_owned)
        .unwrap_or_default()
}

fn compare(left: &Entry, right: &Entry, key: OrderKey, names: &NameOrder) -> Ordering {
    let by_name = || names.compare_names(&left.name, &right.name, true);
    match key {
        OrderKey::Name => by_name(),
        OrderKey::Extension => names
            .compare(&extension_of(left), &extension_of(right), true)
            .then_with(by_name),
        OrderKey::Modified => left
            .modified
            .or(left.created)
            .cmp(&right.modified.or(right.created))
            .then_with(by_name),
        OrderKey::Size => left
            .size
            .unwrap_or(0)
            .cmp(&right.size.unwrap_or(0))
            .then_with(by_name),
    }
}

/// Sorts `entries` by `key`, descending when asked. The sort is stable: equal items
/// keep their order (also when descending).
pub fn sort_entries(entries: &mut [Entry], key: OrderKey, descending: bool) {
    let names = NameOrder::current();
    entries.sort_by(|left, right| {
        let order = compare(left, right, key, &names);
        if descending { order.reverse() } else { order }
    });
}

/// Moves the item at `index` one place up (towards the start). Returns its new index,
/// or `None` when it is already first or `index` is out of range.
pub fn move_up<T>(items: &mut [T], index: usize) -> Option<usize> {
    if index == 0 || index >= items.len() {
        return None;
    }
    items.swap(index, index - 1);
    Some(index - 1)
}

/// Moves the item at `index` one place down. Returns its new index, or `None` when
/// it is already last or `index` is out of range.
pub fn move_down<T>(items: &mut [T], index: usize) -> Option<usize> {
    if index + 1 >= items.len() {
        return None;
    }
    items.swap(index, index + 1);
    Some(index + 1)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;
    use crate::{Attrs, EntryKind, Location};

    fn entry(name: &str, size: u64, seconds: Option<u64>) -> Entry {
        Entry {
            name: name.into(),
            location: Location::local(format!("/x/{name}")),
            kind: EntryKind::File,
            size: Some(size),
            modified: seconds.map(|seconds| UNIX_EPOCH + Duration::from_secs(seconds)),
            created: None,
            attrs: Attrs::default(),
            content_type: None,
            extra: crate::Properties::default(),
        }
    }

    fn names(entries: &[Entry]) -> Vec<String> {
        entries
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect()
    }

    fn sample() -> Vec<Entry> {
        vec![
            entry("b10.txt", 5, Some(30)),
            entry("a.zip", 50, Some(10)),
            entry("B2.txt", 5, None),
            entry("c.md", 1, Some(20)),
        ]
    }

    #[test]
    fn sorts_by_name_naturally_and_ignoring_case() {
        let mut entries = sample();
        sort_entries(&mut entries, OrderKey::Name, false);
        assert_eq!(names(&entries), ["a.zip", "B2.txt", "b10.txt", "c.md"]);
        sort_entries(&mut entries, OrderKey::Name, true);
        assert_eq!(names(&entries), ["c.md", "b10.txt", "B2.txt", "a.zip"]);
    }

    #[test]
    fn sorts_by_extension_then_name() {
        let mut entries = sample();
        sort_entries(&mut entries, OrderKey::Extension, false);
        assert_eq!(names(&entries), ["c.md", "B2.txt", "b10.txt", "a.zip"]);
        sort_entries(&mut entries, OrderKey::Extension, true);
        assert_eq!(names(&entries), ["a.zip", "b10.txt", "B2.txt", "c.md"]);
    }

    #[test]
    fn sorts_by_date_and_size() {
        let mut entries = sample();
        sort_entries(&mut entries, OrderKey::Modified, false);
        assert_eq!(names(&entries), ["B2.txt", "a.zip", "c.md", "b10.txt"]);
        sort_entries(&mut entries, OrderKey::Modified, true);
        assert_eq!(names(&entries), ["b10.txt", "c.md", "a.zip", "B2.txt"]);
        sort_entries(&mut entries, OrderKey::Size, false);
        assert_eq!(names(&entries), ["c.md", "B2.txt", "b10.txt", "a.zip"]);
        sort_entries(&mut entries, OrderKey::Size, true);
        assert_eq!(names(&entries), ["a.zip", "b10.txt", "B2.txt", "c.md"]);
    }

    #[test]
    fn items_move_up_and_down() {
        let mut items = vec![1, 2, 3];
        assert_eq!(move_up(&mut items, 0), None);
        assert_eq!(move_up(&mut items, 2), Some(1));
        assert_eq!(items, [1, 3, 2]);
        assert_eq!(move_down(&mut items, 2), None);
        assert_eq!(move_down(&mut items, 0), Some(1));
        assert_eq!(items, [3, 1, 2]);
        assert_eq!(move_up(&mut items, 9), None);
        assert_eq!(move_down(&mut items, 9), None);
        assert_eq!(move_down(&mut Vec::<u8>::new(), 0), None);
    }

    #[test]
    fn the_counter_follows_the_order() {
        use crate::rename::{RenamePlan, RenameSpec};
        let mut entries = vec![entry("b", 1, None), entry("a", 1, None)];
        let spec = || RenameSpec {
            mask: "[C]".into(),
            ..RenameSpec::default()
        };
        let first = RenamePlan::build(&entries, spec());
        assert_eq!(first.items[0].to.file_name().unwrap(), "001");
        assert_eq!(first.items[0].from.file_name().unwrap(), "b");
        sort_entries(&mut entries, OrderKey::Name, false);
        let second = RenamePlan::build(&entries, spec());
        assert_eq!(second.items[0].from.file_name().unwrap(), "a");
        assert_eq!(second.items[0].to.file_name().unwrap(), "001");
        move_down(&mut entries, 0);
        let third = RenamePlan::build(&entries, spec());
        assert_eq!(third.items[1].from.file_name().unwrap(), "a");
        assert_eq!(third.items[1].to.file_name().unwrap(), "002");
    }
}

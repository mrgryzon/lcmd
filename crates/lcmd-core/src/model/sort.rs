use std::borrow::Cow;
use std::cmp::Ordering;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::name_order::{NameKey, NameOrder};
use crate::script::SortValue;
use crate::{CustomColumns, Entry, Location};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortKey {
    #[default]
    Name,
    Ext,
    Size,
    Date,
    Attrs,
    /// The Git status column ([`crate::git`]): changed entries first. Sorts like
    /// [`SortKey::Name`] where there is no Git status to sort by.
    Git,
    /// The Comment column ([`crate::comments`]): by the text of the comment,
    /// entries without one first. Sorts like [`SortKey::Name`] where there
    /// are no comments to sort by.
    Comment,
    /// The Owner column ([`crate::owner`]): by the name of the owner, then by
    /// its number, entries without an owner together.
    Owner,
    /// The custom column with this id (`[[custom_columns]]`). Sorts like
    /// [`SortKey::Name`] when no such column exists.
    Custom(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SortSpec {
    pub key: SortKey,
    pub ascending: bool,
    pub dirs_first: bool,
    pub natural: bool,
    /// How names are compared (case, the rules of a language). The user's
    /// settings, not a part of a tab: never saved with it.
    #[serde(skip)]
    pub names: NameOrder,
}

impl Default for SortSpec {
    fn default() -> Self {
        Self {
            key: SortKey::Name,
            ascending: true,
            dirs_first: true,
            natural: true,
            names: NameOrder::current(),
        }
    }
}

impl SortSpec {
    /// Compares two entries by a built-in key. A custom key compares like Name; use
    /// [`SortSpec::sort_with`] to sort by a custom column.
    pub fn comparator(&self, left: &Entry, right: &Entry) -> Ordering {
        self.order(left, right, || self.builtin(left, right))
    }

    /// Like [`SortSpec::comparator`], for a listing that is a branch view (the
    /// flattened tree below a folder). The name key then orders by the full path:
    /// the items of a folder stay together and a folder's content follows it, folders
    /// first within each level when `dirs_first` is set. The other keys sort as usual
    /// (directories first, if set) and break ties by path.
    pub fn branch_comparator(&self, left: &Entry, right: &Entry) -> Ordering {
        if matches!(
            self.key,
            SortKey::Name | SortKey::Git | SortKey::Comment | SortKey::Owner | SortKey::Custom(_)
        ) {
            return self.path_order(left, right);
        }
        if self.dirs_first && left.is_dir_like() != right.is_dir_like() {
            return if left.is_dir_like() {
                Ordering::Less
            } else {
                Ordering::Greater
            };
        }
        let mut result = self.builtin(left, right);
        if !self.ascending {
            result = result.reverse();
        }
        result.then_with(|| self.path_order(left, right))
    }

    /// The comparator of a listing: [`SortSpec::branch_comparator`] for a branch view,
    /// else [`SortSpec::comparator`].
    pub fn listing_comparator(&self, branch: bool, left: &Entry, right: &Entry) -> Ordering {
        if branch {
            self.branch_comparator(left, right)
        } else {
            self.comparator(left, right)
        }
    }

    /// Compares by full path, component by component. A component is a folder when
    /// more follows it, or when its entry is one. The direction applies to the names,
    /// never to "a folder before its content" or "folders first".
    fn path_order(&self, left: &Entry, right: &Entry) -> Ordering {
        let compare = |a: &str, b: &str| {
            // Most paths begin with the same folders.
            if a == b {
                return Ordering::Equal;
            }
            // Total, or the contents of `A` and `a` would be mixed.
            let result = self
                .names
                .compare(a, b, self.natural)
                .then_with(|| a.cmp(b));
            if self.ascending {
                result
            } else {
                result.reverse()
            }
        };
        let result = match (&left.location, &right.location) {
            (Location::Local(a), Location::Local(b)) => self.compare_components(
                left,
                right,
                a.components()
                    .map(|part| part.as_os_str().to_string_lossy()),
                b.components()
                    .map(|part| part.as_os_str().to_string_lossy()),
                compare,
            ),
            (
                Location::Archive {
                    container: ca,
                    inner: a,
                },
                Location::Archive {
                    container: cb,
                    inner: b,
                },
            ) if ca == cb => self.compare_components(
                left,
                right,
                a.0.components()
                    .map(|part| part.as_os_str().to_string_lossy()),
                b.0.components()
                    .map(|part| part.as_os_str().to_string_lossy()),
                compare,
            ),
            (Location::Remote { uri: a }, Location::Remote { uri: b }) => self.compare_components(
                left,
                right,
                a.split('/')
                    .filter(|part| !part.is_empty())
                    .map(|part| std::borrow::Cow::Owned(crate::vfs::branch::percent_decode(part))),
                b.split('/')
                    .filter(|part| !part.is_empty())
                    .map(|part| std::borrow::Cow::Owned(crate::vfs::branch::percent_decode(part))),
                compare,
            ),
            _ => compare(&left.location.to_string(), &right.location.to_string()),
        };
        result.then_with(|| left.location.to_string().cmp(&right.location.to_string()))
    }

    fn compare_components<'a>(
        &self,
        left: &Entry,
        right: &Entry,
        left_parts: impl Iterator<Item = std::borrow::Cow<'a, str>>,
        right_parts: impl Iterator<Item = std::borrow::Cow<'a, str>>,
        compare: impl Fn(&str, &str) -> Ordering,
    ) -> Ordering {
        let mut left_parts = left_parts.peekable();
        let mut right_parts = right_parts.peekable();
        loop {
            let (Some(a), Some(b)) = (left_parts.next(), right_parts.next()) else {
                // The shorter path (the folder itself) comes before its content.
                return left_parts
                    .peek()
                    .is_some()
                    .cmp(&right_parts.peek().is_some());
            };
            if self.dirs_first {
                let a_dir = left_parts.peek().is_some() || left.is_dir_like();
                let b_dir = right_parts.peek().is_some() || right.is_dir_like();
                if a_dir != b_dir {
                    return if a_dir {
                        Ordering::Less
                    } else {
                        Ordering::Greater
                    };
                }
            }
            let result = compare(&a, &b);
            if result != Ordering::Equal {
                return result;
            }
        }
    }

    /// Directories first, the `primary` order of the key, then the tie-breakers, then
    /// the sort direction.
    fn order(&self, left: &Entry, right: &Entry, primary: impl FnOnce() -> Ordering) -> Ordering {
        if self.dirs_first && left.is_dir_like() != right.is_dir_like() {
            return if left.is_dir_like() {
                Ordering::Less
            } else {
                Ordering::Greater
            };
        }

        let mut result = primary();
        if result == Ordering::Equal {
            // As the Name column orders them; by bytes where that sees no difference.
            result = self
                .names
                .compare_names(&left.name, &right.name, self.natural);
        }
        if result == Ordering::Equal && left.location != right.location {
            // Same name in different directories (branch view): order by path.
            result = left.location.to_string().cmp(&right.location.to_string());
        }
        if !self.ascending {
            result = result.reverse();
        }
        result
    }

    fn builtin(&self, left: &Entry, right: &Entry) -> Ordering {
        match &self.key {
            SortKey::Name
            | SortKey::Git
            | SortKey::Comment
            | SortKey::Owner
            | SortKey::Custom(_) => match (left.name.to_str(), right.name.to_str()) {
                (Some(left), Some(right)) => self.names.compare(left, right, self.natural),
                _ => self.names.compare(
                    &left.name.to_string_lossy(),
                    &right.name.to_string_lossy(),
                    self.natural,
                ),
            },
            SortKey::Ext => self.names.compare(
                extension_of(&left.name.to_string_lossy()),
                extension_of(&right.name.to_string_lossy()),
                self.natural,
            ),
            SortKey::Size => compare_option(left.size, right.size),
            SortKey::Date => compare_option(left.modified, right.modified),
            SortKey::Attrs => compare_option(
                left.attrs.unix_mode.map(u64::from),
                right.attrs.unix_mode.map(u64::from),
            ),
        }
    }

    /// Sorts by a built-in key (a custom key sorts by name).
    ///
    /// The name and extension keys compute their comparison key (the extension
    /// slice, the case-folded name, the collation key of the language) once per
    /// entry, not once per comparison; the order is exactly that of
    /// [`SortSpec::comparator`].
    pub fn sort(&self, entries: &mut [Arc<Entry>]) {
        if !self.has_text_key() || entries.len() < 2 {
            entries.sort_by(|left, right| self.comparator(left, right));
            return;
        }
        // Many entries share an extension, so their names are compared by
        // keys too.
        let by_ext = self.key == SortKey::Ext;
        let keys = for_each_entry(entries, |entry| {
            let name = by_ext.then(|| self.names.key(entry.name.to_string_lossy(), self.natural));
            (self.text_key(entry), name)
        });
        let mut order: Vec<usize> = (0..entries.len()).collect();
        order.sort_by(|&left, &right| {
            let (a, b) = (&entries[left], &entries[right]);
            self.order(a, b, || {
                let (first, second) = (&keys[left], &keys[right]);
                NameOrder::compare_keys(&first.0, &second.0, self.natural).then_with(|| {
                    match (&first.1, &second.1) {
                        (Some(first), Some(second)) => {
                            NameOrder::compare_keys(first, second, self.natural)
                                .then_with(|| a.name.cmp(&b.name))
                        }
                        _ => Ordering::Equal,
                    }
                })
            })
        });
        let sorted: Vec<Arc<Entry>> = order.iter().map(|&at| Arc::clone(&entries[at])).collect();
        for (slot, entry) in entries.iter_mut().zip(sorted) {
            *slot = entry;
        }
    }

    /// Whether the key compares text of the entry (name or extension; Git and
    /// custom keys sort like the name).
    fn has_text_key(&self) -> bool {
        matches!(
            self.key,
            SortKey::Name
                | SortKey::Ext
                | SortKey::Git
                | SortKey::Comment
                | SortKey::Owner
                | SortKey::Custom(_)
        )
    }

    /// What the key compares of `entry`: its name or extension, as
    /// [`NameOrder::key`] makes it.
    fn text_key<'a>(&self, entry: &'a Entry) -> NameKey<'a> {
        let text = entry.name.to_string_lossy();
        let text = if self.key == SortKey::Ext {
            match text {
                Cow::Borrowed(text) => Cow::Borrowed(extension_of(text)),
                Cow::Owned(text) => Cow::Owned(extension_of(&text).to_owned()),
            }
        } else {
            text
        };
        self.names.key(text, self.natural)
    }

    /// [`SortSpec::sort`] for the entries of a branch view.
    pub fn sort_branch(&self, entries: &mut [Arc<Entry>]) {
        entries.sort_by(|left, right| self.branch_comparator(left, right));
    }

    /// Whether [`SortSpec::sort`] alone orders entries for this key: no Git
    /// status or custom column (they sort by values computed from outside the
    /// entry).
    pub fn is_builtin(&self) -> bool {
        !matches!(
            self.key,
            SortKey::Git | SortKey::Comment | SortKey::Owner | SortKey::Custom(_)
        )
    }

    /// Adds `added` to `sorted`, which is already sorted by this spec's built-in
    /// key, giving the order [`SortSpec::sort`] would give all of them: the new
    /// entries are sorted, and each finds its place by a binary search, so a
    /// listing that grows chunk by chunk costs `O(n)` moves but only
    /// `O(k log n)` comparisons per chunk, not `O(n)`.
    pub fn merge_sorted(&self, sorted: &mut Vec<Arc<Entry>>, added: Vec<Arc<Entry>>) {
        self.merge_sorted_in(false, sorted, added);
    }

    /// [`SortSpec::merge_sorted`] for a listing that may be a branch view.
    pub fn merge_sorted_in(
        &self,
        branch: bool,
        sorted: &mut Vec<Arc<Entry>>,
        mut added: Vec<Arc<Entry>>,
    ) {
        if added.is_empty() {
            return;
        }
        let comparator = |left: &Entry, right: &Entry| self.listing_comparator(branch, left, right);
        if branch {
            self.sort_branch(&mut added);
        } else {
            self.sort(&mut added);
        }
        // Where each new entry goes in the old order (after equal ones).
        let mut at = 0;
        let places: Vec<usize> = added
            .iter()
            .map(|entry| {
                at +=
                    sorted[at..].partition_point(|old| comparator(old, entry) != Ordering::Greater);
                at
            })
            .collect();
        let mut merged = Vec::with_capacity(sorted.len() + added.len());
        let mut old = std::mem::take(sorted).into_iter();
        let mut moved = 0;
        for (entry, place) in added.into_iter().zip(places) {
            merged.extend(old.by_ref().take(place - moved));
            moved = place;
            merged.push(entry);
        }
        merged.extend(old);
        *sorted = merged;
    }

    /// Sorts by a built-in key, or by the Git status of the entries of the folder
    /// `git` describes when the key is [`SortKey::Git`] (and `git` is known).
    pub fn sort_with_git(&self, entries: &mut [Arc<Entry>], git: Option<&crate::git::GitView>) {
        let (SortKey::Git, Some(git)) = (&self.key, git) else {
            self.sort(entries);
            return;
        };
        let mut keyed: Vec<(u8, Arc<Entry>)> = entries
            .iter()
            .map(|entry| {
                (
                    git.rank(&entry.name, matches!(entry.kind, crate::EntryKind::Dir)),
                    Arc::clone(entry),
                )
            })
            .collect();
        keyed.sort_by(|(left_rank, left), (right_rank, right)| {
            self.order(left, right, || left_rank.cmp(right_rank))
        });
        for (slot, (_, entry)) in entries.iter_mut().zip(keyed) {
            *slot = entry;
        }
    }

    /// Sorts by a built-in key, or by the comments of the folder when the key
    /// is [`SortKey::Comment`] (and `comments` is known): entries without a
    /// comment first, the others by their text, then by name.
    pub fn sort_with_comments(
        &self,
        entries: &mut [Arc<Entry>],
        comments: Option<&crate::comments::FolderComments>,
    ) {
        let (SortKey::Comment, Some(comments)) = (&self.key, comments) else {
            self.sort(entries);
            return;
        };
        let mut keyed: Vec<(String, Arc<Entry>)> = entries
            .iter()
            .map(|entry| {
                let text = comments
                    .get_os(&entry.name)
                    .map(|comment| crate::comments::one_line(comment).to_lowercase())
                    .unwrap_or_default();
                (text, Arc::clone(entry))
            })
            .collect();
        keyed.sort_by(|(left_text, left), (right_text, right)| {
            self.order(left, right, || {
                self.names.compare(left_text, right_text, self.natural)
            })
        });
        for (slot, (_, entry)) in entries.iter_mut().zip(keyed) {
            *slot = entry;
        }
    }

    /// Sorts by a built-in key, or by the owner when the key is
    /// [`SortKey::Owner`]: by name (those of accounts of this computer as far
    /// as `names` has them), then by number, entries without an owner
    /// together, ties by name.
    pub fn sort_with_owners(&self, entries: &mut [Arc<Entry>], names: &crate::owner::AccountNames) {
        if self.key != SortKey::Owner {
            self.sort(entries);
            return;
        }
        let mut keyed: Vec<_> = entries
            .iter()
            .map(|entry| {
                (
                    crate::owner::OwnerSource::of(entry).sort_key(names),
                    Arc::clone(entry),
                )
            })
            .collect();
        keyed.sort_by(|(left_key, left), (right_key, right)| {
            self.order(left, right, || {
                left_key
                    .0
                    .cmp(&right_key.0)
                    .then_with(|| self.names.compare(&left_key.1, &right_key.1, self.natural))
                    .then_with(|| left_key.2.cmp(&right_key.2))
            })
        });
        for (slot, (_, entry)) in entries.iter_mut().zip(keyed) {
            *slot = entry;
        }
    }

    /// Sorts, also by a custom column of `columns`. Each entry's sort value is
    /// computed once, not per comparison; failing rows sort first. A custom key whose
    /// column does not exist sorts by name.
    pub fn sort_with(&self, entries: &mut [Arc<Entry>], columns: &CustomColumns) {
        let Some(column) = (match &self.key {
            SortKey::Custom(id) => columns.get(id),
            _ => None,
        }) else {
            self.sort(entries);
            return;
        };
        let mut keyed: Vec<(SortValue, Arc<Entry>)> = entries
            .iter()
            .map(|entry| (column.sort_value(entry), Arc::clone(entry)))
            .collect();
        keyed.sort_by(|(left_value, left), (right_value, right)| {
            self.order(left, right, || left_value.cmp(right_value))
        });
        for (slot, (_, entry)) in entries.iter_mut().zip(keyed) {
            *slot = entry;
        }
    }
}

/// Below this many entries the keys of a sort are made on the calling thread.
const PARALLEL_KEYS: usize = 20_000;

/// `make` of every entry, in their order. The keys of a big listing are made on
/// a few threads: a collation key costs several times what the comparisons of
/// its entry do.
fn for_each_entry<'a, T: Send>(
    entries: &'a [Arc<Entry>],
    make: impl Fn(&'a Entry) -> T + Sync,
) -> Vec<T> {
    let threads = if entries.len() < PARALLEL_KEYS {
        1
    } else {
        std::thread::available_parallelism().map_or(1, |count| count.get().min(4))
    };
    if threads == 1 {
        return entries.iter().map(|entry| make(entry)).collect();
    }
    let make = &make;
    std::thread::scope(|scope| {
        let parts: Vec<_> = entries
            .chunks(entries.len().div_ceil(threads))
            .map(|chunk| {
                scope.spawn(move || chunk.iter().map(|entry| make(entry)).collect::<Vec<_>>())
            })
            .collect();
        let mut all = Vec::with_capacity(entries.len());
        for part in parts {
            match part.join() {
                Ok(part) => all.extend(part),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
        all
    })
}

/// The part of a name after its last dot, or "" without a dot.
fn extension_of(name: &str) -> &str {
    name.rsplit_once('.').map_or("", |(_, ext)| ext)
}

fn compare_option<T: Ord>(left: Option<T>, right: Option<T>) -> Ordering {
    match (left, right) {
        (Some(left), Some(right)) => left.cmp(&right),
        (Some(_), None) => Ordering::Greater,
        (None, Some(_)) => Ordering::Less,
        (None, None) => Ordering::Equal,
    }
}

/// The ASCII digits at the start of `text`.
fn digit_run(text: &str) -> &str {
    let end = text
        .bytes()
        .position(|byte| !byte.is_ascii_digit())
        .unwrap_or(text.len());
    &text[..end]
}

pub(crate) fn natural_compare_str(
    left: &str,
    right: &str,
    natural: bool,
    case_sensitive: bool,
) -> Ordering {
    if !natural {
        return if case_sensitive {
            left.cmp(right)
        } else {
            left.to_lowercase().cmp(&right.to_lowercase())
        };
    }

    // Walks both names by slices (no allocation): a run of digits on both
    // sides compares by value, anything else character by character.
    // What both begin with is the same in every order: names of one kind
    // mostly differ near their end. Not from inside a number or a character.
    let mut same = left
        .bytes()
        .zip(right.bytes())
        .take_while(|(left, right)| left == right)
        .count();
    while same > 0 && left.as_bytes()[same - 1].is_ascii_digit() {
        same -= 1;
    }
    while !left.is_char_boundary(same) {
        same -= 1;
    }
    let mut left = &left[same..];
    let mut right = &right[same..];
    loop {
        let (Some(left_char), Some(right_char)) = (left.chars().next(), right.chars().next())
        else {
            return left.is_empty().cmp(&right.is_empty()).reverse();
        };
        if left_char.is_ascii_digit() && right_char.is_ascii_digit() {
            let left_digits = digit_run(left);
            let right_digits = digit_run(right);
            let left_trimmed = left_digits.trim_start_matches('0');
            let right_trimmed = right_digits.trim_start_matches('0');
            let result = left_trimmed
                .len()
                .cmp(&right_trimmed.len())
                .then_with(|| left_trimmed.cmp(right_trimmed));
            if result != Ordering::Equal {
                return result;
            }
            left = &left[left_digits.len()..];
            right = &right[right_digits.len()..];
        } else {
            let (left_char_cmp, right_char_cmp) = if case_sensitive {
                (left_char, right_char)
            } else {
                (
                    left_char.to_lowercase().next().unwrap_or(left_char),
                    right_char.to_lowercase().next().unwrap_or(right_char),
                )
            };
            let result = left_char_cmp.cmp(&right_char_cmp);
            left = &left[left_char.len_utf8()..];
            right = &right[right_char.len_utf8()..];
            if result != Ordering::Equal {
                return result;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Attrs, EntryKind, Location};
    use std::ffi::OsString;
    use std::sync::Arc;

    #[test]
    fn equal_values_keep_the_order_of_the_name_column() {
        let names = ["f1", "f3", "f40", "f114", "f151", "f188"];
        for key in [SortKey::Size, SortKey::Date, SortKey::Ext, SortKey::Attrs] {
            for ascending in [true, false] {
                let mut entries: Vec<_> = ["f188", "f3", "f114", "f1", "f151", "f40"]
                    .map(|name| entry(name, EntryKind::File, 7))
                    .into();
                SortSpec {
                    key: key.clone(),
                    ascending,
                    ..SortSpec::default()
                }
                .sort(&mut entries);
                let mut expected = names.to_vec();
                if !ascending {
                    expected.reverse();
                }
                let found: Vec<_> = entries
                    .iter()
                    .map(|entry| entry.name.to_string_lossy())
                    .collect();
                assert_eq!(found, expected, "{key:?} {ascending}");
            }
        }
    }

    #[test]
    fn names_the_name_column_takes_for_equal_still_have_one_order() {
        let spec = SortSpec {
            key: SortKey::Size,
            names: NameOrder::new(true, None),
            ..SortSpec::default()
        };
        for (first, second) in [("A", "a"), ("f01", "f1"), ("F2", "f2")] {
            let (first, second) = (
                entry(first, EntryKind::File, 1),
                entry(second, EntryKind::File, 1),
            );
            assert_eq!(spec.comparator(&first, &second), Ordering::Less);
            assert_eq!(spec.comparator(&second, &first), Ordering::Greater);
        }
    }

    #[test]
    fn a_shared_beginning_does_not_change_the_natural_order() {
        for (left, right) in [
            ("photo 9.jpg", "photo 10.jpg"),
            ("photo 19", "photo 100"),
            ("v1.01a", "v1.009"),
            ("a007", "a7b"),
            ("zoé 2", "zoé 11"),
            ("zoè", "zoé"),
            ("name", "name 2"),
        ] {
            for case_sensitive in [true, false] {
                let compare = |a, b| natural_compare_str(a, b, true, case_sensitive);
                assert_eq!(compare(left, right), Ordering::Less, "{left} {right}");
                assert_eq!(compare(right, left), Ordering::Greater, "{right} {left}");
            }
        }
    }

    fn entry(name: &str, kind: EntryKind, size: u64) -> Arc<Entry> {
        Arc::new(Entry {
            name: OsString::from(name),
            location: Location::local(format!("/tmp/{name}")),
            kind,
            size: Some(size),
            modified: None,
            created: None,
            attrs: Attrs::default(),
            content_type: None,
            extra: crate::Properties::default(),
        })
    }

    #[test]
    fn natural_sort_orders_numbers_naturally() {
        let mut entries = vec![
            entry("file10.txt", EntryKind::File, 0),
            entry("file2.txt", EntryKind::File, 0),
            entry("file1.txt", EntryKind::File, 0),
        ];
        SortSpec::default().sort(&mut entries);
        let names: Vec<_> = entries
            .iter()
            .map(|entry| entry.name.to_string_lossy())
            .collect();
        assert_eq!(names, ["file1.txt", "file2.txt", "file10.txt"]);
    }

    #[test]
    fn directories_sort_before_files_and_output_is_stable() {
        let mut entries = vec![
            entry("z-file", EntryKind::File, 0),
            entry("b-dir", EntryKind::Dir, 0),
            entry("a-file", EntryKind::File, 0),
        ];
        SortSpec::default().sort(&mut entries);
        assert!(entries[0].is_dir());
        assert_eq!(entries[1].name, "a-file");
        assert_eq!(entries[2].name, "z-file");
    }

    #[test]
    fn equal_names_in_different_directories_sort_by_path() {
        let at = |path: &str| {
            let mut item = entry("mod.rs", EntryKind::File, 0);
            Arc::make_mut(&mut item).location = Location::local(path);
            item
        };
        let mut entries = vec![at("/r/z/mod.rs"), at("/r/a/mod.rs"), at("/r/m/mod.rs")];
        SortSpec::default().sort(&mut entries);
        let paths: Vec<_> = entries.iter().map(|e| e.location.to_string()).collect();
        assert_eq!(paths, ["/r/a/mod.rs", "/r/m/mod.rs", "/r/z/mod.rs"]);
    }

    #[test]
    fn directory_links_sort_among_directories() {
        let link = |name: &str, to_dir: bool, broken: bool| {
            entry(
                name,
                EntryKind::Symlink {
                    target: "t".into(),
                    broken,
                    to_dir,
                },
                38,
            )
        };
        let mut entries = vec![
            entry("a-file", EntryKind::File, 0),
            link("b-filelink", false, false),
            link("c-brokenlink", true, true),
            link("d-dirlink", true, false),
            entry("e-dir", EntryKind::Dir, 0),
        ];
        SortSpec::default().sort(&mut entries);
        let names: Vec<_> = entries
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            ["d-dirlink", "e-dir", "a-file", "b-filelink", "c-brokenlink"]
        );
    }

    fn columns(templates: &[(&str, &str)]) -> CustomColumns {
        let configs: Vec<_> = templates
            .iter()
            .map(|(id, template)| crate::CustomColumnConfig {
                id: (*id).to_owned(),
                template: (*template).to_owned(),
                ..crate::CustomColumnConfig::default()
            })
            .collect();
        CustomColumns::build(&crate::script::ScriptEngine::new(), &configs)
    }

    fn custom(id: &str, ascending: bool) -> SortSpec {
        SortSpec {
            key: SortKey::Custom(id.to_owned()),
            ascending,
            ..SortSpec::default()
        }
    }

    fn names(entries: &[Arc<Entry>]) -> Vec<String> {
        entries
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn custom_key_sorts_numbers_by_value_and_text_naturally() {
        let columns = columns(&[("size", "{size}"), ("text", "{name.to_upper()}")]);
        let mut entries = vec![
            entry("a", EntryKind::File, 100),
            entry("b", EntryKind::File, 9),
            entry("c", EntryKind::File, 1000),
        ];
        custom("size", true).sort_with(&mut entries, &columns);
        assert_eq!(names(&entries), ["b", "a", "c"]);
        custom("size", false).sort_with(&mut entries, &columns);
        assert_eq!(names(&entries), ["c", "a", "b"]);

        let mut entries = vec![
            entry("f10", EntryKind::File, 0),
            entry("f2", EntryKind::File, 0),
            entry("F1", EntryKind::File, 0),
        ];
        custom("text", true).sort_with(&mut entries, &columns);
        assert_eq!(names(&entries), ["F1", "f2", "f10"]);
    }

    #[test]
    fn custom_key_sorts_times_chronologically() {
        let columns = columns(&[("when", "{modified}")]);
        let at = |name: &str, seconds: u64| {
            let mut item = entry(name, EntryKind::File, 0);
            Arc::make_mut(&mut item).modified =
                Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds));
            item
        };
        let mut entries = vec![
            at("late", 3_000_000_000),
            at("early", 5),
            at("mid", 1_000_000),
        ];
        custom("when", true).sort_with(&mut entries, &columns);
        assert_eq!(names(&entries), ["early", "mid", "late"]);
    }

    #[test]
    fn custom_key_puts_failing_rows_first_and_keeps_directories_first() {
        // Division by zero fails for the empty file only.
        let columns = columns(&[("c", "{100 / size}")]);
        let mut entries = vec![
            entry("two", EntryKind::File, 2),
            entry("zero", EntryKind::File, 0),
            entry("dir", EntryKind::Dir, 4),
            entry("ten", EntryKind::File, 10),
        ];
        custom("c", true).sort_with(&mut entries, &columns);
        assert_eq!(names(&entries), ["dir", "zero", "ten", "two"]);
        custom("c", false).sort_with(&mut entries, &columns);
        assert_eq!(names(&entries), ["dir", "two", "ten", "zero"]);
    }

    #[test]
    fn custom_key_breaks_ties_by_name_and_unknown_column_sorts_by_name() {
        let columns = columns(&[("same", "x")]);
        let mut entries = vec![
            entry("b", EntryKind::File, 0),
            entry("a", EntryKind::File, 0),
        ];
        custom("same", true).sort_with(&mut entries, &columns);
        assert_eq!(names(&entries), ["a", "b"]);
        let mut entries = vec![
            entry("b", EntryKind::File, 0),
            entry("a", EntryKind::File, 0),
        ];
        custom("missing", true).sort_with(&mut entries, &columns);
        assert_eq!(names(&entries), ["a", "b"]);
        custom("missing", false).sort(&mut entries);
        assert_eq!(names(&entries), ["b", "a"]);
    }

    #[test]
    fn custom_key_sorts_many_entries() {
        let columns = columns(&[("n", "{size}")]);
        let mut entries: Vec<_> = (0..2000_u64)
            .map(|index| entry(&format!("f{index}"), EntryKind::File, (index * 7919) % 2000))
            .collect();
        custom("n", true).sort_with(&mut entries, &columns);
        let sizes: Vec<_> = entries.iter().map(|entry| entry.size.unwrap()).collect();
        assert!(sizes.windows(2).all(|pair| pair[0] <= pair[1]));
    }

    #[test]
    fn custom_sort_key_serializes_with_its_id() {
        let spec = custom("owner", false);
        let text = toml::to_string(&spec).unwrap();
        assert_eq!(toml::from_str::<SortSpec>(&text).unwrap(), spec);
    }

    /// The allocating implementation `natural_compare_str` replaced.
    fn natural_reference(left: &str, right: &str, natural: bool, case_sensitive: bool) -> Ordering {
        if !natural {
            return if case_sensitive {
                left.cmp(right)
            } else {
                left.to_lowercase().cmp(&right.to_lowercase())
            };
        }
        let mut left = left.chars().peekable();
        let mut right = right.chars().peekable();
        loop {
            match (left.peek(), right.peek()) {
                (None, None) => return Ordering::Equal,
                (None, Some(_)) => return Ordering::Less,
                (Some(_), None) => return Ordering::Greater,
                (Some(left_char), Some(right_char)) => {
                    if left_char.is_ascii_digit() && right_char.is_ascii_digit() {
                        let mut left_digits = String::new();
                        let mut right_digits = String::new();
                        while let Some(character) = left.peek().filter(|c| c.is_ascii_digit()) {
                            left_digits.push(*character);
                            left.next();
                        }
                        while let Some(character) = right.peek().filter(|c| c.is_ascii_digit()) {
                            right_digits.push(*character);
                            right.next();
                        }
                        let left_trimmed = left_digits.trim_start_matches('0');
                        let right_trimmed = right_digits.trim_start_matches('0');
                        let result = left_trimmed
                            .len()
                            .cmp(&right_trimmed.len())
                            .then_with(|| left_trimmed.cmp(right_trimmed));
                        if result != Ordering::Equal {
                            return result;
                        }
                    } else {
                        let fold = |c: char| {
                            if case_sensitive {
                                c
                            } else {
                                c.to_lowercase().next().unwrap_or(c)
                            }
                        };
                        let result = fold(*left_char).cmp(&fold(*right_char));
                        left.next();
                        right.next();
                        if result != Ordering::Equal {
                            return result;
                        }
                    }
                }
            }
        }
    }

    proptest::proptest! {
        #[test]
        fn natural_compare_matches_the_reference(
            a in "[A-Za-z0-9 ._éß-]{0,24}",
            b in "[A-Za-z0-9 ._éß-]{0,24}",
            natural in proptest::bool::ANY,
            case_sensitive in proptest::bool::ANY,
        ) {
            assert_eq!(
                natural_compare_str(&a, &b, natural, case_sensitive),
                natural_reference(&a, &b, natural, case_sensitive)
            );
        }

        #[test]
        fn merging_chunks_gives_the_order_of_sorting_everything(
            names in proptest::collection::vec("[a-c0-9.]{1,6}", 0..60),
            sizes in proptest::collection::vec(0_u64..5, 60),
            chunk in 1_usize..9,
            key in 0_usize..4,
            ascending in proptest::bool::ANY,
        ) {
            let spec = SortSpec {
                key: [SortKey::Name, SortKey::Ext, SortKey::Size, SortKey::Attrs][key].clone(),
                ascending,
                ..SortSpec::default()
            };
            let entries: Vec<Arc<Entry>> = names
                .iter()
                .enumerate()
                .map(|(index, name)| {
                    let kind = if index % 7 == 0 { EntryKind::Dir } else { EntryKind::File };
                    entry(&format!("{name}-{index}"), kind, sizes[index])
                })
                .collect();
            let mut merged = Vec::new();
            for part in entries.chunks(chunk) {
                spec.merge_sorted(&mut merged, part.to_vec());
            }
            let mut sorted = entries.clone();
            spec.sort(&mut sorted);
            let names = |list: &[Arc<Entry>]| list.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
            assert_eq!(names(&merged), names(&sorted));
        }
    }

    proptest::proptest! {
        #[test]
        fn keyed_sort_matches_the_comparator_sort(
            names in proptest::collection::vec(
                "(\\.?[A-Za-zÀ-ÿßİıΣσ0-9 _-]{0,6}){0,2}(\\.[A-Za-zÉé0-9]{0,4}){0,2}",
                0..80,
            ),
            dirs in proptest::collection::vec(proptest::bool::ANY, 80),
            sizes in proptest::collection::vec(0_u64..3, 80),
            key in 0_usize..6,
            ascending in proptest::bool::ANY,
            dirs_first in proptest::bool::ANY,
            natural in proptest::bool::ANY,
            case_sensitive in proptest::bool::ANY,
            language in 0_usize..3,
        ) {
            let spec = SortSpec {
                key: [
                    SortKey::Name,
                    SortKey::Ext,
                    SortKey::Size,
                    SortKey::Git,
                    SortKey::Custom("none".into()),
                    SortKey::Attrs,
                ][key].clone(),
                ascending,
                dirs_first,
                natural,
                names: NameOrder::new(!case_sensitive, [None, Some("pl_PL"), Some("tr_TR")][language]),
            };
            let entries: Vec<Arc<Entry>> = names
                .iter()
                .enumerate()
                .map(|(index, name)| {
                    let kind = if dirs[index] { EntryKind::Dir } else { EntryKind::File };
                    entry(name, kind, sizes[index])
                })
                .collect();
            let mut reference = entries.clone();
            reference.sort_by(|left, right| spec.comparator(left, right));
            let mut keyed = entries.clone();
            spec.sort(&mut keyed);
            let paths = |list: &[Arc<Entry>]| {
                list.iter().map(|e| e.location.to_string()).collect::<Vec<_>>()
            };
            assert_eq!(paths(&keyed), paths(&reference));
            // Merging chunks sorts each with the keys too.
            let mut merged = Vec::new();
            for part in entries.chunks(7) {
                spec.merge_sorted(&mut merged, part.to_vec());
            }
            assert_eq!(paths(&merged), paths(&reference));
        }

        #[test]
        fn comparator_is_antisymmetric(a in "[A-Za-z0-9 ._-]{0,30}", b in "[A-Za-z0-9 ._-]{0,30}") {
            let spec = SortSpec::default();
            let left = entry(&a, EntryKind::File, 0);
            let right = entry(&b, EntryKind::File, 0);
            let forward = spec.comparator(&left, &right);
            let reverse = spec.comparator(&right, &left);
            assert!(!(forward == Ordering::Greater && reverse == Ordering::Greater));
            assert!(!(forward == Ordering::Less && reverse == Ordering::Less));
            assert!(if a == b { reverse == forward } else { true });
        }
    }

    fn at(path: &str, kind: EntryKind, size: u64) -> Arc<Entry> {
        let mut item = entry(path.rsplit('/').next().unwrap(), kind, size);
        Arc::make_mut(&mut item).location = Location::local(path);
        item
    }

    fn branch_paths(spec: &SortSpec, items: &[(&str, EntryKind, u64)]) -> Vec<String> {
        let mut entries: Vec<_> = items
            .iter()
            .map(|(path, kind, size)| at(path, kind.clone(), *size))
            .collect();
        spec.sort_branch(&mut entries);
        entries
            .iter()
            .map(|e| e.location.to_string().replacen("/r/", "", 1))
            .collect()
    }

    #[test]
    fn branch_name_sort_orders_by_full_path() {
        use EntryKind::{Dir, File};
        let items = [
            ("/r/b.txt", File, 1),
            ("/r/z/a.txt", File, 2),
            ("/r/z", Dir, 0),
            ("/r/a/y.txt", File, 3),
            ("/r/a", Dir, 0),
            ("/r/a/x", Dir, 0),
            ("/r/a/x/q.txt", File, 4),
            ("/r/a.txt", File, 5),
            ("/r/a/b.txt", File, 6),
        ];
        let spec = |ascending, dirs_first| SortSpec {
            ascending,
            dirs_first,
            ..SortSpec::default()
        };
        // Folders first at each level, each folder followed by its content.
        assert_eq!(
            branch_paths(&spec(true, true), &items),
            [
                "a",
                "a/x",
                "a/x/q.txt",
                "a/b.txt",
                "a/y.txt",
                "z",
                "z/a.txt",
                "a.txt",
                "b.txt"
            ]
        );
        // Without folders first, plain path order (a folder still precedes its content).
        assert_eq!(
            branch_paths(&spec(true, false), &items),
            [
                "a",
                "a/b.txt",
                "a/x",
                "a/x/q.txt",
                "a/y.txt",
                "a.txt",
                "b.txt",
                "z",
                "z/a.txt"
            ]
        );
        // Descending reverses sibling order, keeps folders first and parent before content.
        assert_eq!(
            branch_paths(&spec(false, true), &items),
            [
                "z",
                "z/a.txt",
                "a",
                "a/x",
                "a/x/q.txt",
                "a/y.txt",
                "a/b.txt",
                "b.txt",
                "a.txt"
            ]
        );
    }

    #[test]
    fn branch_name_sort_uses_the_natural_and_case_options() {
        use EntryKind::File;
        let items = [
            ("/r/d/f10", File, 0),
            ("/r/d/f9", File, 0),
            ("/r/d/F1", File, 0),
        ];
        let spec = |natural, case_sensitive: bool| SortSpec {
            natural,
            names: NameOrder::new(!case_sensitive, None),
            ..SortSpec::default()
        };
        assert_eq!(
            branch_paths(&spec(true, false), &items),
            ["d/F1", "d/f9", "d/f10"]
        );
        assert_eq!(
            branch_paths(&spec(false, true), &items),
            ["d/F1", "d/f10", "d/f9"]
        );
    }

    #[test]
    fn branch_other_keys_sort_as_usual_and_break_ties_by_path() {
        use EntryKind::{Dir, File};
        let items = [
            ("/r/z/a", File, 5),
            ("/r/a/b", File, 5),
            ("/r/m/c", File, 1),
            ("/r/q", Dir, 0),
        ];
        let spec = SortSpec {
            key: SortKey::Size,
            ..SortSpec::default()
        };
        assert_eq!(branch_paths(&spec, &items), ["q", "m/c", "a/b", "z/a"]);
        let descending = SortSpec {
            ascending: false,
            ..spec
        };
        assert_eq!(
            branch_paths(&descending, &items),
            ["q", "z/a", "a/b", "m/c"]
        );
    }

    #[test]
    fn branch_merge_gives_the_order_of_sorting_everything() {
        use EntryKind::{Dir, File};
        let entries: Vec<_> = [
            ("/r/b", Dir),
            ("/r/b/x", File),
            ("/r/a/x", File),
            ("/r/a", Dir),
            ("/r/c.txt", File),
            ("/r/b/a", Dir),
        ]
        .iter()
        .map(|(path, kind)| at(path, kind.clone(), 0))
        .collect();
        let spec = SortSpec::default();
        let mut merged = Vec::new();
        for part in entries.chunks(2) {
            spec.merge_sorted_in(true, &mut merged, part.to_vec());
        }
        let mut sorted = entries.clone();
        spec.sort_branch(&mut sorted);
        let paths =
            |list: &[Arc<Entry>]| list.iter().map(|e| e.location.clone()).collect::<Vec<_>>();
        assert_eq!(paths(&merged), paths(&sorted));
    }

    #[test]
    fn normal_listings_keep_sorting_by_name() {
        use EntryKind::File;
        let mut entries = vec![at("/r/z/a", File, 0), at("/r/a/b", File, 0)];
        SortSpec::default().sort(&mut entries);
        assert_eq!(entries[0].name, "a");
    }
}

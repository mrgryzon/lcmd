use lcmd_vfs::temp::is_unfinished_here;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use crate::{Entry, EntryKey, Location, SortKey, SortSpec};

pub(super) fn ensure_visible_cursor(tab: &mut crate::state::TabState) {
    // Usually it is: no keys are built for the rest of the listing then.
    if let Some(key) = &tab.cursor
        && tab
            .listing
            .entries
            .iter()
            .any(|entry| entry.has_key(key) && tab.shows(entry))
    {
        return;
    }
    let visible: Vec<_> = tab.visible_entries().map(|entry| entry.key()).collect();
    if !tab.cursor.as_ref().is_some_and(|key| visible.contains(key)) {
        tab.cursor = cursor_after_vanish(&visible, tab.cursor_hint);
    }
}

/// Where the cursor goes when its entry is gone from `visible`: the entry now
/// at the old position (clamped to the end), else the first one. Never an
/// out-of-range position, so a refresh does not throw the cursor to the top.
pub(super) fn cursor_after_vanish(visible: &[EntryKey], hint: Option<usize>) -> Option<EntryKey> {
    hint.and_then(|index| visible.get(index.min(visible.len().saturating_sub(1))))
        .or_else(|| visible.first())
        .cloned()
}

/// Adds a chunk of a read to `entries`, keeping them sorted.
#[allow(clippy::too_many_arguments)] // the values a sort key can need
pub(super) fn add_chunk(
    sort: &SortSpec,
    location: &Location,
    columns: &crate::CustomColumns,
    git: Option<&crate::git::GitView>,
    comments: Option<&crate::comments::FolderComments>,
    owners: &crate::owner::AccountNames,
    entries: &mut Vec<Arc<Entry>>,
    mut added: Vec<Arc<Entry>>,
) {
    added.retain(|entry| !is_left_out(location, entry));
    if keeps_order(sort, location) {
        // The listing is sorted all along (a load starts empty and every sort
        // change sorts it), so the chunk is merged in.
        let branch = crate::vfs::branch::is_branch_location(location);
        sort.merge_sorted_in(branch, entries, added);
    } else {
        entries.extend(added);
        sort_listing(sort, location, entries, columns, git, comments, owners);
    }
}

/// Whether the panel listing of `location` leaves `entry` out: what a job of
/// this process has not finished, which would be gone from under the cursor.
/// Only the panel does: jobs, searches and sizes read the folders themselves.
/// The other virtual listings show what their tool found.
pub(super) fn is_left_out(location: &Location, entry: &Entry) -> bool {
    if crate::vfs::branch::is_branch_location(location) {
        // Also what lies in an unfinished folder below the branch's root.
        return match &entry.location {
            Location::Local(path) => is_unfinished_here(path.as_os_str()),
            Location::Remote { uri } => is_unfinished_here(OsStr::new(uri)),
            Location::Archive { inner, .. } => is_unfinished_here(inner.0.as_os_str()),
            Location::Virtual { .. } => is_unfinished_here(&entry.name),
        };
    }
    !matches!(location, Location::Virtual { .. }) && is_unfinished_here(&entry.name)
}

/// Whether a listing sorted this way stays sorted when entries are removed
/// and others merged in: the order depends on the entries alone.
pub(super) fn keeps_order(sort: &SortSpec, location: &Location) -> bool {
    sort.is_builtin()
        && crate::disk_usage::parse_usage_location(location).is_none()
        && !crate::duplicates::is_results_location(location)
}

/// An [`EntryKey`] without owning it, hashed by its name alone: the entries of
/// a folder differ in their names, and hashing a location (a path, part by
/// part) for every entry of a very large folder takes long.
#[derive(PartialEq, Eq)]
struct KeyRef<'a> {
    name: &'a OsStr,
    location: &'a Location,
}

impl Hash for KeyRef<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.name.hash(state);
    }
}

impl<'a> From<&'a EntryKey> for KeyRef<'a> {
    fn from(key: &'a EntryKey) -> Self {
        Self {
            name: &key.name,
            location: &key.location,
        }
    }
}

impl<'a> From<&'a Entry> for KeyRef<'a> {
    fn from(entry: &'a Entry) -> Self {
        Self {
            name: &entry.name,
            location: &entry.location,
        }
    }
}

/// The delta that turns the entries `shown` into `read`, the folder's list read
/// again: the keys that are gone, and the entries that are new or differ.
#[must_use]
pub fn listing_changes(shown: &[Arc<Entry>], mut read: Vec<Entry>) -> (Vec<EntryKey>, Vec<Entry>) {
    let places: HashMap<KeyRef, usize> = shown
        .iter()
        .enumerate()
        .map(|(at, entry)| (KeyRef::from(&**entry), at))
        .collect();
    let mut there = vec![false; shown.len()];
    read.retain(|entry| {
        places.get(&KeyRef::from(entry)).is_none_or(|&at| {
            there[at] = true;
            *shown[at] != *entry
        })
    });
    let removed = shown
        .iter()
        .zip(there)
        .filter(|(_, there)| !there)
        .map(|(entry, _)| entry.key())
        .collect();
    (removed, read)
}

/// Applies a change of the folder to the listing of a tab, its marks and its
/// cursor. With `k` entries removed or upserted out of `n` this costs
/// `O(k log n)` comparisons and one pass over the listing, unless the order
/// depends on more than the entries ([`keeps_order`]): then all are sorted.
#[allow(clippy::too_many_arguments)] // the values a sort key can need
pub(super) fn apply_delta(
    tab: &mut crate::state::TabState,
    columns: &crate::CustomColumns,
    owners: &crate::owner::AccountNames,
    removed: &[EntryKey],
    mut upserted: Vec<Entry>,
) {
    upserted.retain(|entry| !is_left_out(&tab.location, entry));
    let listing = Arc::make_mut(&mut tab.listing);
    let entries = &mut listing.entries;
    let mut previous_index = tab
        .cursor
        .as_ref()
        .and_then(|key| entries.iter().position(|entry| entry.has_key(key)));
    let upserted_keys: Vec<EntryKey> = upserted.iter().map(Entry::key).collect();
    // What the delta says of an entry: whether it was removed, and where it
    // is among the upserted ones. One lookup answers both.
    let mut changed: HashMap<KeyRef, (bool, Option<usize>)> =
        HashMap::with_capacity(removed.len() + upserted.len());
    for key in removed {
        changed.entry(KeyRef::from(key)).or_default().0 = true;
    }
    for (at, key) in upserted_keys.iter().enumerate() {
        changed.entry(KeyRef::from(key)).or_default().1 = Some(at);
    }
    let cursor_removed = tab.cursor.as_ref().is_some_and(|key| {
        changed
            .get(&KeyRef::from(key))
            .is_some_and(|(gone, _)| *gone)
    });
    let mut unchanged = vec![false; upserted.len()];
    let mut first_removed = None;
    if !changed.is_empty() {
        // A few names are compared directly: hashing every name of a very
        // large folder costs more.
        let few: Option<Vec<&OsStr>> =
            (changed.len() <= 8).then(|| changed.keys().map(|key| key.name).collect());
        let mut index = 0;
        entries.retain(|entry| {
            let at = index;
            index += 1;
            if few
                .as_ref()
                .is_some_and(|names| !names.contains(&entry.name.as_os_str()))
            {
                return true;
            }
            let Some(&(is_gone, new)) = changed.get(&KeyRef::from(&**entry)) else {
                return true;
            };
            // An entry that is removed and upserted again has not left.
            if cursor_removed && is_gone && new.is_none() && first_removed.is_none() {
                first_removed = Some(at);
            }
            // An entry that is upserted as it is stays.
            match new {
                Some(new) if !unchanged[new] && upserted[new] == **entry => {
                    unchanged[new] = true;
                    true
                }
                _ => false,
            }
        });
    }
    let mut unchanged = unchanged.into_iter();
    upserted.retain(|_| !unchanged.next().unwrap_or(false));
    let added: Vec<Arc<Entry>> = upserted.into_iter().map(Arc::new).collect();
    if keeps_order(&tab.sort, &tab.location) {
        let branch = crate::vfs::branch::is_branch_location(&tab.location);
        debug_assert!(entries.is_sorted_by(|left, right| {
            tab.sort.listing_comparator(branch, left, right) != std::cmp::Ordering::Greater
        }));
        tab.sort.merge_sorted_in(branch, entries, added);
    } else {
        entries.extend(added);
        sort_listing(
            &tab.sort,
            &tab.location,
            entries,
            columns,
            tab.git.as_ref(),
            tab.comments.as_deref(),
            owners,
        );
    }
    if !tab.marks.is_empty() {
        let back: HashSet<&EntryKey> = upserted_keys.iter().collect();
        for key in removed {
            if !back.contains(key) && tab.marks.contains(key) {
                tab.marks.set(key.clone(), false);
            }
        }
    }
    if tab
        .cursor
        .as_ref()
        .is_some_and(|key| !entries.iter().any(|entry| entry.has_key(key)))
    {
        // Several entries deleted at once: the cursor takes the place
        // of the first of them, not of its own.
        previous_index = first_removed.or(previous_index);
        tab.cursor = previous_index
            .and_then(|index| entries.get(index.min(entries.len().saturating_sub(1))))
            .map(|entry| entry.key());
    }
    if tab.cursor.is_some() || !tab.filter.quick_filter.query().is_empty() {
        ensure_visible_cursor(tab);
    }
}

/// Sorts a tab's listing. A disk usage listing keeps its own order (biggest first,
/// "Others" last) whatever the tab's sort is, because the shares only read right in
/// that order; so does the result of a duplicate search (group by group).
pub(super) fn sort_listing(
    sort: &SortSpec,
    location: &Location,
    entries: &mut [Arc<Entry>],
    columns: &crate::CustomColumns,
    git: Option<&crate::git::GitView>,
    comments: Option<&crate::comments::FolderComments>,
    owners: &crate::owner::AccountNames,
) {
    if crate::disk_usage::parse_usage_location(location).is_some() {
        crate::disk_usage::sort_entries(entries);
    } else if crate::duplicates::is_results_location(location) {
        crate::duplicates::sort_entries(entries);
    } else if sort.key == SortKey::Owner {
        // Also in a branch view: every entry has its own owner.
        sort.sort_with_owners(entries, owners);
    } else if crate::vfs::branch::is_branch_location(location) {
        // The flattened tree of a branch view: by path.
        sort.sort_branch(entries);
    } else if sort.key == SortKey::Git {
        sort.sort_with_git(entries, git);
    } else if sort.key == SortKey::Comment {
        sort.sort_with_comments(entries, comments);
    } else {
        sort.sort_with(entries, columns);
    }
}

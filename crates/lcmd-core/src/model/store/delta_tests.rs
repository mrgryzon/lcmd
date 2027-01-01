//! A delta leaves the tab as sorting everything from scratch would.

use super::listing::{cursor_after_vanish, listing_changes, sort_listing};
use super::*;
use crate::{Attrs, EntryKind, Mask, SortKey, SortSpec};
use proptest::prelude::*;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::time::{Duration, UNIX_EPOCH};

/// A file or folder of the pool the listings and deltas draw from.
#[derive(Clone, Debug)]
struct Item {
    name: usize,
    kind: bool,
    size: Option<u64>,
    day: u64,
}

const NAMES: [&str; 14] = [
    "a", "A", "a2", "a10", "a010", "b.txt", "B.TXT", "c.rs", ".hidden", "d 1.log", "é", "z9.md",
    "z10.md", "noext",
];

fn entry(folder: &str, item: &Item) -> Entry {
    let name = NAMES[item.name];
    Entry {
        name: OsString::from(name),
        location: Location::local(format!("{folder}/{name}")),
        kind: if item.kind {
            EntryKind::Dir
        } else {
            EntryKind::File
        },
        size: item.size,
        modified: Some(UNIX_EPOCH + Duration::from_secs(item.day)),
        created: None,
        attrs: Attrs {
            hidden: name.starts_with('.'),
            ..Attrs::default()
        },
        content_type: None,
        extra: crate::Properties::default(),
    }
}

fn item() -> impl Strategy<Value = Item> {
    (
        0..NAMES.len(),
        proptest::bool::weighted(0.2),
        proptest::option::of(0_u64..4),
        0_u64..4,
    )
        .prop_map(|(name, kind, size, day)| Item {
            name,
            kind,
            size,
            day,
        })
}

fn sort_spec() -> impl Strategy<Value = SortSpec> {
    let key = prop_oneof![
        Just(SortKey::Name),
        Just(SortKey::Ext),
        Just(SortKey::Size),
        Just(SortKey::Date),
        Just(SortKey::Attrs),
        Just(SortKey::Git),
        Just(SortKey::Comment),
        Just(SortKey::Owner),
        Just(SortKey::Custom("none".into())),
    ];
    (key, any::<[bool; 4]>()).prop_map(|(key, [ascending, dirs_first, natural, ignore_case])| {
        SortSpec {
            key,
            ascending,
            dirs_first,
            natural,
            names: crate::name_order::NameOrder::new(ignore_case, None),
        }
    })
}

/// The entries of one folder, in one of two subfolders in a branch view.
fn make(branch: bool, item: &Item) -> Entry {
    let folder = if branch && item.day.is_multiple_of(2) {
        "/work/sub"
    } else {
        "/work"
    };
    entry(folder, item)
}

fn sorted(sort: &SortSpec, location: &Location, entries: &[Entry]) -> Vec<Arc<Entry>> {
    let mut entries: Vec<_> = entries.iter().cloned().map(Arc::new).collect();
    sort_listing(
        sort,
        location,
        &mut entries,
        &crate::CustomColumns::default(),
        None,
        None,
        &crate::owner::AccountNames::new(),
    );
    entries
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(600))]

    #[test]
    fn a_delta_gives_what_sorting_from_scratch_gives(
        sort in sort_spec(),
        branch in any::<bool>(),
        show_hidden in any::<bool>(),
        mask in prop_oneof![Just("*"), Just("*.*"), Just("a*;*.md")],
        query in prop_oneof![Just(""), Just("a"), Just("1")],
        start in proptest::collection::vec(item(), 0..30),
        removed in proptest::collection::vec(item(), 0..12),
        upserted in proptest::collection::vec(item(), 0..12),
        marked in proptest::collection::vec(any::<prop::sample::Index>(), 0..8),
        cursor in proptest::option::of(any::<prop::sample::Index>()),
    ) {
        let location = if branch {
            Location::Virtual {
                id: format!("{}1", crate::vfs::branch::BRANCH_ID_PREFIX),
            }
        } else {
            Location::local("/work")
        };
        // One entry per key: the folder holds a name once.
        let mut before: HashMap<EntryKey, Entry> = HashMap::new();
        for item in &start {
            let entry = make(branch, item);
            before.insert(entry.key(), entry);
        }
        let removed: Vec<EntryKey> = removed.iter().map(|item| make(branch, item).key()).collect();
        let mut arriving: HashMap<EntryKey, Entry> = HashMap::new();
        for item in &upserted {
            let entry = make(branch, item);
            arriving.insert(entry.key(), entry);
        }
        let mut after = before.clone();
        after.retain(|key, _| !removed.contains(key));
        after.extend(arriving.clone());

        let mut state = AppState::new(location.clone(), Location::local("/"));
        let tab = state.panel_mut(Side::Left).active_tab_mut();
        tab.sort = sort.clone();
        tab.filter.show_hidden = show_hidden;
        tab.filter.mask = Mask::parse(mask).unwrap();
        tab.filter.quick_filter =
            QuickFilterState::new(query.to_owned(), QuickFilterMode::Contains);
        tab.load = LoadState::Loaded { r#gen: 1 };
        let start: Vec<Entry> = before.values().cloned().collect();
        let old = sorted(&sort, &location, &start);
        Arc::make_mut(&mut tab.listing).entries.clone_from(&old);
        if !old.is_empty() {
            for index in &marked {
                tab.marks.set(index.get(&old).key(), true);
            }
            tab.cursor = cursor.map(|index| index.get(&old).key());
        }
        let cursor = tab.cursor.clone();
        let marks: HashSet<EntryKey> = tab.marks.iter().cloned().collect();

        update(&mut state, Msg::ListingDelta {
            side: Side::Left,
            tab_id: 0,
            r#gen: 1,
            removed: removed.clone(),
            upserted: arriving.values().cloned().collect(),
        });
        let tab = state.panel(Side::Left).active_tab();

        let all: Vec<Entry> = after.values().cloned().collect();
        let expected = sorted(&sort, &location, &all);
        prop_assert_eq!(&tab.listing.entries, &expected);

        let kept: HashSet<EntryKey> = marks.into_iter().filter(|key| after.contains_key(key)).collect();
        prop_assert_eq!(tab.marks.iter().cloned().collect::<HashSet<_>>(), kept);

        // What did not change is the same entry still.
        for entry in &old {
            if after.get(&entry.key()) == Some(&**entry) {
                prop_assert!(tab.listing.entries.iter().any(|new| Arc::ptr_eq(new, entry)));
            }
        }

        // The cursor stays on its entry while that is listed and shown, else it
        // takes the place of the first entry that went away with it.
        let visible: Vec<EntryKey> = tab.visible_entries().map(|entry| entry.key()).collect();
        if let Some(cursor) = cursor {
            let listed: Vec<EntryKey> = expected.iter().map(|entry| entry.key()).collect();
            let at = old.iter().position(|entry| entry.has_key(&cursor));
            let want = if listed.contains(&cursor) {
                Some(cursor.clone())
            } else {
                let first = removed
                    .contains(&cursor)
                    .then(|| old.iter().position(|entry| {
                        removed.contains(&entry.key()) && !listed.contains(&entry.key())
                    }))
                    .flatten();
                first
                    .or(at)
                    .and_then(|at| listed.get(at.min(listed.len().saturating_sub(1))))
                    .cloned()
            };
            let want = want.map(|key| {
                if visible.contains(&key) {
                    Some(key)
                } else {
                    cursor_after_vanish(&visible, tab.cursor_hint)
                }
            });
            // With no cursor left and no quick filter there is none.
            let want = match want {
                Some(want) => want,
                None if !query.is_empty() => cursor_after_vanish(&visible, tab.cursor_hint),
                None => None,
            };
            prop_assert_eq!(tab.cursor.clone(), want);
        }
    }
}

#[test]
fn a_folder_read_again_says_only_what_is_different() {
    let file = |name: usize, size| {
        entry(
            "/folder",
            &Item {
                name,
                kind: false,
                size: Some(size),
                day: 1,
            },
        )
    };
    let shown: Vec<Arc<Entry>> = [file(0, 1), file(3, 1), file(5, 1)]
        .into_iter()
        .map(Arc::new)
        .collect();

    // In another order, as a folder is read: nothing to do.
    let same = vec![file(5, 1), file(0, 1), file(3, 1)];
    assert_eq!(listing_changes(&shown, same), (Vec::new(), Vec::new()));

    let read = vec![file(7, 1), file(3, 2), file(0, 1)];
    let (removed, upserted) = listing_changes(&shown, read);
    assert_eq!(removed, vec![file(5, 1).key()]);
    assert_eq!(upserted, vec![file(7, 1), file(3, 2)]);
}

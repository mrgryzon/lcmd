use std::cmp::Ordering;
use std::ffi::OsString;
use std::sync::Arc;

use proptest::prelude::*;

use super::NameOrder;
use crate::{Attrs, Entry, EntryKind, Location, SortKey, SortSpec};

/// `names` in the order of `order`, numbers by value.
fn sorted(order: &NameOrder, names: &[&str]) -> Vec<String> {
    let mut entries: Vec<_> = names.iter().map(|name| entry(name, false)).collect();
    spec(order.clone()).sort(&mut entries);
    listed(&entries)
}

fn spec(names: NameOrder) -> SortSpec {
    SortSpec {
        names,
        ..SortSpec::default()
    }
}

fn entry(name: impl Into<OsString>, dir: bool) -> Arc<Entry> {
    let name = name.into();
    Arc::new(Entry {
        location: Location::local(std::path::Path::new("/tmp").join(&name)),
        name,
        kind: if dir { EntryKind::Dir } else { EntryKind::File },
        size: Some(1),
        modified: None,
        created: None,
        attrs: Attrs::default(),
        content_type: None,
        extra: crate::Properties::default(),
    })
}

fn listed(entries: &[Arc<Entry>]) -> Vec<String> {
    entries
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect()
}

#[test]
fn case_is_ignored_or_capitals_come_first() {
    let names = ["b", "A", "a", "B"];
    assert_eq!(
        sorted(&NameOrder::new(true, None), &names),
        ["A", "a", "B", "b"]
    );
    assert_eq!(
        sorted(&NameOrder::new(false, None), &names),
        ["A", "B", "a", "b"]
    );
    for locale in [None, Some("C"), Some("POSIX"), Some("C.UTF-8")] {
        assert_eq!(NameOrder::new(true, locale).language(), None, "{locale:?}");
    }
    // Without rules of a language "ł" comes after "z".
    assert_eq!(
        sorted(&NameOrder::new(true, Some("C")), &["ł", "z", "l"]),
        ["l", "z", "ł"]
    );
}

#[test]
fn the_letters_of_a_language_are_where_it_has_them() {
    for (locale, names) in [
        (
            "pl_PL.UTF-8",
            &["a", "ą", "b", "l", "ł", "m", "ó", "p", "z", "ź", "ż"][..],
        ),
        ("de_DE", &["a", "ä", "b", "o", "ö", "p", "s", "ß", "t", "z"]),
        ("sv_SE", &["a", "o", "z", "å", "ä", "ö"]),
        (
            "cs_CZ",
            &["c", "č", "d", "h", "hz", "ch", "i", "r", "ř", "s", "š"],
        ),
        ("tr_TR", &["g", "h", "ı", "I", "i", "İ", "j"]),
    ] {
        for ignore_case in [true, false] {
            let order = NameOrder::new(ignore_case, Some(locale));
            let mut shuffled = names.to_vec();
            shuffled.reverse();
            let found = sorted(&order, &shuffled);
            if locale == "tr_TR" {
                // Dotless i (and its capital I) before dotted i (and İ).
                assert!(
                    matches!(found.join("").as_str(), "ghıIiİj" | "ghIıiİj"),
                    "{found:?}"
                );
            } else {
                assert_eq!(found, names, "{locale} {ignore_case}");
            }
        }
    }
}

#[test]
fn numbers_go_by_value_with_every_choice() {
    let names = ["ż10", "Ż9", "ż2", "file10", "File9", "file2"];
    for ignore_case in [true, false] {
        for locale in [None, Some("pl_PL")] {
            let found = sorted(&NameOrder::new(ignore_case, locale), &names);
            let at = |name: &str| found.iter().position(|found| found == name).unwrap();
            assert!(at("file2") < at("file10"), "{found:?}");
            assert!(at("ż2") < at("ż10"), "{found:?}");
            if ignore_case || locale.is_some() {
                assert_eq!(
                    found,
                    ["file2", "File9", "file10", "ż2", "Ż9", "ż10"],
                    "{locale:?} {ignore_case}"
                );
            }
        }
    }
}

/// Folders first and the direction stay what they are.
#[test]
fn folders_first_and_descending_order_with_a_language() {
    let mut entries = vec![
        entry("z", false),
        entry("ł", false),
        entry("Ź", true),
        entry("a", true),
    ];
    let mut order = spec(NameOrder::new(true, Some("pl_PL")));
    order.sort(&mut entries);
    assert_eq!(listed(&entries), ["a", "Ź", "ł", "z"]);
    order.ascending = false;
    order.sort(&mut entries);
    assert_eq!(listed(&entries), ["Ź", "a", "z", "ł"]);
}

/// Names the rules find equal have one order, whatever order they arrive in.
#[test]
fn equal_names_keep_one_order() {
    let names = ["\u{e9}", "e\u{301}", "f01", "f1", "A", "a", "a\u{1}"];
    for order in [
        NameOrder::new(true, None),
        NameOrder::new(true, Some("pl_PL")),
        NameOrder::new(false, Some("de_DE")),
    ] {
        let forwards = sorted(&order, &names);
        let mut reversed = names.to_vec();
        reversed.reverse();
        assert_eq!(sorted(&order, &reversed), forwards, "{order:?}");
    }
}

/// A branch view keeps what a folder holds together, also for folders whose
/// names differ only in case.
#[test]
fn a_branch_view_does_not_mix_folders_the_rules_find_equal() {
    let file = |path: &str| {
        let mut item = entry(path.rsplit('/').next().unwrap(), false);
        Arc::make_mut(&mut item).location = Location::local(format!("/r/{path}"));
        item
    };
    for locale in [None, Some("pl_PL")] {
        let spec = spec(NameOrder::new(true, locale));
        let mut entries = vec![file("a/2"), file("A/3"), file("a/1"), file("A/4")];
        spec.sort_branch(&mut entries);
        assert_eq!(listed(&entries), ["3", "4", "1", "2"], "{locale:?}");
    }
}

#[cfg(unix)]
#[test]
fn names_that_are_not_utf_8() {
    use std::os::unix::ffi::OsStringExt;
    let order = spec(NameOrder::new(true, Some("pl_PL")));
    let mut entries: Vec<_> = [&b"z"[..], b"\xff", b"\xfe", b"a"]
        .into_iter()
        .map(|bytes| entry(OsString::from_vec(bytes.to_vec()), false))
        .collect();
    order.sort(&mut entries);
    let bytes: Vec<_> = entries
        .iter()
        .map(|entry| entry.name.clone().into_vec())
        .collect();
    // Both read as U+FFFD, which comes after the letters; then by bytes.
    assert_eq!(
        bytes,
        [
            b"a".to_vec(),
            b"z".to_vec(),
            b"\xfe".to_vec(),
            b"\xff".to_vec()
        ]
    );
}

/// A big listing makes its keys on several threads: the same order.
#[test]
fn a_big_sort_is_the_order_of_the_comparator() {
    let parts = ["Ab", "ab", "\u{142}", "z", "ch", "10", "9", "\u{e9}", "."];
    let mut entries: Vec<_> = (0..30_000_usize)
        .map(|at| {
            let part = |shift: usize| parts[((at * 7919) >> shift) % parts.len()];
            entry(
                format!("{}{}{}.{at}{}", part(0), part(3), part(6), part(2)),
                false,
            )
        })
        .collect();
    for key in [SortKey::Name, SortKey::Ext] {
        let spec = SortSpec {
            key,
            ..spec(NameOrder::new(true, Some("pl_PL")))
        };
        let mut compared = entries.clone();
        compared.sort_by(|a, b| spec.comparator(a, b));
        spec.sort(&mut entries);
        assert_eq!(listed(&entries), listed(&compared));
    }
}

/// What an older lcmd saved with a tab: it could not be chosen anywhere, so it
/// does not switch the new default off.
#[test]
fn a_saved_case_sensitive_tab_takes_the_settings() {
    let old: SortSpec = toml::from_str("key = \"ext\"\ncase_sensitive = true\n").unwrap();
    assert_eq!(old.names, NameOrder::current());
    assert!(old.names.ignores_case());
    let saved = toml::to_string(&old).unwrap();
    assert!(
        !saved.contains("case") && !saved.contains("names"),
        "{saved}"
    );
}

fn name() -> impl Strategy<Value = String> {
    proptest::collection::vec(
        proptest::sample::select(vec![
            "a", "A", "ą", "c", "h", "ch", "Ch", "i", "I", "ı", "İ", "l", "ł", "Ł", "z", "å", "ö",
            "e\u{301}", "\u{e9}", "ß", "ss", "0", "1", "2", "10", "٣", " ", "_", "-", ".", "\u{1}",
            "\u{200d}", "~",
        ]),
        0..5,
    )
    .prop_map(|parts| parts.concat())
}

fn any_spec() -> impl Strategy<Value = SortSpec> {
    let locales = vec![
        None,
        Some("pl_PL"),
        Some("de_DE"),
        Some("sv_SE"),
        Some("cs_CZ"),
        Some("tr_TR"),
    ];
    (
        any::<[bool; 4]>(),
        proptest::sample::select(locales),
        prop_oneof![Just(SortKey::Name), Just(SortKey::Ext)],
    )
        .prop_map(
            |([ascending, dirs_first, natural, ignore_case], locale, key)| SortSpec {
                key,
                ascending,
                dirs_first,
                natural,
                names: NameOrder::new(ignore_case, locale),
            },
        )
}

fn entries() -> impl Strategy<Value = Vec<Arc<Entry>>> {
    proptest::collection::btree_map(name(), any::<bool>(), 0..24).prop_map(|names| {
        names
            .into_iter()
            .map(|(name, dir)| entry(name, dir))
            .collect()
    })
}

proptest! {
    #[test]
    fn the_order_is_total(spec in any_spec(), entries in entries()) {
        for a in &entries {
            prop_assert_eq!(spec.comparator(a, a), Ordering::Equal);
            for b in &entries {
                if a.name != b.name {
                    let order = spec.comparator(a, b);
                    prop_assert_ne!(order, Ordering::Equal, "{:?} {:?}", a.name, b.name);
                    prop_assert_eq!(spec.comparator(b, a), order.reverse());
                    for c in &entries {
                        if spec.comparator(b, c) == order {
                            prop_assert_eq!(spec.comparator(a, c), order);
                        }
                    }
                }
            }
        }
    }

    /// The sort (by keys made once per entry) is the order of the comparator,
    /// and merging chunks gives the same as sorting all at once.
    #[test]
    fn a_merge_is_a_sort(spec in any_spec(), entries in entries(), cut in 0_usize..24) {
        let mut all = entries.clone();
        spec.sort(&mut all);
        let mut compared = entries.clone();
        compared.sort_by(|a, b| spec.comparator(a, b));
        prop_assert_eq!(listed(&all), listed(&compared));
        let mut added = entries;
        added.reverse();
        let mut merged = added.split_off(cut.min(added.len()));
        spec.sort(&mut merged);
        spec.merge_sorted(&mut merged, added);
        prop_assert_eq!(listed(&all), listed(&merged));
    }
}

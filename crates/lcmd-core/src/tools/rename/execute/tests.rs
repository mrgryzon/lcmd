use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs;
use std::io;

use proptest::prelude::*;

use super::super::job::{RenameResult, apply, take_back};
use super::super::{RenameItem, RenamePlan};
use super::*;

/// Stops a batch after so many questions whether to stop.
struct StopAfter(Cell<usize>);

impl StopAfter {
    fn new(questions: usize) -> Self {
        Self(Cell::new(questions))
    }
    fn ask(&self) -> bool {
        let left = self.0.get();
        self.0.set(left.saturating_sub(1));
        left == 0
    }
}

impl Watch for StopAfter {
    fn stop(&self) -> bool {
        self.ask()
    }
    fn cancelled(&self) -> bool {
        self.ask()
    }
    fn renaming(&self, _path: &Path, _done: usize) {}
}

fn change(from: &str, to: &str) -> Change {
    Change {
        from: Path::new("/d").join(from),
        to: Path::new("/d").join(to),
        base: "/d".into(),
    }
}

fn plan(root: &Path, pairs: &[(&str, &str)]) -> RenamePlan {
    RenamePlan {
        items: pairs
            .iter()
            .map(|(from, to)| RenameItem {
                from: root.join(from),
                to: root.join(to),
                error: None,
                skipped: None,
            })
            .collect(),
    }
}

/// The files below `root`, each with its content.
fn files(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, found: &mut BTreeMap<String, String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, found);
            } else {
                let name = path.strip_prefix(root).unwrap().to_str().unwrap();
                found.insert(name.replace('\\', "/"), fs::read_to_string(&path).unwrap());
            }
        }
    }
    let mut found = BTreeMap::new();
    walk(root, root, &mut found);
    found
}

/// Files named and filled with `names`.
fn fixture(names: &[&str]) -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    for name in names {
        fs::write(temp.path().join(name), name).unwrap();
    }
    temp
}

fn run(plan: &RenamePlan, watch: &dyn Watch) -> (RenameResult, End) {
    apply(
        paths::RenameFs::NATIVE,
        plan,
        &mut |from, to| fs::rename(from, to),
        watch,
    )
}

fn undo(result: &RenameResult) -> (RenameResult, End) {
    take_back(
        paths::RenameFs::NATIVE,
        result.record.as_ref().unwrap(),
        &mut |from, to| fs::rename(from, to),
        &Unwatched,
    )
}

#[test]
fn an_item_comes_after_the_one_that_frees_its_name() {
    let order = |pairs: &[(&str, &str)]| -> Vec<(Vec<usize>, bool)> {
        let changes: Vec<_> = pairs.iter().map(|(from, to)| change(from, to)).collect();
        groups(&changes)
            .into_iter()
            .map(|group| (group.items, group.cycle))
            .collect()
    };
    // Independent items keep their order.
    assert_eq!(
        order(&[("b", "y"), ("a", "x")]),
        [(vec![0], false), (vec![1], false)]
    );
    // a -> b -> c -> d.
    assert_eq!(
        order(&[("a", "b"), ("b", "c"), ("c", "d")]),
        [(vec![2], false), (vec![1], false), (vec![0], false)]
    );
    // A swap, with one that waits for it, and a change of case.
    assert_eq!(
        order(&[("e", "sub/a"), ("a", "b"), ("b", "a"), ("x", "X")]),
        [(vec![0], false), (vec![1, 2], true), (vec![3], true)]
    );
    // A chain as long as a big batch needs no deep stack.
    let names: Vec<String> = (0..=100_000).map(|n| format!("n{n}")).collect();
    let chain: Vec<_> = names
        .windows(2)
        .map(|pair| (pair[0].as_str(), pair[1].as_str()))
        .collect();
    let chain = order(&chain);
    assert_eq!(chain.len(), 100_000);
    assert_eq!(chain[0], (vec![99_999], false));
}

#[test]
fn only_a_cycle_goes_through_temporary_names() {
    let temp = fixture(&["a", "b", "c", "d"]);
    let plan = plan(
        temp.path(),
        &[("a", "b"), ("b", "e"), ("c", "d"), ("d", "c")],
    );
    let mut calls = Vec::new();
    let (result, end) = apply(
        paths::RenameFs::NATIVE,
        &plan,
        &mut |from, to| {
            let name = |path: &Path| path.file_name().unwrap().to_string_lossy().into_owned();
            calls.push((name(from), name(to)));
            fs::rename(from, to)
        },
        &Unwatched,
    );
    assert!(matches!(end, End::Complete));
    assert_eq!(calls.len(), 6);
    assert_eq!(calls[0], ("b".into(), "e".into()));
    assert_eq!(calls[1], ("a".into(), "b".into()));
    let expected = [("b", "a"), ("c", "d"), ("d", "c"), ("e", "b")];
    let expected: BTreeMap<_, _> = expected
        .map(|(name, content)| (name.to_owned(), content.to_owned()))
        .into();
    assert_eq!(files(temp.path()), expected);
    undo(&result);
    assert_eq!(files(temp.path()).len(), 4);
    for (name, content) in files(temp.path()) {
        assert_eq!(name, content);
    }
}

#[test]
fn a_cancelled_batch_leaves_no_item_under_a_temporary_name() {
    let pairs = [("a", "b"), ("b", "c"), ("c", "a"), ("d", "n/e"), ("e", "f")];
    // Two questions an item before anything is renamed.
    let mut endings = std::collections::HashSet::new();
    for questions in 10..24 {
        let temp = fixture(&["a", "b", "c", "d", "e"]);
        let (result, end) = run(&plan(temp.path(), &pairs), &StopAfter::new(questions));
        let after = files(temp.path());
        assert!(
            after.keys().all(|name| !name.contains(".lcmd-rename")),
            "{after:?}"
        );
        let renamed = result
            .record
            .as_ref()
            .map_or(0, |record| record.changes.len());
        assert!([0, 3, 4, 5].contains(&renamed), "{renamed}");
        assert_eq!(matches!(end, End::Complete), renamed == 5);
        endings.insert(renamed);
        if result.record.is_some() {
            let (undone, end) = undo(&result);
            assert!(matches!(end, End::Complete));
            assert_eq!(undone.record, None);
        }
        assert!(!temp.path().join("n").exists());
        assert_eq!(files(temp.path()).len(), 5);
        for (name, content) in files(temp.path()) {
            assert_eq!(name, content);
        }
    }
    assert_eq!(endings.len(), 4);
}

/// What could not be taken back after an error is in the result, so a later undo
/// brings it back.
#[test]
fn items_left_behind_by_a_failed_rollback_can_be_undone() {
    let temp = fixture(&["a", "b", "c"]);
    let plan = plan(temp.path(), &[("a", "b"), ("b", "a"), ("c", "d")]);
    let mut calls = 0;
    let (result, end) = apply(
        paths::RenameFs::NATIVE,
        &plan,
        &mut |from, to| {
            calls += 1;
            // "c" fails, then every way back.
            if calls >= 5 {
                Err(io::Error::other(format!("failure {calls}")))
            } else {
                fs::rename(from, to)
            }
        },
        &Unwatched,
    );
    let End::Failed(RenameError::Rollback { failures, .. }) = end else {
        panic!("{end:?}");
    };
    assert_eq!(failures.len(), 2);
    let record = result.record.as_ref().unwrap();
    assert_eq!(record.changes.len(), 2);
    undo(&result);
    for (name, content) in files(temp.path()) {
        assert_eq!(name, content);
    }
    assert_eq!(files(temp.path()).len(), 3);
}

/// Taking back a big batch can be stopped, too.
#[test]
fn a_cancelled_rollback_says_what_keeps_its_new_name() {
    let temp = fixture(&["a", "b", "c", "d"]);
    let plan = plan(
        temp.path(),
        &[("a", "a1"), ("b", "b1"), ("c", "c1"), ("d", "d1")],
    );
    let mut calls = 0;
    // 8 for the checks, 4 for the groups, then one before the second way back.
    let (result, end) = apply(
        paths::RenameFs::NATIVE,
        &plan,
        &mut |from, to| {
            calls += 1;
            if calls == 4 {
                Err(io::Error::other("broken"))
            } else {
                fs::rename(from, to)
            }
        },
        &StopAfter::new(12),
    );
    let End::Failed(error) = end else {
        panic!("{end:?}");
    };
    assert!(
        error.to_string().contains("2 items keep their new names"),
        "{error}"
    );
    assert_eq!(result.record.as_ref().unwrap().changes.len(), 2);
    assert!(temp.path().join("c").exists() && temp.path().join("b1").exists());
    undo(&result);
    assert_eq!(files(temp.path()).len(), 4);
    for (name, content) in files(temp.path()) {
        assert_eq!(name, content);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    /// Whatever the names, wherever the batch is cancelled or fails and whether or
    /// not it can be taken back: the result says where everything is, and undoing it
    /// restores everything.
    #[test]
    fn undo_restores_everything_after_any_end(
        targets in Just((0..12usize).collect::<Vec<_>>()).prop_shuffle(),
        used in 1..8usize,
        stop in 0..60usize,
        fail in 0..24usize,
        failures in 0..4usize,
    ) {
        let names: Vec<String> = (0..12).map(|n| format!("f{n}")).collect();
        let sources: Vec<&str> = names[..used].iter().map(String::as_str).collect();
        let temp = fixture(&sources);
        let pairs: Vec<_> = (0..used)
            .map(|n| (names[n].as_str(), names[targets[n]].as_str()))
            .collect();
        let plan = plan(temp.path(), &pairs);
        let mut calls = 0;
        let (result, end) = apply(
            paths::RenameFs::NATIVE,
            &plan,
            &mut |from, to| {
                calls += 1;
                if (fail..fail + failures).contains(&calls) {
                    return Err(io::Error::other("injected"));
                }
                assert!(!to.exists());
                fs::rename(from, to)
            },
            &StopAfter::new(stop),
        );
        let changed = pairs.iter().filter(|(from, to)| from != to).count();
        let renamed = result.record.as_ref().map_or(0, |record| record.changes.len());
        if matches!(end, End::Complete) {
            prop_assert_eq!(renamed, changed);
        }
        for (from, to) in result.record.iter().flat_map(|record| &record.changes) {
            let content = fs::read_to_string(to).unwrap();
            prop_assert_eq!(content.as_str(), from.file_name().unwrap().to_str().unwrap());
        }
        if result.record.is_some() {
            // In two goes: the first one is cancelled.
            let record = result.record.as_ref().unwrap();
            let (first, _) = take_back(
                paths::RenameFs::NATIVE,
                record,
                &mut |from, to| fs::rename(from, to),
                &StopAfter::new(stop),
            );
            if first.record.is_some() {
                let (second, end) = undo(&first);
                prop_assert!(matches!(end, End::Complete));
                prop_assert_eq!(second.record, None);
            }
        }
        let after = files(temp.path());
        prop_assert_eq!(after.len(), used);
        for (name, content) in after {
            prop_assert_eq!(name, content);
        }
    }
}

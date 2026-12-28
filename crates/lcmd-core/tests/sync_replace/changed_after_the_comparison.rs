//! What changed between the comparison and the synchronization is left alone
//! and named; the rest goes on.

use std::fs::File;
use std::time::SystemTime;

use super::*;

const SIDES: [fn(&Trees, &str) -> Location; 2] = [Trees::local, Trees::fake];

fn write(trees: &Trees, name: &str, text: &str) {
    let path = trees.path(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn set_time(trees: &Trees, name: &str, seconds_ago: u64) {
    File::open(trees.path(name))
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(seconds_ago))
        .unwrap();
}

/// Compares, sets the actions `choose` gives (the suggested one else),
/// makes `change` and synchronizes. Both sides are local or remote.
fn run_after(
    trees: &Trees,
    side: fn(&Trees, &str) -> Location,
    choose: impl Fn(&DiffItem) -> Option<SyncAction>,
    change: impl FnOnce(&Trees),
) -> Outcome {
    let (left, right) = (side(trees, "left"), side(trees, "right"));
    let mut items = trees.items(&left, &right);
    for item in &mut items {
        if let Some(action) = choose(item) {
            item.action = action;
        }
    }
    change(trees);
    trees.run(&items, &left, &right)
}

fn suggested(_: &DiffItem) -> Option<SyncAction> {
    None
}

#[allow(clippy::unnecessary_wraps)]
fn delete_right(_: &DiffItem) -> Option<SyncAction> {
    Some(SyncAction::DeleteRight)
}

#[allow(clippy::unnecessary_wraps)]
fn copy_right(_: &DiffItem) -> Option<SyncAction> {
    Some(SyncAction::CopyToRight)
}

/// Asserts that the job left something out and names `expected` (a
/// location's end and its message).
fn assert_names(outcome: &Outcome, expected: &[(&str, &str)]) {
    let Outcome::Partial {
        errors, skipped, ..
    } = outcome
    else {
        panic!("{outcome:?}");
    };
    assert!(skipped.is_empty(), "{skipped:?}");
    let found = messages(outcome);
    assert_eq!(errors.len(), expected.len(), "{found}");
    for (path, message) in expected {
        assert!(
            errors.iter().any(|error| {
                error.location.to_string().ends_with(path) && error.message.contains(message)
            }),
            "{path}: {message}: {found}"
        );
    }
}

#[test]
fn unchanged_items_are_copied_and_deleted() {
    for side in SIDES {
        let trees = Trees::new(&["new", "old", "dir/a", "empty/"], &["old", "gone/sub/b"]);
        set_time(&trees, "right/old", 100);
        let outcome = run_after(
            &trees,
            side,
            |item| {
                item.rel_path
                    .starts_with("gone")
                    .then_some(SyncAction::DeleteRight)
            },
            |_| {},
        );
        assert_eq!(outcome, Outcome::Ok);
        let right = trees.right();
        assert_eq!(right["old"].as_deref(), Some("left old"));
        assert_eq!(right["dir/a"].as_deref(), Some("left dir/a"));
        assert_eq!(right["empty"], None);
        assert!(!right.contains_key("gone"), "{right:?}");
    }
}

#[test]
fn a_target_that_appeared_is_not_overwritten() {
    for side in SIDES {
        let trees = Trees::new(&["a", "b", "dir/c"], &[]);
        let outcome = run_after(&trees, side, suggested, |trees| {
            write(trees, "right/a", "theirs");
            write(trees, "right/dir/other", "theirs");
        });
        let message = "the target changed since the comparison; compare again";
        assert_names(&outcome, &[("/right/a", message), ("/right/dir", message)]);
        let right = trees.right();
        assert_eq!(right["a"].as_deref(), Some("theirs"));
        assert_eq!(right["b"].as_deref(), Some("left b"));
        assert!(!right.contains_key("dir/c"), "{right:?}");
    }
}

#[test]
fn a_target_that_changed_or_vanished_is_left_alone() {
    for side in SIDES {
        let trees = Trees::new(
            &["size", "time", "gone", "kind", "other"],
            &["size", "time", "gone", "kind"],
        );
        for name in ["size", "time", "gone", "kind"] {
            set_time(&trees, &format!("right/{name}"), 100);
        }
        let outcome = run_after(&trees, side, suggested, |trees| {
            write(trees, "right/size", "a longer text");
            set_time(trees, "right/size", 100);
            // The same size, another time.
            write(trees, "right/time", "right tim!");
            set_time(trees, "right/time", 50);
            fs::remove_file(trees.path("right/gone")).unwrap();
            fs::remove_file(trees.path("right/kind")).unwrap();
            fs::create_dir(trees.path("right/kind")).unwrap();
        });
        let message = "not copied: the target changed";
        assert_names(
            &outcome,
            &[
                ("/right/size", message),
                ("/right/time", message),
                ("/right/gone", message),
                ("/right/kind", message),
            ],
        );
        let right = trees.right();
        assert_eq!(right["size"].as_deref(), Some("a longer text"));
        assert_eq!(right["time"].as_deref(), Some("right tim!"));
        assert_eq!(right["kind"], None);
        assert!(!right.contains_key("gone"), "{right:?}");
        assert_eq!(right["other"].as_deref(), Some("left other"));
    }
}

#[test]
fn coarse_listing_times_do_not_count_as_changes() {
    let trees = Trees::new(&["a", "b"], &["a", "c"]);
    trees.faults.set(|faults| faults.coarse_listings = true);
    // Not on the hour.
    for name in ["right/a", "right/c"] {
        let file = File::options().write(true).open(trees.path(name)).unwrap();
        file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_123))
            .unwrap();
    }
    let outcome = run_after(
        &trees,
        Trees::fake,
        |item| (item.rel_path == Path::new("c")).then_some(SyncAction::DeleteRight),
        |_| {},
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(trees.right()["a"].as_deref(), Some("left a"));
    assert!(!trees.right().contains_key("c"));
}

/// A time that differs within the tolerance of the comparison is the same.
#[test]
fn the_date_tolerance_of_the_comparison_applies() {
    let mut trees = Trees::new(&["a"], &["a"]);
    trees.options.ignore_dst_diff_seconds = 30;
    set_time(&trees, "right/a", 100);
    let outcome = run_after(&trees, Trees::local, suggested, |trees| {
        set_time(trees, "right/a", 90);
    });
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(trees.right()["a"].as_deref(), Some("left a"));
}

#[test]
fn a_newer_source_is_copied_but_not_one_that_vanished_or_changed_kind() {
    for side in SIDES {
        let trees = Trees::new(&["newer", "gone", "kind", "dir/x"], &["stays"]);
        let outcome = run_after(&trees, side, suggested, |trees| {
            write(trees, "left/newer", "edited after the comparison");
            fs::remove_file(trees.path("left/gone")).unwrap();
            fs::remove_file(trees.path("left/kind")).unwrap();
            fs::create_dir(trees.path("left/kind")).unwrap();
            fs::remove_dir_all(trees.path("left/dir")).unwrap();
        });
        let message = "the source changed since the comparison; compare again";
        assert_names(
            &outcome,
            &[
                ("/left/gone", message),
                ("/left/kind", message),
                ("/left/dir", message),
            ],
        );
        let right = trees.right();
        assert_eq!(
            right["newer"].as_deref(),
            Some("edited after the comparison")
        );
        // `stays` is copied to the left.
        assert_eq!(right.len(), 2, "{right:?}");
    }
}

#[test]
fn a_changed_file_is_not_deleted() {
    for side in SIDES {
        let trees = Trees::new(&[], &["a", "b", "gone"]);
        let outcome = run_after(&trees, side, delete_right, |trees| {
            write(trees, "right/a", "edited after the comparison");
            fs::remove_file(trees.path("right/gone")).unwrap();
        });
        let message = "not deleted: changed since the comparison; compare again";
        assert_names(&outcome, &[("/right/a", message), ("/right/gone", message)]);
        let right = trees.right();
        assert_eq!(right["a"].as_deref(), Some("edited after the comparison"));
        assert!(!right.contains_key("b"), "{right:?}");
    }
}

#[test]
fn a_folder_that_gained_or_changed_an_item_is_not_deleted() {
    for side in SIDES {
        for name in ["dir/new", "dir/sub/new", "dir/sub/b", "dir/more/new"] {
            let trees = Trees::new(&[], &["dir/a", "dir/sub/b", "whole/c"]);
            let outcome = run_after(&trees, side, delete_right, |trees| {
                write(trees, &format!("right/{name}"), "written afterwards");
            });
            let item = if name == "dir/more/new" {
                "/right/dir/more"
            } else {
                name
            };
            assert_names(
                &outcome,
                &[
                    (item, "new or changed since the comparison"),
                    ("/right/dir", "not deleted: its contents changed"),
                ],
            );
            let right = trees.right();
            assert_eq!(right[name].as_deref(), Some("written afterwards"));
            assert_eq!(right["dir/a"].as_deref(), Some("right dir/a"));
            assert!(!right.contains_key("whole"), "{right:?}");
        }
    }
}

#[test]
fn a_folder_that_only_lost_an_item_is_deleted() {
    let trees = Trees::new(&[], &["dir/a", "dir/sub/b"]);
    let outcome = run_after(&trees, Trees::local, delete_right, |trees| {
        fs::remove_file(trees.path("right/dir/a")).unwrap();
    });
    assert_eq!(outcome, Outcome::Ok);
    assert!(trees.right().is_empty());
}

/// A file that would replace a folder which gained a file, and a folder
/// that would replace a changed file.
#[test]
fn a_changed_old_item_is_not_replaced() {
    for side in SIDES {
        let trees = file_over_folder();
        set_time(&trees, "right/m", 100);
        let outcome = run_after(&trees, side, copy_right, |trees| {
            write(trees, "right/m/new", "written afterwards");
        });
        assert_names(
            &outcome,
            &[("/right/m", "not replaced: the target changed")],
        );
        let right = trees.right();
        assert_eq!(right["m/new"].as_deref(), Some("written afterwards"));
        assert_eq!(right["m/a"].as_deref(), Some("right m/a"));
        assert!(!right.contains_key("m.lcmd-old"), "{right:?}");

        let trees = folder_over_file();
        let outcome = run_after(&trees, side, copy_right, |trees| {
            write(trees, "right/m", "edited after the comparison");
        });
        assert_names(
            &outcome,
            &[("/right/m", "not replaced: the target changed")],
        );
        assert_eq!(
            trees.right()["m"].as_deref(),
            Some("edited after the comparison")
        );
        assert_eq!(trees.right().len(), 1);
    }
}

#[test]
fn a_vanished_source_replaces_nothing() {
    let trees = file_over_folder();
    let outcome = run_after(&trees, Trees::local, copy_right, |trees| {
        fs::remove_file(trees.path("left/m")).unwrap();
    });
    assert_names(&outcome, &[("/left/m", "not replaced: the source changed")]);
    assert_eq!(trees.right()["m/a"].as_deref(), Some("right m/a"));
}

/// The protection of the other side holds: what was not copied may be the
/// new name of what is to be deleted.
#[test]
fn nothing_is_deleted_after_a_copy_that_was_left_out() {
    let trees = Trees::new(&["a"], &["z"]);
    let outcome = run_after(
        &trees,
        Trees::local,
        |item| item.right.is_some().then_some(SyncAction::DeleteRight),
        |trees| fs::remove_file(trees.path("left/a")).unwrap(),
    );
    assert_names(
        &outcome,
        &[
            ("/left/a", "not copied: the source changed"),
            ("/right/z", "not deleted: not everything could be copied"),
        ],
    );
}

/// Both rows are chosen to be copied, though both folders are there.
#[test]
fn a_folder_copied_into_one_that_is_there_keeps_what_appeared_in_it() {
    let trees = Trees::new(&["dir/a", "dir/b"], &["dir/"]);
    let outcome = run_after(&trees, Trees::local, copy_right, |trees| {
        write(trees, "right/dir/a", "theirs");
    });
    assert_names(&outcome, &[("/right/dir/a", "the target changed")]);
    assert_eq!(trees.right()["dir/a"].as_deref(), Some("theirs"));
    assert_eq!(trees.right()["dir/b"].as_deref(), Some("left dir/b"));
}

/// Writes into the floppy image, as another program would.
fn write_into(trees: &Trees, image: &Location, name: &str) {
    let Location::Archive { container, .. } = image else {
        panic!("{image}");
    };
    let at = Location::Archive {
        container: container.clone(),
        inner: ArchivePath(PathBuf::from(name)),
    };
    let mut output = trees
        .registry
        .resolve(&at)
        .open_write(&at, WriteOpts)
        .unwrap();
    output.write_all(b"written afterwards").unwrap();
    output.flush().unwrap();
}

fn read_from(trees: &Trees, image: &Location, name: &str) -> String {
    let Location::Archive { container, .. } = image else {
        panic!("{image}");
    };
    let at = Location::Archive {
        container: container.clone(),
        inner: ArchivePath(PathBuf::from(name)),
    };
    let mut text = String::new();
    trees
        .registry
        .resolve(&at)
        .open_read(&at)
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    text
}

/// On a target that ignores case, "absent" holds for other spellings too.
#[test]
fn a_file_of_other_case_that_appeared_is_not_overwritten() {
    let trees = Trees::new(&["Readme.txt"], &[]);
    let (left, right) = (trees.local("left"), image(&trees, "OTHER.TXT"));
    let mut items = trees.items(&left, &right);
    copy_left_only(&mut items);
    write_into(&trees, &right, "README.TXT");
    let outcome = trees.run(&items, &left, &right);
    assert_names(&outcome, &[("Readme.txt", "the target changed")]);
    assert_eq!(
        read_from(&trees, &right, "README.TXT"),
        "written afterwards"
    );
}

/// The pair of two spellings is overwritten only as it was seen.
#[test]
fn a_paired_file_of_other_case_is_overwritten_only_as_it_was_seen() {
    for change in [false, true] {
        let trees = Trees::new(&["Readme.txt"], &[]);
        let (left, right) = (trees.local("left"), image(&trees, "README.TXT"));
        let mut items = trees.items(&left, &right);
        assert_eq!(items.len(), 1, "{items:?}");
        items[0].action = SyncAction::CopyToRight;
        if change {
            write_into(&trees, &right, "README.TXT");
        }
        let outcome = trees.run(&items, &left, &right);
        if change {
            assert_names(&outcome, &[("README.TXT", "the target changed")]);
            assert_eq!(
                read_from(&trees, &right, "README.TXT"),
                "written afterwards"
            );
        } else {
            assert_eq!(outcome, Outcome::Ok);
            assert_eq!(read_from(&trees, &right, "README.TXT"), "left Readme.txt");
            let again = trees.items(&left, &right);
            assert_eq!(again.len(), 1, "no second file: {again:?}");
        }
    }
}

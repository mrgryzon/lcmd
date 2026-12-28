//! Names that differ only in case, where one side does not tell them apart:
//! one pair, compared as such, with both spellings.

use super::*;

/// `ignoring`: the sides that take such names for one.
fn trees(left: &[&str], right: &[&str], ignoring: &[&str]) -> Trees {
    let trees = Trees::new(left, right);
    trees
        .faults
        .set(|faults| faults.ignores_case = ignoring.iter().map(|&s| s.into()).collect());
    trees
}

fn compared(trees: &Trees) -> Vec<DiffItem> {
    trees.items(&trees.fake("left"), &trees.fake("right"))
}

fn run(trees: &Trees, items: &[DiffItem]) -> Outcome {
    let (left, right) = (trees.fake("left"), trees.fake("right"));
    check_actions(&trees.registry, items, &left, &right).unwrap();
    trees.run(items, &left, &right)
}

/// The rows as (left path, right path), an absent side empty.
fn rows(items: &[DiffItem]) -> Vec<(String, String)> {
    let path = |item: &DiffItem, side, entry: &Option<Entry>| {
        entry
            .as_ref()
            .map(|_| item.path_on(side).display().to_string())
            .unwrap_or_default()
    };
    let mut rows: Vec<_> = items
        .iter()
        .map(|item| {
            (
                path(item, Side::Left, &item.left),
                path(item, Side::Right, &item.right),
            )
        })
        .collect();
    rows.sort();
    rows
}

fn pairs(rows: &[(&str, &str)]) -> Vec<(String, String)> {
    rows.iter()
        .map(|&(left, right)| (left.into(), right.into()))
        .collect()
}

fn row_of<'a>(items: &'a mut [DiffItem], path: &str) -> &'a mut DiffItem {
    items
        .iter_mut()
        .find(|item| item.rel_path == Path::new(path))
        .unwrap_or_else(|| panic!("{path}"))
}

fn names(trees: &Trees, side: &str) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(trees.path(side))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn text(trees: &Trees, path: &str) -> String {
    fs::read_to_string(trees.path(path)).unwrap()
}

/// Makes `path` an hour old, so that the other side is the newer one.
fn age(trees: &Trees, path: &str) {
    std::fs::File::options()
        .write(true)
        .open(trees.path(path))
        .unwrap()
        .set_modified(std::time::SystemTime::now() - Duration::from_hours(1))
        .unwrap();
}

/// Gives the left file of a pair the size of the right one, and other content:
/// by date and size they are the same.
fn same_size(trees: &Trees, left: &str, right: &str) {
    let size = text(trees, &format!("right/{right}")).len();
    fs::write(trees.path(&format!("left/{left}")), "l".repeat(size)).unwrap();
}

#[test]
fn a_pair_is_one_row_and_a_copy_takes_the_source_spelling() {
    for ignoring in [&["left"][..], &["right"], &["left", "right"]] {
        for action in [SyncAction::CopyToRight, SyncAction::CopyToLeft] {
            let trees = trees(&["Case.txt"], &["case.TXT"], ignoring);
            let (name, older) = if action == SyncAction::CopyToRight {
                ("Case.txt", "right/case.TXT")
            } else {
                ("case.TXT", "left/Case.txt")
            };
            age(&trees, older);
            let mut items = compared(&trees);
            assert_eq!(
                rows(&items),
                pairs(&[("Case.txt", "case.TXT")]),
                "{ignoring:?}"
            );
            items[0].action = action;
            assert_eq!(run(&trees, &items), Outcome::Ok);
            assert_eq!(names(&trees, "left"), [name]);
            assert_eq!(names(&trees, "right"), [name]);
            let side = if action == SyncAction::CopyToRight {
                "left"
            } else {
                "right"
            };
            for copy in ["left", "right"] {
                assert_eq!(
                    text(&trees, &format!("{copy}/{name}")),
                    format!("{side} {name}")
                );
            }
            let again = compared(&trees);
            assert_eq!(
                rows(&again),
                pairs(&[(name, name)]),
                "no difference is left"
            );
        }
    }
}

/// A pair that is otherwise the same is skipped; chosen, it is only renamed.
#[test]
fn a_same_pair_chosen_is_only_renamed() {
    let trees = trees(&["Dir/File"], &["dir/file"], &["right"]);
    same_size(&trees, "Dir/File", "dir/file");
    let mut items = compared(&trees);
    assert!(
        items
            .iter()
            .all(|item| item.status == DiffStatus::Same && item.action == SyncAction::Skip)
    );
    for item in &mut items {
        assert!(!item.only_renames());
        item.action = SyncAction::CopyToRight;
        assert!(item.only_renames());
    }
    assert_eq!(run(&trees, &items), Outcome::Ok);
    assert_eq!(names(&trees, "right"), ["Dir"]);
    assert_eq!(names(&trees, "right/Dir"), ["File"]);
    assert_eq!(text(&trees, "right/Dir/File"), "right dir/file");
}

/// A copied folder row renames the folder after what is copied into it, at
/// every level.
#[test]
fn a_copied_folder_takes_the_source_name_after_its_contents() {
    let trees = trees(&["A/B/C/New", "A/B/new"], &["a/b/c/old"], &["right"]);
    let mut items = compared(&trees);
    for item in &mut items {
        if item.left.is_some() {
            item.action = SyncAction::CopyToRight;
        }
    }
    assert_eq!(run(&trees, &items), Outcome::Ok);
    assert_eq!(names(&trees, "right"), ["A"]);
    assert_eq!(names(&trees, "right/A"), ["B"]);
    assert_eq!(names(&trees, "right/A/B"), ["C", "new"]);
    assert_eq!(names(&trees, "right/A/B/C"), ["New", "old"]);
}

/// A third file with the source's spelling, on a side that tells case apart,
/// is never written over: the copy stands under the old name.
#[test]
fn a_rename_onto_another_file_is_left_out_and_said() {
    let trees = trees(&["File"], &["file"], &["left"]);
    age(&trees, "right/file");
    let mut items = compared(&trees);
    items[0].action = SyncAction::CopyToRight;
    fs::write(trees.path("right/File"), "third").unwrap();
    let outcome = run(&trees, &items);
    assert!(
        messages(&outcome).contains("copied, but not renamed to File"),
        "{outcome:?}"
    );
    assert_eq!(text(&trees, "right/File"), "third");
    assert_eq!(text(&trees, "right/file"), "left File");
}

#[test]
fn a_rename_that_fails_keeps_the_copy() {
    let trees = trees(&["File"], &["file"], &["right"]);
    age(&trees, "right/file");
    trees
        .faults
        .set(|faults| faults.no_rename = vec![("/file".into(), "/File".into())]);
    let mut items = compared(&trees);
    items[0].action = SyncAction::CopyToRight;
    let outcome = run(&trees, &items);
    assert!(
        messages(&outcome).contains("copied, but not renamed to File"),
        "{outcome:?}"
    );
    assert_eq!(names(&trees, "right"), ["file"]);
    assert_eq!(text(&trees, "right/file"), "left File");
}

/// A copy that failed is not followed by the rename.
#[test]
fn a_failed_copy_keeps_the_destination_name_and_contents() {
    let trees = trees(&["File"], &["file"], &["right"]);
    age(&trees, "right/file");
    trees
        .faults
        .set(|faults| faults.broken = Some("File".into()));
    let mut items = compared(&trees);
    items[0].action = SyncAction::CopyToRight;
    assert!(matches!(run(&trees, &items), Outcome::Partial { .. }));
    assert_eq!(names(&trees, "right"), ["file"]);
    assert_eq!(text(&trees, "right/file"), "right file");
}

#[test]
fn sides_that_both_tell_case_apart_keep_two_rows() {
    let trees = trees(&["Case.txt", "Dir/"], &["case.txt", "dir/"], &[]);
    let items = compared(&trees);
    assert_eq!(
        rows(&items),
        pairs(&[("", "case.txt"), ("", "dir"), ("Case.txt", ""), ("Dir", "")])
    );
    assert!(items.iter().all(|item| item.clash.is_none()));
}

#[test]
fn folders_pair_at_every_level() {
    let trees = trees(
        &["Dir/Sub/Both.txt", "Dir/Sub/mine.txt"],
        &["dir/sub/both.txt", "dir/sub/theirs.txt"],
        &["right"],
    );
    let items = compared(&trees);
    assert_eq!(
        rows(&items),
        pairs(&[
            ("", "dir/sub/theirs.txt"),
            ("Dir", "dir"),
            ("Dir/Sub", "dir/sub"),
            ("Dir/Sub/Both.txt", "dir/sub/both.txt"),
            ("Dir/Sub/mine.txt", ""),
        ])
    );
    // The new files go into the folders as each side spells them.
    assert_eq!(run(&trees, &items), Outcome::Ok);
    assert_eq!(names(&trees, "left"), ["Dir"]);
    assert_eq!(names(&trees, "right"), ["dir"]);
    assert_eq!(
        text(&trees, "right/dir/sub/mine.txt"),
        "left Dir/Sub/mine.txt"
    );
    assert_eq!(
        text(&trees, "left/Dir/Sub/theirs.txt"),
        "right dir/sub/theirs.txt"
    );
}

#[test]
fn the_exact_name_pairs_and_the_others_are_never_copied_over_it() {
    for side in ["left", "right"] {
        let other = if side == "left" { "right" } else { "left" };
        let several = ["A.txt", "a.txt"];
        let one = ["a.txt"];
        let trees = if side == "left" {
            trees(&several, &one, &[other])
        } else {
            trees(&one, &several, &[other])
        };
        let mut items = compared(&trees);
        assert_eq!(items.len(), 2, "{items:?}");
        let clash = row_of(&mut items, "A.txt");
        assert_eq!(clash.status, DiffStatus::CaseClash);
        assert_eq!(clash.action, SyncAction::Skip);
        assert_eq!(
            clash.clash,
            Some(CaseClash {
                other: "a.txt".into(),
                copy: false,
                delete: true,
            })
        );
        assert!(!clash.allows(SyncAction::CopyToRight));
        assert!(!clash.allows(SyncAction::CopyToLeft));
        let delete = if side == "left" {
            SyncAction::DeleteLeft
        } else {
            SyncAction::DeleteRight
        };
        assert!(clash.allows(delete));
    }
}

#[test]
fn several_spellings_and_no_exact_one_pair_nothing() {
    let trees = trees(&["A.txt", "a.txt"], &["a.TXT"], &["right"]);
    let items = compared(&trees);
    assert_eq!(
        rows(&items),
        pairs(&[("", "a.TXT"), ("A.txt", ""), ("a.txt", "")])
    );
    for item in &items {
        assert_eq!(item.status, DiffStatus::CaseClash, "{item:?}");
        assert_eq!(item.action, SyncAction::Skip);
        assert!(!item.allows(SyncAction::CopyToRight));
        assert!(!item.allows(SyncAction::CopyToLeft));
    }
    // The only one on its side is not deleted either: nothing replaces it.
    let only = items.iter().find(|item| item.left.is_none()).unwrap();
    assert!(!only.allows(SyncAction::DeleteRight));
}

#[test]
fn several_spellings_with_nothing_opposite_are_copied_one_at_most() {
    let trees = trees(&["A.txt", "a.txt"], &[], &["right"]);
    let mut items = compared(&trees);
    assert_eq!(items.len(), 2);
    assert!(items.iter().all(|item| item.status == DiffStatus::CaseClash
        && item.action == SyncAction::Skip
        && item.allows(SyncAction::CopyToRight)));
    let (left, right) = (trees.fake("left"), trees.fake("right"));
    for item in &mut items {
        item.action = SyncAction::CopyToRight;
    }
    let denial = check_actions(&trees.registry, &items, &left, &right).unwrap_err();
    assert!(denial.reason.contains("only in case"), "{}", denial.reason);
    row_of(&mut items, "A.txt").action = SyncAction::Skip;
    assert_eq!(run(&trees, &items), Outcome::Ok);
    assert_eq!(names(&trees, "right"), ["a.txt"]);
}

/// A folder of another spelling beside the pair: what is in it is listed, and
/// none of it goes into the folder of the pair.
#[test]
fn what_is_in_a_clashing_folder_clashes_too() {
    let trees = trees(&["Dir/new", "dir/a"], &["dir/a"], &["right"]);
    let items = compared(&trees);
    assert_eq!(
        rows(&items),
        pairs(&[
            ("Dir", ""),
            ("Dir/new", ""),
            ("dir", "dir"),
            ("dir/a", "dir/a")
        ])
    );
    for item in items.iter().filter(|item| item.rel_path.starts_with("Dir")) {
        assert_eq!(item.status, DiffStatus::CaseClash, "{item:?}");
        assert!(!item.allows(SyncAction::CopyToRight));
        assert!(item.allows(SyncAction::DeleteLeft));
    }
}

#[test]
fn mirroring_deletes_nothing_that_is_paired() {
    let trees = trees(
        &["Case.txt", "Dir/f"],
        &["case.txt", "dir/F", "extra"],
        &["right"],
    );
    same_size(&trees, "Case.txt", "case.txt");
    same_size(&trees, "Dir/f", "dir/F");
    let mut items = compared(&trees);
    for item in &mut items {
        item.action = if item.left.is_some() {
            SyncAction::CopyToRight
        } else {
            SyncAction::DeleteRight
        };
    }
    let deleted: Vec<_> = items
        .iter()
        .filter(|item| item.action == SyncAction::DeleteRight)
        .map(|item| item.rel_path.clone())
        .collect();
    assert_eq!(deleted, [Path::new("extra")]);
    assert_eq!(run(&trees, &items), Outcome::Ok);
    // The pairs were the same: they are only renamed.
    assert_eq!(names(&trees, "right"), ["Case.txt", "Dir"]);
    assert_eq!(text(&trees, "right/Dir/f"), "right dir/F");
}

#[test]
fn a_replacement_takes_the_source_spelling() {
    for (left, right) in [("Item", "item/inside"), ("Item/inside", "item")] {
        let trees = trees(&[left], &[right], &["right"]);
        let mut items = compared(&trees);
        assert_eq!(items[0].status, DiffStatus::TypeMismatch, "{items:?}");
        items[0].action = SyncAction::CopyToRight;
        assert_eq!(run(&trees, &items), Outcome::Ok);
        assert_eq!(names(&trees, "right"), ["Item"]);
    }
}

/// "ss" is not another case of "ß": no file system here takes them for one.
#[test]
fn a_folding_that_changes_the_length_does_not_pair() {
    let trees = trees(&["straße"], &["strasse"], &["right"]);
    assert_eq!(compared(&trees).len(), 2);
}

/// A mask tells case apart, the drive does not: the file it leaves out is the
/// one the copy would write over, so it is paired and skipped.
#[test]
fn a_target_left_out_by_the_mask_is_paired_and_skipped() {
    let mut trees = trees(
        &["Report.TXT", "Dir/A.TXT"],
        &["report.txt", "dir/a.txt"],
        &["right"],
    );
    trees.options.masks = Some(Mask::parse("*.TXT").unwrap());
    let items = compared(&trees);
    assert_eq!(
        rows(&items),
        pairs(&[
            ("Dir", "dir"),
            ("Dir/A.TXT", "dir/a.txt"),
            ("Report.TXT", "report.txt"),
        ])
    );
    for item in items
        .iter()
        .filter(|item| item.left.as_ref().is_some_and(|e| !e.is_dir()))
    {
        assert_eq!(item.action, SyncAction::Skip, "{item:?}");
    }
}

#[test]
fn names_are_listed_in_natural_order() {
    let trees = trees(&["file-20", "File-3", "file-2"], &[], &[]);
    let order: Vec<_> = compared(&trees)
        .iter()
        .map(|item| item.rel_path.display().to_string())
        .collect();
    assert_eq!(order, ["file-2", "File-3", "file-20"]);
}

/// A real file system that ignores case: the floppy image.
#[test]
fn a_copy_into_an_image_takes_the_source_spelling() {
    let trees = Trees::new(&["Dir/A.txt", "Dir/new.txt"], &[]);
    let (left, right) = (trees.local("left"), image_with_folder(&trees));
    let mut items = trees.items(&left, &right);
    assert_eq!(
        rows(&items),
        pairs(&[
            ("Dir", "dir"),
            ("Dir/A.txt", "dir/a.txt"),
            ("Dir/new.txt", "")
        ])
    );
    for item in &mut items {
        if item.left.as_ref().is_some_and(|entry| !entry.is_dir()) {
            item.action = SyncAction::CopyToRight;
        }
    }
    check_actions(&trees.registry, &items, &left, &right).unwrap();
    assert_eq!(trees.run(&items, &left, &right), Outcome::Ok);
    let again = trees.items(&left, &right);
    assert_eq!(
        rows(&again),
        pairs(&[
            ("Dir", "dir"),
            // The folder's own row was not copied.
            ("Dir/A.txt", "dir/A.txt"),
            ("Dir/new.txt", "dir/new.txt"),
        ])
    );
    // Its row chosen, the folder takes the name too.
    let mut items = again;
    for item in &mut items {
        if item.rel_path == Path::new("Dir") {
            item.action = SyncAction::CopyToRight;
        }
    }
    assert_eq!(trees.run(&items, &left, &right), Outcome::Ok);
    assert_eq!(
        rows(&trees.items(&left, &right)),
        pairs(&[
            ("Dir", "Dir"),
            ("Dir/A.txt", "Dir/A.txt"),
            ("Dir/new.txt", "Dir/new.txt"),
        ])
    );
}

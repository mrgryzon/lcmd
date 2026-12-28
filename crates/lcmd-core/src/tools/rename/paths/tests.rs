//! New names with folder separators: moves into subfolders, refusals, conflicts,
//! policy, rollback, undo and checks repeated at execution time.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use proptest::prelude::*;

use crate::rename::{RenameError, RenameLog, RenamePipeline, RenamePlan, RenameSpec};
use crate::script::ScriptEngine;
use crate::vfs::{FsInfo, FsKind, FsTraits, ReadOnlyReason, VfsCaps};
use crate::{Attrs, Entry, EntryKind, Location};

fn entry(path: &Path) -> Entry {
    let kind = if path.is_dir() {
        EntryKind::Dir
    } else {
        EntryKind::File
    };
    Entry {
        name: path.file_name().unwrap_or_default().to_os_string(),
        location: Location::local(path),
        kind,
        size: Some(0),
        modified: Some(UNIX_EPOCH),
        created: None,
        attrs: Attrs::default(),
        content_type: None,
        extra: crate::Properties::default(),
    }
}

fn spec(mask: &str) -> RenameSpec {
    RenameSpec {
        mask: mask.into(),
        ..RenameSpec::default()
    }
}

fn plan(paths: &[PathBuf], mask: &str) -> RenamePlan {
    let entries = paths.iter().map(|path| entry(path)).collect::<Vec<_>>();
    RenamePlan::build(&entries, spec(mask))
}

fn plan_with(paths: &[PathBuf], mask: &str, info: &dyn Fn(&Location) -> FsInfo) -> RenamePlan {
    let entries = paths.iter().map(|path| entry(path)).collect::<Vec<_>>();
    RenamePlan::build_pipeline_with(
        &entries,
        &RenamePipeline::single(spec(mask)),
        &ScriptEngine::new(),
        info,
    )
}

fn windows_info(_: &Location) -> FsInfo {
    FsInfo {
        kind: FsKind::from_static("smb"),
        label: "Windows share (SMB)".into(),
        traits: FsTraits::windows(),
        ..FsInfo::basic(VfsCaps::all())
    }
}

fn file(path: &Path, content: &str) -> PathBuf {
    fs::write(path, content).unwrap();
    path.to_path_buf()
}

fn error(plan: &RenamePlan, index: usize) -> &str {
    plan.items[index].error.as_deref().unwrap_or("")
}

/// Every path below `root`, relative, for "nothing else changed" checks.
fn tree(root: &Path) -> BTreeSet<PathBuf> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeSet<PathBuf>) {
        for item in fs::read_dir(dir).unwrap() {
            let path = item.unwrap().path();
            out.insert(path.strip_prefix(root).unwrap().to_path_buf());
            let metadata = fs::symlink_metadata(&path).unwrap();
            if metadata.is_dir() {
                walk(root, &path, out);
            }
        }
    }
    let mut out = BTreeSet::new();
    walk(root, root, &mut out);
    out
}

fn set(paths: &[&str]) -> BTreeSet<PathBuf> {
    paths.iter().map(PathBuf::from).collect()
}

#[test]
fn moves_into_a_new_subfolder_and_undo_removes_it() {
    let temp = tempfile::tempdir().unwrap();
    let a = file(&temp.path().join("a.txt"), "A");
    let b = file(&temp.path().join("b.txt"), "B");
    let plan = plan(&[a.clone(), b.clone()], "sub/[N]");
    assert!(plan.is_valid(), "{plan:?}");
    assert_eq!(plan.items[0].to, temp.path().join("sub").join("a.txt"));
    assert_eq!(
        plan.items[0].new_name(),
        Path::new("sub").join("a.txt").display().to_string()
    );
    let mut log = RenameLog::default();
    log.apply(&plan).unwrap();
    assert_eq!(
        log.last_record().unwrap().created_dirs,
        [temp.path().join("sub")]
    );
    assert_eq!(tree(temp.path()), set(&["sub", "sub/a.txt", "sub/b.txt"]));
    assert_eq!(
        fs::read_to_string(temp.path().join("sub/a.txt")).unwrap(),
        "A"
    );
    let report = log.undo_last().unwrap();
    assert_eq!(report.kept_dirs, Vec::<PathBuf>::new());
    assert_eq!(report.message(), "Last rename undone");
    assert_eq!(tree(temp.path()), set(&["a.txt", "b.txt"]));
    assert_eq!(fs::read_to_string(&b).unwrap(), "B");
}

#[test]
fn nested_new_folders_are_created_and_removed() {
    let temp = tempfile::tempdir().unwrap();
    let a = file(&temp.path().join("a.txt"), "A");
    let plan = plan(&[a], "x/y/z/[N]");
    let mut log = RenameLog::default();
    log.apply(&plan).unwrap();
    assert_eq!(
        log.last_record().unwrap().created_dirs,
        [
            temp.path().join("x"),
            temp.path().join("x/y"),
            temp.path().join("x/y/z")
        ]
    );
    assert_eq!(
        tree(temp.path()),
        set(&["x", "x/y", "x/y/z", "x/y/z/a.txt"])
    );
    log.undo_last().unwrap();
    assert_eq!(tree(temp.path()), set(&["a.txt"]));
}

#[test]
fn existing_folders_are_reused_and_kept() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir_all(temp.path().join("sub/inner")).unwrap();
    file(&temp.path().join("sub/other"), "");
    let a = file(&temp.path().join("a.txt"), "A");
    let plan = plan(&[a], "sub/inner/new/[N]");
    let mut log = RenameLog::default();
    log.apply(&plan).unwrap();
    assert_eq!(
        log.last_record().unwrap().created_dirs,
        [temp.path().join("sub/inner/new")]
    );
    log.undo_last().unwrap();
    assert_eq!(
        tree(temp.path()),
        set(&["a.txt", "sub", "sub/inner", "sub/other"])
    );
}

#[test]
fn directories_can_be_renamed_into_new_subfolders() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("photos");
    fs::create_dir(&dir).unwrap();
    file(&dir.join("p.jpg"), "");
    let plan = plan(&[dir], "2024/[N]");
    assert!(plan.is_valid(), "{plan:?}");
    let mut log = RenameLog::default();
    log.apply(&plan).unwrap();
    assert_eq!(
        tree(temp.path()),
        set(&["2024", "2024/photos", "2024/photos/p.jpg"])
    );
    log.undo_last().unwrap();
    assert_eq!(tree(temp.path()), set(&["photos", "photos/p.jpg"]));
}

#[test]
fn unsafe_relative_names_are_refused() {
    let temp = tempfile::tempdir().unwrap();
    let a = file(&temp.path().join("a"), "");
    for (mask, expected) in [
        ("/tmp/[N]", "absolute path"),
        ("../[N]", "“.” and “..”"),
        ("sub/../../[N]", "“.” and “..”"),
        ("./[N]", "“.” and “..”"),
        ("sub/./[N]", "“.” and “..”"),
        ("..", "reserved"),
        ("sub//[N]", "empty folder name"),
        ("sub/", "empty folder name"),
        ("", "empty"),
    ] {
        let plan = plan(std::slice::from_ref(&a), mask);
        assert!(error(&plan, 0).contains(expected), "{mask}: {plan:?}");
        assert_eq!(plan.items[0].to, a, "{mask}");
        assert!(matches!(plan.execute(), Err(RenameError::Invalid(_))));
    }
    assert_eq!(tree(temp.path()), set(&["a"]));
}

#[test]
fn a_file_on_the_way_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    let a = file(&temp.path().join("a"), "");
    file(&temp.path().join("f"), "");
    let plan = plan(&[a], "f/[N]");
    assert_eq!(error(&plan, 0), "“f” exists and is not a folder");
}

#[cfg(unix)]
#[test]
fn symlinked_folders_on_the_way_are_refused() {
    let root = tempfile::tempdir().unwrap();
    let base = root.path().join("base");
    let outside = root.path().join("outside");
    fs::create_dir_all(base.join("real")).unwrap();
    fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, base.join("link")).unwrap();
    std::os::unix::fs::symlink(&outside, base.join("real/deeper")).unwrap();
    let a = file(&base.join("a"), "A");
    for mask in ["link/[N]", "link/new/[N]", "real/deeper/[N]"] {
        let plan = plan(std::slice::from_ref(&a), mask);
        assert!(
            error(&plan, 0).contains("symbolic link"),
            "{mask}: {plan:?}"
        );
        assert!(plan.execute().is_err());
    }
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    assert!(a.exists());
}

#[cfg(unix)]
#[test]
fn a_hand_built_plan_cannot_leave_the_folder() {
    use crate::rename::RenameItem;
    let root = tempfile::tempdir().unwrap();
    let base = root.path().join("base");
    fs::create_dir(&base).unwrap();
    let a = file(&base.join("a"), "A");
    std::os::unix::fs::symlink(root.path(), base.join("up")).unwrap();
    for to in [
        root.path().join("escaped"),
        base.join("../escaped"),
        base.join("up/escaped"),
    ] {
        let plan = RenamePlan {
            items: vec![RenameItem {
                from: a.clone(),
                to,
                error: None,
                skipped: None,
            }],
        };
        assert!(matches!(plan.execute(), Err(RenameError::Invalid(_))));
    }
    assert!(a.exists());
    assert_eq!(tree(root.path()), set(&["base", "base/a", "base/up"]));
}

#[test]
fn windows_name_rules_apply_to_every_component() {
    let temp = tempfile::tempdir().unwrap();
    let a = file(&temp.path().join("a"), "");
    let ok = plan_with(std::slice::from_ref(&a), "sub\\deeper/[N]", &windows_info);
    assert!(ok.is_valid(), "{ok:?}");
    assert_eq!(
        ok.items[0].to,
        temp.path().join("sub").join("deeper").join("a")
    );
    for (mask, expected) in [
        ("x/a:b/[N]", "“:” is not allowed"),
        ("con/[N]", "“CON” is a reserved name"),
        ("dot./[N]", "cannot end with a dot"),
        ("C:/[N]", "absolute path"),
        ("\\[N]", "absolute path"),
        ("x\\..\\[N]", "“.” and “..”"),
    ] {
        let plan = plan_with(std::slice::from_ref(&a), mask, &windows_info);
        assert!(error(&plan, 0).contains(expected), "{mask}: {plan:?}");
    }
    let colon = plan_with(std::slice::from_ref(&a), "x/a:b/[N]", &windows_info);
    assert_eq!(
        error(&colon, 0),
        "“a:b” is not a valid name on Windows shares (SMB): “:” is not allowed"
    );
    // A backslash is an ordinary character on POSIX file systems.
    let posix = plan(std::slice::from_ref(&a), "x\\y");
    assert_eq!(posix.items[0].to, temp.path().join("x\\y"));
}

#[test]
fn duplicate_targets_are_refused_also_case_insensitively() {
    let temp = tempfile::tempdir().unwrap();
    let a = file(&temp.path().join("a"), "");
    let b = file(&temp.path().join("b"), "");
    let same = plan(&[a.clone(), b.clone()], "same/x");
    assert_eq!(error(&same, 0), "Several items would get the same new name");
    assert_eq!(error(&same, 1), "Several items would get the same new name");
    let upper = file(&temp.path().join("X.txt"), "");
    let lower = file(&temp.path().join("x.TXT"), "");
    if upper.metadata().unwrap().len() == 0 && fs::read_dir(temp.path()).unwrap().count() < 4 {
        // A case-insensitive file system (the default on Windows) cannot hold
        // both files, so there is nothing that differs only by case to test.
        return;
    }
    let paths = [upper, lower];
    assert!(plan(&paths, "Sub/[L][N]").is_valid());
    let folded = plan_with(&paths, "Sub/[L][N]", &windows_info);
    assert_eq!(
        error(&folded, 0),
        "Several items would get the same new name"
    );
    // Different spellings of a new folder are one folder there.
    let folders = plan_with(
        &[a, b],
        "[=if index == 0 { \"Sub\" } else { \"SUB\" }]/[N]",
        &windows_info,
    );
    assert!(folders.is_valid(), "{folders:?}");
}

#[test]
fn existing_targets_in_subfolders_are_refused() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir(temp.path().join("sub")).unwrap();
    file(&temp.path().join("sub/a"), "");
    let a = file(&temp.path().join("a"), "");
    let plan = plan(&[a], "sub/[N]");
    assert_eq!(
        error(&plan, 0),
        "A file or folder with the new name already exists"
    );
}

#[test]
fn a_folder_cannot_move_into_itself() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("d");
    fs::create_dir(&dir).unwrap();
    for mask in ["[N]/inner", "[N]/[N]", "[N]/a/b"] {
        let plan = plan(std::slice::from_ref(&dir), mask);
        assert_eq!(
            error(&plan, 0),
            "A folder cannot be moved into itself",
            "{mask}"
        );
    }
    let folded = plan_with(std::slice::from_ref(&dir), "D/inner", &windows_info);
    assert_eq!(error(&folded, 0), "A folder cannot be moved into itself");
}

/// Renaming a folder and moving items into it (by its old or new name) in one
/// batch is refused with a clear reason; moving several items into one new folder
/// (also folders) works, in plan order.
#[test]
fn folder_renames_and_moves_into_them_do_not_mix() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("a");
    fs::create_dir(&dir).unwrap();
    let inner = file(&dir.join("inner"), "");
    let x = file(&temp.path().join("x"), "X");
    let script = |names: &[&str]| {
        let arms = names
            .iter()
            .enumerate()
            .map(|(index, name)| format!("if index == {index} {{ \"{name}\" }}"))
            .collect::<Vec<_>>()
            .join(" else ");
        format!("[={arms} else {{ \"\" }}]")
    };
    // Into the old name of a folder that is renamed.
    let old = plan(&[dir.clone(), x.clone()], &script(&["b", "a/x"]));
    assert_eq!(error(&old, 0), "");
    assert!(
        error(&old, 1).contains("“a” is renamed by another item"),
        "{old:?}"
    );
    // Into the new name of a folder that is renamed.
    let new = plan(&[dir.clone(), x.clone()], &script(&["b", "b/x"]));
    assert!(
        error(&new, 0).contains("“b” is the new name of one item"),
        "{new:?}"
    );
    assert!(
        error(&new, 1).contains("“b” is the new name of one item"),
        "{new:?}"
    );
    // An item inside a renamed folder.
    let nested = plan(&[dir.clone(), inner], &script(&["b", "inner2"]));
    assert!(
        error(&nested, 1).contains("inside the folder “a”"),
        "{nested:?}"
    );
    assert!(!old.is_valid() && !new.is_valid() && !nested.is_valid());
    // A folder and a file into one new folder, and a swap of names, together.
    let y = file(&temp.path().join("y"), "Y");
    let together = plan(
        &[dir.clone(), x.clone(), y.clone()],
        &script(&["n/a", "y", "x"]),
    );
    assert!(together.is_valid(), "{together:?}");
    let mut log = RenameLog::default();
    log.apply(&together).unwrap();
    assert_eq!(tree(temp.path()), set(&["n", "n/a", "n/a/inner", "x", "y"]));
    assert_eq!(fs::read_to_string(&x).unwrap(), "Y");
    log.undo_last().unwrap();
    assert_eq!(tree(temp.path()), set(&["a", "a/inner", "x", "y"]));
    assert_eq!(fs::read_to_string(&x).unwrap(), "X");
}

#[test]
fn policy_denials_are_item_errors() {
    let temp = tempfile::tempdir().unwrap();
    let a = file(&temp.path().join("a"), "");
    let read_only = |_: &Location| FsInfo {
        label: "Local file system (ext4)".into(),
        read_only: Some(ReadOnlyReason::Mount),
        ..FsInfo::basic(VfsCaps::all())
    };
    let plan = plan_with(std::slice::from_ref(&a), "b", &read_only);
    assert_eq!(
        error(&plan, 0),
        "This folder is on a read-only mount (ext4)"
    );
    // Unchanged names are not checked.
    assert!(plan_with(std::slice::from_ref(&a), "[N]", &read_only).is_valid());
    let no_folders = |_: &Location| FsInfo::basic(VfsCaps::all() - VfsCaps::CREATE_DIR);
    assert!(plan_with(std::slice::from_ref(&a), "b", &no_folders).is_valid());
    let plan = plan_with(std::slice::from_ref(&a), "new/b", &no_folders);
    assert_eq!(
        error(&plan, 0),
        "These locations do not support creating folders"
    );
    let no_rename = |_: &Location| FsInfo::basic(VfsCaps::all() - VfsCaps::RENAME);
    let plan = plan_with(std::slice::from_ref(&a), "b", &no_rename);
    assert_eq!(error(&plan, 0), "These locations do not support renaming");
}

#[test]
fn items_outside_local_folders_get_the_policy_reason() {
    let mut remote = entry(Path::new("/nonexistent-lcmd/file"));
    remote.location = Location::Remote {
        uri: "nosuchscheme://host/dir/file".into(),
    };
    let plan = RenamePlan::build(&[remote], spec("x"));
    assert_eq!(
        error(&plan, 0),
        "“nosuchscheme:” locations are not supported"
    );
    assert!(plan.execute().is_err());
}

#[test]
fn failure_midway_rolls_back_and_removes_created_folders() {
    let temp = tempfile::tempdir().unwrap();
    let paths = ["a", "b", "c"].map(|name| file(&temp.path().join(name), name));
    let plan = plan(&paths, "new/deeper/[N]");
    assert!(plan.is_valid());
    let mut calls = 0;
    // The first item is in the new folders when the second one fails.
    let error = plan
        .execute_with(&mut |from, to| {
            calls += 1;
            if calls == 2 {
                Err(std::io::Error::other("injected commit failure"))
            } else {
                fs::rename(from, to)
            }
        })
        .unwrap_err();
    assert!(matches!(error, RenameError::Io { .. }), "{error}");
    assert_eq!(tree(temp.path()), set(&["a", "b", "c"]));
    for path in &paths {
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            path.file_name().unwrap().to_str().unwrap()
        );
    }
}

#[test]
fn rollback_keeps_a_created_folder_that_is_not_empty() {
    let temp = tempfile::tempdir().unwrap();
    let paths = ["a", "b"].map(|name| file(&temp.path().join(name), name));
    let plan = plan(&paths, "new/[N]");
    let new = temp.path().join("new");
    let mut calls = 0;
    let error = plan
        .execute_with(&mut |from, to| {
            calls += 1;
            if calls == 2 {
                // Someone writes into the new folder, then the commit fails.
                fs::write(new.join("intruder"), "").unwrap();
                Err(std::io::Error::other("injected commit failure"))
            } else {
                fs::rename(from, to)
            }
        })
        .unwrap_err();
    let RenameError::Rollback {
        failures,
        kept_dirs,
        ..
    } = &error
    else {
        panic!("expected a rollback error: {error}");
    };
    assert_eq!(failures.len(), 0);
    assert_eq!(kept_dirs, std::slice::from_ref(&new));
    assert!(error.to_string().contains("created folders kept"));
    assert_eq!(tree(temp.path()), set(&["a", "b", "new", "new/intruder"]));
}

#[test]
fn undo_keeps_created_folders_that_got_new_content() {
    let temp = tempfile::tempdir().unwrap();
    let a = file(&temp.path().join("a"), "A");
    let b = file(&temp.path().join("b"), "B");
    let plan = plan(
        &[a.clone(), b],
        "[=if index == 0 { \"one/x\" } else { \"two/y/z\" }]",
    );
    let mut log = RenameLog::default();
    log.apply(&plan).unwrap();
    file(&temp.path().join("one/added"), "");
    let report = log.undo_last().unwrap();
    assert_eq!(report.kept_dirs, [temp.path().join("one")]);
    assert!(
        report
            .message()
            .contains("was kept because it is not empty")
    );
    assert!(!log.can_undo());
    assert_eq!(tree(temp.path()), set(&["a", "b", "one", "one/added"]));
    assert_eq!(fs::read_to_string(a).unwrap(), "A");
}

#[cfg(unix)]
#[test]
fn a_folder_replaced_by_a_link_after_planning_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let base = root.path().join("base");
    let outside = root.path().join("outside");
    fs::create_dir_all(base.join("sub")).unwrap();
    fs::create_dir(&outside).unwrap();
    let a = file(&base.join("a"), "A");
    // The folder existed when the plan was built ...
    let existing = plan(std::slice::from_ref(&a), "sub/[N]");
    assert!(existing.is_valid());
    // ... and was missing for this one.
    let missing = plan(std::slice::from_ref(&a), "fresh/[N]");
    assert!(missing.is_valid());
    fs::remove_dir(base.join("sub")).unwrap();
    std::os::unix::fs::symlink(&outside, base.join("sub")).unwrap();
    std::os::unix::fs::symlink(&outside, base.join("fresh")).unwrap();
    for plan in [existing, missing] {
        let error = plan.execute().unwrap_err();
        assert!(error.to_string().contains("symbolic link"), "{error}");
    }
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    assert_eq!(fs::read_to_string(&a).unwrap(), "A");
}

#[cfg(unix)]
#[test]
fn a_folder_replaced_by_a_link_during_execution_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let base = root.path().join("base");
    let outside = root.path().join("outside");
    fs::create_dir_all(base.join("sub")).unwrap();
    fs::create_dir(&outside).unwrap();
    let paths = ["a", "b"].map(|name| file(&base.join(name), name));
    let plan = plan(&paths, "sub/[N]");
    let mut calls = 0;
    let error = plan
        .execute_with(&mut |from, to| {
            calls += 1;
            fs::rename(from, to)?;
            if calls == 1 {
                // Between two items, swap the folder for a link to elsewhere.
                fs::rename(base.join("sub"), base.join("moved")).unwrap();
                std::os::unix::fs::symlink(&outside, base.join("sub")).unwrap();
            }
            Ok(())
        })
        .unwrap_err();
    assert!(error.to_string().contains("symbolic link"), "{error}");
    // Taking the first one back does not go through the link either.
    let RenameError::Rollback { failures, .. } = error else {
        panic!("the first item cannot be taken back: {error}");
    };
    assert_eq!(failures.len(), 1);
    assert_eq!(calls, 1);
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    assert_eq!(tree(&base), set(&["b", "moved", "moved/a", "sub"]));
}

#[cfg(unix)]
#[test]
fn undo_refuses_a_created_folder_replaced_by_a_link() {
    let root = tempfile::tempdir().unwrap();
    let base = root.path().join("base");
    let outside = root.path().join("outside");
    fs::create_dir_all(&base).unwrap();
    fs::create_dir(&outside).unwrap();
    file(&outside.join("a"), "decoy");
    let a = file(&base.join("a"), "A");
    let mut log = RenameLog::default();
    log.apply(&plan(&[a], "sub/[N]")).unwrap();
    fs::rename(base.join("sub"), root.path().join("moved")).unwrap();
    std::os::unix::fs::symlink(&outside, base.join("sub")).unwrap();
    let error = log.undo_last().unwrap_err();
    assert!(error.to_string().contains("symbolic link"), "{error}");
    assert!(log.can_undo());
    assert_eq!(fs::read_to_string(outside.join("a")).unwrap(), "decoy");
    assert!(!base.join("a").exists());
}

fn normal_below(base: &Path, path: &Path) -> bool {
    path.strip_prefix(base).is_ok_and(|relative| {
        relative.components().count() > 0
            && relative
                .components()
                .all(|component| matches!(component, Component::Normal(_)))
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    /// Whatever the new name, a valid target is below the item's folder, never
    /// reached through the link, and executing and undoing touches nothing outside.
    #[test]
    fn random_relative_names_stay_inside_the_folder(
        name in "[/\\\\]?((\\.|\\.\\.|a|b|d|f|link|)[/\\\\]){0,3}(\\.|\\.\\.|a|b|d|f|link|)",
        windows in any::<bool>(),
    ) {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join("base");
        let outside = root.path().join("outside");
        fs::create_dir_all(base.join("d")).unwrap();
        fs::create_dir(&outside).unwrap();
        let source = file(&base.join("f"), "F");
        let linked = crate::test_util::symlink_dir(&outside, &base.join("link")).is_ok();
        let before = tree(root.path());
        let info = move |location: &Location| if windows {
            windows_info(location)
        } else {
            super::super::default_info(location)
        };
        let plan = plan_with(std::slice::from_ref(&source), &name, &info);
        let item = &plan.items[0];
        if item.error.is_none() {
            prop_assert!(normal_below(&base, &item.to), "{name:?} -> {:?}", item.to);
            prop_assert!(
                !linked || !item.to.starts_with(base.join("link")) || item.to == base.join("link")
            );
        }
        let mut log = RenameLog::default();
        if log.apply(&plan).is_ok() && item.from != item.to {
            prop_assert!(fs::symlink_metadata(&item.to).is_ok());
            log.undo_last().unwrap();
        }
        prop_assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
        prop_assert_eq!(tree(root.path()), before);
        prop_assert_eq!(fs::read_to_string(&source).unwrap(), "F");
    }
}

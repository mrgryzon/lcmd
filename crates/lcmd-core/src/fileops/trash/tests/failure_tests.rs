//! The trash on a full disk, without permission, with a write error and with a
//! process that ends in the middle: an item is where it was or whole in the
//! trash (and back), and never an empty file in its place. Only trash folders
//! below the test's own folder are touched.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};

use nix::libc::{EACCES, EIO, ENOSPC, EXDEV};

use super::*;
use crate::fileops::fault::{Action, Point, arm, hits};
use crate::fileops::trash::{SystemTrash, TrashBackend, TrashItem};

fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// Every name below `folder`, relative to it.
fn names(folder: &Path) -> Vec<String> {
    fn walk(root: &Path, folder: &Path, out: &mut Vec<String>) {
        for entry in fs::read_dir(folder).into_iter().flatten() {
            let path = entry.unwrap().path();
            out.push(path.strip_prefix(root).unwrap().display().to_string());
            if fs::symlink_metadata(&path).unwrap().is_dir() {
                walk(root, &path, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(folder, folder, &mut out);
    out.sort();
    out
}

/// A trash below `root`, which the mount table calls the one mount.
fn places(root: &Path) -> Places {
    Places {
        home: Some(root.join("Trash")),
        mounts: vec!["/".into()],
        no_trash: Vec::new(),
        user: current_user(),
    }
}

/// A folder with the file `from/a`, whose text is `data`.
fn item() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    fs::create_dir(root.join("from")).unwrap();
    let source = root.join("from/a");
    fs::write(&source, "data").unwrap();
    (folder, root, source)
}

const EMPTY_TRASH: [&str; 5] = ["Trash", "Trash/files", "Trash/info", "from", "from/a"];

#[test]
fn a_failure_on_the_way_to_the_trash_leaves_the_item_and_no_record() {
    for point in [Point::Write, Point::Rename] {
        for errno in [ENOSPC, EACCES, EIO] {
            let (_folder, root, source) = item();
            let fault = arm(&source, point, 1, Action::Fail(errno));
            let error = places(&root).put(&source).unwrap_err();
            assert_eq!(hits(&fault), 1);
            assert_eq!(error.raw_os_error(), Some(errno), "{point:?}");
            assert_eq!(names(&root), EMPTY_TRASH, "{point:?}, error {errno}");
            assert_eq!(fs::read_to_string(&source).unwrap(), "data");
        }
    }
}

#[test]
fn an_item_of_a_read_only_folder_stays_without_a_record() {
    let (_folder, root, source) = item();
    chmod(&root.join("from"), 0o500);
    let result = places(&root).put(&source);
    chmod(&root.join("from"), 0o700);
    assert!(result.is_err());
    assert_eq!(names(&root), EMPTY_TRASH);
}

#[test]
fn a_trash_that_cannot_be_written_takes_nothing() {
    let (_folder, root, source) = item();
    fs::create_dir_all(root.join("Trash/files")).unwrap();
    fs::create_dir_all(root.join("Trash/info")).unwrap();
    chmod(&root.join("Trash/info"), 0o500);
    let result = places(&root).put(&source);
    chmod(&root.join("Trash/info"), 0o700);
    assert!(result.is_err());
    assert_eq!(names(&root), EMPTY_TRASH);
}

const CHILD: &str = "LCMD_TRASH_CHILD";

/// Runs `plan` in a process of its own whose home trash is `<root>/data/Trash`.
fn child(root: &Path, plan: &str) -> std::process::ExitStatus {
    let test = format!(
        "{}::in_a_process_of_its_own",
        module_path!().split_once("::").unwrap().1
    );
    std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &test, "--nocapture"])
        .env(CHILD, format!("{plan}\n{}", root.display()))
        .env("XDG_DATA_HOME", root.join("data"))
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap()
}

/// The item of the system's trash that was at `path`.
fn listed(path: &Path) -> Option<TrashItem> {
    SystemTrash
        .list()
        .unwrap()
        .into_iter()
        .find(|item| item.original_path == path)
}

/// Moves `path` to the system's trash and returns what the trash lists.
fn trashed(path: &Path) -> TrashItem {
    Places::current().unwrap().put(path).unwrap();
    listed(path).unwrap()
}

/// A read-only folder with a file, and a file.
fn restoring(root: &Path) {
    let from = root.join("from");

    // A read-only folder goes back where it was, as it was.
    let folder = from.join("locked");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("inside"), "in").unwrap();
    chmod(&folder, 0o500);
    let item = trashed(&folder);
    SystemTrash.restore(&item, &folder).unwrap();
    assert_eq!(fs::read_to_string(folder.join("inside")).unwrap(), "in");
    assert_eq!(
        fs::metadata(&folder).unwrap().permissions().mode() & 0o777,
        0o500
    );
    assert_eq!(listed(&folder), None);
    chmod(&folder, 0o700);

    // A full disk, another file system, an error: the item stays in the
    // trash and nothing takes its place.
    let path = from.join("a");
    fs::write(&path, "data").unwrap();
    let item = trashed(&path);
    let data = SystemTrash.data_path(&item).unwrap();
    for errno in [ENOSPC, EXDEV, EIO] {
        let fault = arm(&data, Point::Rename, 1, Action::Fail(errno));
        assert!(SystemTrash.restore(&item, &path).is_err(), "{errno}");
        assert_eq!(hits(&fault), 1);
        assert!(fs::symlink_metadata(&path).is_err(), "{errno}");
        assert_eq!(listed(&path).as_ref(), Some(&item), "{errno}");
    }

    // A read-only place.
    chmod(&from, 0o500);
    let result = SystemTrash.restore(&item, &path);
    chmod(&from, 0o700);
    assert!(matches!(result, Err(crate::VfsError::PermissionDenied(_))));
    assert!(fs::symlink_metadata(&path).is_err());
    assert_eq!(listed(&path).as_ref(), Some(&item));

    // A taken name.
    fs::write(&path, "newer").unwrap();
    assert!(
        SystemTrash
            .restore(&item, &path)
            .unwrap_err()
            .is_already_exists()
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), "newer");
    fs::remove_file(&path).unwrap();

    // The record cannot be removed: the error names it, the item is back,
    // and the record that is left can be deleted.
    let fault = arm(Path::new(&item.id), Point::Unlink, 1, Action::Fail(EACCES));
    let error = SystemTrash.restore(&item, &path).unwrap_err();
    assert!(error.to_string().contains(".trashinfo"), "{error}");
    drop(fault);
    assert_eq!(fs::read_to_string(&path).unwrap(), "data");
    SystemTrash.purge(&item).unwrap();
    assert_eq!(listed(&path), None);
    assert_eq!(fs::read_to_string(&path).unwrap(), "data");
}

/// What a move to the trash that was killed leaves: the item where it was,
/// and a record that can be deleted or none.
fn after_a_kill(root: &Path, complete: bool) {
    let path = root.join("from/a");
    assert_eq!(fs::read_to_string(&path).unwrap(), "data");
    let ghost = listed(&path);
    assert_eq!(ghost.is_some(), complete);
    if let Some(ghost) = ghost {
        assert!(SystemTrash.restore(&ghost, &root.join("back")).is_err());
        SystemTrash.purge(&ghost).unwrap();
        assert_eq!(listed(&path), None);
    }
    // The next move takes another name or the freed one.
    let item = trashed(&path);
    SystemTrash.restore(&item, &path).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "data");
}

/// Does nothing unless started by [`child`].
#[test]
fn in_a_process_of_its_own() {
    let Ok(plan) = std::env::var(CHILD) else {
        return;
    };
    let (plan, root) = plan.split_once('\n').unwrap();
    let root = Path::new(root);
    match plan {
        "restore" => restoring(root),
        "after write" => after_a_kill(root, false),
        "after rename" => after_a_kill(root, true),
        _ => {
            let source = root.join("from/a");
            let point = if plan == "write" {
                Point::Write
            } else {
                Point::Rename
            };
            let _kill = arm(&source, point, 1, Action::Kill);
            let _ = Places::current().unwrap().put(&source);
        }
    }
}

#[test]
fn a_restore_that_fails_leaves_nothing_in_the_way() {
    let (_folder, root, source) = item();
    fs::remove_file(source).unwrap();
    let status = child(&root, "restore");
    assert!(status.success(), "{status}");
}

#[test]
fn a_move_to_the_trash_that_is_killed_leaves_the_item() {
    for point in ["write", "rename"] {
        let (_folder, root, source) = item();
        let status = child(&root, point);
        assert_eq!(status.signal(), Some(9), "{point}: {status}");
        assert_eq!(fs::read_to_string(&source).unwrap(), "data", "{point}");
        assert_eq!(
            names(&root.join("data/Trash")),
            ["files", "info", "info/a.trashinfo"],
            "{point}"
        );
        let status = child(&root, &format!("after {point}"));
        assert!(status.success(), "{point}: {status}");
    }
}

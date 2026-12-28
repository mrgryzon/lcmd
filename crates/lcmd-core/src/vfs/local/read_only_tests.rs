//! The shared walk on its own: finding the user's read-only folders, removing a tree
//! with and without making them writable, and moving a read-only folder. Every tree
//! is a temporary directory. The trash purge tests (`trash/purge_tests.rs`) cover
//! the walk as the purge uses it.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use super::{current_user, find_read_only_folder, make_movable, remove_tree};
use crate::{CancelToken, VfsError};

/// A temporary folder, made writable again before it is cleaned up.
struct Tree {
    dir: tempfile::TempDir,
}

impl Tree {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        make_writable(self.dir.path());
    }
}

fn make_writable(path: &Path) {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return;
    };
    if metadata.is_dir() {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
        for entry in fs::read_dir(path).into_iter().flatten().flatten() {
            make_writable(&entry.path());
        }
    }
}

fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// `root/a/b/c.txt` with `root/a/b` given `mode`.
fn tree_with(tree: &Tree, mode: u32) -> PathBuf {
    let root = tree.path("root");
    fs::create_dir_all(root.join("a/b")).unwrap();
    fs::write(root.join("a/file.txt"), "x").unwrap();
    fs::write(root.join("a/b/c.txt"), "c").unwrap();
    chmod(&root.join("a/b"), mode);
    root
}

#[test]
fn read_only_folders_are_found_whatever_rights_they_lack() {
    for folder_mode in [0o555, 0o500, 0o000, 0o300, 0o600] {
        let tree = Tree::new();
        let root = tree_with(&tree, folder_mode);
        assert_eq!(
            find_read_only_folder(&root, current_user(), &CancelToken::default()).unwrap(),
            Some(root.join("a/b")),
            "{folder_mode:o}"
        );
        // Looking changes nothing.
        assert_eq!(mode(&root.join("a/b")), folder_mode);
    }
}

#[test]
fn the_item_itself_counts_and_writable_trees_files_and_missing_items_have_none() {
    let tree = Tree::new();
    let root = tree_with(&tree, 0o755);
    assert_eq!(
        find_read_only_folder(&root, current_user(), &CancelToken::default()).unwrap(),
        None
    );
    chmod(&root, 0o555);
    assert_eq!(
        find_read_only_folder(&root, current_user(), &CancelToken::default()).unwrap(),
        Some(root.clone())
    );
    let file = tree.path("file.txt");
    fs::write(&file, "x").unwrap();
    chmod(&file, 0o444);
    assert_eq!(
        find_read_only_folder(&file, current_user(), &CancelToken::default()).unwrap(),
        None
    );
    assert_eq!(
        find_read_only_folder(
            &tree.path("missing"),
            current_user(),
            &CancelToken::default()
        )
        .unwrap(),
        None
    );
}

#[test]
fn a_link_to_a_read_only_folder_outside_is_neither_found_nor_changed() {
    let tree = Tree::new();
    let outside = tree.path("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("precious.txt"), "precious").unwrap();
    chmod(&outside, 0o555);
    let root = tree.path("root");
    fs::create_dir(&root).unwrap();
    symlink(&outside, root.join("link")).unwrap();

    assert_eq!(
        find_read_only_folder(&root, current_user(), &CancelToken::default()).unwrap(),
        None
    );
    remove_tree(&root, current_user(), true, &CancelToken::default()).unwrap();

    assert!(!exists(&root));
    assert_eq!(mode(&outside), 0o555);
    assert_eq!(
        fs::read_to_string(outside.join("precious.txt")).unwrap(),
        "precious"
    );
}

#[test]
fn without_making_writable_read_only_folders_are_reported_and_kept() {
    let tree = Tree::new();
    let root = tree_with(&tree, 0o555);
    let error = remove_tree(&root, current_user(), false, &CancelToken::default()).unwrap_err();
    assert!(error.to_string().contains("root/a/b"), "{error}");
    assert_eq!(mode(&root.join("a/b")), 0o555, "not made writable");
    assert!(exists(&root.join("a/b/c.txt")));
    // What could go is gone.
    assert!(!exists(&root.join("a/file.txt")));
}

#[test]
fn making_writable_removes_every_kind_of_read_only_folder() {
    let tree = Tree::new();
    let root = tree.path("root");
    for (name, folder_mode) in [("ro", 0o555), ("private", 0o500), ("locked", 0o000)] {
        fs::create_dir_all(root.join(name).join("inner")).unwrap();
        fs::write(root.join(name).join("inner/f.txt"), "f").unwrap();
        chmod(&root.join(name).join("inner"), 0o555);
        chmod(&root.join(name), folder_mode);
    }
    chmod(&root, 0o555);
    remove_tree(&root, current_user(), true, &CancelToken::default()).unwrap();
    assert!(!exists(&root));
}

#[test]
fn folders_of_another_user_are_not_found_not_changed_and_reported() {
    let tree = Tree::new();
    let root = tree_with(&tree, 0o555);
    let other = current_user().wrapping_add(1);
    // Another user's read-only folder is nothing to ask about: it is never changed.
    assert_eq!(
        find_read_only_folder(&root, other, &CancelToken::default()).unwrap(),
        None
    );
    let error = remove_tree(&root, other, true, &CancelToken::default()).unwrap_err();
    let message = error.to_string();
    assert!(message.contains("root/a/b"), "{message}");
    assert!(message.contains("another user"), "{message}");
    assert_eq!(mode(&root.join("a/b")), 0o555);
    assert!(exists(&root.join("a/b/c.txt")));
}

#[test]
fn a_read_only_folder_moves_to_another_folder_while_made_movable_and_keeps_its_mode() {
    let tree = Tree::new();
    let folder = tree.path("folder");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("f.txt"), "f").unwrap();
    chmod(&folder, 0o555);
    let parent = tree.path("other");
    fs::create_dir(&parent).unwrap();
    let moved = parent.join("folder");

    // Linux refuses: the folder's `..` would change.
    assert!(fs::rename(&folder, &moved).is_err());
    {
        let _movable = make_movable(&folder, current_user()).expect("a read-only folder");
        fs::rename(&folder, &moved).unwrap();
    }
    assert_eq!(mode(&moved), 0o555, "the mode comes back after the move");
    assert_eq!(fs::read_to_string(moved.join("f.txt")).unwrap(), "f");

    // A failed move gives the mode back too.
    {
        let _movable = make_movable(&moved, current_user()).unwrap();
        assert!(fs::rename(&moved, tree.path("missing/folder")).is_err());
    }
    assert_eq!(mode(&moved), 0o555);
}

#[test]
fn only_the_users_read_only_folders_are_made_movable() {
    let tree = Tree::new();
    let writable = tree.path("writable");
    fs::create_dir(&writable).unwrap();
    assert!(make_movable(&writable, current_user()).is_none());
    let file = tree.path("file.txt");
    fs::write(&file, "x").unwrap();
    chmod(&file, 0o444);
    assert!(make_movable(&file, current_user()).is_none());
    assert_eq!(mode(&file), 0o444);
    let target = tree.path("target");
    fs::create_dir(&target).unwrap();
    chmod(&target, 0o555);
    let link = tree.path("link");
    symlink(&target, &link).unwrap();
    assert!(
        make_movable(&link, current_user()).is_none(),
        "links are not followed"
    );
    assert_eq!(mode(&target), 0o555);
    assert!(make_movable(&target, current_user().wrapping_add(1)).is_none());
    assert_eq!(mode(&target), 0o555);
}

#[test]
fn a_cancelled_walk_removes_and_finds_nothing() {
    let tree = Tree::new();
    let root = tree.path("root");
    fs::create_dir_all(root.join("a/b")).unwrap();
    fs::write(root.join("a/b/f"), "f").unwrap();
    let cancel = CancelToken::default();
    cancel.cancel();
    assert!(matches!(
        find_read_only_folder(&root, current_user(), &cancel),
        Err(VfsError::Cancelled)
    ));
    assert!(matches!(
        remove_tree(&root, current_user(), true, &cancel),
        Err(VfsError::Cancelled)
    ));
    assert!(root.join("a/b/f").exists());
}

#[test]
fn a_walk_reports_the_entries_it_removed() {
    let tree = Tree::new();
    let root = tree.path("root");
    fs::create_dir_all(root.join("a")).unwrap();
    fs::write(root.join("a/f"), "f").unwrap();
    fs::write(root.join("g"), "g").unwrap();
    let cancel = CancelToken::default();
    remove_tree(&root, current_user(), false, &cancel).unwrap();
    // Two files, the folder and the root.
    assert_eq!(cancel.progress(), 4);
}

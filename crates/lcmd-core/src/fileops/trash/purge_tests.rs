//! Purging items of a freedesktop.org trash directory: read-only folders inside a
//! trashed folder, symbolic links out of the trash, entries that cannot be removed.
//! Every trash here is a temporary directory; never the user's.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use super::purge::purge_as;
use super::{SystemTrash, TrashBackend, TrashItem};
use crate::vfs::local::read_only::MAX_DEPTH;

/// A trash directory (`files/`, `info/`) in a temporary folder, cleaned up even
/// when a test leaves read-only folders behind.
struct Trash {
    dir: tempfile::TempDir,
}

impl Trash {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("Trash/files")).unwrap();
        fs::create_dir_all(dir.path().join("Trash/info")).unwrap();
        Self { dir }
    }

    fn files(&self) -> PathBuf {
        self.dir.path().join("Trash/files")
    }

    fn info(&self, name: &str) -> PathBuf {
        self.dir
            .path()
            .join("Trash/info")
            .join(format!("{name}.trashinfo"))
    }

    /// Records `files/<name>` (created by the caller) as trashed.
    fn record(&self, name: &str) -> TrashItem {
        let info = self.info(name);
        fs::write(
            &info,
            format!("[Trash Info]\nPath=/home/user/{name}\nDeletionDate=2024-05-01T12:34:56\n"),
        )
        .unwrap();
        // A read-only record must not stop the purge either.
        fs::set_permissions(&info, fs::Permissions::from_mode(0o444)).unwrap();
        TrashItem {
            id: info.to_string_lossy().into_owned(),
            name: name.into(),
            original_path: PathBuf::from(format!("/home/user/{name}")),
            deleted: None,
            size: None,
            is_dir: self.files().join(name).is_dir(),
            link: None,
        }
    }

    fn outside(&self) -> PathBuf {
        let outside = self.dir.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        outside
    }
}

impl Drop for Trash {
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

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
}

fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn euid() -> u32 {
    nix::unistd::geteuid().as_raw()
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// A folder like a Go module cache or an extracted read-only archive: a 0555
/// folder with files, a 0500 folder, a read-only file, a 0000 folder, a deep tree
/// and a link to a read-only folder outside the trash.
fn read_only_tree(trash: &Trash, name: &str) -> PathBuf {
    let outside = trash.outside().join(format!("{name}-target"));
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("precious.txt"), "precious").unwrap();
    chmod(&outside, 0o555);

    let root = trash.files().join(name);
    fs::create_dir_all(root.join("ro/inner")).unwrap();
    fs::write(root.join("ro/a.txt"), "a").unwrap();
    fs::write(root.join("ro/inner/b.txt"), "b").unwrap();
    fs::create_dir_all(root.join("private")).unwrap();
    fs::write(root.join("private/c.txt"), "c").unwrap();
    fs::write(root.join("readonly.txt"), "r").unwrap();
    chmod(&root.join("readonly.txt"), 0o444);
    fs::create_dir_all(root.join("locked")).unwrap();
    fs::write(root.join("locked/d.txt"), "d").unwrap();
    let mut deep = root.join("deep");
    for level in 0..40 {
        deep.push(format!("level{level}"));
    }
    fs::create_dir_all(&deep).unwrap();
    fs::write(deep.join("bottom.txt"), "bottom").unwrap();
    symlink(&outside, root.join("ro/link-out")).unwrap();
    symlink(outside.join("precious.txt"), root.join("file-link-out")).unwrap();
    // Read-only from the bottom up, as `chmod -R a-w` leaves them.
    let mut level = deep.clone();
    while level != root.join("deep") {
        chmod(&level, 0o555);
        level.pop();
    }
    chmod(&root.join("ro/inner"), 0o555);
    chmod(&root.join("ro"), 0o555);
    chmod(&root.join("private"), 0o500);
    chmod(&root.join("locked"), 0o000);
    chmod(&root, 0o555);
    outside
}

fn assert_target_untouched(outside: &Path) {
    assert_eq!(mode(outside), 0o555, "the link target's mode is unchanged");
    assert_eq!(
        fs::read_to_string(outside.join("precious.txt")).unwrap(),
        "precious"
    );
}

#[test]
fn read_only_folders_inside_a_trashed_folder_are_purged() {
    let trash = Trash::new();
    let outside = read_only_tree(&trash, "gomodcache");
    let item = trash.record("gomodcache");

    SystemTrash.purge(&item).unwrap();

    assert!(!exists(&trash.files().join("gomodcache")));
    assert!(!exists(&trash.info("gomodcache")));
    assert_target_untouched(&outside);
}

#[test]
fn a_read_only_file_and_a_link_out_of_the_trash_are_purged_as_themselves() {
    let trash = Trash::new();
    let outside = trash.outside().join("dir");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("precious.txt"), "precious").unwrap();
    chmod(&outside, 0o555);
    fs::write(trash.files().join("file.txt"), "x").unwrap();
    chmod(&trash.files().join("file.txt"), 0o444);
    symlink(&outside, trash.files().join("link")).unwrap();
    let file = trash.record("file.txt");
    let link = trash.record("link");

    SystemTrash.purge(&file).unwrap();
    SystemTrash.purge(&link).unwrap();

    assert!(!exists(&trash.files().join("file.txt")));
    assert!(!exists(&trash.files().join("link")));
    assert!(!exists(&trash.info("file.txt")));
    assert!(!exists(&trash.info("link")));
    assert_target_untouched(&outside);
}

#[test]
fn a_record_without_data_is_purged() {
    let trash = Trash::new();
    let item = trash.record("gone");
    SystemTrash.purge(&item).unwrap();
    assert!(!exists(&trash.info("gone")));
}

#[test]
fn a_folder_of_another_user_is_reported_the_rest_removed_and_the_record_kept() {
    let trash = Trash::new();
    let root = trash.files().join("theirs");
    fs::create_dir_all(root.join("ro")).unwrap();
    fs::write(root.join("ro/kept.txt"), "kept").unwrap();
    fs::write(root.join("removable.txt"), "x").unwrap();
    fs::create_dir_all(root.join("open/sub")).unwrap();
    fs::write(root.join("open/sub/y.txt"), "y").unwrap();
    chmod(&root.join("ro"), 0o555);
    let item = trash.record("theirs");
    let info = PathBuf::from(&item.id);

    // As if everything belonged to someone else: nothing may be made writable.
    let error = purge_as(&info, &root, euid().wrapping_add(1)).unwrap_err();

    let message = error.to_string();
    assert!(message.contains("theirs/ro"), "{message}");
    assert!(message.contains("another user"), "{message}");
    assert_eq!(mode(&root.join("ro")), 0o555, "not made writable");
    assert_eq!(
        fs::read_to_string(root.join("ro/kept.txt")).unwrap(),
        "kept"
    );
    // What could be removed is gone; the record stays so the item can be retried.
    assert!(!exists(&root.join("removable.txt")));
    assert!(!exists(&root.join("open")));
    assert!(exists(&info));

    // Retried as the owner, it goes.
    purge_as(&info, &root, euid()).unwrap();
    assert!(!exists(&root));
    assert!(!exists(&info));
}

#[test]
fn a_tree_too_deep_is_reported_and_its_record_kept() {
    let trash = Trash::new();
    let root = trash.files().join("abyss");
    let mut deep = root.clone();
    for _ in 0..=MAX_DEPTH {
        deep.push("d");
    }
    fs::create_dir_all(&deep).unwrap();
    let item = trash.record("abyss");
    let error = SystemTrash.purge(&item).unwrap_err();
    assert!(error.to_string().contains("nested too deeply"), "{error}");
    assert!(exists(&trash.info("abyss")));
    // Removing the bottom by hand makes it purgeable.
    fs::remove_dir(&deep).unwrap();
    SystemTrash.purge(&item).unwrap();
    assert!(!exists(&root));
}

#[test]
fn a_trash_whose_files_folder_is_read_only_reports_the_item_and_keeps_its_record() {
    let trash = Trash::new();
    fs::write(trash.files().join("note.txt"), "x").unwrap();
    let item = trash.record("note.txt");
    // The trash's own folders are never made writable.
    chmod(&trash.files(), 0o555);
    let error = SystemTrash.purge(&item).unwrap_err();
    assert!(error.to_string().contains("note.txt"), "{error}");
    assert!(exists(&trash.info("note.txt")));
    assert_eq!(mode(&trash.files()), 0o555);
    chmod(&trash.files(), 0o755);
    SystemTrash.purge(&item).unwrap();
    assert!(!exists(&trash.files().join("note.txt")));
}

#[test]
fn a_read_only_trashed_folder_is_restored_to_another_folder_with_its_mode() {
    let trash = Trash::new();
    let root = trash.files().join("ro-folder");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("f.txt"), "f").unwrap();
    chmod(&root, 0o555);
    let item = trash.record("ro-folder");
    let destination = trash.outside().join("ro-folder");

    SystemTrash.restore(&item, &destination).unwrap();

    assert_eq!(mode(&destination), 0o555);
    assert_eq!(fs::read_to_string(destination.join("f.txt")).unwrap(), "f");
    assert!(!exists(&root));
    assert!(!exists(&trash.info("ro-folder")));
}

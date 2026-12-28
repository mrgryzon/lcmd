//! Settings and session on a full disk, without permission, with a read or
//! write error and with a process that ends in the middle: every file holds
//! its old content or the new one, and what could not be done is said.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};

use nix::libc::{EACCES, EIO, ENOSPC};

use super::{ConfigFile, ConfigStore};
use crate::fileops::fault::{Action, Point, arm, hits};
use crate::model::session::{SessionStore, WindowSession};
use crate::network::NetworkLocation;

const POINTS: [Point; 4] = [Point::Create, Point::Write, Point::Sync, Point::Rename];

/// The content of every file in `folder`.
fn files(folder: &Path) -> BTreeMap<String, Vec<u8>> {
    fs::read_dir(folder)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (
                entry.file_name().into_string().unwrap(),
                fs::read(entry.path()).unwrap(),
            )
        })
        .collect()
}

fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// A configuration with something in every file.
fn stored(folder: &Path) {
    let mut store = ConfigStore::open_at(folder).unwrap();
    let mut location = NetworkLocation::new("Work", "sftp://files.test/").unwrap();
    location.secret = Some("v1:old".to_owned());
    store.config_mut().network.locations = vec![location];
    store.save().unwrap();
}

/// Changes a setting of every file.
fn change(store: &mut ConfigStore) {
    store.set("appearance.theme", "dark").unwrap();
    store.set("terminal.shell", "/bin/fish").unwrap();
    store.set("network.connect_timeout_seconds", 7).unwrap();
    store.set("terminal.height", 321).unwrap();
    store.config_mut().network.locations[0].secret = Some("v1:new".to_owned());
}

/// The files after [`change`] was saved without trouble.
fn changed() -> BTreeMap<String, Vec<u8>> {
    let folder = tempfile::tempdir().unwrap();
    stored(folder.path());
    // The id of the location is its own in every folder.
    let mut store = ConfigStore::open_at(folder.path()).unwrap();
    change(&mut store);
    store.save().unwrap();
    files(folder.path())
}

#[test]
fn a_file_that_cannot_be_saved_keeps_its_content_and_the_others_are_saved() {
    let new_names: Vec<String> = changed().into_keys().collect();
    assert_eq!(new_names.len(), ConfigFile::ALL.len(), "{new_names:?}");
    for file in ConfigFile::ALL {
        for point in POINTS {
            for errno in [ENOSPC, EACCES, EIO] {
                let what = format!("{} at {point:?}, error {errno}", file.file_name());
                let folder = tempfile::tempdir().unwrap();
                stored(folder.path());
                let before = files(folder.path());
                let mut store = ConfigStore::open_at(folder.path()).unwrap();
                change(&mut store);
                let path = folder.path().join(file.file_name());
                let fault = arm(&path, point, 1, Action::Fail(errno));
                assert!(store.save().is_err(), "{what}");
                assert_eq!(hits(&fault), 1, "{what}");
                let after = files(folder.path());
                assert_eq!(after.len(), before.len(), "{what}: {:?}", after.keys());
                for (name, content) in &after {
                    let kept = name == file.file_name();
                    assert_eq!(content == &before[name], kept, "{what}: {name}");
                }
                // What could not be written is written the next time.
                drop(fault);
                store.save().unwrap();
                assert_ne!(
                    files(folder.path())[file.file_name()],
                    before[file.file_name()]
                );
            }
        }
    }
}

#[test]
fn a_folder_without_write_permission_keeps_every_file() {
    let folder = tempfile::tempdir().unwrap();
    stored(folder.path());
    let before = files(folder.path());
    let mut store = ConfigStore::open_at(folder.path()).unwrap();
    change(&mut store);
    chmod(folder.path(), 0o500);
    let result = store.save();
    chmod(folder.path(), 0o700);
    assert!(result.is_err());
    assert_eq!(files(folder.path()), before);
}

#[test]
fn a_damaged_file_of_which_no_copy_can_be_made_is_not_written_over() {
    let folder = tempfile::tempdir().unwrap();
    stored(folder.path());
    let settings = folder.path().join("settings.toml");
    fs::write(&settings, "version = 5\n[appearance]\nthe").unwrap();
    let before = files(folder.path());
    // The disk is full while the copy is written: no half of it stays.
    let _full = arm(
        &folder.path().join("settings.toml.bak"),
        Point::Sync,
        1,
        Action::Fail(ENOSPC),
    );
    let mut store = ConfigStore::open_at(folder.path()).unwrap();
    assert!(
        store
            .diagnostic()
            .unwrap()
            .contains("No copy could be made")
    );
    assert_eq!(files(folder.path()), before);
    store.set("appearance.theme", "dark").unwrap();
    chmod(folder.path(), 0o500);
    let result = store.save();
    chmod(folder.path(), 0o700);
    assert!(result.is_err());
    assert_eq!(files(folder.path()), before);
}

#[test]
fn an_old_file_that_cannot_be_split_is_split_at_the_next_start() {
    for file in ConfigFile::ALL {
        let folder = tempfile::tempdir().unwrap();
        let legacy = "version = 1\n[appearance]\ntheme = \"dark\"\n[terminal]\nshell = \"/bin/fish\"\n[places]\n[[places.bookmarks]]\nlocation = \"/x\"\nlabel = \"X\"\n";
        fs::write(folder.path().join("lcmd.toml"), legacy).unwrap();
        let path = folder.path().join(file.file_name());
        let fault = arm(&path, Point::Sync, 1, Action::Fail(ENOSPC));
        let opened = ConfigStore::open_at(folder.path());
        // No password, no file for them.
        if hits(&fault) == 0 {
            assert_eq!(file, ConfigFile::Secrets);
            continue;
        }
        assert!(opened.is_err(), "{}", file.file_name());
        let after = files(folder.path());
        assert_eq!(
            after.keys().collect::<Vec<_>>(),
            ["lcmd.toml"],
            "{}",
            file.file_name()
        );
        drop(fault);
        let store = ConfigStore::open_at(folder.path()).unwrap();
        assert_eq!(store.config().appearance.theme, "dark");
        assert_eq!(store.config().terminal.shell, "/bin/fish");
        assert_eq!(store.config().places.bookmarks.len(), 1);
    }
}

#[test]
fn a_first_start_that_cannot_write_every_file_is_still_the_first_one() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("machine.toml");
    let fault = arm(&path, Point::Write, 1, Action::Fail(ENOSPC));
    let store = ConfigStore::open_at(folder.path()).unwrap();
    assert_eq!(hits(&fault), 1);
    assert_eq!(store.config().rename.scripts.len(), 0);
    assert!(
        files(folder.path()).is_empty(),
        "{:?}",
        files(folder.path())
    );
    drop(fault);
    assert!(ConfigStore::is_first_use(Some(folder.path())));
    let store = ConfigStore::open_at(folder.path()).unwrap();
    assert_ne!(store.config().rename.scripts.len(), 0);
}

/// A session with `count` windows, saved.
fn session(folder: &Path, count: usize) -> (PathBuf, SessionStore) {
    let path = folder.join("session.toml");
    let mut store = SessionStore::open_at(&path).unwrap();
    store.session_mut().windows = vec![WindowSession::default(); count];
    store.save().unwrap();
    (path, store)
}

#[test]
fn a_session_that_cannot_be_saved_keeps_the_old_file() {
    for point in POINTS {
        for errno in [ENOSPC, EACCES, EIO] {
            let what = format!("{point:?}, error {errno}");
            let folder = tempfile::tempdir().unwrap();
            let (path, mut store) = session(folder.path(), 1);
            let before = files(folder.path());
            store.session_mut().windows.push(WindowSession::default());
            let fault = arm(&path, point, 1, Action::Fail(errno));
            // As the timer does.
            assert!(store.prepare_save().write_if_changed().is_err(), "{what}");
            assert_eq!(files(folder.path()), before, "{what}");
            drop(fault);
            assert!(store.prepare_save().write_if_changed().unwrap(), "{what}");
        }
    }
}

#[test]
fn every_damaged_session_keeps_a_copy_of_its_own() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("session.toml");
    let damaged = [&b"[[windows"[..], b"version = 2\n\xff"];
    for contents in damaged {
        fs::write(&path, contents).unwrap();
        let store = SessionStore::open_at(&path).unwrap();
        assert!(store.diagnostic().unwrap().contains("session.toml.bak"));
        assert_eq!(store.session().windows.len(), 0);
        store.save().unwrap();
    }
    let all = files(folder.path());
    assert_eq!(all["session.toml.bak"], damaged[0]);
    assert_eq!(all["session.toml.bak.1"], damaged[1]);
}

#[test]
fn a_damaged_session_of_which_no_copy_can_be_made_is_not_written_over() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("session.toml");
    fs::write(&path, "[[windows").unwrap();
    let full = arm(
        &folder.path().join("session.toml.bak"),
        Point::Write,
        1,
        Action::Fail(ENOSPC),
    );
    let store = SessionStore::open_at(&path).unwrap();
    assert!(store.diagnostic().unwrap().contains("Backup failed"));
    drop(full);
    let full = arm(
        &folder.path().join("session.toml.bak"),
        Point::Write,
        1,
        Action::Fail(ENOSPC),
    );
    assert!(store.save().is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "[[windows");
    assert_eq!(files(folder.path()).len(), 1);
    drop(full);
    store.save().unwrap();
    assert_eq!(files(folder.path())["session.toml.bak"], b"[[windows");
    assert!(SessionStore::open_at(&path).unwrap().diagnostic().is_none());
}

#[test]
fn a_session_that_cannot_be_read_is_left_alone() {
    let folder = tempfile::tempdir().unwrap();
    let (path, _) = session(folder.path(), 1);
    let before = files(folder.path());
    chmod(&path, 0o000);
    let opened = SessionStore::open_at(&path);
    chmod(&path, 0o600);
    assert!(opened.is_err());
    assert_eq!(files(folder.path()), before);
}

const CHILD: &str = "LCMD_SAVE_CHILD";

/// The process that is killed: does nothing unless started by
/// [`a_killed_save_leaves_old_or_new_files`].
#[test]
fn killed_child() {
    let Ok(plan) = std::env::var(CHILD) else {
        return;
    };
    let mut plan = plan.split('\n');
    let name = plan.next().unwrap();
    let point: usize = plan.next().unwrap().parse().unwrap();
    let folder = PathBuf::from(plan.next().unwrap());
    let path = folder.join(name);
    if name == "session.toml" {
        let mut store = SessionStore::open_at(&path).unwrap();
        store.session_mut().windows.push(WindowSession::default());
        let _kill = arm(&path, POINTS[point], 1, Action::Kill);
        store.save().unwrap();
    } else {
        let mut store = ConfigStore::open_at(&folder).unwrap();
        change(&mut store);
        let _kill = arm(&path, POINTS[point], 1, Action::Kill);
        store.save().unwrap();
    }
}

#[test]
fn a_killed_save_leaves_old_or_new_files() {
    let test = format!(
        "{}::killed_child",
        module_path!().split_once("::").unwrap().1
    );
    let names = ConfigFile::ALL.map(ConfigFile::file_name);
    for name in names.into_iter().chain(["session.toml"]) {
        for (number, point) in POINTS.into_iter().enumerate() {
            let what = format!("{name}, killed at {point:?}");
            let folder = tempfile::tempdir().unwrap();
            stored(folder.path());
            session(folder.path(), 1);
            let before = files(folder.path());
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &test])
                .env(
                    CHILD,
                    format!("{name}\n{number}\n{}", folder.path().display()),
                )
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap();
            assert_eq!(status.signal(), Some(9), "{what}: {status}");
            let after = files(folder.path());
            assert_eq!(after[name], before[name], "{what}");
            // What is left says what it was for.
            for left in after.keys().filter(|left| !before.contains_key(*left)) {
                assert!(
                    left.starts_with(&format!(".{name}.lcmd-save-")),
                    "{what}: {left}"
                );
            }
            let store = ConfigStore::open_at(folder.path()).unwrap();
            assert_eq!(store.diagnostic(), None, "{what}");
            let session = SessionStore::open_at(folder.path().join("session.toml")).unwrap();
            assert_eq!(session.diagnostic(), None, "{what}");
            assert_eq!(session.session().windows.len(), 1, "{what}");
        }
    }
}

/// Settings kept elsewhere and linked into the folder, as dotfile managers do.
#[test]
fn a_linked_file_is_written_where_it_is_and_stays_a_link() {
    let folder = tempfile::tempdir().unwrap();
    let config = folder.path().join("config");
    let dotfiles = folder.path().join("dotfiles");
    fs::create_dir_all(&dotfiles).unwrap();
    stored(&config);
    for file in ConfigFile::ALL {
        let name = file.file_name();
        fs::rename(config.join(name), dotfiles.join(name)).unwrap();
        symlink(Path::new("../dotfiles").join(name), config.join(name)).unwrap();
    }
    let mut store = ConfigStore::open_at(&config).unwrap();
    change(&mut store);
    // A full disk where the file is: both stay as they were.
    let path = config.join("settings.toml");
    let before = files(&dotfiles);
    let fault = arm(&path, Point::Write, 1, Action::Fail(ENOSPC));
    assert!(store.save().is_err());
    assert_eq!(files(&dotfiles)["settings.toml"], before["settings.toml"]);
    drop(fault);
    store.save().unwrap();
    for file in ConfigFile::ALL {
        let name = file.file_name();
        let link = fs::symlink_metadata(config.join(name)).unwrap();
        assert!(link.is_symlink(), "{name}");
        assert_ne!(files(&dotfiles)[name], before[name], "{name}");
    }
    assert_eq!(files(&dotfiles).len(), ConfigFile::ALL.len());
    let secrets = fs::metadata(dotfiles.join("secrets.toml")).unwrap();
    assert_eq!(secrets.permissions().mode() & 0o777, 0o600);

    // A link that leads nowhere is replaced, as before.
    fs::remove_file(dotfiles.join("settings.toml")).unwrap();
    store.set("appearance.theme", "light").unwrap();
    store.save().unwrap();
    assert!(fs::symlink_metadata(&path).unwrap().is_file());
    assert!(!dotfiles.join("settings.toml").exists());
}

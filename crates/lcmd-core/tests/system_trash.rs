//! The freedesktop.org trash through the `trash` crate (`SystemTrash`): list with
//! original path, browse, restore, purge. Linux only; runs only with a throwaway
//! home (the test script's), never against the real trash of whoever runs it.

#![cfg(target_os = "linux")]

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use lcmd_core::jobs::{Answer, JobEvent, JobManager, JobState, Outcome};
use lcmd_core::trash::{self, SystemTrash, TrashBackend, TrashItem, TrashVfs};
use lcmd_core::undo::{Journal, Step, UndoRecorder};
use lcmd_core::vfs::TrashArrivals;
use lcmd_core::{
    BasicPlatform, CancelToken, Location, PlatformServices, Vfs, VfsError, VfsRegistry,
};

/// Whether the trash would land in a temporary directory.
fn isolated() -> bool {
    let temp = std::env::temp_dir();
    let data = std::env::var_os("XDG_DATA_HOME")
        .or_else(|| std::env::var_os("HOME"))
        .map(std::path::PathBuf::from);
    data.is_some_and(|data| data.starts_with(&temp) || data.starts_with("/tmp"))
}

/// The data home, on the mount of the home trash.
fn data_home() -> std::path::PathBuf {
    let data = std::env::var_os("XDG_DATA_HOME").map_or_else(
        || Path::new(&std::env::var_os("HOME").unwrap()).join(".local/share"),
        Into::into,
    );
    fs::create_dir_all(&data).unwrap();
    data
}

/// A folder whose items go to the home trash: `/tmp` may be on another mount,
/// with a top folder that cannot be written to and so without a trash.
fn home_folder() -> tempfile::TempDir {
    tempfile::tempdir_in(data_home()).unwrap()
}

fn names(vfs: &dyn Vfs, location: &Location) -> Vec<String> {
    let mut names = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |batch| {
        names.extend(
            batch
                .into_iter()
                .map(|entry| entry.name.to_string_lossy().into_owned()),
        );
    })
    .unwrap();
    names.sort();
    names
}

#[test]
fn trashed_files_are_listed_browsed_restored_and_purged() {
    if !isolated() {
        eprintln!("skipped: HOME and XDG_DATA_HOME are not in a temporary directory");
        return;
    }
    let work = home_folder();
    let marker = format!("lcmd-trash-test-{}", std::process::id());
    let folder = work.path().join(format!("{marker}-folder"));
    fs::create_dir_all(folder.join("inner")).unwrap();
    fs::write(folder.join("inner/data.txt"), "inside").unwrap();
    let file = work.path().join(format!("{marker}-file.txt"));
    fs::write(&file, "payload").unwrap();
    BasicPlatform
        .trash(&[Location::local(&folder), Location::local(&file)])
        .unwrap();
    assert!(!file.exists() && !folder.exists());

    let backend = Arc::new(SystemTrash);
    let registry = Arc::new(VfsRegistry::default());
    registry.register_scheme(trash::SCHEME, Arc::new(TrashVfs::new(backend.clone())));
    let vfs = registry.resolve(&trash::root());

    let listed: Vec<_> = backend
        .list()
        .unwrap()
        .into_iter()
        .filter(|item| item.name.to_string_lossy().starts_with(&marker))
        .collect();
    assert_eq!(listed.len(), 2, "{listed:?}");
    let file_item = listed.iter().find(|item| !item.is_dir).unwrap();
    assert_eq!(file_item.original_path, file);
    assert_eq!(file_item.size, Some(7));
    assert!(file_item.deleted.is_some());
    let folder_item = listed.iter().find(|item| item.is_dir).unwrap();
    assert_eq!(folder_item.original_path, folder);

    // The folder can be browsed and its files read.
    let folder_location = trash::item_location(&folder_item.id, &[]);
    assert_eq!(names(vfs.as_ref(), &folder_location), ["inner"]);
    let data = trash::item_location(&folder_item.id, &["inner".into(), "data.txt".into()]);
    let mut text = String::new();
    std::io::Read::read_to_string(&mut vfs.open_read(&data).unwrap(), &mut text).unwrap();
    assert_eq!(text, "inside");

    // Restore both through the job, into a folder that is gone now.
    fs::remove_dir_all(work.path()).unwrap();
    let manager = JobManager::with_services(1, registry.clone(), Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(lcmd_core::ops::Restore::new(vec![
        trash::item_location(&file_item.id, &[]),
        folder_location,
    ]));
    let outcome = wait(&events, id);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(fs::read_to_string(&file).unwrap(), "payload");
    assert_eq!(
        fs::read_to_string(folder.join("inner/data.txt")).unwrap(),
        "inside"
    );
    assert!(
        backend
            .list()
            .unwrap()
            .iter()
            .all(|item| !item.name.to_string_lossy().starts_with(&marker))
    );

    // Trash again and purge: gone from the trash and from the disk.
    BasicPlatform.trash(&[Location::local(&file)]).unwrap();
    let item = backend
        .list()
        .unwrap()
        .into_iter()
        .find(|item| item.name.to_string_lossy().starts_with(&marker) && !item.is_dir)
        .unwrap();
    let id = manager.submit(lcmd_core::ops::Delete::permanent(vec![
        trash::item_location(&item.id, &[]),
    ]));
    assert_eq!(wait(&events, id), Outcome::Ok);
    assert!(
        backend
            .list()
            .unwrap()
            .iter()
            .all(|item| !item.name.to_string_lossy().starts_with(&marker))
    );
    fs::remove_dir_all(folder.parent().unwrap_or(Path::new("/"))).ok();
}

/// F5 and F6 of private items out of the home trash and out of the trash of
/// another mount (`$topdir/.Trash-$uid`), each onto the other file system.
#[test]
fn what_leaves_the_trash_stays_private_and_keeps_its_time() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    if !isolated() {
        eprintln!("skipped: HOME and XDG_DATA_HOME are not in a temporary directory");
        return;
    }
    let backend = Arc::new(SystemTrash);
    let registry = Arc::new(VfsRegistry::default());
    registry.register_scheme(trash::SCHEME, Arc::new(TrashVfs::new(backend.clone())));
    let manager = JobManager::with_services(1, registry, Arc::new(BasicPlatform));
    let events = manager.subscribe();
    // On the file system of the home trash, so that the trash renames.
    let home = home_folder();
    let mount = tempfile::tempdir_in("/dev/shm").unwrap();
    let set = |path: &Path, mode: u32| {
        let time = std::time::UNIX_EPOCH + Duration::from_secs(1_500_000_001);
        fs::File::open(path).unwrap().set_modified(time).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    for (from, to) in [(home.path(), mount.path()), (mount.path(), home.path())] {
        let marker = format!("lcmd-private-{}", std::process::id());
        let (file, folder) = (
            from.join(format!("{marker}-file")),
            from.join(format!("{marker}-folder")),
        );
        fs::write(&file, "secret").unwrap();
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("note"), "text").unwrap();
        set(&file, 0o600);
        set(&folder, 0o700);
        BasicPlatform
            .trash(&[Location::local(&file), Location::local(&folder)])
            .unwrap();
        let sources: Vec<_> = backend
            .list()
            .unwrap()
            .into_iter()
            .filter(|item| item.name.to_string_lossy().starts_with(&marker))
            .map(|item| {
                assert_eq!(
                    item.id.contains("/.Trash-"),
                    from == mount.path(),
                    "{}",
                    item.id
                );
                trash::item_location(&item.id, &[])
            })
            .collect();
        assert_eq!(sources.len(), 2);
        let options = lcmd_core::ops::CopyOptions {
            preserve_permissions: true,
            preserve_times: true,
            ..Default::default()
        };
        for moves in [false, true] {
            let place = to.join(if moves { "moved" } else { "copied" });
            fs::create_dir(&place).unwrap();
            let target = Location::local(&place);
            let id = if moves {
                let mut job = lcmd_core::ops::Move::new(sources.clone(), target);
                job.options.copy_options = options.clone();
                manager.submit(job)
            } else {
                manager.submit(lcmd_core::ops::Copy::with_options(
                    sources.clone(),
                    target,
                    options.clone(),
                ))
            };
            assert_eq!(wait(&events, id), Outcome::Ok);
            for (name, mode) in [("file", 0o600), ("folder", 0o700)] {
                let copy = fs::metadata(place.join(format!("{marker}-{name}"))).unwrap();
                assert_eq!(
                    (copy.mode() & 0o7777, copy.mtime()),
                    (mode, 1_500_000_001),
                    "{name} to {}",
                    place.display()
                );
            }
        }
        assert!(
            backend
                .list()
                .unwrap()
                .iter()
                .all(|item| !item.name.to_string_lossy().starts_with(&marker))
        );
    }
}

/// What lcmd writes to the trash, the `trash` crate reads: odd names and a
/// folder with a read-only folder inside, in the home trash and in that of
/// another mount, listed with their original paths and brought back by Undo.
#[test]
fn what_is_trashed_is_listed_with_its_path_and_comes_back() {
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::PermissionsExt;
    if !isolated() {
        eprintln!("skipped: HOME and XDG_DATA_HOME are not in a temporary directory");
        return;
    }
    let backend = Arc::new(SystemTrash);
    let registry = Arc::new(VfsRegistry::default());
    registry.register_scheme(trash::SCHEME, Arc::new(TrashVfs::new(backend.clone())));
    let manager = JobManager::with_services(1, registry.clone(), Arc::new(BasicPlatform));
    let events = manager.subscribe();
    for place in [home_folder(), tempfile::tempdir_in("/dev/shm").unwrap()] {
        let root = place.path().canonicalize().unwrap();
        let marker = format!("lcmd-round-{}", std::process::id());
        let folder = root.join(format!("{marker} a b%ü"));
        fs::create_dir_all(folder.join("locked")).unwrap();
        for name in ["a", "locked/b"] {
            fs::write(folder.join(name), name).unwrap();
        }
        let locked = fs::Permissions::from_mode(0o555);
        fs::set_permissions(folder.join("locked"), locked).unwrap();
        let mut name = marker.clone().into_bytes();
        name.extend(b"\n\xff=");
        // In a folder whose name is no text either.
        let odd_folder = root.join(std::ffi::OsString::from_vec(b"in\xfe".to_vec()));
        fs::create_dir(&odd_folder).unwrap();
        let odd = odd_folder.join(std::ffi::OsString::from_vec(name));
        fs::write(&odd, "odd").unwrap();

        let sources = [Location::local(&folder), Location::local(&odd)];
        let mut job = lcmd_core::ops::Delete::trash(sources.to_vec());
        let recorder = UndoRecorder::new();
        lcmd_core::jobs::Operation::set_undo(&mut job, recorder.clone());
        assert_eq!(wait(&events, manager.submit(job)), Outcome::Ok);
        assert!(!folder.exists() && !odd.exists());
        let mut originals: Vec<_> = backend
            .list()
            .unwrap()
            .into_iter()
            .map(|item| item.original_path)
            .filter(|path| path.starts_with(&root))
            .collect();
        originals.sort();
        let mut expected = [folder.clone(), odd.clone()];
        expected.sort();
        assert_eq!(originals, expected);

        let (action, steps) = recorder.take().unwrap();
        assert_eq!(steps.len(), 2);
        let mut journal = Journal::new();
        journal.push(action, steps);
        let (_, undo, _) = journal.undo_last().unwrap();
        assert_eq!(wait(&events, manager.submit(undo)), Outcome::Ok);
        assert_eq!(
            fs::read_to_string(folder.join("locked/b")).unwrap(),
            "locked/b"
        );
        assert_eq!(fs::read_to_string(&odd).unwrap(), "odd");
        // Nothing came back under another name.
        assert_eq!(fs::read_dir(&odd_folder).unwrap().count(), 1);
        let mode = fs::metadata(folder.join("locked")).unwrap().permissions();
        assert_eq!(mode.mode() & 0o777, 0o555);
        fs::set_permissions(folder.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// A trash folder planted as a link, as a prepared stick may hold one, is not a
/// trash folder: nothing it leads to is listed, restored or deleted.
#[test]
fn a_trash_folder_that_is_a_link_is_left_alone() {
    use std::os::unix::fs::MetadataExt;
    let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) else {
        return;
    };
    let mounts = fs::read_to_string("/proc/mounts").unwrap();
    let is_mount = mounts
        .lines()
        .any(|line| line.split(' ').nth(1).map(Path::new) == Some(&home));
    if !isolated() || !is_mount {
        eprintln!("skipped: HOME is not a mount point of its own in a temporary directory");
        return;
    }
    let user = fs::metadata(&home).unwrap().uid();
    let victim = home.join(format!("lcmd-victim-{}", std::process::id()));
    let planted = home.join(format!(".Trash-{user}"));
    assert!(fs::symlink_metadata(&planted).is_err());
    let backend = SystemTrash;
    // The folder itself, and its `files` or `info`.
    for part in ["", "files", "info"] {
        for folder in ["files", "info"] {
            fs::create_dir_all(victim.join(folder)).unwrap();
        }
        fs::write(victim.join("files/precious"), "keep").unwrap();
        let record = "[Trash Info]\nPath=precious\nDeletionDate=2026-01-01T00:00:00\n";
        fs::write(victim.join("info/precious.trashinfo"), record).unwrap();
        if part.is_empty() {
            std::os::unix::fs::symlink(&victim, &planted).unwrap();
        } else {
            fs::create_dir(&planted).unwrap();
            let other = if part == "files" { "info" } else { "files" };
            std::os::unix::fs::symlink(victim.join(part), planted.join(part)).unwrap();
            fs::create_dir(planted.join(other)).unwrap();
            if part == "files" {
                fs::write(planted.join("info/precious.trashinfo"), record).unwrap();
            } else {
                fs::write(planted.join("files/precious"), "keep").unwrap();
            }
        }
        let inside: Vec<_> = backend
            .list()
            .unwrap()
            .into_iter()
            .filter(|item| item.id.starts_with(planted.to_str().unwrap()))
            .collect();
        assert_eq!(inside, [], "{part}");
        // What was listed while the folder was a real one.
        let stale = TrashItem {
            id: planted
                .join("info/precious.trashinfo")
                .to_str()
                .unwrap()
                .to_owned(),
            name: "precious".into(),
            original_path: home.join("precious"),
            deleted: None,
            size: Some(4),
            is_dir: false,
            link: None,
        };
        assert!(backend.purge(&stale).is_err(), "{part}");
        assert!(
            backend.restore(&stale, &home.join("precious")).is_err(),
            "{part}"
        );
        assert!(
            backend.restore(&stale, &home.join("other")).is_err(),
            "{part}"
        );
        assert_eq!(
            fs::read_to_string(victim.join("files/precious")).unwrap(),
            "keep"
        );
        assert!(victim.join("info/precious.trashinfo").exists(), "{part}");
        if part.is_empty() {
            fs::remove_file(&planted).unwrap();
        } else {
            fs::remove_dir_all(&planted).unwrap();
        }
        fs::remove_dir_all(&victim).unwrap();
    }
}

/// The system trash that must not be listed. With `foreign_ids` it is like
/// `GVfs`'s: the paths of records mean nothing to it.
struct Unlisted {
    foreign_ids: bool,
}

impl TrashBackend for Unlisted {
    fn list(&self) -> Result<Vec<TrashItem>, VfsError> {
        panic!("the whole trash was listed");
    }

    fn find(&self, id: &str) -> Result<Option<TrashItem>, VfsError> {
        if self.foreign_ids {
            return Ok(None);
        }
        SystemTrash
            .list()
            .map(|items| items.into_iter().find(|item| item.id == id))
    }

    fn lists_to_find(&self) -> bool {
        false
    }

    fn watch(&self, sources: &[std::path::PathBuf]) -> Option<TrashArrivals> {
        SystemTrash.watch(sources)
    }

    fn takes_record_ids(&self) -> bool {
        self.foreign_ids
    }

    fn content(&self, item: &TrashItem) -> Option<Location> {
        SystemTrash.content(item)
    }

    fn restore(&self, item: &TrashItem, destination: &Path) -> Result<(), VfsError> {
        SystemTrash.restore(item, destination)
    }

    fn purge(&self, item: &TrashItem) -> Result<(), VfsError> {
        SystemTrash.purge(item)
    }
}

/// Moving to the trash is journaled without listing the trash, and the items
/// recorded are the new ones: not older ones of the same name or path, also
/// where the trash's numbering of a name has a gap. In the home trash and in
/// that of another mount.
#[test]
fn what_a_move_to_the_trash_made_is_found_without_listing_the_trash() {
    if !isolated() {
        eprintln!("skipped: HOME and XDG_DATA_HOME are not in a temporary directory");
        return;
    }
    let home = home_folder();
    let mount = tempfile::tempdir_in("/dev/shm").unwrap();
    for (place, foreign_ids) in [
        (home.path(), false),
        (home.path(), true),
        (mount.path(), true),
    ] {
        let name = format!("lcmd watched %{}-{foreign_ids}.txt", std::process::id());
        let (first, second) = (place.join("a"), place.join("b"));
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();
        let (one, other) = (first.join(&name), second.join(&name));
        // Three older items of the path; the middle one leaves a gap.
        for text in ["old 1", "old 2", "old 3"] {
            fs::write(&one, text).unwrap();
            BasicPlatform.trash(&[Location::local(&one)]).unwrap();
        }
        let older: Vec<_> = SystemTrash
            .list()
            .unwrap()
            .into_iter()
            .filter(|item| item.original_path == one)
            .collect();
        assert_eq!(older.len(), 3);
        let middle = older
            .iter()
            .find(|item| item.id.ends_with(".2.trashinfo"))
            .unwrap();
        SystemTrash.purge(middle).unwrap();
        // The new item will take the place of the purged one.
        let kept: Vec<_> = older
            .iter()
            .filter(|item| item.id != middle.id)
            .map(|item| trash::item_location(&item.id, &[]))
            .collect();

        fs::write(&one, "new one").unwrap();
        fs::write(&other, "new other").unwrap();
        let registry = Arc::new(VfsRegistry::default());
        registry.register_scheme(
            trash::SCHEME,
            Arc::new(TrashVfs::new(Arc::new(Unlisted { foreign_ids }))),
        );
        let manager = JobManager::with_services(1, registry, Arc::new(BasicPlatform));
        let events = manager.subscribe();
        let recorder = UndoRecorder::new();
        let mut delete =
            lcmd_core::ops::Delete::trash(vec![Location::local(&one), Location::local(&other)]);
        lcmd_core::jobs::Operation::set_undo(&mut delete, recorder.clone());
        assert_eq!(wait(&events, manager.submit(delete)), Outcome::Ok);

        let (action, steps) = recorder.take().expect("recorded");
        assert_eq!(steps.len(), 2);
        for step in &steps {
            let Step::Trashed { item, .. } = step else {
                panic!("{step:?}");
            };
            assert!(!kept.contains(item), "an older item was recorded: {item}");
        }
        let mut journal = Journal::new();
        journal.push(action, steps);
        let (_, undo, _) = journal.undo_last().unwrap();
        assert_eq!(wait(&events, manager.submit(undo)), Outcome::Ok);
        assert_eq!(fs::read_to_string(&one).unwrap(), "new one");
        assert_eq!(fs::read_to_string(&other).unwrap(), "new other");

        for item in SystemTrash.list().unwrap() {
            if item.name.to_string_lossy() == name {
                SystemTrash.purge(&item).unwrap();
            }
        }
    }
}

/// Names of the full length, which leave no room for `.trashinfo`, are trashed,
/// listed under their own names, and Undo puts them back with every byte. In the
/// home trash and in that of another mount.
#[test]
fn a_name_of_the_full_length_is_trashed_and_comes_back() {
    if !isolated() {
        eprintln!("skipped: HOME and XDG_DATA_HOME are not in a temporary directory");
        return;
    }
    let home = home_folder();
    let mount = tempfile::tempdir_in("/dev/shm").unwrap();
    for place in [home.path(), mount.path()] {
        let names = [
            format!("{}.txt", "a".repeat(251)),
            format!("a{}.d", "\u{444}".repeat(126)),
        ];
        let paths: Vec<_> = names.iter().map(|name| place.join(name)).collect();
        for path in &paths {
            assert_eq!(path.file_name().unwrap().len(), 255);
            fs::write(path, "long").unwrap();
        }
        let registry = Arc::new(VfsRegistry::default());
        registry.register_scheme(
            trash::SCHEME,
            Arc::new(TrashVfs::new(Arc::new(Unlisted { foreign_ids: true }))),
        );
        let manager = JobManager::with_services(1, registry, Arc::new(BasicPlatform));
        let events = manager.subscribe();
        let recorder = UndoRecorder::new();
        let mut delete = lcmd_core::ops::Delete::trash(paths.iter().map(Location::local).collect());
        lcmd_core::jobs::Operation::set_undo(&mut delete, recorder.clone());
        assert_eq!(wait(&events, manager.submit(delete)), Outcome::Ok);
        assert!(paths.iter().all(|path| !path.exists()));
        let listed: Vec<_> = SystemTrash
            .list()
            .unwrap()
            .into_iter()
            .filter(|item| paths.contains(&item.original_path))
            .collect();
        assert_eq!(listed.len(), 2);

        let (action, steps) = recorder.take().expect("recorded");
        assert_eq!(steps.len(), 2);
        let mut journal = Journal::new();
        journal.push(action, steps);
        let (_, undo, _) = journal.undo_last().unwrap();
        assert_eq!(wait(&events, manager.submit(undo)), Outcome::Ok);
        for path in &paths {
            assert_eq!(fs::read_to_string(path).unwrap(), "long");
        }
    }
}

/// A trashed link is listed as a link with where it leads, not as a file.
#[test]
fn a_link_in_the_trash_is_listed_as_a_link() {
    use lcmd_core::entry::EntryKind;
    if !isolated() {
        eprintln!("skipped: HOME and XDG_DATA_HOME are not in a temporary directory");
        return;
    }
    let data = std::env::var_os("XDG_DATA_HOME").map_or_else(
        || Path::new(&std::env::var_os("HOME").unwrap()).join(".local/share"),
        Into::into,
    );
    fs::create_dir_all(&data).unwrap();
    // On the file system of the home trash: a link is not copied to another.
    let work = tempfile::tempdir_in(data).unwrap();
    let name = format!("lcmd-link-{}", std::process::id());
    let link = work.path().join(&name);
    std::os::unix::fs::symlink(work.path(), &link).unwrap();
    BasicPlatform.trash(&[Location::local(&link)]).unwrap();

    let vfs = TrashVfs::new(Arc::new(SystemTrash));
    let mut entries = Vec::new();
    vfs.read_dir(&trash::root(), &CancelToken::default(), &mut |batch| {
        entries.extend(batch);
    })
    .unwrap();
    let entry = entries
        .into_iter()
        .find(|entry| entry.name.to_string_lossy() == name)
        .unwrap();
    assert_eq!(
        entry.kind,
        EntryKind::Symlink {
            target: work.path().into(),
            broken: false,
            to_dir: false,
        }
    );
    vfs.remove(&entry.location, false).unwrap();
    assert!(work.path().exists());
}

fn wait(events: &std::sync::mpsc::Receiver<JobEvent>, id: u64) -> Outcome {
    loop {
        match events.recv_timeout(Duration::from_secs(20)).unwrap() {
            JobEvent::Question { reply, .. } => reply.send(Answer::Abort).unwrap(),
            JobEvent::State {
                id: event,
                state: JobState::Finished(outcome),
            } if event == id => return outcome,
            _ => {}
        }
    }
}

/// Measures Undo of a large move to the trash. `LCMD_UNDO_FILES` sets the
/// number of files (default 5000); the time is printed.
#[test]
#[ignore = "a measurement: run it alone"]
fn undo_of_a_large_move_to_the_trash() {
    if !isolated() {
        eprintln!("skipped: HOME and XDG_DATA_HOME are not in a temporary directory");
        return;
    }
    let count: usize = std::env::var("LCMD_UNDO_FILES")
        .ok()
        .and_then(|count| count.parse().ok())
        .unwrap_or(5000);
    let work = home_folder();
    let files: Vec<_> = (0..count)
        .map(|n| work.path().join(format!("lcmd-undo-{n}.txt")))
        .collect();
    for file in &files {
        fs::write(file, "x").unwrap();
    }
    let sources: Vec<_> = files.iter().map(Location::local).collect();
    BasicPlatform.trash(&sources).unwrap();

    let backend = Arc::new(SystemTrash);
    let registry = Arc::new(VfsRegistry::default());
    registry.register_scheme(trash::SCHEME, Arc::new(TrashVfs::new(backend.clone())));
    let recorder = lcmd_core::undo::UndoRecorder::new();
    for item in backend.list().unwrap() {
        if item.original_path.starts_with(work.path()) {
            recorder.trashed(
                &Location::local(&item.original_path),
                &trash::item_location(&item.id, &[]),
            );
        }
    }
    let (action, steps) = recorder.take().unwrap();
    let mut journal = lcmd_core::undo::Journal::new();
    journal.push(action, steps);
    let (_, undo, _) = journal.undo_last().unwrap();
    let manager = JobManager::with_services(1, registry, Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let start = std::time::Instant::now();
    let id = manager.submit(undo);
    // The counts the progress went through.
    let mut steps = vec![0];
    let outcome = loop {
        match events.recv_timeout(Duration::from_secs(600)).unwrap() {
            JobEvent::Progress { progress, .. } => {
                let last = steps[steps.len() - 1];
                assert!(progress.files_done >= last, "progress went back");
                if progress.files_done > last {
                    steps.push(progress.files_done);
                }
            }
            JobEvent::State {
                id: event,
                state: JobState::Finished(outcome),
            } if event == id => break outcome,
            _ => {}
        }
    };
    eprintln!(
        "undo of {count} files: {:.2} s, {} progress steps",
        start.elapsed().as_secs_f64(),
        steps.len()
    );
    assert!(steps.len() > 2, "{steps:?}");
    assert_eq!(outcome, Outcome::Ok);
    assert!(files.iter().all(|file| file.exists()));
}

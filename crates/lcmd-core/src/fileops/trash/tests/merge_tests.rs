//! Restoring onto what is there, and how often a job lists the trash.

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::time::SystemTime;

use super::*;
use crate::undo::{Journal, StepState, UndoRecorder};

/// How long to wait for what must come: long enough for a busy computer.
const EVENT_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

/// The files below `root` with their text.
fn tree(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, folder: &Path, found: &mut BTreeMap<String, String>) {
        let Ok(entries) = fs::read_dir(folder) else {
            return;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() && !path.is_symlink() {
                walk(root, &path, found);
            } else {
                let name = path.strip_prefix(root).unwrap().to_string_lossy();
                let text = fs::read_to_string(&path).unwrap_or_default();
                found.insert(name.replace('\\', "/"), text);
            }
        }
    }
    let mut found = BTreeMap::new();
    walk(root, root, &mut found);
    found
}

fn files(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(name, text)| ((*name).to_owned(), (*text).to_owned()))
        .collect()
}

fn age(path: &Path, seconds: u64) {
    let time = SystemTime::now() - Duration::from_secs(seconds);
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(time)
        .unwrap();
}

/// A folder in the trash and one of the same name at its original place:
/// `both` differs (the trashed one is longer and newer), `old` differs (the
/// trashed one is shorter and older).
struct Folders {
    _dir: tempfile::TempDir,
    backend: Arc<FakeTrash>,
    target: PathBuf,
    data: PathBuf,
}

impl Folders {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let backend = FakeTrash::new(&dir.path().join("bin"));
        let target = dir.path().join("home/folder");
        backend.put(
            "one",
            target.to_str().unwrap(),
            &[
                ("trashed.txt", "t"),
                ("in/both.txt", "trashed, longer"),
                ("in/old.txt", "t"),
            ],
            true,
        );
        let data = dir.path().join("bin/files/one");
        fs::create_dir_all(target.join("in")).unwrap();
        fs::write(target.join("kept.txt"), "only here").unwrap();
        fs::write(target.join("in/both.txt"), "mine").unwrap();
        fs::write(target.join("in/old.txt"), "mine, longer").unwrap();
        age(&target.join("in/both.txt"), 1000);
        age(&data.join("in/old.txt"), 1000);
        Self {
            _dir: dir,
            backend,
            target,
            data,
        }
    }

    fn restore(&self, answer: &Answer) -> Outcome {
        let registry = registry_with(self.backend.clone());
        run_restore(registry, vec![item_location("one", &[])], Some(answer)).0
    }
}

#[test]
fn overwrite_merges_a_folder_and_removes_nothing_that_is_only_there() {
    let folders = Folders::new();
    assert_eq!(folders.restore(&Answer::Overwrite), Outcome::Ok);
    assert_eq!(
        tree(&folders.target),
        files(&[
            ("in/both.txt", "trashed, longer"),
            ("in/old.txt", "t"),
            ("kept.txt", "only here"),
            ("trashed.txt", "t"),
        ])
    );
    assert_eq!(folders.backend.ids(), Vec::<String>::new());
    assert!(!folders.data.exists());
}

#[test]
fn a_conditional_rule_decides_for_each_file_and_keeps_the_rest_in_the_trash() {
    // The answer, what is taken over `both` and `old`.
    for (answer, both, old) in [
        (Answer::OverwriteOlder, true, false),
        // "If smaller": what is there is replaced when it is the smaller one.
        (Answer::OverwriteSmaller, true, false),
        (Answer::OverwriteLarger, false, true),
    ] {
        let folders = Folders::new();
        let outcome = folders.restore(&answer);
        let name = if both { "old" } else { "both" };
        assert_eq!(
            outcome,
            Outcome::Partial {
                errors: Vec::new(),
                // Named by where it was, not by its record in the trash.
                skipped: vec![Location::local(
                    folders.target.join("in").join(format!("{name}.txt"))
                )],
                links: crate::jobs::LeftOutLinks::default(),
            },
            "{answer:?}"
        );
        let there = tree(&folders.target);
        assert_eq!(
            there["in/both.txt"] == "trashed, longer",
            both,
            "{answer:?}"
        );
        assert_eq!(there["in/old.txt"] == "t", old, "{answer:?}");
        assert_eq!(there["kept.txt"], "only here");
        assert_eq!(there["trashed.txt"], "t");
        // Only what was kept is left in the trash, still restorable.
        assert_eq!(folders.backend.ids(), ["one"]);
        assert_eq!(
            tree(&folders.data).keys().collect::<Vec<_>>(),
            [&format!("in/{name}.txt")],
            "{answer:?}"
        );
        assert_eq!(folders.restore(&Answer::Overwrite), Outcome::Ok);
        assert_eq!(folders.backend.ids(), Vec::<String>::new());
        assert_eq!(tree(&folders.target).len(), 4);
    }
}

#[test]
fn a_file_and_a_folder_never_replace_each_other() {
    for trashed_folder in [false, true] {
        for answer in [
            Answer::Overwrite,
            Answer::OverwriteOlder,
            Answer::OverwriteSmaller,
            Answer::OverwriteLarger,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let backend = FakeTrash::new(&dir.path().join("bin"));
            let target = dir.path().join("home/thing");
            let inner = if trashed_folder { "a" } else { "" };
            backend.put(
                "one",
                target.to_str().unwrap(),
                &[(inner, "trashed")],
                trashed_folder,
            );
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            if trashed_folder {
                fs::write(&target, "mine").unwrap();
            } else {
                fs::create_dir(&target).unwrap();
                fs::write(target.join("mine"), "mine").unwrap();
            }
            let (outcome, _) = run_restore(
                registry_with(backend.clone()),
                vec![item_location("one", &[])],
                Some(&answer),
            );
            assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
            assert_eq!(backend.ids(), ["one"], "{answer:?}");
            let mine = if trashed_folder {
                target.clone()
            } else {
                target.join("mine")
            };
            assert_eq!(fs::read_to_string(mine).unwrap(), "mine", "{answer:?}");
        }
    }
}

#[test]
fn a_replaced_file_stays_until_the_restored_one_is_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let backend = FakeTrash::new(&dir.path().join("bin"));
    let target = dir.path().join("home/a.txt");
    backend.put("one", target.to_str().unwrap(), &[("", "trashed")], false);
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    fs::write(&target, "mine").unwrap();
    // The data is gone: the restore fails.
    fs::remove_file(dir.path().join("bin/files/one")).unwrap();
    let (outcome, _) = run_restore(
        registry_with(backend),
        vec![item_location("one", &[])],
        Some(&Answer::Overwrite),
    );
    assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
    assert_eq!(tree(target.parent().unwrap()), files(&[("a.txt", "mine")]));
}

#[cfg(unix)]
#[test]
fn links_are_merged_as_links_and_a_linked_folder_is_merged_into() {
    let dir = tempfile::tempdir().unwrap();
    let backend = FakeTrash::new(&dir.path().join("bin"));
    let target = dir.path().join("home/folder");
    backend.put("one", target.to_str().unwrap(), &[("f.txt", "t")], true);
    std::os::unix::fs::symlink("f.txt", dir.path().join("bin/files/one/link")).unwrap();
    let real = dir.path().join("home/real");
    fs::create_dir_all(&real).unwrap();
    fs::write(real.join("mine"), "mine").unwrap();
    std::os::unix::fs::symlink(&real, &target).unwrap();
    let (outcome, _) = run_restore(
        registry_with(backend.clone()),
        vec![item_location("one", &[])],
        Some(&Answer::Overwrite),
    );
    assert_eq!(outcome, Outcome::Ok);
    assert!(target.is_symlink() && real.join("link").is_symlink());
    assert_eq!(fs::read_to_string(real.join("mine")).unwrap(), "mine");
    assert_eq!(fs::read_to_string(real.join("f.txt")).unwrap(), "t");
    assert_eq!(backend.ids(), Vec::<String>::new());
}

fn undo_of(backend: &Arc<FakeTrash>, ids: &[String]) -> Journal {
    let recorder = UndoRecorder::new();
    for id in ids {
        let item = backend.find(id).unwrap().unwrap();
        recorder.trashed(
            &Location::local(item.original_path),
            &item_location(id, &[]),
        );
    }
    let (action, steps) = recorder.take().unwrap();
    let mut journal = Journal::new();
    journal.push(action, steps);
    journal
}

#[test]
fn undo_lists_the_trash_once_and_still_notices_what_left_it() {
    let dir = tempfile::tempdir().unwrap();
    let backend = FakeTrash::new(&dir.path().join("bin"));
    let ids: Vec<String> = (0..20).map(|n| format!("item{n}")).collect();
    for id in &ids {
        let original = dir.path().join("home").join(id);
        backend.put(id, original.to_str().unwrap(), &[("", "x")], false);
    }
    fs::create_dir(dir.path().join("home")).unwrap();
    let mut journal = undo_of(&backend, &ids);
    // Emptied out of the trash before the undo.
    backend
        .purge(&backend.find("item7").unwrap().unwrap())
        .unwrap();
    backend.lists.store(0, Ordering::Relaxed);
    let (entry, undo, report) = journal.undo_last().unwrap();
    let manager =
        JobManager::with_services(1, registry_with(backend.clone()), Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let job = manager.submit(undo);
    let mut counts = Vec::new();
    let outcome = loop {
        match events.recv_timeout(EVENT_WAIT).unwrap() {
            JobEvent::Progress { progress, .. } => {
                assert!(progress.files_done <= progress.files_total);
                counts.push((progress.files_done, progress.files_total));
            }
            JobEvent::State {
                id,
                state: JobState::Finished(outcome),
            } if id == job => break outcome,
            _ => {}
        }
    };
    assert_eq!(backend.lists.load(Ordering::Relaxed), 1);
    let Outcome::Partial { errors, .. } = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(errors.len(), 1);
    let gone = if cfg!(windows) {
        "“item7” is no longer in the Recycle Bin"
    } else {
        "“item7” is no longer in the trash"
    };
    assert_eq!(errors[0].message, gone);
    assert!(counts.iter().all(|&(_, total)| total == 20), "{counts:?}");
    journal.settle(entry, &report);
    assert_eq!(journal.len(), 0);
    assert_eq!(tree(&dir.path().join("home")).len(), 19);
    assert!(report.states().contains(&StepState::Dropped));
}

#[test]
fn a_restore_of_many_items_lists_the_trash_once() {
    let dir = tempfile::tempdir().unwrap();
    let backend = FakeTrash::new(&dir.path().join("bin"));
    let ids: Vec<String> = (0..10).map(|n| format!("item{n}")).collect();
    for id in &ids {
        let original = dir.path().join("home").join(id);
        backend.put(id, original.to_str().unwrap(), &[("", "x")], false);
    }
    let sources = ids.iter().map(|id| item_location(id, &[])).collect();
    let (outcome, _) = run_restore(registry_with(backend.clone()), sources, None);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(backend.lists.load(Ordering::Relaxed), 1);
}

#[test]
fn an_item_that_leaves_after_the_listing_is_noticed() {
    let dir = tempfile::tempdir().unwrap();
    let backend = FakeTrash::new(&dir.path().join("bin"));
    for id in ["a", "b"] {
        let original = dir.path().join(id);
        backend.put(id, original.to_str().unwrap(), &[("", "x")], false);
    }
    let vfs = TrashVfs::new(backend.clone()).for_job().unwrap();
    vfs.stat(&item_location("a", &[])).unwrap();
    // Taken by someone else, not through this view.
    fs::remove_file(dir.path().join("bin/files/b")).unwrap();
    assert!(
        vfs.stat(&item_location("b", &[]))
            .unwrap_err()
            .is_not_found()
    );
    assert_eq!(backend.lists.load(Ordering::Relaxed), 1);
}

#[test]
fn undo_is_cancelled_between_items() {
    let dir = tempfile::tempdir().unwrap();
    let backend = FakeTrash::new(&dir.path().join("bin"));
    let ids: Vec<String> = (0..10).map(|n| format!("item{n}")).collect();
    for id in &ids {
        let original = dir.path().join(id);
        backend.put(id, original.to_str().unwrap(), &[("", "x")], false);
    }
    // Undo goes from the newest; this one asks.
    fs::write(dir.path().join("item6"), "taken").unwrap();
    let mut journal = undo_of(&backend, &ids);
    let (entry, undo, report) = journal.undo_last().unwrap();
    let manager =
        JobManager::with_services(1, registry_with(backend.clone()), Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let job = manager.submit(undo);
    let outcome = loop {
        match events.recv_timeout(EVENT_WAIT).unwrap() {
            JobEvent::Question { reply, .. } => {
                manager.cancel(job);
                // The cancelled job may have stopped waiting already.
                let _ = reply.send(Answer::Skip);
            }
            JobEvent::State {
                id,
                state: JobState::Finished(outcome),
            } if id == job => break outcome,
            _ => {}
        }
    };
    assert_eq!(outcome, Outcome::Cancelled);
    assert_eq!(backend.ids().len(), 7);
    journal.settle(entry, &report);
    assert_eq!(journal.last().unwrap().items(), 7);
}

#[test]
fn a_typed_name_that_is_taken_is_not_written_over() {
    let dir = tempfile::tempdir().unwrap();
    let backend = FakeTrash::new(&dir.path().join("bin"));
    let home = dir.path().join("home");
    backend.put(
        "one",
        home.join("a.txt").to_str().unwrap(),
        &[("", "trashed")],
        false,
    );
    fs::create_dir_all(&home).unwrap();
    fs::write(home.join("a.txt"), "mine").unwrap();
    fs::write(home.join("b.txt"), "other").unwrap();
    let (outcome, _) = run_restore(
        registry_with(backend.clone()),
        vec![item_location("one", &[])],
        Some(&Answer::Rename("b.txt".to_owned())),
    );
    assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
    assert_eq!(backend.ids(), ["one"]);
    assert_eq!(tree(&home), files(&[("a.txt", "mine"), ("b.txt", "other")]));
}

/// The folder the item goes back to is on another file system than the trash:
/// what comes out is open to nobody it was closed to.
#[cfg(target_os = "linux")]
#[test]
fn a_restore_to_another_file_system_keeps_permissions_and_times() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let dir = tempfile::tempdir().unwrap();
    let there = tempfile::tempdir_in("/dev/shm").unwrap();
    let device = |path: &Path| fs::metadata(path).unwrap().dev();
    assert_ne!(device(dir.path()), device(there.path()));
    let folder = there.path().join("private");
    // Restored as a whole, then merged into a folder that is there.
    for merged in [false, true] {
        let backend = FakeTrash::new(&dir.path().join("bin"));
        let files = [("in/key", "secret"), ("in/tool", "x")];
        backend.put("one", folder.to_str().unwrap(), &files, true);
        let note = there.path().join(if merged { "b" } else { "a" });
        backend.put("two", note.to_str().unwrap(), &[("", "note")], false);
        let data = dir.path().join("bin/files");
        let wanted = [
            ("in/key", 0o600),
            ("in/tool", 0o750),
            ("in", 0o700),
            ("", 0o711),
        ];
        for (path, mode) in wanted {
            let path = data.join("one").join(path);
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        }
        fs::set_permissions(data.join("two"), fs::Permissions::from_mode(0o640)).unwrap();
        age(&data.join("two"), 1000);
        let time = fs::metadata(data.join("two")).unwrap().mtime();
        if merged {
            fs::remove_dir_all(folder.join("in")).unwrap();
        }
        let sources = vec![item_location("one", &[]), item_location("two", &[])];
        let (outcome, _) = run_restore(
            registry_with(backend.clone()),
            sources,
            Some(&Answer::Overwrite),
        );
        assert_eq!(outcome, Outcome::Ok);
        for (path, mode) in wanted {
            let found = fs::metadata(folder.join(path)).unwrap().mode() & 0o7777;
            assert_eq!(found, mode, "{path}, merged: {merged}");
        }
        let restored = fs::metadata(&note).unwrap();
        assert_eq!((restored.mode() & 0o7777, restored.mtime()), (0o640, time));
        assert_eq!(backend.ids(), Vec::<String>::new());
    }
}

use std::fs;
use std::sync::Mutex;
use std::time::Duration;

use super::*;
use crate::jobs::{Answer, JobEvent, JobManager, JobQuestion, JobState, Outcome};
use crate::policy::{DenialCode, FsOperation, check};
use crate::{BasicPlatform, OpContext, VfsRegistry};

/// How long to wait for what must come: long enough for a busy computer.
const EVENT_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

/// A trash in a temporary folder: item `n` has its data in `files/<n>`.
struct FakeTrash {
    root: PathBuf,
    items: Mutex<Vec<TrashItem>>,
    /// How often the trash was listed.
    lists: std::sync::atomic::AtomicUsize,
    /// How often an item was asked for as it is itself.
    asked: std::sync::atomic::AtomicUsize,
    /// Its data cannot be renamed out: it is on another file system.
    other_device: std::sync::atomic::AtomicBool,
}

impl FakeTrash {
    fn new(root: &Path) -> Arc<Self> {
        fs::create_dir_all(root.join("files")).unwrap();
        Arc::new(Self {
            root: root.to_path_buf(),
            items: Mutex::new(Vec::new()),
            lists: std::sync::atomic::AtomicUsize::new(0),
            asked: std::sync::atomic::AtomicUsize::new(0),
            other_device: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// Puts a file or folder (with `inner` files) in the trash as if it had been
    /// deleted from `original`.
    fn put(&self, id: &str, original: &str, inner: &[(&str, &str)], is_dir: bool) {
        let data = self.root.join("files").join(id);
        if is_dir {
            fs::create_dir_all(&data).unwrap();
            for (name, text) in inner {
                let file = data.join(name);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, text).unwrap();
            }
        } else {
            fs::write(&data, inner[0].1).unwrap();
        }
        let original = PathBuf::from(original);
        self.items.lock().unwrap().push(TrashItem {
            id: id.to_owned(),
            name: original.file_name().unwrap().to_owned(),
            original_path: original,
            deleted: Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
            size: (!is_dir).then(|| fs::metadata(&data).unwrap().len()),
            is_dir,
            link: None,
        });
    }

    fn ids(&self) -> Vec<String> {
        self.items
            .lock()
            .unwrap()
            .iter()
            .map(|item| item.id.clone())
            .collect()
    }
}

impl TrashBackend for FakeTrash {
    fn change_stamp(&self) -> Option<(u64, SystemTime)> {
        Some((7, UNIX_EPOCH))
    }

    fn list(&self) -> Result<Vec<TrashItem>, VfsError> {
        self.lists
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(self.items.lock().unwrap().clone())
    }

    fn stamp(&self, item: &TrashItem) -> Option<RecordStamp> {
        let data = fs::symlink_metadata(self.root.join("files").join(&item.id)).ok()?;
        Some(RecordStamp {
            file: 0,
            modified: UNIX_EPOCH,
            len: u64::from(data.is_dir()),
        })
    }

    fn content(&self, item: &TrashItem) -> Option<Location> {
        Some(Location::Local(self.root.join("files").join(&item.id)))
    }

    fn own_entry(&self, item: &TrashItem) -> Option<Entry> {
        self.asked
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        LocalVfs.stat(&self.content(item)?).ok()
    }

    fn restore(&self, item: &TrashItem, destination: &Path) -> Result<(), VfsError> {
        if self.other_device.load(std::sync::atomic::Ordering::Relaxed) {
            // EXDEV.
            let error = std::io::Error::from_raw_os_error(18);
            return Err(VfsError::from_io(&destination.display(), error));
        }
        fs::rename(self.root.join("files").join(&item.id), destination)
            .map_err(|e| VfsError::from_io(&destination.display(), e))?;
        self.items
            .lock()
            .unwrap()
            .retain(|other| other.id != item.id);
        Ok(())
    }

    fn purge(&self, item: &TrashItem) -> Result<(), VfsError> {
        let data = self.root.join("files").join(&item.id);
        if data.is_dir() {
            fs::remove_dir_all(data).unwrap();
        } else {
            fs::remove_file(data).unwrap();
        }
        self.items
            .lock()
            .unwrap()
            .retain(|other| other.id != item.id);
        Ok(())
    }
}

fn registry_with(backend: Arc<FakeTrash>) -> Arc<VfsRegistry> {
    let registry = Arc::new(VfsRegistry::default());
    registry.register_scheme(SCHEME, Arc::new(TrashVfs::new(backend)));
    registry
}

/// A POSIX-style absolute path as the current platform spells it: Windows
/// paths need a drive to be absolute.
fn abs(path: &str) -> String {
    if cfg!(windows) && path.starts_with('/') {
        format!("C:{path}")
    } else {
        path.to_owned()
    }
}

fn item(id: &str, original: &str) -> TrashItem {
    TrashItem {
        id: id.to_owned(),
        name: Path::new(original)
            .file_name()
            .unwrap_or_default()
            .to_owned(),
        original_path: PathBuf::from(original),
        deleted: None,
        size: None,
        is_dir: false,
        link: None,
    }
}

#[test]
fn original_paths_are_vetted() {
    let table: &[(&str, Result<&str, OriginalPathError>)] = &[
        ("/home/user/report.txt", Ok("/home/user/report.txt")),
        ("/home//user/./report.txt", Ok("/home/user/report.txt")),
        ("/home/user/dir/", Ok("/home/user/dir")),
        ("report.txt", Err(OriginalPathError::NotAbsolute)),
        ("home/user/report.txt", Err(OriginalPathError::NotAbsolute)),
        ("./report.txt", Err(OriginalPathError::NotAbsolute)),
        ("", Err(OriginalPathError::NoName)),
        ("/", Err(OriginalPathError::NoName)),
        (
            "/home/../etc/passwd",
            Err(OriginalPathError::ParentComponent),
        ),
        ("/home/user/..", Err(OriginalPathError::ParentComponent)),
        ("/../x", Err(OriginalPathError::ParentComponent)),
        (
            "/home/user/a/../../b",
            Err(OriginalPathError::ParentComponent),
        ),
        ("/home/user/a\0b", Err(OriginalPathError::NullByte)),
    ];
    for (path, expected) in table {
        assert_eq!(
            validate_original(Path::new(&abs(path))),
            expected.clone().map(|ok| PathBuf::from(abs(ok))),
            "{path:?}"
        );
    }
}

#[test]
fn a_restore_plan_keeps_every_item_with_its_own_verdict() {
    let items = [
        item("a", &abs("/home/user/a.txt")),
        item("b", "relative/b.txt"),
        item("c", &abs("/tmp/../etc/c")),
    ];
    let plan = plan_restore(&items);
    assert_eq!(plan.len(), 3);
    assert_eq!(plan[0].target, Ok(PathBuf::from(abs("/home/user/a.txt"))));
    assert_eq!(plan[1].target, Err(OriginalPathError::NotAbsolute));
    assert_eq!(plan[2].target, Err(OriginalPathError::ParentComponent));
    assert_eq!(
        plan.iter().map(|step| step.id.as_str()).collect::<Vec<_>>(),
        ["a", "b", "c"]
    );
}

#[test]
fn trash_locations_round_trip_odd_ids_and_names() {
    for id in ["plain", "with space", "a/b", "ünï", "100%", "x?y#z"] {
        let rest = [OsString::from("sub dir"), OsString::from("f%le.txt")];
        let location = item_location(id, &rest);
        let parsed = parse(&location).unwrap();
        assert_eq!(parsed.id.as_deref(), Some(id));
        assert_eq!(parsed.rest, rest);
        assert!(is_trash(&location));
    }
    assert_eq!(
        parse(&root()),
        Some(TrashPath {
            id: None,
            rest: Vec::new()
        })
    );
    assert!(parse(&Location::local("/tmp")).is_none());
    assert!(!is_trash(&Location::Remote {
        uri: "sftp://host/".into()
    }));
}

#[test]
fn the_listing_carries_original_location_path_and_deletion_date() {
    let dir = tempfile::tempdir().unwrap();
    let backend = FakeTrash::new(dir.path());
    backend.put("one", "/home/user/docs/report.txt", &[("", "hello")], false);
    backend.put(
        "two",
        "/home/user/photos",
        &[("a/b.jpg", "x"), ("c.jpg", "y")],
        true,
    );
    let registry = registry_with(backend);
    let vfs = registry.resolve(&root());
    let mut entries = Vec::new();
    vfs.read_dir(&root(), &CancelToken::default(), &mut |batch| {
        entries.extend(batch);
    })
    .unwrap();
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    assert_eq!(entries.len(), 2);
    let photos = &entries[0];
    assert_eq!(photos.name, "photos");
    assert!(photos.is_dir());
    assert_eq!(photos.size, None);
    let report = &entries[1];
    assert_eq!(report.name, "report.txt");
    assert_eq!(report.size, Some(5));
    assert_eq!(
        report.property(APP_TRASH_ORIGIN),
        Some(PropertyValue::text("/home/user/docs"))
    );
    assert_eq!(
        report.property(APP_TRASH_PATH),
        Some(PropertyValue::text("/home/user/docs/report.txt"))
    );
    assert_eq!(
        report.property(APP_TRASH_DELETED),
        Some(PropertyValue::Time(
            UNIX_EPOCH + Duration::from_secs(1_700_000_000)
        ))
    );
    // The location names the item, not the file it was.
    assert_eq!(report.location, item_location("one", &[]));
}

#[test]
fn folders_in_the_trash_can_be_browsed_and_read_but_not_changed() {
    let dir = tempfile::tempdir().unwrap();
    let backend = FakeTrash::new(dir.path());
    backend.put(
        "two",
        "/home/user/photos",
        &[("a/b.jpg", "bee"), ("c.jpg", "sea")],
        true,
    );
    let registry = registry_with(backend);
    let folder = item_location("two", &[]);
    let vfs = registry.resolve(&folder);

    let mut names = Vec::new();
    vfs.read_dir(&folder, &CancelToken::default(), &mut |batch| {
        names.extend(batch.into_iter().map(|e| (e.name, e.location)));
    })
    .unwrap();
    names.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(names[0].0, "a");
    assert_eq!(names[0].1, item_location("two", &[OsString::from("a")]));
    assert_eq!(names[1].0, "c.jpg");

    let nested = item_location("two", &["a".into(), "b.jpg".into()]);
    let mut text = String::new();
    std::io::Read::read_to_string(&mut vfs.open_read(&nested).unwrap(), &mut text).unwrap();
    assert_eq!(text, "bee");
    let stat = vfs.stat(&nested).unwrap();
    assert_eq!(stat.location, nested);
    assert_eq!(stat.name, "b.jpg");

    assert!(vfs.remove(&nested, true).is_err());
    assert!(
        vfs.create_dir(&item_location("two", &["new".into()]))
            .is_err()
    );
    assert!(vfs.open_write(&nested, WriteOpts).is_err());
    assert!(
        vfs.rename(&nested, &Location::local(dir.path().join("out")))
            .is_err()
    );
    assert!(matches!(
        vfs.stat(&item_location("missing", &[])),
        Err(VfsError::NotFound(_))
    ));
}

#[test]
fn the_policy_allows_taking_things_out_and_refuses_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let backend = FakeTrash::new(dir.path());
    backend.put("one", "/home/user/a.txt", &[("", "a")], false);
    backend.put("two", "/home/user/d", &[("x", "x")], true);
    let registry = registry_with(backend);
    let local = Location::local(dir.path());
    let item = item_location("one", &[]);
    let nested = item_location("two", &["x".into()]);

    // In the trash: restore, empty, delete, copy out.
    for op in [FsOperation::Restore, FsOperation::Delete, FsOperation::Copy] {
        assert!(
            registry
                .check(op, std::slice::from_ref(&item), None)
                .is_ok(),
            "{op:?}"
        );
    }
    assert!(
        registry
            .check(FsOperation::EmptyTrash, &[root()], None)
            .is_ok()
    );

    // Not inside a trashed folder, and not outside the trash.
    let denied = registry
        .check(FsOperation::Restore, std::slice::from_ref(&nested), None)
        .unwrap_err();
    assert!(
        matches!(denied.code, DenialCode::MissingCapability(_)),
        "{denied:?}"
    );
    assert!(
        registry
            .check(FsOperation::Delete, &[nested], None)
            .is_err()
    );
    let outside = registry
        .check(FsOperation::Restore, std::slice::from_ref(&local), None)
        .unwrap_err();
    assert_eq!(
        outside.code,
        DenialCode::MissingCapability(VfsCaps::TRASH_BIN)
    );
    assert_eq!(
        outside.reason,
        crate::i18n::gettext("This works only in the trash")
    );
    assert!(
        registry
            .check(FsOperation::EmptyTrash, std::slice::from_ref(&local), None)
            .is_err()
    );

    // Nothing goes into the trash, nothing is renamed or created in it.
    for op in [FsOperation::Copy, FsOperation::Move] {
        let denied = registry
            .check(op, std::slice::from_ref(&local), Some(&root()))
            .unwrap_err();
        assert_eq!(
            denied.reason,
            crate::i18n::gettext("Items in the trash can only be restored, copied out or deleted"),
            "{op:?}"
        );
    }
    for op in [
        FsOperation::Rename,
        FsOperation::CreateDir,
        FsOperation::CreateFile,
        FsOperation::Trash,
    ] {
        let info = registry.info(&root());
        let denied = check(op, &OpContext::at(&info)).unwrap_err();
        assert!(
            matches!(denied.code, DenialCode::MissingCapability(_)),
            "{op:?}"
        );
    }
}

fn run_restore(
    registry: Arc<VfsRegistry>,
    sources: Vec<Location>,
    answer: Option<&Answer>,
) -> (Outcome, Vec<JobQuestion>) {
    let manager = JobManager::with_services(1, registry, Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(crate::ops::Restore::new(sources));
    let mut questions = Vec::new();
    loop {
        match events.recv_timeout(EVENT_WAIT).unwrap() {
            JobEvent::Question {
                question, reply, ..
            } => {
                questions.push(question);
                reply
                    .send(answer.cloned().unwrap_or(Answer::Abort))
                    .unwrap();
            }
            JobEvent::State {
                id: event,
                state: JobState::Finished(outcome),
            } if event == id => return (outcome, questions),
            _ => {}
        }
    }
}

#[test]
fn restore_recreates_missing_folders_and_moves_the_data_back() {
    let dir = tempfile::tempdir().unwrap();
    let backend = FakeTrash::new(&dir.path().join("bin"));
    let home = dir.path().join("home");
    let original = home.join("gone/deep/report.txt");
    backend.put("one", original.to_str().unwrap(), &[("", "text")], false);
    let folder = home.join("folder");
    backend.put(
        "two",
        folder.to_str().unwrap(),
        &[("in/side.txt", "s")],
        true,
    );
    let registry = registry_with(backend.clone());
    let (outcome, questions) = run_restore(
        registry,
        vec![item_location("one", &[]), item_location("two", &[])],
        None,
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(questions.len(), 0);
    assert_eq!(fs::read_to_string(original).unwrap(), "text");
    assert_eq!(fs::read_to_string(folder.join("in/side.txt")).unwrap(), "s");
    assert_eq!(backend.ids(), Vec::<String>::new());
}

#[test]
fn a_taken_name_asks_and_nothing_is_overwritten_without_an_answer() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let target = home.join("a.txt");
    for (answer, trash_left, files) in [
        (None, true, vec![("a.txt", "mine")]),
        (Some(Answer::Skip), true, vec![("a.txt", "mine")]),
        (
            Some(Answer::Rename(String::new())),
            false,
            vec![("a (1).txt", "trashed"), ("a.txt", "mine")],
        ),
        (
            Some(Answer::Rename("b.txt".to_owned())),
            false,
            vec![("a.txt", "mine"), ("b.txt", "trashed")],
        ),
        (Some(Answer::Overwrite), false, vec![("a.txt", "trashed")]),
    ] {
        fs::remove_dir_all(&home).unwrap();
        fs::create_dir_all(&home).unwrap();
        fs::write(&target, "mine").unwrap();
        let backend = FakeTrash::new(&dir.path().join("bin"));
        backend.items.lock().unwrap().clear();
        backend.put("one", target.to_str().unwrap(), &[("", "trashed")], false);
        let registry = registry_with(backend.clone());
        let (outcome, questions) =
            run_restore(registry, vec![item_location("one", &[])], answer.as_ref());
        assert_eq!(questions.len(), 1, "{answer:?}");
        assert!(matches!(questions[0], JobQuestion::Conflict { .. }));
        if answer.is_none() {
            assert_eq!(outcome, Outcome::Cancelled);
        }
        assert_eq!(!backend.ids().is_empty(), trash_left, "{answer:?}");
        let mut found: Vec<_> = fs::read_dir(&home)
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                (
                    e.file_name().to_string_lossy().into_owned(),
                    fs::read_to_string(e.path()).unwrap(),
                )
            })
            .collect();
        found.sort();
        let expected: Vec<_> = files
            .into_iter()
            .map(|(n, t)| (n.to_owned(), t.to_owned()))
            .collect();
        assert_eq!(found, expected, "{answer:?}");
    }
}

#[test]
fn unsafe_original_paths_are_refused_per_item_and_the_others_restored() {
    let dir = tempfile::tempdir().unwrap();
    let backend = FakeTrash::new(&dir.path().join("bin"));
    let good = dir.path().join("home/good.txt");
    backend.put("bad1", "relative/evil.txt", &[("", "1")], false);
    backend.put(
        "bad2",
        &format!("{}/../escape.txt", dir.path().display()),
        &[("", "2")],
        false,
    );
    backend.put("good", good.to_str().unwrap(), &[("", "3")], false);
    let registry = registry_with(backend.clone());
    let (outcome, questions) = run_restore(
        registry,
        vec![
            item_location("bad1", &[]),
            item_location("bad2", &[]),
            item_location("good", &[]),
        ],
        None,
    );
    assert_eq!(questions.len(), 0);
    let Outcome::Partial { errors, .. } = outcome else {
        panic!("expected a partial outcome, got {outcome:?}");
    };
    assert_eq!(errors.len(), 2);
    assert_eq!(errors[0].location, item_location("bad1", &[]));
    assert_eq!(
        errors[0].message,
        "The original location is not an absolute path"
    );
    assert_eq!(errors[1].message, "The original location contains “..”");
    assert_eq!(fs::read_to_string(good).unwrap(), "3");
    assert!(!dir.path().join("relative").exists());
    assert!(!dir.path().parent().unwrap().join("escape.txt").exists());
    assert_eq!(backend.ids(), ["bad1", "bad2"]);
}

#[test]
fn deleting_trash_items_removes_them_for_good() {
    let dir = tempfile::tempdir().unwrap();
    let backend = FakeTrash::new(dir.path());
    backend.put("one", "/home/user/a.txt", &[("", "a")], false);
    backend.put("two", "/home/user/d", &[("x", "x")], true);
    let registry = registry_with(backend.clone());
    let manager = JobManager::with_services(1, registry, Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(crate::ops::Delete::permanent(vec![
        item_location("one", &[]),
        item_location("two", &[]),
    ]));
    let outcome = loop {
        match events.recv_timeout(EVENT_WAIT).unwrap() {
            JobEvent::State {
                id: event,
                state: JobState::Finished(outcome),
            } if event == id => break outcome,
            _ => {}
        }
    };
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(backend.ids(), Vec::<String>::new());
    assert!(!dir.path().join("files/two").exists());
}

/// Emptying a very full trash: nothing is asked about each item before the first
/// one goes, and one that left since it was listed is still reported.
#[test]
fn deleting_many_trash_items_asks_about_none_first() {
    let dir = tempfile::tempdir().unwrap();
    let backend = FakeTrash::new(dir.path());
    for id in ["a", "b", "c"] {
        backend.put(id, &abs(&format!("/home/user/{id}")), &[("", id)], false);
    }
    let manager = JobManager::with_services(1, registry_with(backend.clone()), {
        Arc::new(BasicPlatform)
    });
    let events = manager.subscribe();
    let job = manager.submit(crate::ops::Delete::permanent(
        ["a", "gone", "b", "c"]
            .map(|id| item_location(id, &[]))
            .to_vec(),
    ));
    let mut counts = Vec::new();
    let outcome = loop {
        match events.recv_timeout(Duration::from_secs(20)).unwrap() {
            JobEvent::Progress { progress, .. } => {
                counts.push((progress.files_done, progress.files_total));
            }
            JobEvent::Question { reply, .. } => reply.send(Answer::Skip).unwrap(),
            JobEvent::State {
                id,
                state: JobState::Finished(outcome),
            } if id == job => break outcome,
            JobEvent::State { .. } => {}
        }
    };
    assert!(
        matches!(&outcome, Outcome::Partial { errors, .. } if errors.len() == 1),
        "{outcome:?}"
    );
    assert_eq!(backend.ids(), Vec::<String>::new());
    assert_eq!(counts.last(), Some(&(4, 4)));
    assert_eq!(backend.asked.load(std::sync::atomic::Ordering::Relaxed), 0);
    assert_eq!(backend.lists.load(std::sync::atomic::Ordering::Relaxed), 1);
}

#[test]
fn short_names_title_the_trash_and_what_is_below_it() {
    assert_eq!(short_name(&root()), None);
    assert_eq!(
        short_name(&item_location(
            "/home/u/.local/share/Trash/info/photos.2.trashinfo",
            &[]
        )),
        Some("photos.2".to_owned())
    );
    assert_eq!(
        short_name(&item_location("one", &["a".into(), "deep dir".into()])),
        Some("deep dir".to_owned())
    );
}

#[test]
fn breadcrumbs_list_the_item_and_the_folders_below_it() {
    assert_eq!(breadcrumb(&root()), Some(Vec::new()));
    assert_eq!(
        breadcrumb(&item_location("x/info/Photos.trashinfo", &[])),
        Some(vec!["Photos".to_owned()])
    );
    assert_eq!(
        breadcrumb(&item_location("Photos", &["2020".into(), "raw".into()])),
        Some(vec![
            "Photos".to_owned(),
            "2020".to_owned(),
            "raw".to_owned()
        ])
    );
    assert_eq!(breadcrumb(&Location::local("/tmp")), None);
}

#[test]
fn the_parent_of_a_trash_location_stays_in_the_trash() {
    let parent = crate::parent_location;
    assert_eq!(parent(&root()), None);
    assert_eq!(parent(&item_location("one", &[])), Some(root()));
    assert_eq!(
        parent(&item_location("one", &["a".into(), "b".into()])),
        Some(item_location("one", &["a".into()]))
    );
}

mod merge_tests;
#[cfg(target_os = "linux")]
mod own_attributes_tests;
mod taken_name_tests;

/// A change inside a trashed folder leaves the records alone, so the stamp of the
/// trash says nothing about it and the folder is read again.
#[test]
fn only_the_list_of_the_trash_has_a_stamp() {
    let dir = tempfile::tempdir().unwrap();
    let backend = FakeTrash::new(dir.path());
    backend.put("1", "/home/user/album", &[("a", "x")], true);
    let vfs = TrashVfs::new(backend);
    assert!(vfs.change_stamp(&root()).is_some());
    assert!(vfs.change_stamp(&item_location("1", &[])).is_none());
}

#[test]
fn a_failed_restore_names_the_item_by_where_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let backend = FakeTrash::new(&dir.path().join("bin"));
    // A file where the folder of the original place should be.
    let blocker = dir.path().join("blocker");
    fs::write(&blocker, "x").unwrap();
    let original = blocker.join("lost.txt");
    backend.put("123", original.to_str().unwrap(), &[("", "1")], false);
    let registry = registry_with(backend);
    let (outcome, _) = run_restore(registry, vec![item_location("123", &[])], None);
    let Outcome::Partial { errors, .. } = outcome else {
        panic!("expected a partial outcome, got {outcome:?}");
    };
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0].location, Location::Local(original));
    assert!(
        !errors[0].message.contains("trash:"),
        "{}",
        errors[0].message
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_restore_that_cannot_write_its_copy_leaves_the_trash_and_what_is_there() {
    use crate::fileops::fault::{Action, Point, arm};

    for taken in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let backend = FakeTrash::new(&dir.path().join("bin"));
        let target = dir.path().join("home/file");
        backend.put("one", target.to_str().unwrap(), &[("", "trashed")], false);
        backend
            .other_device
            .store(true, std::sync::atomic::Ordering::Relaxed);
        fs::create_dir_all(dir.path().join("home")).unwrap();
        if taken {
            fs::write(&target, "mine").unwrap();
        }
        // EIO.
        let _sync = arm(dir.path(), Point::Sync, 1, Action::Fail(5));
        let registry = registry_with(backend.clone());
        let (outcome, _) = run_restore(
            registry,
            vec![item_location("one", &[])],
            Some(&Answer::Overwrite),
        );
        assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
        assert_eq!(backend.ids(), ["one"], "{taken}");
        let data = dir.path().join("bin/files/one");
        assert_eq!(fs::read_to_string(data).unwrap(), "trashed");
        if taken {
            assert_eq!(fs::read_to_string(&target).unwrap(), "mine");
            assert_eq!(fs::read_dir(dir.path().join("home")).unwrap().count(), 1);
        }
    }
}

/// A backend that reads its items one batch after another.
struct Batched;

impl TrashBackend for Batched {
    fn list(&self) -> Result<Vec<TrashItem>, VfsError> {
        panic!("the listing waits for all items")
    }

    fn list_batches(
        &self,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<TrashItem>),
    ) -> Result<(), VfsError> {
        for id in ["a", "b"] {
            if cancel.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            sink(vec![item(id, &abs("/gone/name"))]);
        }
        Ok(())
    }

    fn content(&self, _item: &TrashItem) -> Option<Location> {
        None
    }

    fn restore(&self, _item: &TrashItem, _destination: &Path) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }

    fn purge(&self, _item: &TrashItem) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }
}

#[test]
fn the_listing_hands_over_each_batch_of_the_backend_and_can_be_stopped() {
    let vfs = TrashVfs::new(Arc::new(Batched));
    let mut batches = 0;
    vfs.read_dir(&root(), &CancelToken::default(), &mut |_| batches += 1)
        .unwrap();
    assert_eq!(batches, 2);

    let cancel = CancelToken::default();
    let mut batches = 0;
    let stopped = vfs.read_dir(&root(), &cancel, &mut |_| {
        batches += 1;
        cancel.cancel();
    });
    assert!(matches!(stopped, Err(VfsError::Cancelled)), "{stopped:?}");
    assert_eq!(batches, 1);
}

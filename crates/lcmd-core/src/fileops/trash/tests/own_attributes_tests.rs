//! Copies and moves out of the trash keep what the item had, not what its
//! deletion says (Unix permissions, so not on Windows).

use std::io::Read;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::SystemTime;

use super::*;
use crate::jobs::Operation;
use crate::ops::{Copy, CopyOptions, Move, MoveOptions};
use crate::vfs::ReadSeek;
use crate::{ConflictPolicy, Mask};

/// The time of what the tests put in the trash, before its deletion.
const OWN: u64 = 1_500_000_000;
const DELETED: u64 = 1_700_000_000;

fn at(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

fn set(path: &Path, mode: u32, modified: u64) {
    fs::File::open(path)
        .unwrap()
        .set_modified(at(modified))
        .unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn look(path: &Path) -> (u32, i64) {
    let metadata = fs::symlink_metadata(path).unwrap();
    (metadata.mode() & 0o7777, metadata.mtime())
}

/// A trash with the private file `key` and the private folder `safe` (with the
/// file `note` in it), and two places to copy to.
struct Case {
    dir: tempfile::TempDir,
    /// On another file system than the trash.
    elsewhere: tempfile::TempDir,
    backend: Arc<FakeTrash>,
}

impl Case {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir_in("/dev/shm").unwrap();
        let device = |path: &Path| fs::metadata(path).unwrap().dev();
        assert_ne!(device(dir.path()), device(elsewhere.path()));
        let backend = FakeTrash::new(&dir.path().join("bin"));
        backend.put("one", "/home/user/key", &[("", "secret")], false);
        backend.put("two", "/home/user/safe", &[("note", "text")], true);
        let data = dir.path().join("bin/files");
        set(&data.join("one"), 0o600, OWN);
        set(&data.join("two/note"), 0o640, OWN + 1);
        set(&data.join("two"), 0o700, OWN + 2);
        fs::create_dir(dir.path().join("here")).unwrap();
        Self {
            dir,
            elsewhere,
            backend,
        }
    }

    fn places(&self) -> [PathBuf; 2] {
        [
            self.dir.path().join("here"),
            self.elsewhere.path().to_path_buf(),
        ]
    }
}

fn transfer(moves: bool, sources: Vec<Location>, to: &Path, options: CopyOptions) -> Transfer {
    let target = Location::local(to);
    if moves {
        let mut operation = Move::new(sources, target);
        operation.options = MoveOptions {
            copy_options: options,
        };
        Transfer::Move(operation)
    } else {
        Transfer::Copy(Copy::with_options(sources, target, options))
    }
}

enum Transfer {
    Copy(Copy),
    Move(Move),
}

fn run(
    registry: Arc<VfsRegistry>,
    transfer: Transfer,
    answer: impl FnMut(&JobQuestion) -> Answer,
) -> Outcome {
    match transfer {
        Transfer::Copy(operation) => run_job(registry, operation, answer),
        Transfer::Move(operation) => run_job(registry, operation, answer),
    }
}

fn run_job(
    registry: Arc<VfsRegistry>,
    operation: impl Operation + 'static,
    mut answer: impl FnMut(&JobQuestion) -> Answer,
) -> Outcome {
    let manager = JobManager::with_services(1, registry, Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let job = manager.submit(operation);
    loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::Question {
                question, reply, ..
            } => reply.send(answer(&question)).unwrap(),
            JobEvent::State {
                id,
                state: JobState::Finished(outcome),
            } if id == job => return outcome,
            _ => {}
        }
    }
}

fn unasked(question: &JobQuestion) -> Answer {
    panic!("{question:?}")
}

fn items() -> Vec<Location> {
    vec![item_location("one", &[]), item_location("two", &[])]
}

fn keeping() -> CopyOptions {
    CopyOptions {
        preserve_permissions: true,
        preserve_times: true,
        ..CopyOptions::default()
    }
}

#[test]
fn what_leaves_the_trash_keeps_its_own_permissions_and_time() {
    for moves in [false, true] {
        for masked in [false, true] {
            let case = Case::new();
            for (index, place) in case.places().iter().enumerate() {
                if moves && index > 0 {
                    continue;
                }
                let options = CopyOptions {
                    mask: masked.then(|| Mask::parse("*").unwrap()),
                    ..keeping()
                };
                // A mask takes files out of folders, which the trash refuses.
                let sources = if moves && masked {
                    vec![item_location("one", &[])]
                } else {
                    items()
                };
                let count = sources.len();
                let job = transfer(moves, sources, place, options);
                let outcome = run(registry_with(case.backend.clone()), job, unasked);
                let what = format!("moves: {moves}, masked: {masked}, {}", place.display());
                assert_eq!(outcome, Outcome::Ok, "{what}");
                assert_eq!(look(&place.join("key")), (0o600, 1_500_000_000), "{what}");
                if count > 1 {
                    let (folder, note) = (place.join("safe"), place.join("safe/note"));
                    assert_eq!(look(&folder), (0o700, 1_500_000_002), "{what}");
                    assert_eq!(look(&note), (0o640, 1_500_000_001), "{what}");
                }
                assert_eq!(case.backend.ids().len(), if moves { 2 - count } else { 2 });
            }
        }
    }
}

#[test]
fn a_move_to_another_file_system_keeps_them_too() {
    let case = Case::new();
    let place = case.elsewhere.path();
    let job = transfer(true, items(), place, keeping());
    let outcome = run(registry_with(case.backend.clone()), job, unasked);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(look(&place.join("key")), (0o600, 1_500_000_000));
    assert_eq!(look(&place.join("safe")), (0o700, 1_500_000_002));
    assert_eq!(case.backend.ids(), Vec::<String>::new());
}

/// Without the option, as a copy of the same files from any other folder.
#[test]
fn without_the_option_they_are_as_in_any_copy() {
    let case = Case::new();
    let options = || CopyOptions {
        preserve_permissions: false,
        preserve_times: false,
        ..CopyOptions::default()
    };
    let [here, place] = case.places();
    let data = case.dir.path().join("bin/files");
    let ordinary = vec![
        Location::local(data.join("one")),
        Location::local(data.join("two")),
    ];
    let registry = registry_with(case.backend.clone());
    let started = SystemTime::now() - Duration::from_secs(5);
    let job = transfer(false, ordinary, &here, options());
    assert_eq!(run(registry.clone(), job, unasked), Outcome::Ok);
    let job = transfer(false, items(), &place, options());
    assert_eq!(run(registry, job, unasked), Outcome::Ok);
    for (ordinary, copy) in [("one", "key"), ("two", "safe"), ("two/note", "safe/note")] {
        let copy = place.join(copy);
        assert_eq!(look(&here.join(ordinary)).0, look(&copy).0, "{ordinary}");
        let modified = fs::metadata(&copy).unwrap().modified().unwrap();
        assert!(modified >= started, "{ordinary}: the time of the copy");
    }
}

/// Reads local files, and lets the test look before the second read of each.
struct Watched {
    reading: mpsc::SyncSender<()>,
    go_on: Arc<Mutex<mpsc::Receiver<()>>>,
}

struct WatchedReader {
    file: Box<dyn ReadSeek + Send>,
    reads: usize,
    reading: mpsc::SyncSender<()>,
    go_on: Arc<Mutex<mpsc::Receiver<()>>>,
}

impl Read for WatchedReader {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.reads += 1;
        if self.reads == 2 && self.reading.send(()).is_ok() {
            let _ = self.go_on.lock().unwrap().recv();
        }
        self.file.read(buffer)
    }
}

impl std::io::Seek for WatchedReader {
    fn seek(&mut self, position: std::io::SeekFrom) -> std::io::Result<u64> {
        self.file.seek(position)
    }
}

impl Vfs for Watched {
    fn capabilities(&self) -> VfsCaps {
        LocalVfs.capabilities()
    }

    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        LocalVfs.read_dir(location, cancel, sink)
    }

    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        LocalVfs.stat(location)
    }

    fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        Ok(Box::new(WatchedReader {
            file: LocalVfs.open_read(location)?,
            reads: 0,
            reading: self.reading.clone(),
            go_on: self.go_on.clone(),
        }))
    }

    fn open_write(
        &self,
        location: &Location,
        _opts: WriteOpts,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        Err(VfsError::PermissionDenied(location.to_string()))
    }

    fn create_dir(&self, location: &Location) -> Result<(), VfsError> {
        Err(VfsError::PermissionDenied(location.to_string()))
    }

    fn remove(&self, location: &Location, _recursive: bool) -> Result<(), VfsError> {
        Err(VfsError::PermissionDenied(location.to_string()))
    }

    fn rename(&self, from: &Location, _to: &Location) -> Result<(), VfsError> {
        Err(VfsError::PermissionDenied(from.to_string()))
    }
}

struct WatchedTrash {
    trash: Arc<FakeTrash>,
    files: Arc<Watched>,
}

impl TrashBackend for WatchedTrash {
    fn list(&self) -> Result<Vec<TrashItem>, VfsError> {
        self.trash.list()
    }

    fn content(&self, item: &TrashItem) -> Option<Location> {
        self.trash.content(item)
    }

    fn content_vfs(&self) -> Arc<dyn Vfs> {
        self.files.clone()
    }

    fn restore(&self, item: &TrashItem, destination: &Path) -> Result<(), VfsError> {
        self.trash.restore(item, destination)
    }

    fn purge(&self, item: &TrashItem) -> Result<(), VfsError> {
        self.trash.purge(item)
    }
}

/// The names below `folder` that others may open.
fn open_to_others(folder: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if look(&path).0 & 0o077 != 0 {
            found.push(path.clone());
        }
        if path.is_dir() {
            found.extend(open_to_others(&path));
        }
    }
    found
}

#[test]
fn nothing_is_open_to_others_while_it_is_copied_and_after_a_cancel() {
    for moves in [false, true] {
        for id in ["one", "two"] {
            let case = Case::new();
            let data = case.dir.path().join("bin/files");
            fs::set_permissions(data.join("two/note"), fs::Permissions::from_mode(0o600)).unwrap();
            let (reading, looks) = mpsc::sync_channel(0);
            let (go, go_on) = mpsc::channel();
            let registry = Arc::new(VfsRegistry::default());
            registry.register_scheme(
                SCHEME,
                Arc::new(TrashVfs::new(Arc::new(WatchedTrash {
                    trash: case.backend.clone(),
                    files: Arc::new(Watched {
                        reading,
                        go_on: Arc::new(Mutex::new(go_on)),
                    }),
                }))),
            );
            let manager = JobManager::with_services(1, registry, Arc::new(BasicPlatform));
            let events = manager.subscribe();
            let place = case.elsewhere.path();
            let sources = vec![item_location(id, &[])];
            // Several reads for each file.
            let options = CopyOptions {
                buffer_size: 2,
                ..keeping()
            };
            let job = match transfer(moves, sources, place, options) {
                Transfer::Copy(operation) => manager.submit(operation),
                Transfer::Move(operation) => manager.submit(operation),
            };
            looks.recv_timeout(Duration::from_secs(60)).unwrap();
            assert_ne!(fs::read_dir(place).unwrap().count(), 0);
            assert_eq!(open_to_others(place), Vec::<PathBuf>::new());
            manager.cancel(job);
            go.send(()).unwrap();
            let outcome = loop {
                match events.recv_timeout(Duration::from_secs(60)).unwrap() {
                    JobEvent::State {
                        id,
                        state: JobState::Finished(outcome),
                    } if id == job => break outcome,
                    _ => {}
                }
            };
            assert_eq!(outcome, Outcome::Cancelled);
            assert_eq!(open_to_others(place), Vec::<PathBuf>::new());
            assert_eq!(case.backend.ids(), ["one", "two"]);
            assert!(data.join("one").exists() && data.join("two/note").exists());
        }
    }
}

/// Puts links in the trash: to a private file, to a private folder, to nothing,
/// and one inside a folder. Returns their locations.
fn put_links(case: &Case) -> Vec<Location> {
    let real = case.dir.path().join("real");
    fs::create_dir_all(real.join("folder")).unwrap();
    fs::write(real.join("file"), "secret").unwrap();
    fs::write(real.join("folder/in"), "inner").unwrap();
    set(&real.join("file"), 0o600, OWN);
    set(&real.join("folder"), 0o700, OWN + 5);
    let data = case.dir.path().join("bin/files");
    let link = |id: &str, target: &Path| {
        let original = format!("/home/user/{id}");
        case.backend.put(id, &original, &[("", "")], false);
        fs::remove_file(data.join(id)).unwrap();
        std::os::unix::fs::symlink(target, data.join(id)).unwrap();
    };
    link("to-file", &real.join("file"));
    link("to-folder", &real.join("folder"));
    link("to-nothing", Path::new("../gone"));
    case.backend.put("tree", "/home/user/tree", &[], true);
    std::os::unix::fs::symlink(real.join("file"), data.join("tree/link")).unwrap();
    ["to-file", "to-folder", "to-nothing", "tree"]
        .map(|id| item_location(id, &[]))
        .to_vec()
}

fn real_files_are_untouched(case: &Case) {
    let real = case.dir.path().join("real");
    assert_eq!(fs::read_to_string(real.join("file")).unwrap(), "secret");
    assert_eq!(fs::read_to_string(real.join("folder/in")).unwrap(), "inner");
}

/// As a link of any other folder.
#[test]
fn a_link_comes_out_of_the_trash_as_a_link() {
    for moves in [false, true] {
        for place in 0..2 {
            let case = Case::new();
            let sources = put_links(&case);
            let place = &case.places()[place];
            let job = transfer(moves, sources, place, keeping());
            let outcome = run(registry_with(case.backend.clone()), job, unasked);
            assert_eq!(outcome, Outcome::Ok);
            let real = case.dir.path().join("real");
            for (name, target) in [
                ("to-file", real.join("file")),
                ("to-folder", real.join("folder")),
                ("to-nothing", PathBuf::from("../gone")),
                ("tree/link", real.join("file")),
            ] {
                assert_eq!(fs::read_link(place.join(name)).unwrap(), target, "{name}");
            }
            let left = if moves { 2 } else { 6 };
            assert_eq!(case.backend.ids().len(), left);
            real_files_are_untouched(&case);
        }
    }
}

/// "Copy what symbolic links point to": as private as what they lead to, not as
/// the links, which are open to everyone. A move leaves a link that leads nowhere.
#[test]
fn a_followed_link_of_the_trash_is_copied_as_what_it_leads_to() {
    for mask in [None, Some("*")] {
        for moves in [false, true] {
            let case = Case::new();
            let sources = put_links(&case);
            let place = case.elsewhere.path();
            let options = CopyOptions {
                follow_symlinks: true,
                mask: mask.map(|mask| Mask::parse(mask).unwrap()),
                ..keeping()
            };
            // The mask cannot take one file out of a trashed folder.
            let count = if mask.is_some() && moves { 3 } else { 4 };
            let job = transfer(moves, sources[..count].to_vec(), place, options);
            let mut asked = 0;
            let outcome = run(registry_with(case.backend.clone()), job, |_| {
                asked += 1;
                Answer::Skip
            });
            let what = format!("{mask:?} {moves} {outcome:?}");
            assert_eq!(asked, 1, "{what}");
            assert!(
                matches!(&outcome, Outcome::Partial { errors, .. }
                    if errors[0].location == sources[2]),
                "{what}"
            );
            assert_eq!(look(&place.join("to-file")), (0o600, 1_500_000_000));
            assert_eq!(look(&place.join("to-folder")), (0o700, 1_500_000_005));
            let inner = place.join("to-folder/in");
            assert_eq!(fs::read_to_string(inner).unwrap(), "inner");
            if count == 4 {
                assert_eq!(look(&place.join("tree/link")), (0o600, 1_500_000_000));
            }
            let ids = case.backend.ids();
            assert!(ids.iter().any(|id| id == "to-nothing"), "{what}");
            assert_eq!(ids.iter().any(|id| id == "to-file"), !moves, "{what}");
            real_files_are_untouched(&case);
        }
    }
}

#[test]
fn the_listing_shows_the_deletion_and_a_job_sees_the_own_time() {
    let case = Case::new();
    let vfs = TrashVfs::new(case.backend.clone());
    let mut listed = Vec::new();
    vfs.read_dir(&root(), &CancelToken::default(), &mut |batch| {
        listed.extend(batch);
    })
    .unwrap();
    assert_eq!(listed.len(), 2);
    for entry in listed {
        assert_eq!(entry.modified, Some(at(DELETED)));
        let own = vfs.stat(&entry.location).unwrap();
        let expected = if own.is_dir() { OWN + 2 } else { OWN };
        assert_eq!(own.modified, Some(at(expected)));
        assert_eq!(own.extra, entry.extra);
        let mode = if own.is_dir() { 0o700 } else { 0o600 };
        assert_eq!(own.attrs.unix_mode.map(|mode| mode & 0o7777), Some(mode));
    }
}

/// The file that is there is newer than the item, and older than its deletion.
#[test]
fn if_newer_and_the_question_look_at_the_own_time() {
    for moves in [false, true] {
        let case = Case::new();
        let place = case.elsewhere.path();
        let there = place.join("key");
        let sources = || vec![item_location("one", &[])];
        for policy in [ConflictPolicy::OverwriteOlder, ConflictPolicy::Ask] {
            fs::write(&there, "mine").unwrap();
            set(&there, 0o644, OWN + 1000);
            let options = CopyOptions {
                conflict_policy: policy,
                ..keeping()
            };
            let job = transfer(moves, sources(), place, options);
            let mut asked = Vec::new();
            let outcome = run(registry_with(case.backend.clone()), job, |question| {
                let JobQuestion::Conflict { src_meta, .. } = question else {
                    panic!("{question:?}");
                };
                asked.push(src_meta.clone().unwrap());
                Answer::OverwriteOlder
            });
            assert!(
                matches!(&outcome, Outcome::Partial { errors, skipped, .. }
                    if errors.is_empty() && *skipped == sources()),
                "{outcome:?}"
            );
            assert_eq!(fs::read_to_string(&there).unwrap(), "mine");
            assert_eq!(asked.len(), usize::from(policy == ConflictPolicy::Ask));
            assert!(
                asked.iter().all(|text| text.contains(&OWN.to_string())),
                "{asked:?}"
            );
        }
        set(&there, 0o644, OWN - 1000);
        let options = CopyOptions {
            conflict_policy: ConflictPolicy::OverwriteOlder,
            ..keeping()
        };
        let job = transfer(moves, sources(), place, options);
        let outcome = run(registry_with(case.backend.clone()), job, unasked);
        assert_eq!(outcome, Outcome::Ok);
        assert_eq!(fs::read_to_string(&there).unwrap(), "secret");
        assert_eq!(look(&there), (0o600, 1_500_000_000));
    }
}

/// Listed for every look at an item, 20,000 items took hours.
#[test]
fn a_job_lists_the_trash_once_however_many_items_it_takes() {
    const COUNT: usize = 40;
    for what in ["copy", "move", "delete"] {
        let case = Case::new();
        let mut sources = items();
        for index in 0..COUNT {
            let id = format!("many-{index}");
            let original = format!("/home/user/{id}");
            case.backend.put(&id, &original, &[("", "x")], false);
            sources.push(item_location(&id, &[]));
        }
        let registry = registry_with(case.backend.clone());
        let place = case.elsewhere.path();
        let outcome = if what == "delete" {
            run_job(registry, crate::Delete::new(sources), unasked)
        } else {
            let job = transfer(what == "move", sources, place, keeping());
            run(registry, job, unasked)
        };
        assert_eq!(outcome, Outcome::Ok, "{what}");
        assert_eq!(case.backend.lists.load(Ordering::Relaxed), 1, "{what}");
        let copied = if what == "delete" { 0 } else { COUNT + 2 };
        assert_eq!(fs::read_dir(place).unwrap().count(), copied, "{what}");
        let left = if what == "copy" { COUNT + 2 } else { 0 };
        assert_eq!(case.backend.ids().len(), left, "{what}");
    }
}

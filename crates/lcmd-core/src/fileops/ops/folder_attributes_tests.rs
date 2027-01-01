//! Folders keep their permissions and times, and are never open to others while
//! the job fills them.

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use proptest::prelude::*;
use tempfile::{TempDir, tempdir};

use super::tests::RemoteTestVfs;
use super::{Copy, CopyOptions, Move};
use crate::jobs::{Answer, JobEvent, JobManager, JobQuestion, JobState, Operation, Outcome};
use crate::vfs::{CancelToken, ReadSeek, WriteOpts};
use crate::{BasicPlatform, Entry, Location, Mask, Vfs, VfsCaps, VfsError, VfsRegistry};

const LONG_AGO: u64 = 1_500_000_000;

fn run_with(
    registry: Arc<VfsRegistry>,
    operation: impl Operation + 'static,
    mut answer: impl FnMut(&JobQuestion) -> Answer,
) -> Outcome {
    let manager = JobManager::with_services(1, registry, Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(operation);
    loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::State {
                id: event,
                state: JobState::Finished(outcome),
            } if event == id => return outcome,
            JobEvent::Question {
                question, reply, ..
            } => {
                let _ = reply.send(answer(&question));
            }
            _ => {}
        }
    }
}

fn run(operation: impl Operation + 'static) -> Outcome {
    run_with(Arc::default(), operation, |question| {
        panic!("unexpected question {question:?}")
    })
}

fn options(permissions: bool, times: bool) -> CopyOptions {
    CopyOptions {
        preserve_permissions: permissions,
        preserve_times: times,
        ..CopyOptions::default()
    }
}

fn copy(source: &Path, target: &Path, options: CopyOptions) -> Copy {
    Copy::with_options(
        vec![Location::local(source)],
        Location::local(target),
        options,
    )
}

fn moving(source: &Path, target: &Path, options: CopyOptions) -> Move {
    let mut operation = Move::new(vec![Location::local(source)], Location::local(target));
    operation.options.copy_options = options;
    operation
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().mode() & 0o7777
}

fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn time(seconds: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
}

fn seconds(path: &Path) -> u64 {
    fs::symlink_metadata(path)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn dated(path: &Path, seconds: u64) {
    fs::File::open(path)
        .unwrap()
        .set_modified(time(seconds))
        .unwrap();
}

/// `source/` with `outer/inner/` and a file in each folder; the folders get
/// `modes` and times that differ, the inner one's the newer.
struct Tree {
    root: TempDir,
}

const FOLDERS: [&str; 3] = ["source", "source/outer", "source/outer/inner"];

impl Tree {
    fn new(modes: [u32; 3]) -> Self {
        let root = tempdir().unwrap();
        // Root passes every permission check, and the tests would prove nothing.
        assert_ne!(fs::metadata(root.path()).unwrap().uid(), 0, "run as a user");
        fs::create_dir_all(root.path().join(FOLDERS[2])).unwrap();
        fs::create_dir(root.path().join("target")).unwrap();
        for folder in FOLDERS {
            fs::write(root.path().join(folder).join("key.txt"), "k").unwrap();
        }
        for (index, folder) in FOLDERS.iter().enumerate().rev() {
            let path = root.path().join(folder);
            dated(&path, LONG_AGO + index as u64);
            chmod(&path, modes[index]);
        }
        Self { root }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn source(&self) -> PathBuf {
        self.path("source")
    }

    fn target(&self) -> PathBuf {
        self.path("target")
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        writable(self.root.path());
    }
}

/// Opens the folders below `folder` so that they can be removed.
fn writable(folder: &Path) {
    let _ = fs::set_permissions(folder, fs::Permissions::from_mode(0o700));
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            writable(&entry.path());
        }
    }
}

fn modes(target: &Path) -> [u32; 3] {
    FOLDERS.map(|folder| mode(&target.join(folder)))
}

fn times(target: &Path) -> [u64; 3] {
    FOLDERS.map(|folder| seconds(&target.join(folder)))
}

const TIMES: [u64; 3] = [LONG_AGO, LONG_AGO + 1, LONG_AGO + 2];

/// A folder on another file system than the temporary one.
fn elsewhere() -> TempDir {
    let there = tempfile::tempdir_in("/dev/shm").unwrap();
    assert_ne!(
        fs::metadata(there.path()).unwrap().dev(),
        fs::metadata(std::env::temp_dir()).unwrap().dev(),
        "a move must cross file systems here"
    );
    there
}

#[test]
fn copied_folders_keep_modes_and_times() {
    for wanted in [
        [0o700, 0o700, 0o700],
        [0o750, 0o711, 0o2750],
        [0o555, 0o500, 0o555],
        [0o1777, 0o777, 0o755],
        [0o755, 0o555, 0o700],
    ] {
        for mask in [None, Some(Mask::parse("*.txt").unwrap())] {
            let tree = Tree::new(wanted);
            let masked = mask.is_some();
            let options = CopyOptions {
                mask,
                ..options(true, true)
            };
            let outcome = run(copy(&tree.source(), &tree.target(), options));
            assert_eq!(outcome, Outcome::Ok, "{wanted:?} masked {masked}");
            assert_eq!(modes(&tree.target()), wanted, "{wanted:?} masked {masked}");
            assert_eq!(times(&tree.target()), TIMES, "{wanted:?} masked {masked}");
            assert_eq!(times(tree.root.path()), TIMES, "the source");
            for folder in FOLDERS {
                assert!(tree.target().join(folder).join("key.txt").is_file());
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn any_mode_of_a_readable_folder_is_kept(
        outer in 0_u32..0o2000,
        inner in 0_u32..0o2000,
        native in any::<bool>(),
    ) {
        // The job has to read them.
        let wanted = [0o755, outer | 0o500, inner | 0o500];
        let tree = Tree::new(wanted);
        let options = CopyOptions { native_copy: native, ..options(true, true) };
        prop_assert_eq!(run(copy(&tree.source(), &tree.target(), options)), Outcome::Ok);
        prop_assert_eq!(modes(&tree.target()), wanted);
        prop_assert_eq!(times(&tree.target()), TIMES);
    }
}

#[test]
fn each_option_works_on_its_own() {
    for masked in [false, true] {
        for (permissions, dates) in [(true, false), (false, true), (false, false)] {
            let tree = Tree::new([0o700; 3]);
            // What a new folder gets here.
            let plain = tree.path("plain");
            fs::create_dir(&plain).unwrap();
            let options = CopyOptions {
                mask: masked.then(|| Mask::parse("*").unwrap()),
                ..options(permissions, dates)
            };
            assert_eq!(
                run(copy(&tree.source(), &tree.target(), options)),
                Outcome::Ok
            );
            let mode = if permissions { 0o700 } else { mode(&plain) };
            assert_eq!(modes(&tree.target()), [mode; 3], "{permissions} {dates}");
            for (found, kept) in times(&tree.target()).into_iter().zip(TIMES) {
                assert_eq!(found == kept, dates, "{permissions} {dates}");
            }
        }
    }
}

#[test]
fn a_folder_that_was_there_keeps_its_own() {
    for mask in [None, Some(Mask::parse("*").unwrap())] {
        let tree = Tree::new([0o700; 3]);
        let there = tree.target().join("source");
        fs::create_dir(&there).unwrap();
        chmod(&there, 0o751);
        let options = CopyOptions {
            mask,
            ..options(true, true)
        };
        let outcome = run_with(
            Arc::default(),
            copy(&tree.source(), &tree.target(), options),
            |_| Answer::Overwrite,
        );
        assert_eq!(outcome, Outcome::Ok);
        assert_eq!(modes(&tree.target()), [0o751, 0o700, 0o700]);
        let found = times(&tree.target());
        assert!(found[0] > LONG_AGO + 1000);
        assert_eq!(found[1..], TIMES[1..]);
    }
}

/// The job stops at a file it may not read: the folders around it are half done.
#[test]
fn a_folder_is_closed_to_others_while_it_is_filled_and_after_a_cancel() {
    for (answer, moves) in [
        (Answer::Abort, false),
        (Answer::Skip, false),
        (Answer::Abort, true),
        (Answer::Skip, true),
    ] {
        for masked in [false, true] {
            let tree = Tree::new([0o700, 0o750, 0o500]);
            let there = elsewhere();
            let locked = tree.path("source/outer/inner/key.txt");
            chmod(&locked, 0);
            let options = CopyOptions {
                mask: masked.then(|| Mask::parse("*").unwrap()),
                ..options(true, true)
            };
            let mut seen = Vec::new();
            let look = |_: &JobQuestion| {
                seen.push(modes(there.path()));
                answer.clone()
            };
            let outcome = if moves {
                let operation = moving(&tree.source(), there.path(), options);
                run_with(Arc::default(), operation, look)
            } else {
                let operation = copy(&tree.source(), there.path(), options);
                run_with(Arc::default(), operation, look)
            };
            assert_ne!(outcome, Outcome::Ok);
            assert_ne!(seen.len(), 0);
            for found in seen.into_iter().chain([modes(there.path())]) {
                for (found, source) in found.into_iter().zip([0o700, 0o750, 0o500]) {
                    assert_eq!(found & 0o077 & !source, 0, "{found:o} for {source:o}");
                }
            }
            assert!(locked.exists());
            writable(there.path());
        }
    }
}

#[test]
fn a_folder_copied_again_after_an_error_still_gets_its_own() {
    let tree = Tree::new([0o750, 0o700, 0o555]);
    let locked = tree.path("source/outer/inner/key.txt");
    chmod(&locked, 0);
    let outcome = run_with(
        Arc::default(),
        copy(&tree.source(), &tree.target(), options(true, true)),
        |_| {
            chmod(&locked, 0o600);
            Answer::Retry
        },
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(modes(&tree.target()), [0o750, 0o700, 0o555]);
    assert_eq!(times(&tree.target()), TIMES);
}

#[test]
fn a_move_to_another_file_system_keeps_them() {
    let tree = Tree::new([0o700, 0o750, 0o711]);
    let there = elsewhere();
    let outcome = run(moving(&tree.source(), there.path(), options(true, true)));
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(modes(there.path()), [0o700, 0o750, 0o711]);
    assert_eq!(times(there.path()), TIMES);
    assert!(!tree.source().exists());
}

#[test]
fn a_masked_move_keeps_the_times_the_folders_had_before_it() {
    let tree = Tree::new([0o700, 0o750, 0o711]);
    let there = elsewhere();
    let options = CopyOptions {
        mask: Some(Mask::parse("*.txt").unwrap()),
        ..options(true, true)
    };
    let outcome = run(moving(&tree.source(), there.path(), options));
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(modes(there.path()), [0o700, 0o750, 0o711]);
    assert_eq!(times(there.path()), TIMES);
}

/// Nothing can be taken out of a read-only folder; its copy is complete.
#[test]
fn a_read_only_folder_moved_to_another_file_system_is_copied_and_stays() {
    let tree = Tree::new([0o755, 0o555, 0o500]);
    let there = elsewhere();
    let outcome = run_with(
        Arc::default(),
        moving(&tree.source(), there.path(), options(true, true)),
        |_| Answer::Skip,
    );
    assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
    assert_eq!(modes(there.path()), [0o755, 0o555, 0o500]);
    assert_eq!(times(there.path()), TIMES);
    assert!(tree.path("source/outer/inner/key.txt").exists());
    writable(there.path());
}

#[test]
fn a_followed_link_gives_the_attributes_of_the_folder_it_leads_to() {
    for mask in [None, Some(Mask::parse("*").unwrap())] {
        let tree = Tree::new([0o755, 0o755, 0o750]);
        let secret = tree.path("secret");
        fs::create_dir(&secret).unwrap();
        fs::write(secret.join("a.txt"), "a").unwrap();
        dated(&secret, LONG_AGO + 50);
        chmod(&secret, 0o700);
        symlink(&secret, tree.path("source/link")).unwrap();
        let options = CopyOptions {
            mask,
            follow_symlinks: true,
            ..options(true, true)
        };
        assert_eq!(
            run(copy(&tree.source(), &tree.target(), options)),
            Outcome::Ok
        );
        let copied = tree.target().join("source/link");
        assert!(copied.join("a.txt").is_file());
        assert_eq!((mode(&copied), seconds(&copied)), (0o700, LONG_AGO + 50));
    }
}

#[test]
fn a_duplicate_keeps_them() {
    let tree = Tree::new([0o700, 0o750, 0o555]);
    let options = CopyOptions {
        duplicate_in_place: true,
        ..options(true, true)
    };
    let outcome = run(copy(&tree.source(), tree.root.path(), options));
    assert_eq!(outcome, Outcome::Ok);
    let made = tree.path("source (1)");
    assert_eq!((mode(&made), seconds(&made)), (0o700, LONG_AGO));
    assert_eq!(mode(&made.join("outer/inner")), 0o555);
}

/// Someone puts a link in the place of the folder while the job fills it.
#[test]
fn a_link_in_the_place_of_the_folder_is_not_followed() {
    let tree = Tree::new([0o755, 0o755, 0o700]);
    let victim = tree.path("victim");
    fs::create_dir(&victim).unwrap();
    chmod(&victim, 0o711);
    dated(&victim, LONG_AGO + 90);
    let locked = tree.path("source/outer/inner/key.txt");
    chmod(&locked, 0);
    let made = tree.target().join(FOLDERS[2]);
    let outcome = run_with(
        Arc::default(),
        copy(&tree.source(), &tree.target(), options(true, true)),
        |_| {
            fs::rename(&made, tree.path("away")).unwrap();
            symlink(&victim, &made).unwrap();
            Answer::Skip
        },
    );
    let Outcome::Partial { errors, .. } = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert_eq!((mode(&victim), seconds(&victim)), (0o711, LONG_AGO + 90));
}

/// Local files behind `test://host/`, with permissions unless `refuses`.
struct Server {
    files: RemoteTestVfs,
    refuses: bool,
    /// It sets the times of files only.
    file_times: bool,
    /// The folders a mode was set for, and what was in them then.
    set: Arc<Mutex<Vec<(PathBuf, usize)>>>,
}

impl Server {
    fn path(&self, location: &Location) -> PathBuf {
        let Location::Remote { uri } = location else {
            panic!("{location}");
        };
        self.files
            .root
            .join(uri.strip_prefix("test://host/").unwrap())
    }
}

impl Vfs for Server {
    fn capabilities(&self) -> VfsCaps {
        self.files.capabilities()
    }

    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        self.files.read_dir(location, cancel, sink)
    }

    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        self.files.stat(location)
    }

    fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        self.files.open_read(location)
    }

    fn open_write(
        &self,
        location: &Location,
        opts: WriteOpts,
    ) -> Result<Box<dyn std::io::Write + Send>, VfsError> {
        self.files.open_write(location, opts)
    }

    fn create_dir(&self, location: &Location) -> Result<(), VfsError> {
        self.files.create_dir(location)
    }

    fn remove(&self, location: &Location, recursive: bool) -> Result<(), VfsError> {
        self.files.remove(location, recursive)
    }

    fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        self.files.rename(from, to)
    }

    fn set_permissions(&self, location: &Location, mode: u32) -> Result<(), VfsError> {
        let path = self.path(location);
        if self.refuses {
            return Err(VfsError::PermissionDenied(location.to_string()));
        }
        if path.is_dir() {
            let filled = fs::read_dir(&path).unwrap().count();
            self.set.lock().unwrap().push((path.clone(), filled));
        }
        chmod(&path, mode);
        Ok(())
    }

    fn set_modified(&self, location: &Location, modified: SystemTime) -> Result<(), VfsError> {
        let path = self.path(location);
        if self.file_times && path.is_dir() {
            return Err(VfsError::PermissionDenied(location.to_string()));
        }
        fs::File::open(path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        Ok(())
    }
}

fn to_server(tree: &Tree, refuses: bool, file_times: bool) -> (Outcome, Vec<(PathBuf, usize)>) {
    let set = Arc::<Mutex<Vec<_>>>::default();
    let registry = Arc::new(VfsRegistry::default());
    registry.register_scheme(
        "test",
        Arc::new(Server {
            files: RemoteTestVfs {
                root: tree.target(),
                slow_writes: false,
                slow_close: false,
                fail_writes: false,
                corrupt_reads: false,
            },
            refuses,
            file_times,
            set: Arc::clone(&set),
        }),
    );
    // Files that need no mode, so that only the folders are refused one.
    let operation = Copy::with_options(
        vec![Location::local(tree.source())],
        Location::Remote {
            uri: "test://host/".to_owned(),
        },
        options(true, true),
    );
    let outcome = run_with(registry, operation, |question| panic!("{question:?}"));
    let set = set.lock().unwrap().clone();
    (outcome, set)
}

#[test]
fn a_server_closes_the_folder_before_it_is_filled() {
    let tree = Tree::new([0o700, 0o750, 0o555]);
    let (outcome, set) = to_server(&tree, false, false);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(modes(&tree.target()), [0o700, 0o750, 0o555]);
    assert_eq!(times(&tree.target()), TIMES);
    for folder in FOLDERS {
        let filled: Vec<_> = set
            .iter()
            .filter(|(path, _)| *path == tree.target().join(folder))
            .map(|(_, filled)| *filled)
            .collect();
        assert_eq!(filled.len(), 2, "{folder}");
        assert_eq!(filled[0], 0, "{folder}");
        assert!(filled[1] > 0, "{folder}");
    }
}

#[test]
fn a_server_that_refuses_the_permissions_is_reported_for_each_folder() {
    let tree = Tree::new([0o700, 0o750, 0o755]);
    for folder in FOLDERS {
        fs::remove_file(tree.path(folder).join("key.txt")).unwrap();
    }
    for (folder, seconds) in FOLDERS.iter().zip(TIMES).rev() {
        dated(&tree.path(folder), seconds);
    }
    let (outcome, _) = to_server(&tree, true, false);
    let Outcome::Partial { errors, .. } = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(errors.len(), 3, "{errors:?}");
    assert!(errors[0].message.contains("without its permissions"));
    // The other of the two is kept all the same.
    assert_eq!(times(&tree.target()), TIMES);
}

#[test]
fn a_server_that_sets_the_times_of_files_only_is_no_error() {
    let tree = Tree::new([0o700, 0o750, 0o755]);
    let (outcome, _) = to_server(&tree, false, true);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(modes(&tree.target()), [0o700, 0o750, 0o755]);
}

/// Folders and files of an archive have times; its permissions are not to be
/// trusted.
#[test]
fn what_is_copied_out_of_an_archive_keeps_its_time_only() {
    let root = tempdir().unwrap();
    let archive = root.path().join("a.tar");
    let mut builder = tar::Builder::new(fs::File::create(&archive).unwrap());
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Directory);
    header.set_mode(0o777);
    header.set_mtime(LONG_AGO);
    header.set_size(0);
    builder
        .append_data(&mut header, "folder/", std::io::empty())
        .unwrap();
    let mut header = tar::Header::new_gnu();
    header.set_mode(0o600);
    header.set_mtime(LONG_AGO + 5);
    header.set_size(1);
    builder
        .append_data(&mut header, "folder/a.txt", &b"a"[..])
        .unwrap();
    builder.finish().unwrap();
    let target = root.path().join("target");
    fs::create_dir(&target).unwrap();
    let plain = mode(&target);
    let copied = target.join("folder");
    for times in [true, false] {
        let outcome = run(Copy::with_options(
            vec![Location::Archive {
                container: Box::new(Location::local(&archive)),
                inner: crate::location::ArchivePath("folder".into()),
            }],
            Location::local(&target),
            options(true, times),
        ));
        assert_eq!(outcome, Outcome::Ok);
        let file = copied.join("a.txt");
        assert_eq!((mode(&copied), mode(&file)), (plain, plain & 0o666));
        if times {
            assert_eq!((seconds(&copied), seconds(&file)), (LONG_AGO, LONG_AGO + 5));
        } else {
            assert!(seconds(&copied) > LONG_AGO + 5 && seconds(&file) > LONG_AGO + 5);
        }
        fs::remove_dir_all(&copied).unwrap();
    }
}

/// A server with a private file, which looks at the copy while it is read.
struct Watched {
    files: RemoteTestVfs,
    target: PathBuf,
    seen: Arc<Mutex<Vec<u32>>>,
}

struct WatchedReader {
    data: Box<dyn ReadSeek + Send>,
    target: PathBuf,
    seen: Arc<Mutex<Vec<u32>>>,
}

impl std::io::Read for WatchedReader {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        for entry in fs::read_dir(&self.target)? {
            self.seen.lock().unwrap().push(mode(&entry?.path()));
        }
        self.data.read(buffer)
    }
}

impl std::io::Seek for WatchedReader {
    fn seek(&mut self, position: std::io::SeekFrom) -> std::io::Result<u64> {
        self.data.seek(position)
    }
}

impl Vfs for Watched {
    fn capabilities(&self) -> VfsCaps {
        VfsCaps::READ
    }

    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        self.files.read_dir(location, cancel, sink)
    }

    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        let mut entry = self.files.stat(location)?;
        entry.attrs.unix_mode = Some(0o600);
        Ok(entry)
    }

    fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        Ok(Box::new(WatchedReader {
            data: self.files.open_read(location)?,
            target: self.target.clone(),
            seen: Arc::clone(&self.seen),
        }))
    }

    fn open_write(
        &self,
        _location: &Location,
        _opts: WriteOpts,
    ) -> Result<Box<dyn std::io::Write + Send>, VfsError> {
        Err(VfsError::Unsupported)
    }

    fn create_dir(&self, _location: &Location) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }

    fn remove(&self, _location: &Location, _recursive: bool) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }

    fn rename(&self, _from: &Location, _to: &Location) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }
}

#[test]
fn a_private_file_is_closed_to_others_while_it_is_written() {
    let root = tempdir().unwrap();
    let (source, target) = (root.path().join("source"), root.path().join("target"));
    fs::create_dir(&source).unwrap();
    fs::create_dir(&target).unwrap();
    fs::write(source.join("key"), "secret").unwrap();
    let seen = Arc::<Mutex<Vec<_>>>::default();
    let registry = Arc::new(VfsRegistry::default());
    registry.register_scheme(
        "test",
        Arc::new(Watched {
            files: RemoteTestVfs {
                root: source,
                slow_writes: false,
                slow_close: false,
                fail_writes: false,
                corrupt_reads: false,
            },
            target: target.clone(),
            seen: Arc::clone(&seen),
        }),
    );
    let operation = Copy::with_options(
        vec![Location::Remote {
            uri: "test://host/key".to_owned(),
        }],
        Location::local(&target),
        options(true, true),
    );
    let outcome = run_with(registry, operation, |question| panic!("{question:?}"));
    assert_eq!(outcome, Outcome::Ok);
    let seen = seen.lock().unwrap();
    assert!(
        !seen.is_empty() && seen.iter().all(|mode| *mode == 0o600),
        "{seen:?}"
    );
    assert_eq!(mode(&target.join("key")), 0o600);
}

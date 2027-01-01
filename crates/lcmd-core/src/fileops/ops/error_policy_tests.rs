//! "Apply to all errors": the error question of delete, copy and move goes
//! through `JobCtx::resolve_error`, which remembers the batch answer per job.

use super::{Copy, Delete, Move};
use crate::jobs::{JobEvent, JobId, JobManager, JobQuestion, JobState, Operation, Outcome};
use crate::{
    Answer, Attrs, CancelToken, Entry, EntryKind, Location, ReadSeek, Vfs, VfsCaps, VfsError,
    VfsRegistry, WriteOpts,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::tempdir;

/// How long a job may stay silent before the test takes it for hung. Generous:
/// on a busy computer, with the whole suite running, 20 seconds were not enough.
const HANG: Duration = Duration::from_secs(120);

/// A remote-like VFS whose files fail a scripted number of times (permission
/// denied) on `remove` and on `open_read`, then work.
#[derive(Default)]
struct FlakyVfs {
    failures: Mutex<HashMap<String, usize>>,
    /// Files whose failure is a full disk instead.
    full: Mutex<Vec<String>>,
    removed: Mutex<Vec<String>>,
}

impl FlakyVfs {
    fn name(location: &Location) -> String {
        location.to_string()
    }

    fn fail_once_more(&self, location: &Location) -> Result<(), VfsError> {
        let mut failures = self.failures.lock().unwrap();
        match failures.get_mut(&Self::name(location)) {
            Some(left) if *left > 0 => {
                *left -= 1;
                if self.full.lock().unwrap().contains(&Self::name(location)) {
                    return Err(VfsError::Io {
                        location: Self::name(location),
                        source: std::io::ErrorKind::StorageFull.into(),
                    });
                }
                Err(VfsError::PermissionDenied("permission denied".to_owned()))
            }
            _ => Ok(()),
        }
    }
}

impl Vfs for FlakyVfs {
    fn capabilities(&self) -> VfsCaps {
        VfsCaps::READ | VfsCaps::WRITE | VfsCaps::REMOVE
    }
    fn read_dir(
        &self,
        _location: &Location,
        _cancel: &CancelToken,
        _sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        Ok(())
    }
    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        let name = Self::name(location);
        Ok(Entry {
            name: std::ffi::OsString::from(name.rsplit('/').next().unwrap_or(&name)),
            location: location.clone(),
            kind: EntryKind::File,
            size: Some(4),
            modified: None,
            created: None,
            attrs: Attrs::default(),
            content_type: None,
            extra: crate::Properties::default(),
        })
    }
    fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        self.fail_once_more(location)?;
        Ok(Box::new(std::io::Cursor::new(b"data".to_vec())))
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
    fn remove(&self, location: &Location, _recursive: bool) -> Result<(), VfsError> {
        self.fail_once_more(location)?;
        self.removed.lock().unwrap().push(Self::name(location));
        Ok(())
    }
    fn rename(&self, _from: &Location, _to: &Location) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }
}

#[derive(Clone, Copy, Debug)]
enum Kind {
    Delete,
    Copy,
    Move,
}

const KINDS: [Kind; 3] = [Kind::Delete, Kind::Copy, Kind::Move];

/// What a run produced.
struct Run {
    /// The error texts of the questions asked, in order.
    questions: Vec<String>,
    outcome: Outcome,
    vfs: Arc<FlakyVfs>,
    target: std::path::PathBuf,
    _root: tempfile::TempDir,
}

fn file(index: usize) -> Location {
    Location::Remote {
        uri: format!("memory://flaky/f{index}"),
    }
}

/// Runs `kind` on three files `f0..f2` that fail `failures[i]` times, answering
/// the questions with `answers` (the job aborts when they run out).
fn run(kind: Kind, failures: [usize; 3], answers: &[Answer]) -> Run {
    let vfs = Arc::new(FlakyVfs::default());
    let registry = Arc::new(VfsRegistry::default());
    let sources: Vec<Location> = (0..3).map(file).collect();
    for (index, location) in sources.iter().enumerate() {
        vfs.failures
            .lock()
            .unwrap()
            .insert(FlakyVfs::name(location), failures[index]);
        registry.register(location.clone(), vfs.clone());
    }
    let root = tempdir().unwrap();
    let target = root.path().join("target");
    std::fs::create_dir(&target).unwrap();
    let manager = JobManager::with_services(1, registry, Arc::new(crate::BasicPlatform));
    let events = manager.subscribe();
    let id = match kind {
        Kind::Delete => submit(&manager, Delete::permanent(sources)),
        Kind::Copy => submit(&manager, Copy::new(sources, Location::local(&target))),
        Kind::Move => submit(&manager, Move::new(sources, Location::local(&target))),
    };
    let mut answers = answers.iter();
    let mut questions = Vec::new();
    let outcome = loop {
        match events.recv_timeout(HANG).unwrap() {
            JobEvent::Question {
                id: event_id,
                question: JobQuestion::Error { err, .. },
                reply,
            } if event_id == id => {
                questions.push(err);
                reply
                    .send(answers.next().cloned().unwrap_or(Answer::Abort))
                    .unwrap();
            }
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => break outcome,
            _ => {}
        }
    };
    Run {
        questions,
        outcome,
        vfs,
        target,
        _root: root,
    }
}

fn submit(manager: &JobManager, operation: impl Operation + 'static) -> JobId {
    manager.submit(operation)
}

fn all(answer: Answer) -> Answer {
    Answer::ApplyToAll(Box::new(answer))
}

fn error_count(outcome: &Outcome) -> usize {
    match outcome {
        Outcome::Partial { errors, .. } => errors.len(),
        _ => 0,
    }
}

#[test]
fn the_question_about_a_known_failure_brings_a_plain_sentence() {
    let vfs = Arc::new(FlakyVfs::default());
    let registry = Arc::new(VfsRegistry::default());
    vfs.failures
        .lock()
        .unwrap()
        .insert(FlakyVfs::name(&file(0)), 1);
    vfs.full.lock().unwrap().push(FlakyVfs::name(&file(0)));
    registry.register(file(0), vfs);
    let manager = JobManager::with_services(1, registry, Arc::new(crate::BasicPlatform));
    let events = manager.subscribe();
    let id = submit(&manager, Delete::permanent(vec![file(0)]));
    loop {
        match events.recv_timeout(HANG).unwrap() {
            JobEvent::Question {
                id: event_id,
                question: JobQuestion::Error { err, summary, .. },
                reply,
            } if event_id == id => {
                assert_eq!(summary.as_deref(), Some("There is not enough free space."));
                assert!(err.contains("memory://flaky/f0"), "{err}");
                reply.send(Answer::Skip).unwrap();
            }
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(_),
            } if event_id == id => break,
            _ => {}
        }
    }
}

#[test]
fn skip_all_skips_the_remaining_errors_with_one_question() {
    for kind in KINDS {
        let run = run(kind, [100; 3], &[all(Answer::Skip)]);
        assert_eq!(run.questions.len(), 1, "{kind:?}");
        // Every skipped item stays listed in the job's errors.
        assert_eq!(error_count(&run.outcome), 3, "{kind:?}: {:?}", run.outcome);
    }
}

#[test]
fn plain_skip_asks_for_every_error() {
    for kind in KINDS {
        let run = run(kind, [100; 3], &[Answer::Skip, Answer::Skip, Answer::Skip]);
        assert_eq!(run.questions.len(), 3, "{kind:?}");
        assert_eq!(error_count(&run.outcome), 3, "{kind:?}");
    }
}

#[test]
fn skip_all_does_not_cover_another_kind_of_error() {
    let vfs = Arc::new(FlakyVfs::default());
    let registry = Arc::new(VfsRegistry::default());
    let sources: Vec<Location> = (0..3).map(file).collect();
    for location in &sources {
        vfs.failures
            .lock()
            .unwrap()
            .insert(FlakyVfs::name(location), 100);
        registry.register(location.clone(), vfs.clone());
    }
    vfs.full.lock().unwrap().push(FlakyVfs::name(&file(1)));
    let manager = JobManager::with_services(1, registry, Arc::new(crate::BasicPlatform));
    let events = manager.subscribe();
    let id = submit(&manager, Delete::permanent(sources));
    let mut questions = Vec::new();
    loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::Question {
                question: JobQuestion::Error { loc, .. },
                reply,
                ..
            } => {
                questions.push(loc);
                reply.send(all(Answer::Skip)).unwrap();
            }
            JobEvent::State {
                id: event_id,
                state: JobState::Finished(outcome),
            } if event_id == id => {
                assert_eq!(error_count(&outcome), 3, "{outcome:?}");
                break;
            }
            _ => {}
        }
    }
    // The permission errors are one kind, the full disk another.
    assert_eq!(questions, [file(0), file(1)]);
}

#[test]
fn retry_all_retries_each_item_once_and_asks_again_when_that_fails() {
    for kind in KINDS {
        // f0: asked, retried (the user's), asked again; f1 and f2: retried
        // automatically once, then asked.
        let run = run(
            kind,
            [100; 3],
            &[all(Answer::Retry), Answer::Skip, Answer::Skip, Answer::Skip],
        );
        assert_eq!(run.questions.len(), 4, "{kind:?}");
        assert_eq!(error_count(&run.outcome), 3, "{kind:?}");
    }
}

#[test]
fn retry_all_does_not_ask_about_failures_that_succeed_on_retry() {
    for kind in KINDS {
        let run = run(kind, [1; 3], &[all(Answer::Retry)]);
        assert_eq!(run.questions.len(), 1, "{kind:?}");
        assert_eq!(run.outcome, Outcome::Ok, "{kind:?}");
        match kind {
            Kind::Delete | Kind::Move => {
                assert_eq!(run.vfs.removed.lock().unwrap().len(), 3, "{kind:?}");
            }
            Kind::Copy => {}
        }
        if !matches!(kind, Kind::Delete) {
            assert_eq!(
                std::fs::read_dir(&run.target).unwrap().count(),
                3,
                "{kind:?}"
            );
        }
    }
}

#[test]
fn abort_stops_the_job_and_ignores_the_checkbox() {
    for kind in KINDS {
        let run = run(kind, [100; 3], &[all(Answer::Abort)]);
        assert_eq!(run.questions.len(), 1, "{kind:?}");
        assert!(run.vfs.removed.lock().unwrap().is_empty(), "{kind:?}");
    }
}

#[test]
fn the_choice_is_remembered_per_job() {
    for kind in KINDS {
        let first = run(kind, [100; 3], &[all(Answer::Skip)]);
        let second = run(kind, [100; 3], &[all(Answer::Skip)]);
        assert_eq!(first.questions.len(), 1, "{kind:?}");
        assert_eq!(second.questions.len(), 1, "{kind:?}");
    }
}

/// Every job that asks about an error must go through `JobCtx::resolve_error`:
/// the raw question is private to `jobs.rs`, and the only callers are the
/// operations listed here.
#[test]
fn error_questions_are_asked_only_through_the_shared_helper() {
    fn sources(dir: &std::path::Path, found: &mut Vec<(String, usize, usize)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                sources(&path, found);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let text = std::fs::read_to_string(&path).unwrap();
                let raw = text.matches(".ask_error(").count();
                let helper = text.matches(".resolve_error(").count();
                if raw + helper > 0 {
                    found.push((
                        path.file_name().unwrap().to_string_lossy().into(),
                        raw,
                        helper,
                    ));
                }
            }
        }
    }
    let mut found = Vec::new();
    sources(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut found,
    );
    found.sort();
    for (file, raw, helper) in &found {
        match file.as_str() {
            // The helper itself asks the raw question once.
            "jobs.rs" => assert_eq!((*raw, *helper), (1, 0)),
            // Copy (two), renaming, delete, denied entries, packing, unpacking
            // and folder synchronization: one call in each of these files.
            "copy.rs" | "delete.rs" | "extract.rs" | "in_place.rs" | "pack.rs" | "run.rs"
            | "transfer.rs" => {
                assert_eq!((*raw, *helper), (0, 1));
            }
            // Also about the folder an item is to be renamed into.
            "move_op.rs" => assert_eq!((*raw, *helper), (0, 2)),
            // A masked copy asks about a folder it cannot list and about a
            // file, a masked move also about a source it cannot remove.
            "filtered.rs" => assert_eq!((*raw, *helper), (0, 3)),
            // This file mentions both names in its strings.
            "error_policy_tests.rs" => {}
            other => panic!("{other} asks error questions outside the shared helper"),
        }
    }
}

/// Skip on an entry inside a folder being copied leaves out that entry only.
#[cfg(target_os = "linux")]
mod per_entry {
    use super::*;
    use crate::jobs::JobProgress;
    use crate::undo::UndoRecorder;
    use std::collections::{BTreeMap, BTreeSet};
    use std::fs;
    use std::io::{self, Read, Seek, SeekFrom, Write};
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::path::{Path, PathBuf};

    struct Done {
        /// Location and message of each question.
        questions: Vec<(Location, String)>,
        outcome: Outcome,
        progress: JobProgress,
        undoable: bool,
    }

    impl Done {
        fn errors(&self) -> Vec<String> {
            match &self.outcome {
                Outcome::Partial { errors, .. } => errors
                    .iter()
                    .map(|error| error.location.to_string())
                    .collect(),
                _ => Vec::new(),
            }
        }
    }

    fn drive(
        registry: Arc<VfsRegistry>,
        mut operation: impl Operation + 'static,
        mut answer: impl FnMut(&Location) -> Answer,
    ) -> Done {
        let recorder = UndoRecorder::new();
        operation.set_undo(recorder.clone());
        let manager = JobManager::with_services(1, registry, Arc::new(crate::BasicPlatform));
        let events = manager.subscribe();
        manager.submit(operation);
        let mut questions = Vec::new();
        let mut progress = JobProgress::default();
        let outcome = loop {
            match events.recv_timeout(HANG).unwrap() {
                JobEvent::Question {
                    question: JobQuestion::Error { loc, err, .. },
                    reply,
                    ..
                } => {
                    assert!(questions.len() < 30, "endless questions: {err}");
                    reply.send(answer(&loc)).unwrap();
                    questions.push((loc, err));
                }
                // The folder that is merged into.
                JobEvent::Question { reply, .. } => reply.send(Answer::Overwrite).unwrap(),
                JobEvent::Progress {
                    progress: latest, ..
                } => progress = latest,
                JobEvent::State {
                    state: JobState::Finished(outcome),
                    ..
                } => break outcome,
                JobEvent::State { .. } => {}
            }
        };
        Done {
            questions,
            outcome,
            progress,
            undoable: recorder.take().is_some(),
        }
    }

    fn mode(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    /// The files under `root`, relative, with their sizes.
    fn files(root: &Path) -> BTreeMap<String, u64> {
        let mut found = BTreeMap::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(folder) = pending.pop() {
            for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    pending.push(path);
                } else {
                    let name = path.strip_prefix(root).unwrap().display().to_string();
                    found.insert(name, entry.metadata().unwrap().len());
                }
            }
        }
        found
    }

    /// `src` with `f00`..`f19` of four bytes, and a target folder; for a move
    /// on another file system, so that it copies.
    struct Folder {
        source: tempfile::TempDir,
        target: tempfile::TempDir,
        follow: bool,
    }

    impl Folder {
        fn new() -> Self {
            let source = tempdir().unwrap();
            let target = tempfile::tempdir_in("/dev/shm").unwrap();
            assert_ne!(
                fs::metadata(source.path()).unwrap().dev(),
                fs::metadata(target.path()).unwrap().dev(),
                "a move must cross file systems here"
            );
            fs::create_dir(source.path().join("src")).unwrap();
            let folder = Self {
                source,
                target,
                follow: false,
            };
            for index in 0..20 {
                folder.file(&format!("f{index:02}"));
            }
            folder
        }

        fn src(&self) -> PathBuf {
            self.source.path().join("src")
        }

        fn copied(&self) -> PathBuf {
            self.target.path().join("src")
        }

        fn file(&self, name: &str) {
            fs::write(self.src().join(name), b"data").unwrap();
        }

        fn lock(&self, names: &[&str]) {
            // Root would read them anyway and the tests would prove nothing.
            assert_ne!(fs::metadata(self.src()).unwrap().uid(), 0, "run as a user");
            for name in names {
                mode(&self.src().join(name), 0);
            }
        }

        fn run(&self, moving: bool, answer: impl FnMut(&Location) -> Answer) -> Done {
            let registry = Arc::new(VfsRegistry::default());
            let sources = vec![Location::local(self.src())];
            let target = Location::local(self.target.path());
            if moving {
                let mut operation = Move::new(sources, target);
                operation.options.copy_options.follow_symlinks = self.follow;
                drive(registry, operation, answer)
            } else {
                let mut operation = Copy::new(sources, target);
                operation.options.follow_symlinks = self.follow;
                drive(registry, operation, answer)
            }
        }
    }

    const LOCKED: [&str; 3] = ["f03", "f07", "f11"];

    #[test]
    fn skip_leaves_out_the_unreadable_files_only() {
        for moving in [false, true] {
            let folder = Folder::new();
            folder.lock(&LOCKED);
            let done = folder.run(moving, |_| Answer::Skip);

            let asked: BTreeSet<_> = done.questions.iter().map(|(l, _)| l.to_string()).collect();
            let locked: BTreeSet<_> = LOCKED
                .iter()
                .map(|name| Location::local(folder.src().join(name)).to_string())
                .collect();
            assert_eq!(asked, locked, "moving: {moving}");
            assert_eq!(done.questions.len(), 3);
            for (location, message) in &done.questions {
                assert!(message.contains(&location.to_string()), "{message}");
            }
            let copied = files(&folder.copied());
            assert_eq!(copied.len(), 17, "{copied:?}");
            assert!(copied.values().all(|size| *size == 4), "{copied:?}");
            assert!(LOCKED.iter().all(|name| !copied.contains_key(*name)));
            // Nothing is removed from the source when anything was left out.
            assert_eq!(files(&folder.src()).len(), 20);
            // The three files, and for a move that the source was kept.
            assert_eq!(done.errors().len(), 3 + usize::from(moving));
            assert_eq!(done.progress.files_done, 20);
            // A move that kept its source must not be undone as a move.
            assert_eq!(done.undoable, !moving);
        }
    }

    #[test]
    fn apply_to_all_skip_asks_once() {
        for moving in [false, true] {
            let folder = Folder::new();
            folder.lock(&LOCKED);
            let done = folder.run(moving, |_| all(Answer::Skip));
            assert_eq!(done.questions.len(), 1);
            assert_eq!(files(&folder.copied()).len(), 17);
            assert_eq!(files(&folder.src()).len(), 20);
            assert_eq!(done.errors().len(), 3 + usize::from(moving));
        }
    }

    #[test]
    fn an_unreadable_folder_and_a_nested_file_cost_only_themselves() {
        // Following links, the job is planned by another walk.
        for (moving, follow) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut folder = Folder::new();
            folder.follow = follow;
            let src = folder.src();
            for name in ["locked", "open/deeper"] {
                fs::create_dir_all(src.join(name)).unwrap();
            }
            folder.file("locked/inner");
            folder.file("open/a");
            folder.file("open/deeper/b");
            folder.file("open/deeper/c");
            folder.lock(&["locked", "open/deeper/b"]);
            let done = folder.run(moving, |_| Answer::Skip);
            mode(&src.join("locked"), 0o755);

            let mut asked: Vec<_> = done.questions.iter().map(|(l, _)| l.clone()).collect();
            asked.sort_by_key(ToString::to_string);
            assert_eq!(
                asked,
                [
                    Location::local(src.join("locked")),
                    Location::local(src.join("open/deeper/b")),
                ]
            );
            let copied = files(&folder.copied());
            assert_eq!(copied.len(), 22, "{copied:?}");
            assert!(copied.contains_key("open/deeper/c"));
            assert_eq!(files(&src).len(), 24, "the source is whole");
            assert_eq!(done.errors().len(), 2 + usize::from(moving));
        }
    }

    #[test]
    fn retry_after_the_file_became_readable() {
        for moving in [false, true] {
            let folder = Folder::new();
            fs::create_dir(folder.src().join("sub")).unwrap();
            folder.file("sub/inner");
            folder.lock(&["f03", "sub"]);
            let done = folder.run(moving, |location| {
                let Location::Local(path) = location else {
                    panic!("{location}");
                };
                mode(path, if path.is_dir() { 0o755 } else { 0o644 });
                Answer::Retry
            });
            assert_eq!(done.outcome, Outcome::Ok, "moving: {moving}");
            assert_eq!(done.questions.len(), 2);
            assert_eq!(files(&folder.copied()).len(), 21);
            // The plan could not look into the locked folder.
            assert_eq!(done.progress.files_done, 21);
            assert_eq!(folder.src().exists(), !moving);
        }
    }

    #[test]
    fn retry_then_skip_records_the_file_once_and_keeps_the_source() {
        for moving in [false, true] {
            let folder = Folder::new();
            folder.lock(&["f03"]);
            let mut answers = [Answer::Retry, Answer::Skip].into_iter();
            let done = folder.run(moving, |_| answers.next().unwrap());
            assert_eq!(done.questions.len(), 2);
            assert_eq!(done.errors().len(), 1 + usize::from(moving));
            assert_eq!(files(&folder.copied()).len(), 19);
            assert_eq!(files(&folder.src()).len(), 20);
            assert_eq!(done.progress.files_done, 20);
            assert_eq!(done.progress.bytes_done, if moving { 80 } else { 76 });
        }
    }

    /// What goes wrong at a path of [`Tree`].
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Fault {
        /// Cannot be opened.
        Denied,
        /// Fails after two bytes.
        ReadError,
        /// Opening says that the connection is gone, once.
        LostOnce,
        /// Opening fails, and from then on the folder cannot be looked up.
        Unplugged,
        /// The server cannot copy it, though it can be read.
        CopyRefused,
    }

    /// A server: `tree:///a/b` entries held in memory, with scripted faults.
    #[derive(Default)]
    struct Tree {
        files: Mutex<BTreeMap<String, Vec<u8>>>,
        faults: Mutex<HashMap<String, Fault>>,
        gone: std::sync::atomic::AtomicBool,
        full: bool,
        server_copy: bool,
    }

    fn remote(path: &str) -> Location {
        Location::Remote {
            uri: format!("tree://host{path}"),
        }
    }

    fn path_of(location: &Location) -> String {
        location
            .to_string()
            .strip_prefix("tree://host")
            .unwrap()
            .to_owned()
    }

    struct Failing(io::Cursor<Vec<u8>>);

    impl Read for Failing {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if self.0.position() >= 2 {
                return Err(io::Error::other("bad block"));
            }
            self.0.read(&mut buffer[..2])
        }
    }

    impl Seek for Failing {
        fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
            self.0.seek(position)
        }
    }

    struct Upload {
        tree: Arc<Tree>,
        path: String,
        data: Vec<u8>,
    }

    impl Write for Upload {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            if self.tree.full {
                return Err(io::ErrorKind::StorageFull.into());
            }
            self.data.extend_from_slice(buffer);
            Ok(buffer.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            self.tree
                .files
                .lock()
                .unwrap()
                .insert(self.path.clone(), self.data.clone());
            Ok(())
        }
    }

    struct Server(Arc<Tree>);

    impl Server {
        fn fault(&self, location: &Location) -> Option<Fault> {
            self.0
                .faults
                .lock()
                .unwrap()
                .get(&path_of(location))
                .copied()
        }

        fn is_folder(&self, path: &str) -> bool {
            let prefix = format!("{path}/");
            self.0
                .files
                .lock()
                .unwrap()
                .keys()
                .any(|file| file.starts_with(&prefix))
                || ["/src", "/dst"].contains(&path)
        }

        fn entry(&self, location: &Location) -> Result<Entry, VfsError> {
            let path = path_of(location);
            let size = self.0.files.lock().unwrap().get(&path).map(Vec::len);
            if size.is_none() && !self.is_folder(&path) {
                return Err(VfsError::NotFound(location.to_string()));
            }
            Ok(Entry {
                name: path.rsplit('/').next().unwrap().into(),
                location: location.clone(),
                kind: if size.is_some() {
                    EntryKind::File
                } else {
                    EntryKind::Dir
                },
                size: size.map(|size| size as u64),
                modified: None,
                created: None,
                attrs: Attrs::default(),
                content_type: None,
                extra: crate::Properties::default(),
            })
        }
    }

    impl Vfs for Server {
        fn capabilities(&self) -> VfsCaps {
            let caps = VfsCaps::READ | VfsCaps::WRITE | VfsCaps::REMOVE | VfsCaps::RENAME;
            if self.0.server_copy {
                caps | VfsCaps::SERVER_SIDE_COPY
            } else {
                caps
            }
        }
        fn read_dir(
            &self,
            location: &Location,
            _cancel: &CancelToken,
            sink: &mut dyn FnMut(Vec<Entry>),
        ) -> Result<(), VfsError> {
            let prefix = format!("{}/", path_of(location));
            let names: BTreeSet<String> = self
                .0
                .files
                .lock()
                .unwrap()
                .keys()
                .filter_map(|file| file.strip_prefix(&prefix))
                .map(|rest| rest.split('/').next().unwrap().to_owned())
                .collect();
            sink(
                names
                    .iter()
                    .map(|name| self.entry(&remote(&format!("{prefix}{name}"))).unwrap())
                    .collect(),
            );
            Ok(())
        }
        fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
            if self.0.gone.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(VfsError::NotFound(location.to_string()));
            }
            self.entry(location)
        }
        fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
            let data = self
                .0
                .files
                .lock()
                .unwrap()
                .get(&path_of(location))
                .cloned();
            let data = io::Cursor::new(data.unwrap_or_default());
            match self.fault(location) {
                Some(Fault::Denied) => Err(VfsError::PermissionDenied(location.to_string())),
                Some(Fault::ReadError) => Ok(Box::new(Failing(data))),
                Some(Fault::LostOnce) => {
                    self.0.faults.lock().unwrap().remove(&path_of(location));
                    Err(VfsError::from_io(
                        location,
                        io::ErrorKind::ConnectionAborted.into(),
                    ))
                }
                Some(Fault::Unplugged) => {
                    self.0.gone.store(true, std::sync::atomic::Ordering::SeqCst);
                    Err(VfsError::NotFound(location.to_string()))
                }
                Some(Fault::CopyRefused) | None => Ok(Box::new(data)),
            }
        }
        fn open_write(
            &self,
            location: &Location,
            _opts: WriteOpts,
        ) -> Result<Box<dyn Write + Send>, VfsError> {
            Ok(Box::new(Upload {
                tree: self.0.clone(),
                path: path_of(location),
                data: Vec::new(),
            }))
        }
        fn copy_file(
            &self,
            from: &Location,
            to: &Location,
            _cancel: &CancelToken,
        ) -> Result<(), VfsError> {
            if self.fault(from).is_some() {
                return Err(VfsError::PermissionDenied(from.to_string()));
            }
            let mut files = self.0.files.lock().unwrap();
            let data = files.get(&path_of(from)).cloned().unwrap_or_default();
            files.insert(path_of(to), data);
            Ok(())
        }
        fn create_dir(&self, _location: &Location) -> Result<(), VfsError> {
            Ok(())
        }
        fn remove(&self, location: &Location, recursive: bool) -> Result<(), VfsError> {
            let path = path_of(location);
            let prefix = format!("{path}/");
            self.0
                .files
                .lock()
                .unwrap()
                .retain(|file, _| *file != path && !(recursive && file.starts_with(&prefix)));
            Ok(())
        }
        fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
            let mut files = self.0.files.lock().unwrap();
            let data = files
                .remove(&path_of(from))
                .ok_or_else(|| VfsError::NotFound(from.to_string()))?;
            files.insert(path_of(to), data);
            Ok(())
        }
    }

    /// A server with `/src/f0`..`f4` and the given faults.
    fn server(faults: &[(&str, Fault)], full: bool, server_copy: bool) -> Arc<Tree> {
        let tree = Tree {
            full,
            server_copy,
            ..Tree::default()
        };
        for index in 0..5 {
            tree.files
                .lock()
                .unwrap()
                .insert(format!("/src/f{index}"), b"data".to_vec());
        }
        for (path, fault) in faults {
            tree.faults
                .lock()
                .unwrap()
                .insert((*path).to_owned(), *fault);
        }
        Arc::new(tree)
    }

    fn registry(tree: &Arc<Tree>) -> Arc<VfsRegistry> {
        let registry = Arc::new(VfsRegistry::default());
        registry.register_scheme("tree", Arc::new(Server(tree.clone())));
        registry
    }

    /// Downloads `/src` into a temporary folder.
    fn download(
        tree: &Arc<Tree>,
        moving: bool,
        answer: impl FnMut(&Location) -> Answer,
    ) -> (Done, BTreeMap<String, u64>) {
        let target = tempdir().unwrap();
        let sources = vec![remote("/src")];
        let to = Location::local(target.path());
        let done = if moving {
            drive(registry(tree), Move::new(sources, to), answer)
        } else {
            drive(registry(tree), Copy::new(sources, to), answer)
        };
        (done, files(&target.path().join("src")))
    }

    fn remaining(tree: &Tree) -> usize {
        tree.files
            .lock()
            .unwrap()
            .keys()
            .filter(|path| path.starts_with("/src/"))
            .count()
    }

    #[test]
    fn a_failed_read_of_a_server_file_costs_that_file_and_leaves_no_part() {
        for moving in [false, true] {
            let tree = server(
                &[("/src/f1", Fault::Denied), ("/src/f3", Fault::ReadError)],
                false,
                false,
            );
            let (done, copied) = download(&tree, moving, |_| Answer::Skip);
            let asked: Vec<_> = done.questions.iter().map(|(l, _)| l.clone()).collect();
            assert_eq!(asked, [remote("/src/f1"), remote("/src/f3")]);
            assert_eq!(copied.keys().collect::<Vec<_>>(), ["f0", "f2", "f4"]);
            assert_eq!(remaining(&tree), 5);
        }
    }

    #[test]
    fn a_lost_connection_is_asked_about_once_for_the_folder() {
        for fault in [Fault::LostOnce, Fault::Unplugged] {
            let tree = server(&[("/src/f1", fault)], false, false);
            let (done, copied) = download(&tree, true, |_| Answer::Skip);
            assert_eq!(done.questions.len(), 1);
            assert_eq!(done.questions[0].0, remote("/src"));
            assert_eq!(copied.len(), 1);
            assert_eq!(remaining(&tree), 5);
        }
    }

    #[test]
    fn a_retried_folder_records_what_it_skipped_once() {
        for moving in [false, true] {
            let tree = server(
                &[("/src/f1", Fault::Denied), ("/src/f3", Fault::LostOnce)],
                false,
                false,
            );
            let mut answers = [Answer::Skip, Answer::Retry, Answer::Skip].into_iter();
            let (done, copied) = download(&tree, moving, |_| answers.next().unwrap());
            assert_eq!(done.questions.len(), 3);
            assert_eq!(copied.len(), 4);
            assert_eq!(done.errors().len(), 1 + usize::from(moving));
            assert_eq!(remaining(&tree), 5);
        }
    }

    /// A chosen folder that cannot be listed costs itself only, not the job.
    #[test]
    fn an_unreadable_source_folder_is_asked_about_alone() {
        for (moving, follow) in [(false, false), (true, false), (false, true), (true, true)] {
            let folder = Folder::new();
            let src = folder.src();
            fs::create_dir(src.join("locked")).unwrap();
            folder.file("locked/inner");
            folder.lock(&["locked"]);
            let sources = vec![
                Location::local(src.join("locked")),
                Location::local(src.join("f00")),
                Location::local(src.join("f01")),
            ];
            let to = Location::local(folder.target.path());
            let registry = Arc::new(VfsRegistry::default());
            let done = if moving {
                let mut operation = Move::new(sources, to);
                operation.options.copy_options.follow_symlinks = follow;
                drive(registry, operation, |_| Answer::Skip)
            } else {
                let mut operation = Copy::new(sources, to);
                operation.options.follow_symlinks = follow;
                drive(registry, operation, |_| Answer::Skip)
            };
            mode(&src.join("locked"), 0o755);
            assert_eq!(done.questions.len(), 1, "{:?}", done.outcome);
            assert_eq!(done.questions[0].0, Location::local(src.join("locked")));
            assert_eq!(done.errors().len(), 1, "{:?}", done.outcome);
            assert_eq!(
                files(folder.target.path()).keys().collect::<Vec<_>>(),
                ["f00", "f01"]
            );
            assert!(src.join("locked/inner").exists(), "the source is kept");
            assert_eq!(src.join("f00").exists(), !moving);
        }
    }

    #[test]
    fn a_masked_copy_leaves_out_an_unreadable_folder_alone() {
        for moving in [false, true] {
            let folder = Folder::new();
            let src = folder.src();
            fs::create_dir_all(src.join("sub/locked")).unwrap();
            folder.file("sub/locked/inner");
            folder.file("sub/a");
            folder.lock(&["sub/locked"]);
            let run = |answer: fn(&Location) -> Answer| {
                let sources = vec![Location::local(&src)];
                let to = Location::local(folder.target.path());
                let registry = Arc::new(VfsRegistry::default());
                let mask = Some(crate::Mask::parse("*").unwrap());
                if moving {
                    let mut operation = Move::new(sources, to);
                    operation.options.copy_options.mask = mask;
                    drive(registry, operation, answer)
                } else {
                    let mut operation = Copy::new(sources, to);
                    operation.options.mask = mask;
                    drive(registry, operation, answer)
                }
            };
            let done = run(|_| Answer::Skip);
            assert_eq!(done.questions.len(), 1, "{:?}", done.outcome);
            assert_eq!(done.questions[0].0, Location::local(src.join("sub/locked")));
            assert_eq!(done.errors().len(), 1, "{:?}", done.outcome);
            assert_eq!(files(&folder.copied()).len(), 21, "moving: {moving}");
            mode(&src.join("sub/locked"), 0o755);
            assert!(src.join("sub/locked/inner").exists(), "it stays");
        }
    }

    #[test]
    fn a_masked_move_keeps_a_link_to_a_folder_it_could_not_list_whole() {
        let folder = Folder::new();
        let src = folder.src();
        let outside = folder.source.path().join("outside");
        fs::create_dir_all(outside.join("locked")).unwrap();
        fs::write(outside.join("a"), b"data").unwrap();
        std::os::unix::fs::symlink(&outside, src.join("link")).unwrap();
        mode(&outside.join("locked"), 0);
        let mut operation = Move::new(
            vec![Location::local(&src)],
            Location::local(folder.target.path()),
        );
        operation.options.copy_options.mask = Some(crate::Mask::parse("*").unwrap());
        operation.options.copy_options.follow_symlinks = true;
        let done = drive(Arc::new(VfsRegistry::default()), operation, |_| {
            Answer::Skip
        });
        mode(&outside.join("locked"), 0o755);
        assert_eq!(done.errors().len(), 1, "{:?}", done.outcome);
        assert!(src.join("link").is_symlink(), "the link stays");
        assert!(folder.copied().join("link/a").exists());
    }

    #[test]
    fn a_masked_copy_retries_a_folder_it_could_not_list() {
        let folder = Folder::new();
        let src = folder.src();
        fs::create_dir(src.join("locked")).unwrap();
        folder.file("locked/inner");
        folder.lock(&["locked"]);
        let mut copy = Copy::new(
            vec![Location::local(&src)],
            Location::local(folder.target.path()),
        );
        copy.options.mask = Some(crate::Mask::parse("*").unwrap());
        let done = drive(Arc::new(VfsRegistry::default()), copy, |location| {
            let Location::Local(path) = location else {
                panic!("{location}");
            };
            mode(path, 0o755);
            Answer::Retry
        });
        assert_eq!(done.outcome, Outcome::Ok);
        assert_eq!(files(&folder.copied()).len(), 21);
    }

    mod packing {
        use super::*;
        use crate::ops::{Pack, PackFormat, PackOptions, Unpack};

        const FORMATS: [(PackFormat, &str); 4] = [
            (PackFormat::Zip, "a.zip"),
            (PackFormat::Tar, "a.tar"),
            (PackFormat::TarGz, "a.tar.gz"),
            (PackFormat::SevenZip, "a.7z"),
        ];

        /// `src` with `f00`..`f19`, `sub/a`, `sub/b` and `locked/inner`.
        fn tree() -> Folder {
            let folder = Folder::new();
            fs::create_dir(folder.src().join("sub")).unwrap();
            fs::create_dir(folder.src().join("locked")).unwrap();
            for name in ["sub/a", "sub/b", "locked/inner"] {
                folder.file(name);
            }
            folder
        }

        fn pack(
            sources: Vec<Location>,
            output: &Path,
            format: PackFormat,
            answer: impl FnMut(&Location) -> Answer,
        ) -> Done {
            let operation = Pack::new(sources, output, PackOptions::for_format(format));
            drive(Arc::new(VfsRegistry::default()), operation, answer)
        }

        fn unpacked(folder: &Folder, archive: &Path) -> BTreeMap<String, u64> {
            let into = folder.source.path().join("unpacked");
            fs::create_dir(&into).unwrap();
            let done = drive(
                Arc::new(VfsRegistry::default()),
                Unpack::new(archive, &into),
                |_| Answer::Abort,
            );
            assert_eq!(done.outcome, Outcome::Ok);
            let found = files(&into);
            fs::remove_dir_all(into).unwrap();
            found
        }

        #[test]
        fn skip_packs_everything_else() {
            for (format, name) in FORMATS {
                let folder = tree();
                folder.lock(&["f03", "sub/b", "locked"]);
                let output = folder.target.path().join(name);
                let done = pack(vec![Location::local(folder.src())], &output, format, |_| {
                    Answer::Skip
                });
                mode(&folder.src().join("locked"), 0o755);
                assert_eq!(done.questions.len(), 3, "{name}: {:?}", done.outcome);
                assert_eq!(done.errors().len(), 3, "{name}: {:?}", done.outcome);
                let found = unpacked(&folder, &output);
                // 20 files and `sub/a`, without `f03`.
                assert_eq!(found.len(), 20, "{name}: {found:?}");
                assert!(found.values().all(|size| *size == 4), "{name}: {found:?}");
                for left_out in ["src/f03", "src/sub/b", "src/locked/inner"] {
                    assert!(!found.contains_key(left_out), "{name}: {left_out}");
                }
                assert!(folder.src().join("f03").exists());
            }
        }

        #[test]
        fn retry_packs_what_became_readable() {
            for (format, name) in FORMATS {
                let folder = tree();
                folder.lock(&["f03", "locked"]);
                let output = folder.target.path().join(name);
                let done = pack(
                    vec![Location::local(folder.src())],
                    &output,
                    format,
                    |location| {
                        let Location::Local(path) = location else {
                            panic!("{location}");
                        };
                        mode(path, if path.is_dir() { 0o755 } else { 0o644 });
                        Answer::Retry
                    },
                );
                assert_eq!(done.outcome, Outcome::Ok, "{name}");
                assert_eq!(done.questions.len(), 2, "{name}");
                assert_eq!(unpacked(&folder, &output).len(), 23, "{name}");
            }
        }

        /// "Apply to all" with Retry tries each item once, then asks again.
        #[test]
        fn retrying_all_asks_again_for_a_folder_that_stays_unreadable() {
            let folder = tree();
            folder.lock(&["locked"]);
            let output = folder.target.path().join("a.zip");
            let mut answers = [all(Answer::Retry), Answer::Skip].into_iter();
            let done = pack(
                vec![Location::local(folder.src())],
                &output,
                PackFormat::Zip,
                |_| answers.next().unwrap(),
            );
            mode(&folder.src().join("locked"), 0o755);
            assert_eq!(done.questions.len(), 2);
            assert_eq!(done.errors().len(), 1);
        }

        #[test]
        fn abort_and_nothing_left_write_no_archive() {
            for (format, name) in FORMATS {
                let folder = tree();
                folder.lock(&["f03", "f07", "locked"]);
                let output = folder.target.path().join(name);
                let done = pack(vec![Location::local(folder.src())], &output, format, |_| {
                    Answer::Abort
                });
                assert_eq!(done.outcome, Outcome::Cancelled, "{name}");
                let sources = ["f03", "f07", "locked"]
                    .map(|name| Location::local(folder.src().join(name)))
                    .to_vec();
                let done = pack(sources, &output, format, |_| Answer::Skip);
                mode(&folder.src().join("locked"), 0o755);
                assert_eq!(done.errors().len(), 3, "{name}: {:?}", done.outcome);
                assert_eq!(
                    fs::read_dir(folder.target.path()).unwrap().count(),
                    0,
                    "{name}: no archive and no temporary file"
                );
            }
        }
    }

    /// Retrying the whole source starts its bytes over, not only its items.
    #[test]
    fn retrying_a_source_counts_its_bytes_once() {
        for moving in [false, true] {
            let tree = server(&[("/src/f3", Fault::LostOnce)], false, false);
            let (done, copied) = download(&tree, moving, |_| Answer::Retry);
            assert_eq!(done.questions.len(), 1);
            assert_eq!(copied.len(), 5);
            assert_eq!(done.progress.files_done, done.progress.files_total);
            assert_eq!(done.progress.bytes_done, 20, "moving: {moving}");
        }
        let tree = server(&[("/src/f3", Fault::LostOnce)], false, false);
        let target = tempdir().unwrap();
        let mut copy = Copy::new(vec![remote("/src")], Location::local(target.path()));
        copy.options.mask = Some(crate::Mask::parse("f*").unwrap());
        let done = drive(registry(&tree), copy, |_| Answer::Retry);
        assert_eq!(done.progress.bytes_done, 20, "filtered");
    }

    #[test]
    fn a_full_target_is_asked_about_once() {
        for moving in [false, true] {
            let folder = Folder::new();
            let tree = server(&[], true, false);
            let sources = vec![Location::local(folder.src())];
            let to = remote("/dst");
            let done = if moving {
                drive(registry(&tree), Move::new(sources, to), |_| Answer::Skip)
            } else {
                drive(registry(&tree), Copy::new(sources, to), |_| Answer::Skip)
            };
            assert_eq!(done.questions.len(), 1, "{:?}", done.questions);
            assert_eq!(done.questions[0].0, Location::local(folder.src()));
            assert!(
                tree.files
                    .lock()
                    .unwrap()
                    .keys()
                    .all(|p| !p.contains("dst"))
            );
            assert_eq!(files(&folder.src()).len(), 20);
        }
    }

    /// Server-side copies (object stores, the elevation helper) do not say
    /// which side failed: the source is asked.
    #[test]
    fn a_failed_server_side_copy_is_the_files_own_only_if_it_cannot_be_read() {
        for (fault, asked, copied) in [
            (Fault::Denied, "/src/f1", 4),
            (Fault::CopyRefused, "/src", 1),
        ] {
            let tree = server(&[("/src/f1", fault)], false, true);
            let done = drive(
                registry(&tree),
                Copy::new(vec![remote("/src")], remote("/dst")),
                |_| Answer::Skip,
            );
            assert_eq!(done.questions.len(), 1);
            assert_eq!(done.questions[0].0, remote(asked));
            let files = tree.files.lock().unwrap();
            let at_target = files.keys().filter(|p| p.starts_with("/dst/")).count();
            assert_eq!(at_target, copied, "{files:?}");
        }
    }
}

//! No file lost or damaged, whatever fails: each step of a copy and of a move
//! made to fail, or the process killed there (see [`crate::fileops::fault`]).
//! A move is made to copy by failing its rename as one to another file system
//! does.

// Paths are shown quoted in the messages.
#![allow(clippy::unnecessary_debug_formatting)]

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use tempfile::tempdir;

use super::copy::Copy;
use super::move_op::Move;
use super::{CopyOptions, Delete, DeleteOptions};
use crate::coding::DecodeFiles;
use crate::fileops::fault::{Action, Point, arm, hits};
use crate::jobs::{Answer, ConflictPolicy, JobEvent, JobManager, JobState, Operation, Outcome};
use crate::jobs::{DeleteMode, JobPhase};
use crate::rename::{MultiRename, RenameItem, RenamePlan, RenameResults, UndoMultiRename};
use crate::split::SplitFile;
use crate::sync::{SyncAction, SyncOptions, SyncRun, apply_action, compare, plan_sync};
use crate::vfs::{CancelToken, VfsRegistry};
use crate::{Location, Mask};

const EIO: i32 = 5;
const EXDEV: i32 = 18;
const ENOSPC: i32 = 28;
const EDQUOT: i32 = 122;
const EFBIG: i32 = 27;

const POINTS: [Point; 9] = [
    Point::Create,
    Point::Read,
    Point::Write,
    Point::Close,
    Point::Chmod,
    Point::Utimes,
    Point::Rename,
    Point::Sync,
    Point::Unlink,
];

#[derive(Clone, std::marker::Copy, Debug, PartialEq, Eq)]
pub(super) enum Reply {
    Skip,
    SkipAll,
    Abort,
    /// Once, then skip.
    Retry,
}

pub(super) fn run(operation: impl Operation + 'static, reply: Reply) -> Outcome {
    let manager = JobManager::new(1);
    let events = manager.subscribe();
    manager.submit(operation);
    let mut retried = false;
    loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::Question { reply: answer, .. } => {
                let given = match reply {
                    Reply::SkipAll => Answer::ApplyToAll(Box::new(Answer::Skip)),
                    Reply::Retry if !retried => {
                        retried = true;
                        Answer::Retry
                    }
                    Reply::Skip | Reply::Retry => Answer::Skip,
                    Reply::Abort => Answer::Abort,
                };
                answer.send(given).unwrap();
            }
            JobEvent::State {
                state: JobState::Finished(outcome),
                ..
            } => return outcome,
            _ => {}
        }
    }
}

/// What an entry is: a file's content, mode and time, a link's target.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Item {
    Folder,
    File(Vec<u8>, u32, SystemTime),
    Link(PathBuf),
}

pub(crate) fn tree(root: &Path) -> BTreeMap<PathBuf, Item> {
    let mut found = BTreeMap::new();
    let mut open = vec![root.to_path_buf()];
    while let Some(folder) = open.pop() {
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            let metadata = fs::symlink_metadata(&path).unwrap();
            let item = if metadata.is_dir() {
                open.push(path.clone());
                Item::Folder
            } else if metadata.is_symlink() {
                Item::Link(fs::read_link(&path).unwrap())
            } else {
                Item::File(
                    fs::read(&path).unwrap(),
                    metadata.mode() & 0o7777,
                    metadata.modified().unwrap(),
                )
            };
            found.insert(path.strip_prefix(root).unwrap().to_path_buf(), item);
        }
    }
    found
}

fn file(path: &Path, content: &[u8], mode: u32, age: u64) {
    fs::write(path, content).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000 + age);
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(time)
        .unwrap();
}

/// A source folder `from/top` and the folder `to`, which already holds older
/// files of two of its names.
fn build(root: &Path) -> (PathBuf, PathBuf) {
    let (from, to) = (root.join("from"), root.join("to"));
    let top = from.join("top");
    fs::create_dir_all(top.join("sub")).unwrap();
    file(&top.join("a"), &[b'a'; 5000], 0o640, 1);
    file(&top.join("sub/b"), &[b'b'; 9000], 0o755, 2);
    file(&top.join("sub/c"), b"", 0o600, 3);
    symlink("a", top.join("link")).unwrap();
    file(&from.join("single"), &[b's'; 3000], 0o644, 4);
    fs::create_dir_all(to.join("top/sub")).unwrap();
    file(&to.join("top/a"), b"old a", 0o644, 5);
    file(&to.join("single"), b"old single", 0o644, 6);
    symlink("old", to.join("top/link")).unwrap();
    (from, to)
}

fn options() -> CopyOptions {
    CopyOptions {
        preserve_permissions: true,
        conflict_policy: ConflictPolicy::Overwrite,
        // Each step of the plain loop has its point.
        native_copy: false,
        ..CopyOptions::default()
    }
}

fn operation(
    moving: bool,
    masked: bool,
    from: &Path,
    to: &Path,
) -> Box<dyn FnOnce(Reply) -> Outcome> {
    let sources = vec![
        Location::local(from.join("top")),
        Location::local(from.join("single")),
    ];
    if moving {
        let mut operation = Move::new(sources, Location::local(to));
        operation.options.copy_options = options();
        operation.options.copy_options.mask = masked.then(|| Mask::parse("*").unwrap());
        Box::new(move |reply| run(operation, reply))
    } else {
        let mut operation = Copy::new(sources, Location::local(to));
        operation.options = options();
        operation.options.mask = masked.then(|| Mask::parse("*").unwrap());
        Box::new(move |reply| run(operation, reply))
    }
}

/// The rules that hold however a copy or move ends. `partial`: partial files
/// may be left (after a kill).
fn check(
    what: &str,
    moving: bool,
    partial: bool,
    before: &BTreeMap<PathBuf, Item>,
    old: &BTreeMap<PathBuf, Item>,
    from: &Path,
    to: &Path,
) {
    let (source, target) = (tree(from), tree(to));
    for (path, item) in before {
        // Nothing in the source is changed, and a copy removes nothing.
        if let Some(left) = source.get(path) {
            assert_eq!(left, item, "{what}: source {path:?}");
        } else {
            assert!(moving, "{what}: {path:?} gone from the source");
            if *item != Item::Folder {
                assert_eq!(target.get(path), Some(item), "{what}: {path:?} lost");
            }
        }
    }
    for (path, item) in &target {
        let name = path.file_name().unwrap().to_string_lossy();
        if name.contains(".lcmd-part") {
            assert!(partial, "{what}: partial file left {path:?}");
            continue;
        }
        // Under its name: the old entry or the whole new one.
        match item {
            Item::Folder => {}
            Item::File(content, ..) => assert!(
                old.get(path) == Some(item)
                    || before.get(path) == Some(item)
                    // Named before its time and mode are set: whole all the same.
                    || (partial && matches!(before.get(path), Some(Item::File(full, ..)) if full == content)),
                "{what}: half or changed file {path:?}"
            ),
            Item::Link(_) => assert!(
                old.get(path) == Some(item) || before.get(path) == Some(item),
                "{what}: link {path:?}"
            ),
        }
    }
    for path in old.keys() {
        assert!(target.contains_key(path), "{what}: old {path:?} is gone");
    }
}

fn fault_matrix(moving: bool, masked: bool) {
    for point in POINTS {
        for (number, errno) in [ENOSPC, EIO, EDQUOT, EFBIG].into_iter().enumerate() {
            for reply in [Reply::Skip, Reply::SkipAll, Reply::Abort, Reply::Retry] {
                // Every step once with one error number; all numbers at the
                // steps that write.
                if number > 0 && !matches!(point, Point::Write | Point::Close) {
                    continue;
                }
                for nth in 1.. {
                    let dir = tempdir().unwrap();
                    let (from, to) = build(dir.path());
                    let (before, old) = (tree(&from), tree(&to));
                    let _other_device =
                        moving.then(|| arm(&from, Point::Rename, 1, Action::Fail(EXDEV)));
                    let _other_device_2 =
                        moving.then(|| arm(&from, Point::Rename, 2, Action::Fail(EXDEV)));
                    // Renames and unlinks of the sources are another step.
                    let below = match point {
                        Point::Unlink => &from,
                        _ => &to,
                    };
                    let fault = arm(below, point, nth, Action::Fail(errno));
                    let outcome = operation(moving, masked, &from, &to)(reply);
                    let what = format!("{point:?} {nth} errno {errno} {reply:?} {outcome:?}");
                    check(&what, moving, false, &before, &old, &from, &to);
                    if matches!(outcome, Outcome::Ok) {
                        for (path, item) in &before {
                            if *item != Item::Folder {
                                assert_eq!(tree(&to).get(path), Some(item), "{what}: {path:?}");
                            }
                        }
                        // A masked move leaves the folders.
                        if moving && !masked {
                            assert!(tree(&from).is_empty(), "{what}: reported as moved");
                        }
                    }
                    if hits(&fault) < nth {
                        assert_eq!(outcome, Outcome::Ok, "{what}");
                        break;
                    }
                }
            }
        }
    }
}

#[test]
fn a_copy_with_a_failing_step_loses_and_damages_nothing() {
    fault_matrix(false, false);
}

#[test]
fn a_move_with_a_failing_step_loses_and_damages_nothing() {
    fault_matrix(true, false);
}

#[test]
fn a_masked_move_with_a_failing_step_loses_and_damages_nothing() {
    fault_matrix(true, true);
}

const CHILD: &str = "LCMD_FAULT_CHILD";

/// The process that is killed: does nothing unless started by
/// [`a_killed_copy_or_move_loses_and_damages_nothing`].
#[test]
fn killed_child() {
    let Ok(plan) = std::env::var(CHILD) else {
        return;
    };
    let mut plan = plan.split('\n');
    let kind = plan.next();
    if kind == Some("rename") {
        let nth: usize = plan.next().unwrap().parse().unwrap();
        let root = PathBuf::from(plan.next().unwrap());
        if let Some(notes) = plan.next() {
            let run_info = crate::diagnostics::run::RunInfo::current();
            crate::unfinished::start(PathBuf::from(notes), &run_info);
        }
        let _kill = arm(&root, Point::Rename, nth, Action::Kill);
        run(multi_rename(&root).0, Reply::Abort);
        return;
    }
    if kind == Some("noted") {
        killed_with_notes(Path::new(plan.next().unwrap()));
        return;
    }
    let moving = kind == Some("move");
    let point: usize = plan.next().unwrap().parse().unwrap();
    let nth: usize = plan.next().unwrap().parse().unwrap();
    let root = PathBuf::from(plan.next().unwrap());
    let (from, to) = (root.join("from"), root.join("to"));
    let _other_device = moving.then(|| arm(&from, Point::Rename, 1, Action::Fail(EXDEV)));
    let _other_device_2 = moving.then(|| arm(&from, Point::Rename, 2, Action::Fail(EXDEV)));
    let below = match POINTS[point] {
        Point::Unlink => &from,
        _ => &to,
    };
    let _kill = arm(below, POINTS[point], nth, Action::Kill);
    operation(moving, false, &from, &to)(Reply::Abort);
}

#[test]
fn a_killed_copy_or_move_loses_and_damages_nothing() {
    let name = format!(
        "{}::killed_child",
        module_path!().split_once("::").unwrap().1
    );
    let mut killed = 0;
    for moving in [false, true] {
        for (number, point) in POINTS.into_iter().enumerate() {
            for nth in 1.. {
                let dir = tempdir().unwrap();
                let (from, to) = build(dir.path());
                let (before, old) = (tree(&from), tree(&to));
                let plan = format!(
                    "{}\n{number}\n{nth}\n{}",
                    if moving { "move" } else { "copy" },
                    dir.path().display()
                );
                let status = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", &name])
                    .env(CHILD, plan)
                    .stdout(std::process::Stdio::null())
                    .status()
                    .unwrap();
                let what = format!("moving {moving}, killed at {point:?} {nth}");
                check(&what, moving, true, &before, &old, &from, &to);
                if status.signal() != Some(9) {
                    assert!(status.success(), "{what}: {status}");
                    break;
                }
                killed += 1;
            }
        }
    }
    assert!(killed > 40, "the child was killed only {killed} times");
}

/// Copies `from` to `to` as the app does, and is killed in the second file
/// once its notes are written.
fn killed_with_notes(root: &Path) {
    let run_info = crate::diagnostics::run::RunInfo::current();
    let notes = root.join("notes");
    crate::unfinished::start(notes.clone(), &run_info);
    let written = notes.join(format!("{}.notes", run_info.id));
    let (from, to) = (root.join("from"), root.join("to"));
    let _kill = arm(
        &to,
        Point::Write,
        2,
        Action::Call(Arc::new(move |_| {
            while !fs::read_to_string(&written).is_ok_and(|text| text.contains("\"part\"")) {
                std::thread::sleep(Duration::from_millis(10));
            }
            let _ =
                nix::sys::signal::kill(nix::unistd::Pid::this(), nix::sys::signal::Signal::SIGKILL);
        })),
    );
    operation(false, false, &from, &to)(Reply::Abort);
}

#[test]
fn the_next_start_removes_what_a_killed_copy_left() {
    let name = format!(
        "{}::killed_child",
        module_path!().split_once("::").unwrap().1
    );
    let dir = tempdir().unwrap();
    let (from, to) = build(dir.path());
    let before = tree(&from);
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &name])
        .env(CHILD, format!("noted\n{}", dir.path().display()))
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert_eq!(status.signal(), Some(9), "{status}");
    let parts = |tree: &BTreeMap<PathBuf, Item>| {
        tree.keys()
            .filter(|path| path.to_string_lossy().contains(".lcmd-part-"))
            .count()
    };
    let mut there = tree(&to);
    assert_eq!(parts(&there), 1);
    let found = crate::unfinished::sweep(&dir.path().join("notes"), "0-0-0");
    assert_eq!(found.removed.len(), 1, "{found:?}");
    assert!(found.interrupted && found.left.is_empty() && found.restored.is_empty());
    // Nothing but that file went.
    there.retain(|path, _| !path.to_string_lossy().contains(".lcmd-part-"));
    assert_eq!(tree(&to), there);
    assert_eq!(tree(&from), before);
    assert_eq!(fs::read_dir(dir.path().join("notes")).unwrap().count(), 0);
}

#[test]
fn a_move_writes_the_copies_to_disk_before_it_removes_a_source() {
    let dir = tempdir().unwrap();
    let (from, to) = build(dir.path());
    let _other_device = arm(&from, Point::Rename, 1, Action::Fail(EXDEV));
    let _other_device_2 = arm(&from, Point::Rename, 2, Action::Fail(EXDEV));
    let synced = Arc::new(AtomicBool::new(false));
    let seen = synced.clone();
    let _sync = arm(
        &to,
        Point::Sync,
        1,
        Action::Call(Arc::new(move |_| seen.store(true, Ordering::SeqCst))),
    );
    let seen = synced.clone();
    let unlink = arm(
        &from,
        Point::Unlink,
        1,
        Action::Call(Arc::new(move |_| assert!(seen.load(Ordering::SeqCst)))),
    );
    assert_eq!(
        operation(true, false, &from, &to)(Reply::Abort),
        Outcome::Ok
    );
    assert!(synced.load(Ordering::SeqCst) && hits(&unlink) > 0);
}

/// Moves `from/top` and `from/single`, `change` happening to the source once
/// the first file has been copied.
fn move_while(change: impl Fn(&Path) + Send + Sync + 'static) -> (tempfile::TempDir, Outcome) {
    let dir = tempdir().unwrap();
    let (from, to) = build(dir.path());
    fs::remove_dir_all(&to).unwrap();
    fs::create_dir(&to).unwrap();
    let _other_device = arm(&from, Point::Rename, 1, Action::Fail(EXDEV));
    let _other_device_2 = arm(&from, Point::Rename, 2, Action::Fail(EXDEV));
    let source = from.clone();
    let _sync = arm(
        &to,
        Point::Sync,
        1,
        Action::Call(Arc::new(move |_| change(&source))),
    );
    let outcome = operation(true, false, &from, &to)(Reply::Abort);
    (dir, outcome)
}

#[test]
fn a_move_keeps_a_source_that_got_a_new_file_meanwhile() {
    let (dir, outcome) = move_while(|from| {
        fs::write(from.join("top/sub/new"), "new").unwrap();
    });
    assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
    let new = dir.path().join("from/top/sub/new");
    assert_eq!(fs::read_to_string(new).unwrap(), "new");
}

#[test]
fn a_move_keeps_a_source_that_changed_meanwhile() {
    for name in ["top/a", "single"] {
        let (dir, outcome) = move_while(move |from| {
            let mut file = fs::File::options()
                .append(true)
                .open(from.join(name))
                .unwrap();
            file.write_all(b"more").unwrap();
        });
        assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
        let kept = fs::read(dir.path().join("from").join(name)).unwrap();
        assert!(kept.ends_with(b"more"), "{name}");
    }
}

#[test]
fn a_split_that_fails_or_is_killed_leaves_no_half_file_under_a_name() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("big");
    fs::write(&source, vec![b'x'; 3000]).unwrap();
    let out = dir.path().join("out");
    for point in [Point::Read, Point::Write, Point::Rename] {
        for nth in 1.. {
            let _ = fs::remove_dir_all(&out);
            fs::create_dir(&out).unwrap();
            fs::write(out.join("big.002"), "old part").unwrap();
            fs::write(out.join("big.crc"), "old crc").unwrap();
            let split =
                SplitFile::new(Location::local(&source), Location::local(&out), 1000, false);
            let folder = out.clone();
            // What a kill at this step would leave.
            let _killed = arm(
                &out,
                point,
                nth,
                Action::Call(Arc::new(move |_| {
                    for (path, item) in tree(&folder) {
                        let Item::File(content, ..) = item else {
                            panic!("{path:?}");
                        };
                        let name = path.to_string_lossy().into_owned();
                        assert!(
                            name.contains(".lcmd-part")
                                || content == vec![b'x'; 1000]
                                || content == b"old part"
                                || content == b"old crc",
                            "half file under {name}"
                        );
                    }
                })),
            );
            let fault = arm(&out, point, nth, Action::Fail(ENOSPC));
            let manager_outcome = run_with_overwrite(split);
            if hits(&fault) < nth {
                assert_eq!(manager_outcome, Outcome::Ok);
                break;
            }
            assert_ne!(manager_outcome, Outcome::Ok, "{point:?} {nth}");
            for (path, item) in tree(&out) {
                let Item::File(content, ..) = item else {
                    panic!("{path:?}");
                };
                let name = path.to_string_lossy().into_owned();
                assert!(!name.contains(".lcmd-part"), "{point:?} {nth}: {name}");
                assert!(
                    content == vec![b'x'; 1000] || content == b"old part" || content == b"old crc",
                    "{point:?} {nth}: half file {name}"
                );
            }
            assert!(out.join("big.002").exists(), "{point:?} {nth}");
            assert!(out.join("big.crc").exists(), "{point:?} {nth}");
        }
    }
}

/// Runs `operation`, overwriting what is there.
pub(super) fn run_with_overwrite(operation: impl Operation + 'static) -> Outcome {
    let manager = JobManager::new(1);
    let events = manager.subscribe();
    manager.submit(operation);
    loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::Question { reply, .. } => {
                reply.send(Answer::Overwrite).unwrap();
            }
            JobEvent::State {
                state: JobState::Finished(outcome),
                ..
            } => return outcome,
            _ => {}
        }
    }
}

#[test]
fn a_decoding_that_fails_keeps_the_file_it_was_to_replace() {
    let dir = tempdir().unwrap();
    let input = dir.path().join("data.bin.b64");
    fs::write(&input, "aGVsbG8gd29ybGQ=\n").unwrap();
    let out = dir.path().join("out");
    fs::create_dir(&out).unwrap();
    fs::write(out.join("data.bin"), "old").unwrap();
    for point in [Point::Write, Point::Rename] {
        let _fault = arm(&out, point, 1, Action::Fail(ENOSPC));
        let outcome = run_with_overwrite(DecodeFiles::new(
            vec![Location::local(&input)],
            Location::local(&out),
        ));
        assert_ne!(outcome, Outcome::Ok, "{point:?}");
        assert_eq!(tree(&out).len(), 1, "{point:?}");
        assert_eq!(fs::read(out.join("data.bin")).unwrap(), b"old", "{point:?}");
    }
}

#[test]
fn a_delete_reports_what_it_could_not_delete() {
    let dir = tempdir().unwrap();
    let (from, _) = build(dir.path());
    let locked = from.join("top/sub");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o500)).unwrap();
    let delete = Delete::with_options(
        vec![Location::local(from.join("top"))],
        DeleteOptions {
            recursive: true,
            mode: DeleteMode::Permanent,
        },
    );
    let outcome = run(delete, Reply::Skip);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
    assert_ne!(outcome, Outcome::Ok);
    assert!(locked.join("b").exists());
}

/// Runs `operation`, cancelling it when `point` below `root` is reached the
/// `nth` time. Returns the outcome and whether the point was reached.
fn run_cancelled(
    operation: Box<dyn FnOnce(&JobManager) -> crate::jobs::JobId>,
    root: &Path,
    point: Point,
    nth: usize,
) -> (Outcome, bool) {
    let manager = JobManager::new(1);
    let events = manager.subscribe();
    let (reached, waiting) = std::sync::mpsc::channel::<()>();
    let (cancelled, go) = std::sync::mpsc::channel::<()>();
    let go = std::sync::Mutex::new(go);
    let fault = arm(
        root,
        point,
        nth,
        Action::Call(Arc::new(move |_| {
            reached.send(()).unwrap();
            go.lock().unwrap().recv().unwrap();
        })),
    );
    let id = operation(&manager);
    loop {
        if waiting.try_recv().is_ok() {
            manager.cancel(id);
            cancelled.send(()).unwrap();
        }
        match events.recv_timeout(Duration::from_millis(1)) {
            Ok(JobEvent::Question { reply, .. }) => reply.send(Answer::Skip).unwrap(),
            Ok(JobEvent::State {
                state: JobState::Finished(outcome),
                ..
            }) => return (outcome, hits(&fault) >= nth),
            _ => {}
        }
    }
}

fn submitted(
    moving: bool,
    masked: bool,
    from: &Path,
    to: &Path,
) -> Box<dyn FnOnce(&JobManager) -> crate::jobs::JobId> {
    let sources = vec![
        Location::local(from.join("top")),
        Location::local(from.join("single")),
    ];
    let mut options = options();
    options.mask = masked.then(|| Mask::parse("*").unwrap());
    if moving {
        let mut operation = Move::new(sources, Location::local(to));
        operation.options.copy_options = options;
        Box::new(move |manager| manager.submit(operation))
    } else {
        let mut operation = Copy::new(sources, Location::local(to));
        operation.options = options;
        Box::new(move |manager| manager.submit(operation))
    }
}

/// Makes every rename of a source fail as one to another file system does.
fn other_device(from: &Path) -> [crate::fileops::fault::Armed; 8] {
    [1, 2, 3, 4, 5, 6, 7, 8].map(|nth| arm(from, Point::Rename, nth, Action::Fail(EXDEV)))
}

#[test]
fn a_cancel_at_any_step_loses_and_damages_nothing() {
    for (moving, masked) in [(false, false), (true, false), (true, true)] {
        for point in POINTS {
            for nth in 1.. {
                let dir = tempdir().unwrap();
                let (from, to) = build(dir.path());
                let (before, old) = (tree(&from), tree(&to));
                let _other = moving.then(|| other_device(&from));
                let below = if point == Point::Unlink { &from } else { &to };
                let job = submitted(moving, masked, &from, &to);
                let (outcome, reached) = run_cancelled(job, below, point, nth);
                let what = format!("{moving} {masked} cancel at {point:?} {nth}: {outcome:?}");
                check(&what, moving, false, &before, &old, &from, &to);
                if !reached {
                    assert_eq!(outcome, Outcome::Ok, "{what}");
                    break;
                }
            }
        }
    }
}

/// The entry `path` itself, when it is a file.
fn as_file(path: &Path) -> Option<Item> {
    let metadata = fs::symlink_metadata(path).ok()?;
    metadata.is_file().then(|| {
        Item::File(
            fs::read(path).unwrap(),
            metadata.mode() & 0o7777,
            metadata.modified().unwrap(),
        )
    })
}

/// What another program does to the folder written into.
#[derive(Clone, std::marker::Copy, Debug)]
enum Meanwhile {
    /// Renamed away.
    MovedAway,
    Deleted,
    /// Renamed away, and a link to another folder put in its place.
    Linked,
}

#[test]
fn a_target_folder_that_vanishes_or_is_replaced_costs_no_source() {
    let mut through_link = false;
    for moving in [false, true] {
        for meanwhile in [Meanwhile::MovedAway, Meanwhile::Deleted, Meanwhile::Linked] {
            for folder in ["to/top", "to"] {
                for point in POINTS {
                    // A copy deleted as its source is removed is like one
                    // deleted right after the move: nothing can tell.
                    if point == Point::Unlink && matches!(meanwhile, Meanwhile::Deleted) {
                        continue;
                    }
                    for nth in 1.. {
                        let dir = tempdir().unwrap();
                        let (from, to) = build(dir.path());
                        let before = tree(&from);
                        let _other = moving.then(|| other_device(&from));
                        let elsewhere = dir.path().join("elsewhere");
                        fs::create_dir(&elsewhere).unwrap();
                        let (target, away) = (dir.path().join(folder), dir.path().join("away"));
                        let link = elsewhere.clone();
                        let done = Arc::new(AtomicBool::new(false));
                        let did = done.clone();
                        let _change = arm(
                            dir.path(),
                            point,
                            nth,
                            Action::Call(Arc::new(move |_| {
                                did.store(true, Ordering::SeqCst);
                                match meanwhile {
                                    Meanwhile::Deleted => {
                                        let _ = fs::remove_dir_all(&target);
                                    }
                                    Meanwhile::MovedAway => {
                                        let _ = fs::rename(&target, &away);
                                    }
                                    Meanwhile::Linked => {
                                        let _ = fs::rename(&target, &away);
                                        let _ = symlink(&link, &target);
                                    }
                                }
                            })),
                        );
                        let outcome = operation(moving, false, &from, &to)(Reply::Skip);
                        let what = format!(
                            "{moving} {meanwhile:?} {folder} at {point:?} {nth}: {outcome:?}"
                        );
                        // Every source file is still there, or its whole copy is.
                        let (source, mut others) = (tree(&from), Vec::new());
                        for part in ["to", "away", "elsewhere"] {
                            others.extend(tree(&dir.path().join(part)).into_values());
                        }
                        // With the folder gone, a later source is written
                        // under its name.
                        others.extend(as_file(&dir.path().join("to")));
                        for (path, item) in &before {
                            if let Some(left) = source.get(path) {
                                assert_eq!(left, item, "{what}: source {path:?}");
                            } else if matches!(item, Item::File(..)) {
                                assert!(others.contains(item), "{what}: {path:?} lost");
                            }
                        }
                        through_link |= !tree(&elsewhere).is_empty();
                        if !done.load(Ordering::SeqCst) {
                            break;
                        }
                    }
                }
            }
        }
    }
    eprintln!("written through a link put in the target's place: {through_link}");
}

#[test]
fn an_abort_at_the_last_removal_ends_a_masked_move_as_cancelled() {
    let dir = tempdir().unwrap();
    let (from, to) = build(dir.path());
    fs::remove_dir_all(&to).unwrap();
    fs::create_dir(&to).unwrap();
    let before = tree(&from);
    let _other = other_device(&from);
    let _unlink = arm(&from, Point::Unlink, 1, Action::Fail(EIO));
    let outcome = operation(true, true, &from, &to)(Reply::Abort);
    assert_eq!(outcome, Outcome::Cancelled);
    // Nothing after the one that was aborted is removed.
    assert_eq!(tree(&from), before);
}

#[test]
fn a_move_that_cannot_write_its_copies_copies_their_comments() {
    use crate::code_page::CodePage;
    use crate::comments::{CommentSync, FILE_NAME};

    for masked in [false, true] {
        let dir = tempdir().unwrap();
        let (from, to) = (dir.path().join("from"), dir.path().join("to"));
        fs::create_dir(&from).unwrap();
        fs::create_dir(&to).unwrap();
        fs::write(from.join("a"), "a").unwrap();
        fs::write(from.join(FILE_NAME), "a about a\r\n").unwrap();
        let _other = other_device(&from);
        let _sync = arm(&to, Point::Sync, 1, Action::Fail(EIO));
        let mut job = Move::new(vec![Location::local(from.join("a"))], Location::local(&to));
        job.options.copy_options = options();
        job.options.copy_options.mask = masked.then(|| Mask::parse("*").unwrap());
        job.set_comment_sync(CommentSync::new(
            crate::CommentStorage::DescriptIon,
            CodePage::Cp1252,
        ));
        let outcome = run(job, Reply::Skip);
        assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
        for folder in [&from, &to] {
            let text = fs::read_to_string(folder.join(FILE_NAME)).unwrap();
            assert!(text.contains("about a"), "{masked} {folder:?}: {text}");
        }
    }
}

#[test]
fn a_link_that_replaces_something_never_leaves_nothing_there() {
    let dir = tempdir().unwrap();
    let (source, to) = (dir.path().join("link"), dir.path().join("to"));
    symlink("new", &source).unwrap();
    fs::create_dir(&to).unwrap();
    for old_is_link in [true, false] {
        let target = to.join("link");
        let _ = fs::remove_file(&target);
        if old_is_link {
            symlink("old", &target).unwrap();
        } else {
            fs::write(&target, "old").unwrap();
        }
        let old = tree(&to);
        let there = target.clone();
        // What a kill at this step would leave.
        let _killed = arm(
            &to,
            Point::Rename,
            1,
            Action::Call(Arc::new(move |_| {
                assert!(
                    fs::symlink_metadata(&there).is_ok(),
                    "the old entry is gone"
                );
            })),
        );
        let fault = arm(&to, Point::Rename, 1, Action::Fail(ENOSPC));
        let mut job = Copy::new(vec![Location::local(&source)], Location::local(&to));
        job.options = options();
        let outcome = run(job, Reply::Skip);
        assert_eq!(hits(&fault), 1);
        assert_ne!(outcome, Outcome::Ok);
        assert_eq!(tree(&to), old, "old link: {old_is_link}");
    }
}

/// Runs what `operation` makes with a fault at each read, write and rename
/// below `out`, which holds the files `old`: they stay as they are.
fn keeps_old_files<T: Operation + 'static>(
    out: &Path,
    old: &[(&str, &str)],
    operation: impl Fn() -> T,
) {
    for point in [Point::Read, Point::Write, Point::Rename] {
        for nth in 1.. {
            let _ = fs::remove_dir_all(out);
            fs::create_dir(out).unwrap();
            for (name, text) in old {
                fs::write(out.join(name), text).unwrap();
            }
            let before = tree(out);
            let fault = arm(out, point, nth, Action::Fail(ENOSPC));
            let outcome = run_with_overwrite(operation());
            if hits(&fault) < nth {
                assert_eq!(outcome, Outcome::Ok, "{point:?}");
                break;
            }
            assert_ne!(outcome, Outcome::Ok, "{point:?} {nth}");
            assert_eq!(tree(out), before, "{point:?} {nth}");
        }
    }
}

#[test]
fn a_join_that_fails_keeps_the_file_it_was_to_replace() {
    let dir = tempdir().unwrap();
    let out = dir.path().join("out");
    let parts = [dir.path().join("big.001"), dir.path().join("big.002")];
    fs::write(&parts[0], vec![b'x'; 1000]).unwrap();
    fs::write(&parts[1], vec![b'y'; 500]).unwrap();
    keeps_old_files(&out, &[("big", "old")], || {
        crate::split::JoinFiles::new(
            parts.iter().map(Location::local).collect(),
            Location::local(out.join("big")),
            None,
            None,
            "big".to_owned(),
        )
        .0
    });
}

#[test]
fn an_encoding_that_fails_keeps_the_file_it_was_to_replace() {
    use crate::coding::{EncodeFiles, EncodeOptions, Format, SplitBy};

    let dir = tempdir().unwrap();
    let (input, out) = (dir.path().join("data"), dir.path().join("out"));
    fs::write(&input, "hello").unwrap();
    let options = EncodeOptions {
        format: Format::Base64,
        line_length: Some(76),
        split: SplitBy::None,
    };
    let name = EncodeFiles::output_names(&["data".to_owned()], &options).remove(0);
    keeps_old_files(&out, &[(&name, "old")], || {
        EncodeFiles::new(
            vec![Location::local(&input)],
            Location::local(&out),
            options,
        )
    });
}

#[test]
fn a_checksum_file_that_fails_keeps_the_one_it_was_to_replace() {
    use crate::checksum::{Algorithm, ChecksumLayout, CreateChecksums};

    let dir = tempdir().unwrap();
    let (input, out) = (dir.path().join("data"), dir.path().join("out"));
    fs::write(&input, "hello").unwrap();
    keeps_old_files(&out, &[("sums", "old")], || {
        CreateChecksums::new(
            vec![Location::local(&input)],
            Location::local(dir.path()),
            Location::local(&out),
            Algorithm::Sha256,
            ChecksumLayout::Single {
                name: "sums".to_owned(),
            },
        )
    });
}

/// A cycle of three, a chain of two and a single rename.
const RENAMES: [(&str, &str); 6] = [
    ("a", "b"),
    ("b", "c"),
    ("c", "a"),
    ("x", "y"),
    ("y", "z"),
    ("d", "e"),
];

/// Files that hold their own names.
fn named_files(root: &Path) {
    for (name, _) in RENAMES {
        fs::write(root.join(name), name).unwrap();
    }
}

fn multi_rename(root: &Path) -> (MultiRename, RenameResults) {
    let items = RENAMES
        .iter()
        .map(|(from, to)| RenameItem {
            from: root.join(from),
            to: root.join(to),
            error: None,
            skipped: None,
        })
        .collect();
    MultiRename::new(RenamePlan { items })
}

/// Every file is there once, whole, under whatever name.
fn all_there(root: &Path, what: &str) {
    let mut contents: Vec<String> = tree(root)
        .into_values()
        .map(|item| match item {
            Item::File(content, ..) => String::from_utf8(content).unwrap(),
            other => panic!("{what}: {other:?}"),
        })
        .collect();
    contents.sort();
    assert_eq!(contents, ["a", "b", "c", "d", "x", "y"], "{what}");
}

/// The job says where each file is.
fn tells_where(root: &Path, moved: &[(PathBuf, PathBuf)], what: &str) {
    for (name, _) in RENAMES {
        let from = root.join(name);
        let at = moved
            .iter()
            .find(|(moved, _)| *moved == from)
            .map_or(&from, |(_, at)| at);
        assert_eq!(fs::read_to_string(at).unwrap(), name, "{what}: {at:?}");
    }
}

#[test]
fn a_multi_rename_and_its_undo_lose_no_file_when_renames_fail() {
    // One failing rename, or one and a second one while taking them back.
    for second in [None, Some(1), Some(2)] {
        for undoing in [false, true] {
            for nth in 1.. {
                let dir = tempdir().unwrap();
                named_files(dir.path());
                let (job, results) = multi_rename(dir.path());
                let (job, results): (Box<dyn FnOnce() -> Outcome>, _) = if undoing {
                    assert_eq!(run(job, Reply::Abort), Outcome::Ok);
                    let record = results.get().unwrap().record.unwrap();
                    let (undo, results) = UndoMultiRename::new(record);
                    (Box::new(move || run(undo, Reply::Abort)), results)
                } else {
                    (Box::new(move || run(job, Reply::Abort)), results)
                };
                let fault = arm(dir.path(), Point::Rename, nth, Action::Fail(ENOSPC));
                let _second = second
                    .map(|after| arm(dir.path(), Point::Rename, nth + after, Action::Fail(EIO)));
                let outcome = job();
                let what = format!("undo {undoing}, {nth} {second:?}: {outcome:?}");
                all_there(dir.path(), &what);
                let result = results.get().unwrap();
                // After an undo the names are told against the new ones.
                if !undoing {
                    tells_where(dir.path(), &result.moved, &what);
                }
                if hits(&fault) < nth {
                    // Eight renames: the cycle's, the chain's and the single one.
                    assert!(nth > 8, "{what}: only {} renames", nth - 1);
                    assert_eq!(outcome, Outcome::Ok, "{what}");
                    break;
                }
                assert_ne!(outcome, Outcome::Ok, "{what}");
            }
        }
    }
}

#[test]
fn a_killed_multi_rename_loses_no_file() {
    let name = format!(
        "{}::killed_child",
        module_path!().split_once("::").unwrap().1
    );
    let mut killed = 0;
    for nth in 1.. {
        let dir = tempdir().unwrap();
        named_files(dir.path());
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name])
            .env(CHILD, format!("rename\n{nth}\n{}", dir.path().display()))
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        all_there(dir.path(), &format!("killed at rename {nth}"));
        if status.signal() != Some(9) {
            assert!(status.success(), "{status}");
            break;
        }
        killed += 1;
    }
    // Also between the steps of the cycle.
    assert!(killed >= 8, "the child was killed only {killed} times");
}

#[test]
fn the_next_start_gives_the_names_of_a_killed_multi_rename_back() {
    let name = format!(
        "{}::killed_child",
        module_path!().split_once("::").unwrap().1
    );
    let mut restored = 0;
    for nth in 1.. {
        let dir = tempdir().unwrap();
        let (files, notes) = (dir.path().join("files"), dir.path().join("notes"));
        fs::create_dir(&files).unwrap();
        named_files(&files);
        let plan = format!("rename\n{nth}\n{}\n{}", files.display(), notes.display());
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name])
            .env(CHILD, plan)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        let what = format!("killed at rename {nth}");
        let found = crate::unfinished::sweep(&notes, "0-0-0");
        assert!(found.removed.is_empty(), "{what}: {found:?}");
        all_there(&files, &what);
        // What still has its temporary name is told.
        let aside = tree(&files)
            .into_keys()
            .filter(|path| path.to_string_lossy().contains(".lcmd-rename-"))
            .count();
        assert_eq!(aside, found.left.len(), "{what}: {found:?}");
        restored += found.restored.len();
        if status.signal() != Some(9) {
            assert!(status.success() && found.is_empty(), "{status}, {found:?}");
            break;
        }
    }
    assert!(restored >= 3, "only {restored} names were given back");
}

/// `left` has a new file, a newer one and a folder; `right` an older file, one
/// to delete and a file where the folder goes.
fn sync_folders(root: &Path) -> (PathBuf, PathBuf) {
    let (left, right) = (root.join("left"), root.join("right"));
    fs::create_dir_all(left.join("m")).unwrap();
    fs::create_dir_all(&right).unwrap();
    file(&left.join("new"), &[b'n'; 3000], 0o644, 100);
    file(&left.join("changed"), &[b'c'; 4000], 0o644, 100_000);
    file(&left.join("m/inside"), &[b'i'; 2000], 0o644, 100);
    file(&right.join("changed"), b"old changed", 0o644, 1);
    file(&right.join("extra"), b"extra", 0o644, 1);
    file(&right.join("m"), b"old m", 0o644, 1);
    (left, right)
}

fn sync_job(left: &Path, right: &Path) -> SyncRun {
    let options = SyncOptions::default();
    let (from, to) = (Location::local(left), Location::local(right));
    let registry = VfsRegistry::default();
    let mut items = compare(&registry, &from, &to, &options, &CancelToken::default()).unwrap();
    for (index, item) in items.clone().iter().enumerate() {
        let action = match item.rel_path.to_str() {
            Some("extra") => SyncAction::DeleteRight,
            _ => SyncAction::CopyToRight,
        };
        assert_eq!(apply_action(&mut items, &[index], Some(action)).applied, 1);
    }
    let steps = plan_sync(&items, &from, &to, &options).unwrap();
    SyncRun::new(steps, (from, to), 0, 0)
}

#[test]
fn a_synchronization_with_a_failing_step_loses_and_damages_nothing() {
    let mut failed = std::collections::HashSet::new();
    for point in POINTS {
        for reply in [Reply::Skip, Reply::Abort, Reply::Retry] {
            for nth in 1.. {
                let dir = tempdir().unwrap();
                let (left, right) = sync_folders(dir.path());
                let (before, old) = (tree(&left), tree(&right));
                let job = sync_job(&left, &right);
                let fault = arm(dir.path(), point, nth, Action::Fail(ENOSPC));
                let outcome = run(job, reply);
                let what = format!("{point:?} {nth} {reply:?}: {outcome:?}");
                assert_eq!(tree(&left), before, "{what}");
                let now = tree(&right);
                for (path, item) in &now {
                    let name = path.to_string_lossy();
                    assert!(!name.contains(".lcmd-part"), "{what}: {name}");
                    if matches!(item, Item::File(..)) {
                        assert!(
                            before.get(path) == Some(item) || old.values().any(|old| old == item),
                            "{what}: half or changed file {name}"
                        );
                    }
                }
                // The older file: there, or replaced by the whole new one.
                let changed = now.get(Path::new("changed"));
                assert!(
                    changed == old.get(Path::new("changed"))
                        || changed == before.get(Path::new("changed")),
                    "{what}"
                );
                // The replaced one: under some name, unless its successor is
                // complete.
                let replaced = old.get(Path::new("m")).unwrap();
                assert!(
                    now.values().any(|item| item == replaced)
                        || now.get(Path::new("m/inside")) == before.get(Path::new("m/inside")),
                    "{what}: the old item is gone"
                );
                if hits(&fault) < nth {
                    assert_eq!(outcome, Outcome::Ok, "{what}");
                    break;
                }
                if reply != Reply::Retry {
                    assert_ne!(outcome, Outcome::Ok, "{what}");
                }
                failed.insert(format!("{point:?}"));
            }
        }
    }
    // The points a synchronization of local folders passes.
    // The kernel copies here, so no chunk is read by the job itself.
    for point in ["Create", "Write", "Close", "Rename"] {
        assert!(failed.contains(point), "{point} was never reached");
    }
}

#[test]
fn a_move_says_that_it_is_finishing_while_it_writes_the_copies() {
    for masked in [false, true] {
        let dir = tempdir().unwrap();
        let (from, to) = build(dir.path());
        // Without a link, which is written to the disk in a step of its own.
        fs::remove_file(from.join("top/link")).unwrap();
        let _other = other_device(&from);
        // A slow disk. What the job says while it writes to it is what counts:
        // the files were finished one by one before.
        let syncing = Arc::new(AtomicBool::new(false));
        let started = syncing.clone();
        let _slow = arm(
            &to,
            Point::Sync,
            1,
            Action::Call(Arc::new(move |_| {
                std::thread::sleep(Duration::from_millis(300));
                started.store(true, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(300));
            })),
        );
        let manager = JobManager::new(1);
        let events = manager.subscribe();
        let _ = submitted(true, masked, &from, &to)(&manager);
        let mut said = None;
        let mut during = None;
        loop {
            match events.recv_timeout(Duration::from_millis(20)) {
                Ok(JobEvent::Progress { progress, .. }) => said = Some(progress.phase),
                Ok(JobEvent::State {
                    state: JobState::Finished(_),
                    ..
                }) => break,
                _ => {}
            }
            if during.is_none() && syncing.load(Ordering::SeqCst) {
                during = said;
            }
        }
        assert_eq!(during, Some(JobPhase::Finishing), "masked: {masked}");
    }
}

#[test]
fn a_second_source_of_one_name_replaces_the_first_as_asked() {
    for masked in [false, true] {
        let dir = tempdir().unwrap();
        let to = dir.path().join("to");
        fs::create_dir(&to).unwrap();
        let sources: Vec<PathBuf> = ["one", "two"]
            .iter()
            .map(|name| {
                let folder = dir.path().join(name);
                fs::create_dir(&folder).unwrap();
                let source = folder.join("same");
                fs::write(&source, name).unwrap();
                source
            })
            .collect();
        fs::write(&sources[1], "the second, longer content").unwrap();
        let _other_device: Vec<_> = ["one", "two"]
            .iter()
            .flat_map(|name| other_device(&dir.path().join(name)))
            .collect();
        let mut operation = Move::new(
            sources.iter().map(Location::local).collect(),
            Location::local(&to),
        );
        operation.options.copy_options = options();
        operation.options.copy_options.mask = masked.then(|| Mask::parse("*").unwrap());
        assert_eq!(run(operation, Reply::Abort), Outcome::Ok, "masked {masked}");
        assert!(sources.iter().all(|source| !source.exists()));
        assert_eq!(
            fs::read(to.join("same")).unwrap(),
            b"the second, longer content"
        );
    }
}

/// Cancels `operation` while the step at `point` below `root` hangs, as on a
/// slow drive. The outcome, after it is seen that the job did not wait.
fn cancelled_while_slow(operation: impl Operation + 'static, root: &Path, point: Point) -> Outcome {
    let (reached, waiting) = std::sync::mpsc::channel::<()>();
    let _slow = arm(
        root,
        point,
        1,
        Action::Call(Arc::new(move |_| {
            let _ = reached.send(());
            std::thread::sleep(Duration::from_secs(8));
        })),
    );
    let manager = JobManager::new(1);
    let events = manager.subscribe();
    let job = manager.submit(operation);
    waiting.recv_timeout(Duration::from_secs(30)).unwrap();
    let cancelled = std::time::Instant::now();
    manager.cancel(job);
    loop {
        match events.recv_timeout(Duration::from_secs(30)).unwrap() {
            JobEvent::Question { reply, .. } => reply.send(Answer::Skip).unwrap(),
            JobEvent::State {
                state: JobState::Finished(outcome),
                ..
            } => {
                assert!(cancelled.elapsed() < Duration::from_secs(3));
                return outcome;
            }
            _ => {}
        }
    }
}

fn moving(sources: &[PathBuf], to: &Path, masked: bool, conflict_policy: ConflictPolicy) -> Move {
    let mut operation = Move::new(
        sources.iter().map(Location::local).collect(),
        Location::local(to),
    );
    operation.options.copy_options = options();
    operation.options.copy_options.conflict_policy = conflict_policy;
    operation.options.copy_options.mask = masked.then(|| Mask::parse("*").unwrap());
    operation
}

#[test]
fn a_cancel_while_a_move_writes_its_copies_keeps_the_sources_and_removes_the_copies() {
    for masked in [false, true] {
        let dir = tempdir().unwrap();
        let (from, to) = build(dir.path());
        fs::remove_dir_all(&to).unwrap();
        fs::create_dir(&to).unwrap();
        let before = tree(&from);
        let _other = other_device(&from);
        let sources = [from.join("top"), from.join("single")];
        let operation = moving(&sources, &to, masked, ConflictPolicy::Overwrite);
        let outcome = cancelled_while_slow(operation, &to, Point::Sync);
        assert_eq!(outcome, Outcome::Cancelled, "masked: {masked}: {outcome:?}");
        assert_eq!(tree(&from), before, "masked: {masked}");
        let left: Vec<_> = tree(&to)
            .into_iter()
            .filter(|(_, item)| *item != Item::Folder)
            .collect();
        assert!(left.is_empty(), "masked: {masked}: {left:?}");
        if !masked {
            assert!(tree(&to).is_empty(), "{:?}", tree(&to));
        }
    }
}

#[test]
fn a_cancel_while_a_move_writes_over_something_names_the_copy_that_stays() {
    for masked in [false, true] {
        let dir = tempdir().unwrap();
        let (from, to) = build(dir.path());
        let before = tree(&from);
        let _other = other_device(&from);
        let operation = moving(
            &[from.join("single")],
            &to,
            masked,
            ConflictPolicy::Overwrite,
        );
        let outcome = cancelled_while_slow(operation, &to, Point::Sync);
        let Outcome::Partial { errors, .. } = &outcome else {
            panic!("masked: {masked}: {outcome:?}");
        };
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].location, Location::local(to.join("single")));
        assert_eq!(tree(&from), before, "masked: {masked}");
        assert_eq!(fs::read(to.join("single")).unwrap(), [b's'; 3000]);
    }
}

#[test]
fn a_cancel_while_a_move_writes_gives_a_renamed_file_its_name_back() {
    for masked in [false, true] {
        let dir = tempdir().unwrap();
        let (from, to) = build(dir.path());
        let (before, old) = (tree(&from), tree(&to));
        let _other = other_device(&from);
        let operation = moving(&[from.join("single")], &to, masked, ConflictPolicy::Ask);
        let (reached, waiting) = std::sync::mpsc::channel::<()>();
        let _slow = arm(
            &to,
            Point::Sync,
            1,
            Action::Call(Arc::new(move |_| {
                let _ = reached.send(());
                std::thread::sleep(Duration::from_secs(8));
            })),
        );
        let manager = JobManager::new(1);
        let events = manager.subscribe();
        let job = manager.submit(operation);
        let outcome = loop {
            if waiting.try_recv().is_ok() {
                manager.cancel(job);
            }
            match events.recv_timeout(Duration::from_millis(10)) {
                Ok(JobEvent::Question { reply, .. }) => reply
                    .send(Answer::RenameExisting("single.old".to_owned()))
                    .unwrap(),
                Ok(JobEvent::State {
                    state: JobState::Finished(outcome),
                    ..
                }) => break outcome,
                _ => {}
            }
        };
        assert_eq!(outcome, Outcome::Cancelled, "masked: {masked}");
        assert_eq!(tree(&from), before, "masked: {masked}");
        assert_eq!(tree(&to), old, "masked: {masked}");
    }
}

#[test]
fn a_cancel_while_a_file_is_closed_leaves_no_partial_file() {
    for moved in [false, true] {
        for masked in [false, true] {
            let dir = tempdir().unwrap();
            let (from, to) = build(dir.path());
            let (before, old) = (tree(&from), tree(&to));
            let _other = moved.then(|| other_device(&from));
            let what = format!("moved {moved} masked {masked}");
            let outcome = if moved {
                let operation = moving(
                    &[from.join("single")],
                    &to,
                    masked,
                    ConflictPolicy::Overwrite,
                );
                cancelled_while_slow(operation, &to, Point::Close)
            } else {
                let mut operation = Copy::new(
                    vec![Location::local(from.join("single"))],
                    Location::local(&to),
                );
                operation.options = options();
                operation.options.mask = masked.then(|| Mask::parse("*").unwrap());
                cancelled_while_slow(operation, &to, Point::Close)
            };
            assert_eq!(outcome, Outcome::Cancelled, "{what}");
            assert_eq!(tree(&from), before, "{what}");
            assert_eq!(tree(&to), old, "{what}");
        }
    }
}

#[test]
fn a_move_cancelled_at_a_later_file_says_how_many_it_moved() {
    for masked in [false, true] {
        let dir = tempdir().unwrap();
        let (from, to) = (dir.path().join("from"), dir.path().join("to"));
        fs::create_dir(&from).unwrap();
        fs::create_dir(&to).unwrap();
        fs::write(from.join("a"), "a").unwrap();
        fs::write(from.join("b"), "b").unwrap();
        let _other = other_device(&from);
        let manager = JobManager::new(1);
        let events = manager.subscribe();
        let (reached, waiting) = std::sync::mpsc::channel::<()>();
        let (go, held) = std::sync::mpsc::channel::<()>();
        let held = std::sync::Mutex::new(held);
        let _second = arm(
            &to,
            Point::Write,
            2,
            Action::Call(Arc::new(move |_| {
                reached.send(()).unwrap();
                held.lock().unwrap().recv().unwrap();
            })),
        );
        let sources = [from.join("a"), from.join("b")];
        let job = manager.submit(moving(&sources, &to, masked, ConflictPolicy::Overwrite));
        waiting.recv_timeout(Duration::from_secs(30)).unwrap();
        manager.cancel(job);
        go.send(()).unwrap();
        let mut moved = 0;
        let outcome = loop {
            match events.recv_timeout(Duration::from_secs(30)).unwrap() {
                JobEvent::Progress { progress, .. } => moved = progress.moved,
                JobEvent::State {
                    state: JobState::Finished(outcome),
                    ..
                } => break outcome,
                _ => {}
            }
        };
        assert_eq!(outcome, Outcome::Cancelled, "masked: {masked}");
        assert_eq!(moved, 1, "masked: {masked}");
        assert!(!from.join("a").exists(), "masked: {masked}");
        assert_eq!(fs::read(to.join("a")).unwrap(), b"a");
        assert!(from.join("b").exists(), "masked: {masked}");
        assert!(!to.join("b").exists(), "masked: {masked}");
    }
}

#[test]
fn the_disk_of_a_folder_that_cannot_be_read_is_synced() {
    use std::collections::HashSet;

    let dir = tempdir().unwrap();
    let closed = dir.path().join("closed");
    fs::create_dir(&closed).unwrap();
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o300)).unwrap();
    let mut done = HashSet::new();
    super::durable::sync_file_system(&closed, &mut done).unwrap();
    assert!(done.contains(&fs::metadata(dir.path()).unwrap().dev()));
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn a_copy_that_cannot_be_flushed_keeps_its_own_source_only() {
    for masked in [false, true] {
        let dir = tempdir().unwrap();
        let (from, to) = build(dir.path());
        fs::remove_dir_all(&to).unwrap();
        fs::create_dir(&to).unwrap();
        let _other = other_device(&from);
        let flush = arm(&to.join("single"), Point::Flush, 1, Action::Fail(EIO));
        let outcome = operation(true, masked, &from, &to)(Reply::Abort);
        assert_eq!(hits(&flush), 1, "masked: {masked}");
        let Outcome::Partial { errors, .. } = &outcome else {
            panic!("masked: {masked}: {outcome:?}");
        };
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].location, Location::local(from.join("single")));
        assert!(from.join("single").exists());
        assert!(!from.join("top/sub/b").exists(), "masked: {masked}");
        assert_eq!(fs::read(to.join("top/sub/b")).unwrap(), [b'b'; 9000]);
    }
}

#[test]
fn a_cancel_while_a_move_flushes_its_copies_keeps_the_sources() {
    for masked in [false, true] {
        let dir = tempdir().unwrap();
        let (from, to) = build(dir.path());
        fs::remove_dir_all(&to).unwrap();
        fs::create_dir(&to).unwrap();
        let before = tree(&from);
        let _other = other_device(&from);
        let sources = [from.join("top"), from.join("single")];
        let operation = moving(&sources, &to, masked, ConflictPolicy::Overwrite);
        let outcome = cancelled_while_slow(operation, &to, Point::Flush);
        assert_eq!(outcome, Outcome::Cancelled, "masked: {masked}: {outcome:?}");
        assert_eq!(tree(&from), before, "masked: {masked}");
        let files = tree(&to);
        assert!(
            files.values().all(|item| *item == Item::Folder),
            "{files:?}"
        );
    }
}

/// However many wait for their removal, each source is resolved once.
#[test]
fn sources_that_wait_are_resolved_once_each() {
    const COUNT: usize = 50;
    let root = tempdir().unwrap();
    let (from, to) = (root.path().join("from"), root.path().join("to"));
    fs::create_dir(&from).unwrap();
    fs::create_dir(&to).unwrap();
    let sources: Vec<_> = (0..COUNT).map(|i| from.join(format!("f{i}"))).collect();
    for source in &sources {
        fs::write(source, "x").unwrap();
    }
    let _other_device: Vec<_> = (1..=COUNT)
        .map(|nth| arm(&from, Point::Rename, nth, Action::Fail(EXDEV)))
        .collect();
    let resolved = arm(&from, Point::Resolve, 1, Action::Fail(EIO));
    let outcome = run(
        moving(&sources, &to, false, ConflictPolicy::Ask),
        Reply::Abort,
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(fs::read_dir(&to).unwrap().count(), COUNT);
    assert_eq!(fs::read_dir(&from).unwrap().count(), 0);
    assert_eq!(hits(&resolved), COUNT);
}

/// A source inside one that waits is gone when its turn comes, and one that holds
/// it is moved without it, also when a link leads there.
#[test]
fn a_source_inside_another_one_is_moved_once() {
    for (first, second) in [
        ("top", "top/a"),
        ("top/a", "top"),
        ("top", "alias/a"),
        ("alias/a", "top"),
    ] {
        let root = tempdir().unwrap();
        let (from, to) = (root.path().join("from"), root.path().join("to"));
        fs::create_dir_all(from.join("top")).unwrap();
        fs::create_dir(&to).unwrap();
        fs::write(from.join("top/a"), "a").unwrap();
        symlink("top", from.join("alias")).unwrap();
        let _other_device = other_device(&from);
        let sources = [from.join(first), from.join(second)];
        run(
            moving(&sources, &to, false, ConflictPolicy::Ask),
            Reply::Skip,
        );
        let inside = first == "top";
        assert_eq!(to.join("top/a").exists(), inside, "{first}, {second}");
        assert_eq!(to.join("a").exists(), !inside, "{first}, {second}");
        assert!(!from.join("top").exists(), "{first}, {second}");
    }
}

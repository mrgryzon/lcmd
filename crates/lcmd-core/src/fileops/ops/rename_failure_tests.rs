//! Rename (F2) on a full disk, without permission, with a read or write error
//! and with a process that ends in the middle: the item keeps its old name or
//! has the new one, whole, what did not work is said, and Undo offers what
//! happened.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use nix::libc::{EACCES, EINVAL, EIO, ENOSPC};
use tempfile::tempdir;

use super::Rename;
use super::fault_tests::{Item, Reply, run, tree};
use crate::code_page::CodePage;
use crate::comments::{CommentChange, CommentSync, DescriptStore};
use crate::config::CommentStorage;
use crate::fileops::fault::{Action, Point, arm, hits};
use crate::jobs::{JobEvent, JobManager, JobState, Operation, Outcome};
use crate::ops::tests::RemoteTestVfs;
use crate::undo::UndoRecorder;
use crate::vfs::{LocalVfs, ReadSeek, WriteOpts};
use crate::{
    BasicPlatform, CancelToken, Entry, FsInfo, Location, Vfs, VfsCaps, VfsError, VfsRegistry,
};

const CP: CodePage = CodePage::Cp1250;

/// Renames `from` to `to` in `folder`; what was recorded for Undo, too.
fn rename(folder: &Path, from: &str, to: &str, comments: bool) -> (Outcome, UndoRecorder) {
    let mut operation = Rename::new(
        Location::local(folder.join(from)),
        Location::local(folder.join(to)),
    );
    let recorder = UndoRecorder::new();
    operation.set_undo(recorder.clone());
    if comments {
        operation.set_comment_sync(CommentSync::new(CommentStorage::DescriptIon, CP));
    }
    (run(operation, Reply::Abort), recorder)
}

/// The file `a`, the folder `d` with a file, and their comments.
fn build(folder: &Path, comments: bool) {
    fs::write(folder.join("a"), "data").unwrap();
    fs::create_dir(folder.join("d")).unwrap();
    fs::write(folder.join("d/inside"), "in").unwrap();
    if comments {
        DescriptStore::new(&LocalVfs, CP)
            .update(
                &Location::local(folder),
                &[
                    CommentChange::set("a", "about a"),
                    CommentChange::set("d", "about d"),
                ],
                &CancelToken::default(),
            )
            .unwrap();
    }
}

fn comment(folder: &Path, name: &str) -> Option<String> {
    let store = DescriptStore::new(&LocalVfs, CP);
    let file = store
        .locate(&Location::local(folder), &CancelToken::default())
        .unwrap()?;
    let document = store.read_file(&file, &CancelToken::default()).unwrap();
    document
        .comments()
        .into_iter()
        .find(|(found, _)| *found == name)
        .map(|(_, comment)| comment.to_owned())
}

#[test]
fn a_rename_that_fails_keeps_the_old_name_and_offers_no_undo() {
    for comments in [false, true] {
        for (from, to) in [("a", "b"), ("a", "A"), ("d", "e")] {
            for errno in [ENOSPC, EACCES, EIO] {
                let dir = tempdir().unwrap();
                build(dir.path(), comments);
                let before = tree(dir.path());
                let _fault = arm(dir.path(), Point::Rename, 1, Action::Fail(errno));
                let (outcome, recorder) = rename(dir.path(), from, to, comments);
                let what = format!("{from} to {to}, error {errno}, {comments}: {outcome:?}");
                let Outcome::Partial { errors, .. } = &outcome else {
                    panic!("{what}");
                };
                assert_eq!(errors.len(), 1, "{what}");
                assert_eq!(tree(dir.path()), before, "{what}");
                assert!(recorder.take().is_none(), "{what}");
            }
        }
    }
}

/// A file system without a rename that replaces nothing: the plain one is used
/// once the name is seen to be free.
#[test]
fn a_rename_without_the_no_replace_call_keeps_the_same_rules() {
    let dir = tempdir().unwrap();
    build(dir.path(), false);
    let _unknown = arm(dir.path(), Point::NoReplace, 1, Action::Fail(EINVAL));
    let target = dir.path().join("b");
    let appears = target.clone();
    let _other = arm(
        dir.path(),
        Point::NoReplace,
        1,
        Action::Call(Arc::new(move |_| fs::write(&appears, "theirs").unwrap())),
    );
    let (outcome, recorder) = rename(dir.path(), "a", "b", false);
    assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
    assert_eq!(fs::read_to_string(&target).unwrap(), "theirs");
    assert_eq!(fs::read_to_string(dir.path().join("a")).unwrap(), "data");
    assert!(recorder.take().is_none());
}

/// The name is changed, but its comment cannot follow: the user is told, the
/// comment stays in the file, and Undo gives the name its comment back.
#[test]
fn a_comment_that_cannot_follow_a_rename_is_kept_and_said() {
    // The second rename of the job puts the new comments in place; the flush
    // comes before it.
    // A refused rename (EACCES) is tried another way, which works here.
    for (point, nth) in [(Point::Rename, 2), (Point::Flush, 1)] {
        for errno in [ENOSPC, EIO] {
            let dir = tempdir().unwrap();
            build(dir.path(), true);
            let fault = arm(dir.path(), point, nth, Action::Fail(errno));
            let (outcome, recorder) = rename(dir.path(), "a", "b", true);
            let what = format!("{point:?}, error {errno}: {outcome:?}");
            assert_eq!(hits(&fault), nth, "{what}");
            drop(fault);
            let Outcome::Partial { errors, .. } = &outcome else {
                panic!("{what}");
            };
            assert!(errors[0].message.contains("comments"), "{what}");
            assert_eq!(fs::read_to_string(dir.path().join("b")).unwrap(), "data");
            assert_eq!(
                comment(dir.path(), "a").as_deref(),
                Some("about a"),
                "{what}"
            );
            assert_eq!(
                comment(dir.path(), "d").as_deref(),
                Some("about d"),
                "{what}"
            );
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3, "{what}");

            let (_, steps) = recorder.take().expect("the name did change");
            let (mut undo, _) = crate::undo::Undo::new(steps);
            undo.set_comment_sync(CommentSync::new(CommentStorage::DescriptIon, CP));
            assert_eq!(run(undo, Reply::Abort), Outcome::Ok, "{what}");
            assert_eq!(fs::read_to_string(dir.path().join("a")).unwrap(), "data");
            assert_eq!(
                comment(dir.path(), "a").as_deref(),
                Some("about a"),
                "{what}"
            );
        }
    }
}

const CHILD: &str = "LCMD_RENAME_CHILD";

/// The process that is killed: does nothing unless started by
/// [`a_killed_rename_leaves_one_name_and_every_comment`].
#[test]
fn killed_child() {
    let Ok(plan) = std::env::var(CHILD) else {
        return;
    };
    let (nth, folder) = plan.split_once('\n').unwrap();
    let folder = Path::new(folder);
    let _kill = arm(folder, Point::Rename, nth.parse().unwrap(), Action::Kill);
    rename(folder, "a", "b", true);
}

#[test]
fn a_killed_rename_leaves_one_name_and_every_comment() {
    let name = format!(
        "{}::killed_child",
        module_path!().split_once("::").unwrap().1
    );
    // Before the file is renamed, and before its comments are.
    for (nth, kept, gone) in [(1, "a", "b"), (2, "b", "a")] {
        let dir = tempdir().unwrap();
        build(dir.path(), true);
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name])
            .env(CHILD, format!("{nth}\n{}", dir.path().display()))
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert_eq!(status.signal(), Some(9), "{nth}: {status}");
        assert_eq!(fs::read_to_string(dir.path().join(kept)).unwrap(), "data");
        assert!(!dir.path().join(gone).exists(), "{nth}");
        assert_eq!(
            comment(dir.path(), "a").as_deref(),
            Some("about a"),
            "{nth}"
        );
        for entry in fs::read_dir(dir.path()).unwrap() {
            let found = entry.unwrap().file_name().into_string().unwrap();
            assert!(
                ["a", "b", "d", "descript.ion"].contains(&found.as_str())
                    || found.contains(".lcmd"),
                "{nth}: {found}"
            );
        }
    }
}

/// A server whose folders are only the prefixes of names, as object stores,
/// and whose `fail`-th step that changes or reads something fails.
struct Prefixes {
    server: RemoteTestVfs,
    fail: usize,
    errno: i32,
    steps: AtomicUsize,
}

impl Prefixes {
    fn step(&self, location: &Location) -> Result<(), VfsError> {
        if self.steps.fetch_add(1, Ordering::SeqCst) + 1 == self.fail {
            let error = std::io::Error::from_raw_os_error(self.errno);
            return Err(VfsError::from_io(location, error));
        }
        Ok(())
    }
}

impl Vfs for Prefixes {
    fn capabilities(&self) -> VfsCaps {
        self.server.capabilities()
    }
    fn info(&self, location: &Location) -> FsInfo {
        let mut info = self.server.info(location);
        info.traits.directories = crate::vfs::DirectoryModel::Emulated;
        info
    }
    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        self.step(location)?;
        self.server.read_dir(location, cancel, sink)
    }
    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        self.server.stat(location)
    }
    fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        self.step(location)?;
        self.server.open_read(location)
    }
    fn open_write(
        &self,
        location: &Location,
        opts: WriteOpts,
    ) -> Result<Box<dyn std::io::Write + Send>, VfsError> {
        self.step(location)?;
        self.server.open_write(location, opts)
    }
    fn create_dir(&self, location: &Location) -> Result<(), VfsError> {
        self.step(location)?;
        self.server.create_dir(location)
    }
    fn remove(&self, location: &Location, recursive: bool) -> Result<(), VfsError> {
        self.step(location)?;
        self.server.remove(location, recursive)
    }
    fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        self.step(from)?;
        self.server.rename(from, to)
    }
}

fn run_on(registry: Arc<VfsRegistry>, operation: impl Operation + 'static) -> Outcome {
    let manager = JobManager::with_services(1, registry, Arc::new(BasicPlatform));
    let events = manager.subscribe();
    manager.submit(operation);
    loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::Question { reply, .. } => {
                let _ = reply.send(crate::jobs::Answer::Skip);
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
fn a_rename_by_copying_that_fails_keeps_every_file_and_says_so() {
    let files: [(&str, &str); 3] = [("x", "one"), ("sub/y", "two"), ("z", "three")];
    for errno in [ENOSPC, EACCES, EIO] {
        let mut reached = 0;
        for fail in 1.. {
            let root = tempdir().unwrap();
            let folder: PathBuf = root.path().join("in");
            fs::create_dir_all(folder.join("sub")).unwrap();
            for (name, content) in files {
                fs::write(folder.join(name), content).unwrap();
            }
            let vfs = Arc::new(Prefixes {
                server: RemoteTestVfs {
                    root: root.path().to_path_buf(),
                    slow_writes: false,
                    slow_close: false,
                    fail_writes: false,
                    corrupt_reads: false,
                },
                fail,
                errno,
                steps: AtomicUsize::new(0),
            });
            let registry = Arc::new(VfsRegistry::default());
            registry.register_scheme("test", vfs.clone());
            let remote = |name: &str| Location::Remote {
                uri: format!("test://host/{name}"),
            };
            let mut operation = Rename::new(remote("in"), remote("out"));
            let recorder = UndoRecorder::new();
            operation.set_undo(recorder.clone());
            let outcome = run_on(registry, operation);
            let what = format!("step {fail}, error {errno}: {outcome:?}");
            let (old, new) = (tree(&folder), tree(&root.path().join("out")));
            for (name, content) in files {
                let whole = |tree: &std::collections::BTreeMap<PathBuf, Item>| {
                    matches!(tree.get(Path::new(name)),
                        Some(Item::File(found, ..)) if found == content.as_bytes())
                };
                assert!(whole(&old) || whole(&new), "{what}: {name} lost");
                for tree in [&old, &new] {
                    assert!(
                        !tree.contains_key(Path::new(name)) || whole(tree),
                        "{what}: {name} is half"
                    );
                }
            }
            for path in old.keys().chain(new.keys()) {
                assert!(
                    !path.to_string_lossy().contains(".lcmd-part"),
                    "{what}: {path:?} left"
                );
            }
            if vfs.steps.load(Ordering::SeqCst) < fail {
                assert_eq!(outcome, Outcome::Ok, "{what}");
                assert!(!folder.exists() && recorder.take().is_some(), "{what}");
                break;
            }
            reached += 1;
            if outcome == Outcome::Ok {
                assert!(!folder.exists(), "{what}: reported as renamed");
            } else {
                assert!(recorder.take().is_none(), "{what}: undo of a half rename");
            }
        }
        assert!(reached > 8, "only {reached} steps");
    }
}

/// Without permission the real system refuses too.
#[test]
fn a_rename_in_a_folder_closed_to_writing_keeps_the_old_name() {
    let dir = tempdir().unwrap();
    build(dir.path(), true);
    let before = tree(dir.path());
    let chmod = |mode| fs::set_permissions(dir.path(), fs::Permissions::from_mode(mode)).unwrap();
    chmod(0o500);
    let (outcome, recorder) = rename(dir.path(), "a", "b", true);
    chmod(0o700);
    assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
    assert_eq!(tree(dir.path()), before);
    assert!(recorder.take().is_none());
}

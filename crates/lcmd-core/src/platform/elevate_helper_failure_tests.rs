//! Administrator mode when the helper ends in the middle of a copy, a move, a
//! delete or a change of attributes, and when the disk is full there: every
//! file stays whole somewhere, and the job says what did not work.
//!
//! The helper is a process of its own, as in the app, so that it can end at a
//! chosen step.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use crate::elevate::helper::{HelperConnection, HelperVfs, serve};
use crate::fileops::fault::{Action, Point, arm};
use crate::jobs::{Answer, ConflictPolicy, DeleteMode, JobEvent, JobManager, JobState};
use crate::jobs::{Operation, Outcome};
use crate::ops::fault_tests::{Item, tree};
use crate::perms::{BitChange, ChangeAttributes, PermissionChange, Recursion};
use crate::{BasicPlatform, Copy, CopyOptions, Delete, DeleteOptions, Location, Move, VfsRegistry};

const CHILD: &str = "LCMD_HELPER_CHILD";

/// The helper process: does nothing unless started by [`Helper::start`].
#[test]
fn helper_child() {
    let Ok(plan) = std::env::var(CHILD) else {
        return;
    };
    let mut plan = plan.split('\n');
    let socket = plan.next().unwrap();
    let step = plan.next().unwrap();
    let nth: usize = plan.next().unwrap().parse().unwrap();
    let point = match step {
        "unlink" | "unlink fails" => Some(Point::Unlink),
        "chmod" | "chmod fails" => Some(Point::Chmod),
        _ => None,
    };
    let action = if step.ends_with("fails") {
        Action::Fail(nix::libc::ENOSPC)
    } else {
        Action::Kill
    };
    // The helper reaches folders through their descriptors too, and this
    // process works on nothing but the files of the test.
    let _fault = point.map(|point| arm(Path::new("/"), point, nth, action));
    let stream = UnixStream::connect(socket).unwrap();
    let _ = serve(stream.try_clone().unwrap(), stream);
}

#[derive(Clone, std::marker::Copy, Debug)]
enum Trouble {
    /// The process ends at the `.1`-th hit of the step `.0`.
    At(&'static str, usize),
    /// Killed by the system while it writes past 1 MiB of a file.
    KilledWriting,
    /// A write past 1 MiB of a file fails, as on a full disk.
    FullDisk,
}

struct Helper {
    child: Child,
    registry: Arc<VfsRegistry>,
    stream: UnixStream,
    _socket: tempfile::TempDir,
}

impl Helper {
    /// A helper, and a session elevated with it.
    fn start(trouble: Trouble) -> Self {
        let socket = tempfile::tempdir().unwrap();
        let path = socket.path().join("helper");
        let listener = UnixListener::bind(&path).unwrap();
        let (step, nth) = match trouble {
            Trouble::At(step, nth) => (step, nth),
            _ => ("none", 1),
        };
        // In units of 512 bytes; the trap makes the write fail instead.
        let script = match trouble {
            Trouble::KilledWriting => "ulimit -c 0; ulimit -f 2048; exec \"$@\"",
            Trouble::FullDisk => "trap '' XFSZ; ulimit -f 2048; exec \"$@\"",
            Trouble::At(..) => "exec \"$@\"",
        };
        let name = format!(
            "{}::helper_child",
            module_path!().split_once("::").unwrap().1
        );
        let child = Command::new("sh")
            .args(["-c", script, "sh"])
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", &name])
            .env(CHILD, format!("{}\n{step}\n{nth}", path.display()))
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let (stream, _) = listener.accept().unwrap();
        let own = stream.try_clone().unwrap();
        let connection = HelperConnection::connect(stream.try_clone().unwrap(), stream).unwrap();
        let registry = Arc::new(VfsRegistry::default());
        registry.elevate(Arc::new(HelperVfs::new(Arc::new(connection))));
        Self {
            child,
            registry,
            stream: own,
            _socket: socket,
        }
    }

    /// Runs `operation`, skipping what fails.
    fn run(&self, operation: impl Operation + 'static) -> (Outcome, String) {
        let manager = JobManager::with_services(1, self.registry.clone(), Arc::new(BasicPlatform));
        let events = manager.subscribe();
        manager.submit(operation);
        let mut asked = String::new();
        loop {
            match events.recv_timeout(Duration::from_secs(60)).unwrap() {
                JobEvent::Question {
                    question, reply, ..
                } => {
                    asked = format!("{asked}{question:?}");
                    let _ = reply.send(Answer::ApplyToAll(Box::new(Answer::Skip)));
                }
                JobEvent::State {
                    state: JobState::Finished(outcome),
                    ..
                } => return (outcome, asked),
                _ => {}
            }
        }
    }

    /// Ends the session; whether the helper had ended by itself at the step.
    fn stop(mut self) -> bool {
        // Jobs may still hold the connection: the pipe is closed for them.
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
        let status = self.child.wait().unwrap();
        !status.success()
    }
}

/// A folder `from/top` with two small files and one larger than a helper with
/// a limit can write.
fn build(root: &Path) -> (PathBuf, BTreeMap<PathBuf, Item>) {
    let top = root.join("from/top");
    fs::create_dir_all(top.join("sub")).unwrap();
    fs::write(top.join("a"), b"small a").unwrap();
    fs::write(top.join("big"), vec![b'x'; 3 * 1024 * 1024]).unwrap();
    fs::write(top.join("sub/b"), b"small b").unwrap();
    (root.join("from"), tree(&root.join("from")))
}

/// Whether `path` is in `tree` with the content it had.
fn whole(tree: &BTreeMap<PathBuf, Item>, path: &Path, item: &Item) -> bool {
    matches!((tree.get(path), item), (Some(Item::File(found, ..)), Item::File(wanted, ..)) if found == wanted)
}

fn options() -> CopyOptions {
    CopyOptions {
        conflict_policy: ConflictPolicy::Overwrite,
        preserve_permissions: true,
        ..CopyOptions::default()
    }
}

#[test]
fn a_copy_or_move_whose_helper_fails_while_writing_keeps_every_file() {
    for trouble in [Trouble::KilledWriting, Trouble::FullDisk] {
        for moving in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            // Another file system, so that a move copies.
            let other = tempfile::tempdir_in("/dev/shm").unwrap();
            let (from, before) = build(dir.path());
            let to = other.path().to_path_buf();
            fs::create_dir(to.join("top")).unwrap();
            fs::write(to.join("top/big"), "old").unwrap();
            let helper = Helper::start(trouble);
            let sources = vec![Location::local(from.join("top"))];
            let (outcome, asked) = if moving {
                let mut operation = Move::new(sources, Location::local(&to));
                operation.options.copy_options = options();
                helper.run(operation)
            } else {
                helper.run(Copy::with_options(sources, Location::local(&to), options()))
            };
            let what = format!("{trouble:?}, moving {moving}: {outcome:?} {asked}");
            assert!(!matches!(outcome, Outcome::Ok), "{what}");
            let ended = helper.stop();
            assert_eq!(ended, matches!(trouble, Trouble::KilledWriting), "{what}");
            let (source, target) = (tree(&from), tree(&to));
            for (path, item) in &before {
                if matches!(item, Item::File(..)) {
                    assert!(
                        whole(&source, path, item) || (moving && whole(&target, path, item)),
                        "{what}: {path:?} lost or changed"
                    );
                }
            }
            for (path, item) in &target {
                let name = path.to_string_lossy();
                // The temporary file of a helper that is gone.
                if ended && name.contains(".lcmd-helper-") {
                    continue;
                }
                if name.contains(".lcmd-part") {
                    // A helper that is gone cannot remove it: it is named.
                    assert!(ended, "{what}: {name} left");
                    assert!(format!("{outcome:?}").contains(&*name), "{what}: {name}");
                } else if matches!(item, Item::File(..)) {
                    let old = path == Path::new("top/big")
                        && matches!(item, Item::File(found, ..) if found == b"old");
                    assert!(old || whole(&before, path, item), "{what}: half {name}");
                }
            }
            assert!(target.contains_key(Path::new("top/big")), "{what}");
        }
    }
}

#[test]
fn a_move_whose_helper_ends_while_removing_the_sources_loses_nothing() {
    let mut ended = 0;
    for nth in 1.. {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir_in("/dev/shm").unwrap();
        let (from, before) = build(dir.path());
        let to = other.path().to_path_buf();
        let helper = Helper::start(Trouble::At("unlink", nth));
        let mut operation = Move::new(
            vec![Location::local(from.join("top"))],
            Location::local(&to),
        );
        operation.options.copy_options = options();
        let (outcome, asked) = helper.run(operation);
        let what = format!("{nth}: {outcome:?} {asked}");
        let was_killed = helper.stop();
        let (source, target) = (tree(&from), tree(&to));
        for (path, item) in &before {
            if matches!(item, Item::File(..)) {
                assert!(
                    whole(&source, path, item) || whole(&target, path, item),
                    "{what}: {path:?} lost"
                );
                if !whole(&source, path, item) {
                    assert!(whole(&target, path, item), "{what}: {path:?}");
                }
            }
        }
        if !was_killed {
            assert_eq!(outcome, Outcome::Ok, "{what}");
            break;
        }
        assert_ne!(outcome, Outcome::Ok, "{what}");
        ended += 1;
    }
    assert!(ended > 2, "{ended}");
}

#[test]
fn a_delete_whose_helper_ends_or_fails_says_that_it_is_not_done() {
    for step in ["unlink", "unlink fails"] {
        let mut hit = 0;
        for nth in 1.. {
            let dir = tempfile::tempdir().unwrap();
            let (from, before) = build(dir.path());
            let helper = Helper::start(Trouble::At(step, nth));
            let (outcome, asked) = helper.run(Delete::with_options(
                vec![Location::local(from.join("top"))],
                DeleteOptions {
                    recursive: true,
                    mode: DeleteMode::Permanent,
                },
            ));
            let what = format!("{step} {nth}: {outcome:?} {asked}");
            helper.stop();
            let left = tree(&from);
            for (path, item) in &left {
                if matches!(item, Item::File(..)) {
                    assert!(whole(&before, path, item), "{what}: {path:?} changed");
                }
            }
            if outcome == Outcome::Ok {
                assert!(left.is_empty(), "{what}: reported as deleted");
                break;
            }
            assert!(!left.is_empty(), "{what}");
            hit += 1;
        }
        assert!(hit > 3, "{step}: {hit}");
    }
}

#[test]
fn a_change_of_attributes_whose_helper_ends_or_fails_is_reported() {
    for step in ["chmod", "chmod fails"] {
        let mut hit = 0;
        for nth in 1.. {
            let dir = tempfile::tempdir().unwrap();
            let (from, before) = build(dir.path());
            let modes = |root: &Path| -> Vec<u32> {
                ["top/a", "top/big", "top/sub/b"]
                    .map(|name| fs::metadata(root.join(name)).unwrap().permissions().mode() & 0o777)
                    .to_vec()
            };
            for name in ["top/a", "top/big", "top/sub/b"] {
                fs::set_permissions(from.join(name), fs::Permissions::from_mode(0o644)).unwrap();
            }
            let helper = Helper::start(Trouble::At(step, nth));
            let change = PermissionChange {
                mode: BitChange {
                    set: 0,
                    clear: 0o044,
                },
                ..PermissionChange::default()
            };
            let operation = ChangeAttributes::new(vec![Location::local(from.join("top"))], change)
                .with_recursion(Recursion::All)
                .with_folder_change(PermissionChange::default());
            let (outcome, asked) = helper.run(operation);
            let what = format!("{step} {nth}: {outcome:?} {asked}");
            helper.stop();
            let after = modes(&from);
            assert!(
                after.iter().all(|mode| [0o644, 0o600].contains(mode)),
                "{what}: {after:?}"
            );
            assert_eq!(tree(&from).len(), before.len(), "{what}");
            if outcome == Outcome::Ok {
                assert_eq!(after, [0o600; 3], "{what}");
                break;
            }
            hit += 1;
        }
        assert!(hit > 2, "{step}: {hit}");
    }
}

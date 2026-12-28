//! What cannot be replaced, with "Overwrite" chosen in advance: asked about
//! once per reason, and nothing ends in an error.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tempfile::tempdir;

use super::tests::RemoteTestVfs;
use super::{Copy, CopyOptions, Move, MoveOptions};
use crate::jobs::{
    Answer, Blocked, ConflictPolicy, JobEvent, JobManager, JobQuestion, JobState, Operation,
    Outcome,
};
use crate::{
    BasicPlatform, CancelToken, Entry, Location, Mask, ReadSeek, Vfs, VfsCaps, VfsError,
    VfsRegistry, WriteOpts,
};

/// Runs `operation`, answering each question with `answer`; returns the
/// outcome and the reasons asked about.
fn run(
    operation: impl Operation + 'static,
    mut answer: impl FnMut(Blocked) -> Answer,
) -> (Outcome, Vec<Blocked>) {
    let manager = JobManager::new(1);
    let events = manager.subscribe();
    let id = manager.submit(operation);
    let mut asked = Vec::new();
    loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::State {
                id: event,
                state: JobState::Finished(outcome),
            } if event == id => return (outcome, asked),
            JobEvent::Question {
                question, reply, ..
            } => {
                let JobQuestion::NameTaken { why, .. } = question else {
                    panic!("unexpected question {question:?}");
                };
                asked.push(why);
                let _ = reply.send(answer(why));
            }
            _ => {}
        }
    }
}

fn options(conflict_policy: ConflictPolicy) -> CopyOptions {
    CopyOptions {
        conflict_policy,
        ..CopyOptions::default()
    }
}

fn copy(sources: &[&Path], target: &Path, options: CopyOptions) -> Copy {
    Copy::with_options(
        sources.iter().map(Location::local).collect(),
        Location::local(target),
        options,
    )
}

fn moved(sources: &[&Path], target: &Path, conflict_policy: ConflictPolicy) -> Move {
    let mut operation = Move::new(
        sources.iter().map(Location::local).collect(),
        Location::local(target),
    );
    operation.options = MoveOptions {
        copy_options: options(conflict_policy),
    };
    operation
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn for_all(answer: Answer) -> Answer {
    Answer::ApplyToAll(Box::new(answer))
}

/// `from` holds two files and two folders whose names are taken the other way
/// round in `to`.
fn clashes(root: &Path) -> Vec<std::path::PathBuf> {
    for name in ["f1", "f2"] {
        write(&root.join("from").join(name), "new");
        write(&root.join("to").join(name).join("old"), "old");
    }
    for name in ["d1", "d2"] {
        write(&root.join("from").join(name).join("new"), "new");
        write(&root.join("to").join(name), "old");
    }
    ["f1", "f2", "d1", "d2"]
        .map(|name| root.join("from").join(name))
        .into()
}

#[test]
fn each_reason_is_asked_about_once_and_what_is_there_stays() {
    for moving in [false, true] {
        for skip in [true, false] {
            let root = tempdir().unwrap();
            let sources = clashes(root.path());
            let sources: Vec<&Path> = sources.iter().map(AsRef::as_ref).collect();
            let to = root.path().join("to");
            let answer = |_| {
                for_all(if skip {
                    Answer::Skip
                } else {
                    Answer::Rename(String::new())
                })
            };
            let (outcome, asked) = if moving {
                run(moved(&sources, &to, ConflictPolicy::Overwrite), answer)
            } else {
                run(
                    copy(&sources, &to, options(ConflictPolicy::Overwrite)),
                    answer,
                )
            };
            assert_eq!(
                asked,
                [Blocked::FileOverFolder, Blocked::FolderOverFile],
                "moving {moving}, skip {skip}"
            );
            assert_eq!(read(&to.join("f1/old")), "old");
            assert_eq!(read(&to.join("d1")), "old");
            if skip {
                let Outcome::Partial {
                    errors, skipped, ..
                } = outcome
                else {
                    panic!("{outcome:?}");
                };
                assert_eq!((errors.len(), skipped.len()), (0, 4), "{errors:?}");
            } else {
                assert_eq!(outcome, Outcome::Ok);
                assert_eq!(read(&to.join("f2 (1)")), "new");
                assert_eq!(read(&to.join("d2 (1)/new")), "new");
                assert_eq!(root.path().join("from/f1").exists(), !moving);
            }
        }
    }
}

#[test]
fn what_is_inside_a_merged_folder_is_asked_about_too() {
    for moving in [false, true] {
        for (answer, renamed_new, renamed_old) in [
            (Answer::Skip, false, false),
            (Answer::Rename(String::new()), true, false),
            (Answer::RenameExisting(String::new()), false, true),
        ] {
            let root = tempdir().unwrap();
            let sources = clashes(&root.path().join("x"));
            let from = sources[0].parent().unwrap();
            let into = root.path().join("into");
            fs::create_dir(&into).unwrap();
            fs::rename(root.path().join("x/to"), into.join("from")).unwrap();
            write(&from.join("plain"), "new");
            let to = into.join("from");
            let reply = |_| for_all(answer.clone());
            let (outcome, mut asked) = if moving {
                run(moved(&[from], &into, ConflictPolicy::Overwrite), reply)
            } else {
                run(
                    copy(&[from], &into, options(ConflictPolicy::Overwrite)),
                    reply,
                )
            };
            asked.sort_by_key(|why| *why as u8);
            assert_eq!(
                asked,
                [Blocked::FileOverFolder, Blocked::FolderOverFile],
                "moving {moving}, {answer:?}"
            );
            assert_eq!(read(&to.join("plain")), "new");
            if renamed_new {
                assert_eq!(outcome, Outcome::Ok);
                assert_eq!(read(&to.join("f1 (1)")), "new");
                assert_eq!(read(&to.join("f1/old")), "old");
                assert_eq!(read(&to.join("d1 (1)/new")), "new");
                assert_eq!(from.exists(), !moving);
            } else if renamed_old {
                assert_eq!(outcome, Outcome::Ok);
                assert_eq!(read(&to.join("f1")), "new");
                assert_eq!(read(&to.join("f1 (2)/old")), "old");
                assert_eq!(read(&to.join("d1/new")), "new");
                assert_eq!(read(&to.join("d1 (2)")), "old");
                assert_eq!(from.exists(), !moving);
            } else {
                let Outcome::Partial {
                    errors, skipped, ..
                } = outcome
                else {
                    panic!("{outcome:?}");
                };
                assert_eq!((errors.len(), skipped.len()), (0, 4), "{errors:?}");
                assert_eq!(read(&to.join("f1/old")), "old");
                assert_eq!(read(&to.join("d1")), "old");
                // A move keeps what it left out.
                assert_eq!(read(&from.join("f1")), "new");
                assert_eq!(read(&from.join("d1/new")), "new");
                assert_eq!(from.join("plain").exists(), !moving);
            }
        }
    }
}

#[test]
fn an_item_onto_itself_is_asked_about_whatever_was_chosen() {
    for policy in [
        ConflictPolicy::Ask,
        ConflictPolicy::Overwrite,
        ConflictPolicy::OverwriteOlder,
        ConflictPolicy::OverwriteSmaller,
        ConflictPolicy::OverwriteLarger,
        ConflictPolicy::RenameExisting,
    ] {
        let root = tempdir().unwrap();
        let folder = root.path().join("folder");
        let file = folder.join("file");
        write(&file, "data");
        write(&folder.join("sub/in"), "in");
        let sub = folder.join("sub");
        let (outcome, asked) = run(copy(&[&file, &sub], &folder, options(policy)), |_| {
            for_all(Answer::Rename(String::new()))
        });
        assert_eq!(asked, [Blocked::Itself], "{policy:?}");
        assert_eq!(outcome, Outcome::Ok, "{policy:?}");
        assert_eq!(read(&folder.join("file (1)")), "data", "{policy:?}");
        assert_eq!(read(&folder.join("sub (1)/in")), "in", "{policy:?}");
    }
}

#[test]
fn a_masked_copy_asks_too() {
    let root = tempdir().unwrap();
    let sources = clashes(root.path());
    let from = sources[0].parent().unwrap();
    let to = root.path().join("to");
    write(&from.join("plain"), "new");
    let mut options = options(ConflictPolicy::Overwrite);
    options.mask = Some(Mask::parse("f*").unwrap());
    let (outcome, asked) = run(
        copy(&[&from.join("f1"), &from.join("f2")], &to, options),
        |_| for_all(Answer::Skip),
    );
    assert_eq!(asked, [Blocked::FileOverFolder]);
    assert!(
        matches!(&outcome, Outcome::Partial { errors, skipped, .. } if errors.is_empty() && skipped.len() == 2),
        "{outcome:?}"
    );
}

/// A server that counts what it is asked.
struct Counting {
    server: RemoteTestVfs,
    requests: Arc<AtomicUsize>,
}

impl Counting {
    fn count(&self) -> &RemoteTestVfs {
        self.requests.fetch_add(1, Ordering::SeqCst);
        &self.server
    }
}

impl Vfs for Counting {
    fn capabilities(&self) -> VfsCaps {
        self.server.capabilities()
    }
    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        self.count().read_dir(location, cancel, sink)
    }
    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        self.count().stat(location)
    }
    fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        self.count().open_read(location)
    }
    fn open_write(
        &self,
        location: &Location,
        opts: WriteOpts,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        self.count().open_write(location, opts)
    }
    fn create_dir(&self, location: &Location) -> Result<(), VfsError> {
        self.count().create_dir(location)
    }
    fn remove(&self, location: &Location, recursive: bool) -> Result<(), VfsError> {
        self.count().remove(location, recursive)
    }
    fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        self.count().rename(from, to)
    }
}

/// The requests to the server when `files` files replace their namesakes: in
/// a folder that is merged or each a source, up to the server or down from it.
fn requests(
    files: usize,
    merged: bool,
    upload: bool,
    policy: ConflictPolicy,
    ask_blocked: bool,
) -> usize {
    let root = tempdir().unwrap();
    let local = root.path().join("local");
    let server = root.path().join("server");
    for number in 0..files {
        write(&local.join(format!("folder/{number}")), "new");
        write(&server.join(format!("folder/{number}")), "old");
    }
    let remote = |path: &str| Location::Remote {
        uri: format!("test://host{path}"),
    };
    let names: Vec<String> = if merged {
        vec!["folder".to_owned()]
    } else {
        (0..files)
            .map(|number| format!("folder/{number}"))
            .collect()
    };
    let target_folder = if merged { "" } else { "folder" };
    let (sources, target) = if upload {
        let sources = names.iter().map(|name| Location::local(local.join(name)));
        (sources.collect(), remote(&format!("/{target_folder}")))
    } else {
        let sources = names.iter().map(|name| remote(&format!("/{name}")));
        (
            sources.collect(),
            Location::local(local.join(target_folder)),
        )
    };
    let count = Arc::new(AtomicUsize::new(0));
    let registry = Arc::new(VfsRegistry::default());
    registry.register_scheme(
        "test",
        Arc::new(Counting {
            server: RemoteTestVfs {
                root: server,
                slow_writes: false,
                slow_close: false,
                fail_writes: false,
                corrupt_reads: false,
            },
            requests: count.clone(),
        }),
    );
    let manager = JobManager::with_services(1, registry, Arc::new(BasicPlatform));
    let events = manager.subscribe();
    manager.submit(Copy::with_options(
        sources,
        target,
        CopyOptions {
            ask_blocked,
            ..options(policy)
        },
    ));
    loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::Question { reply, .. } => {
                let _ = reply.send(Answer::Overwrite);
            }
            JobEvent::State {
                state: JobState::Finished(outcome),
                ..
            } => {
                assert_eq!(outcome, Outcome::Ok);
                return count.load(Ordering::SeqCst);
            }
            _ => {}
        }
    }
}

/// Looking for what cannot be replaced asks the server nothing per file that
/// a job without it (`ask_blocked` off) does not ask.
#[test]
fn no_request_per_file_is_added() {
    for merged in [true, false] {
        for upload in [true, false] {
            for policy in [ConflictPolicy::Overwrite, ConflictPolicy::Ask] {
                let per_45 = |ask_blocked| {
                    requests(50, merged, upload, policy, ask_blocked)
                        - requests(5, merged, upload, policy, ask_blocked)
                };
                assert_eq!(
                    per_45(true),
                    per_45(false),
                    "merged {merged}, upload {upload}, {policy:?}"
                );
            }
        }
    }
}

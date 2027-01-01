//! Journal and undo behaviour on real temporary folders, with a fake trash that
//! keeps its items in a temporary folder too (the memory VFS is read-only, so
//! it cannot hold what these operations create and move).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use super::*;
use crate::jobs::{Answer, JobCtx, JobEvent, JobKind, JobManager, JobQuestion, JobState, Plan};
use crate::trash::{SCHEME, TrashBackend, TrashItem, TrashVfs};
use crate::{
    Capabilities, Copy, Delete, FreeSpace, Mkdir, Move, PlatformServices, UserDirs, VfsRegistry,
    Volume,
};
#[cfg(unix)]
use crate::{Link, LinkItem, LinkKind};

#[cfg(target_os = "linux")]
mod failure_tests;
mod replaced_tests;

/// Hands what the job replaced to the recorder, as the application does.
struct Noting<T>(T, UndoRecorder);

impl<T: Operation> Operation for Noting<T> {
    fn kind(&self) -> JobKind {
        self.0.kind()
    }
    fn plan(&mut self, ctx: &JobCtx) -> Result<Plan, VfsError> {
        self.0.plan(ctx)
    }
    fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
        let outcome = self.0.run(ctx);
        self.1.replaced(ctx.take_replaced());
        outcome
    }
    fn set_undo(&mut self, recorder: UndoRecorder) {
        self.0.set_undo(recorder);
    }
}

/// A trash in a temporary folder: item `n` has its data in `files/<n>`.
struct FakeTrash {
    root: PathBuf,
    items: Mutex<Vec<TrashItem>>,
    /// How many items each call of the platform's trash got.
    calls: Mutex<Vec<usize>>,
    /// Names it does not take.
    refused: Mutex<Vec<String>>,
    /// Told of every call, which then waits for the answer.
    gate: Mutex<Option<Gate>>,
}

type Gate = (std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>);

impl FakeTrash {
    fn new(root: &Path) -> Arc<Self> {
        fs::create_dir_all(root.join("files")).unwrap();
        Arc::new(Self {
            root: root.to_path_buf(),
            items: Mutex::new(Vec::new()),
            calls: Mutex::default(),
            refused: Mutex::default(),
            gate: Mutex::default(),
        })
    }

    /// Moves `path` into the trash like the system does.
    fn take(&self, path: &Path) -> Result<(), VfsError> {
        let mut items = self.items.lock().unwrap();
        let id = format!("item-{}", items.len() + 1000);
        let metadata =
            fs::symlink_metadata(path).map_err(|e| VfsError::from_io(&path.display(), e))?;
        // As the platforms do for a read-only folder.
        #[cfg(target_os = "linux")]
        let _movable = crate::vfs::local::read_only::make_movable(
            path,
            crate::vfs::local::read_only::current_user(),
        );
        fs::rename(path, self.root.join("files").join(&id))
            .map_err(|e| VfsError::from_io(&path.display(), e))?;
        items.push(TrashItem {
            id,
            name: path.file_name().unwrap().to_owned(),
            original_path: path.to_path_buf(),
            deleted: Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
            size: metadata.is_file().then_some(metadata.len()),
            is_dir: metadata.is_dir(),
            link: None,
        });
        Ok(())
    }

    fn names(&self) -> Vec<String> {
        self.items
            .lock()
            .unwrap()
            .iter()
            .map(|item| item.name.to_string_lossy().into_owned())
            .collect()
    }
}

impl TrashBackend for FakeTrash {
    fn list(&self) -> Result<Vec<TrashItem>, VfsError> {
        Ok(self.items.lock().unwrap().clone())
    }

    fn content(&self, item: &TrashItem) -> Option<Location> {
        Some(Location::Local(self.root.join("files").join(&item.id)))
    }

    fn restore(&self, item: &TrashItem, destination: &Path) -> Result<(), VfsError> {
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
        fs::remove_file(&data)
            .or_else(|_| fs::remove_dir_all(&data))
            .or_else(|error| match error.kind() {
                std::io::ErrorKind::NotFound => Ok(()),
                _ => Err(VfsError::from_io(&data.display(), error)),
            })?;
        self.items
            .lock()
            .unwrap()
            .retain(|other| other.id != item.id);
        Ok(())
    }
}

struct Platform(Arc<FakeTrash>);

impl PlatformServices for Platform {
    fn volumes(&self) -> Result<Vec<Volume>, VfsError> {
        Ok(Vec::new())
    }
    fn user_dirs(&self) -> UserDirs {
        UserDirs::default()
    }
    fn free_space(&self, _loc: &Location) -> Result<FreeSpace, VfsError> {
        Ok(FreeSpace {
            available: 0,
            total: 0,
        })
    }
    fn open_default(&self, _loc: &Location) -> Result<(), VfsError> {
        Ok(())
    }
    fn trash(&self, locs: &[Location]) -> Result<(), VfsError> {
        self.0.calls.lock().unwrap().push(locs.len());
        if let Some((entered, go_on)) = self.0.gate.lock().unwrap().as_ref() {
            entered.send(()).unwrap();
            go_on.recv_timeout(Duration::from_secs(60)).unwrap();
        }
        for location in locs {
            let Location::Local(path) = location else {
                return Err(VfsError::Unsupported);
            };
            let name = path.file_name().unwrap().to_string_lossy();
            if self.0.refused.lock().unwrap().iter().any(|no| *no == name) {
                return Err(VfsError::PermissionDenied(location.to_string()));
            }
            self.0.take(path)?;
        }
        Ok(())
    }
    fn reveal(&self, _loc: &Location) -> Result<(), VfsError> {
        Ok(())
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            trash: true,
            ..Capabilities::default()
        }
    }
}

struct Fixture {
    dir: tempfile::TempDir,
    trash: Arc<FakeTrash>,
    manager: JobManager,
    registry: Arc<VfsRegistry>,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let trash = FakeTrash::new(&dir.path().join(".trash"));
        let registry = Arc::new(VfsRegistry::default());
        registry.register_scheme(SCHEME, Arc::new(TrashVfs::new(trash.clone())));
        let manager =
            JobManager::with_services(1, registry.clone(), Arc::new(Platform(trash.clone())));
        fs::create_dir_all(dir.path().join("work")).unwrap();
        Self {
            dir,
            trash,
            manager,
            registry,
        }
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.dir.path().join("work").join(relative)
    }

    fn loc(&self, relative: &str) -> Location {
        Location::Local(self.path(relative))
    }

    fn file(&self, relative: &str, text: &str) {
        let path = self.path(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn exists(&self, relative: &str) -> bool {
        fs::symlink_metadata(self.path(relative)).is_ok()
    }

    fn read(&self, relative: &str) -> String {
        fs::read_to_string(self.path(relative)).unwrap()
    }

    /// Runs `operation`; `answer` replies to conflict questions.
    fn run(
        &self,
        operation: impl Operation + 'static,
        mut answer: impl FnMut(&JobQuestion) -> Answer,
    ) -> Outcome {
        let events = self.manager.subscribe();
        let id = self.manager.submit(operation);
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

    /// Runs `operation` with a recorder and files what it recorded.
    fn record(
        &self,
        journal: &mut Journal,
        mut operation: impl Operation + 'static,
        answer: impl FnMut(&JobQuestion) -> Answer,
    ) -> Outcome {
        let recorder = UndoRecorder::new();
        operation.set_undo(recorder.clone());
        let outcome = self.run(Noting(operation, recorder.clone()), answer);
        journal.forget_trashed(&recorder.take_gone());
        journal.forget_replaced(&recorder.take_replaced());
        if let Some((action, steps)) = recorder.take() {
            journal.push(action, steps);
        }
        outcome
    }

    /// Undoes the newest entry and settles the journal.
    fn undo(
        &self,
        journal: &mut Journal,
        answer: impl FnMut(&JobQuestion) -> Answer,
    ) -> (Outcome, Vec<StepState>) {
        let (id, undo, report) = journal.undo_last().expect("something to undo");
        let recorder = UndoRecorder::new();
        let outcome = self.run(Noting(undo, recorder.clone()), answer);
        let states = report.states();
        journal.settle(id, &report);
        journal.forget_replaced(&recorder.take_replaced());
        (outcome, states)
    }
}

fn no_question(question: &JobQuestion) -> Answer {
    panic!("unexpected question {question:?}");
}

fn error_text(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Partial { errors, .. } => errors
            .iter()
            .map(|error| error.message.to_string())
            .collect::<Vec<_>>()
            .join("; "),
        other => panic!("expected a partial outcome, got {other:?}"),
    }
}

fn rename_options(mut op: Move) -> Move {
    op.options.copy_options.exact_destination = true;
    op
}

#[test]
fn renaming_is_undone() {
    let f = Fixture::new();
    f.file("a.txt", "alpha");
    let mut journal = Journal::new();
    let outcome = f.record(
        &mut journal,
        rename_options(Move::new(vec![f.loc("a.txt")], f.loc("b.txt"))),
        no_question,
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(journal.last().unwrap().action, Action::Rename);
    assert!(f.exists("b.txt") && !f.exists("a.txt"));
    let (outcome, states) = f.undo(&mut journal, no_question);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(states, [StepState::Done]);
    assert_eq!(f.read("a.txt"), "alpha");
    assert!(!f.exists("b.txt"));
    assert!(journal.is_empty());
}

/// On a file system that ignores case the new name is the folder itself: not a
/// folder moved into itself, nor something to replace.
#[test]
fn a_change_of_case_renames_a_folder_and_is_undone() {
    let f = Fixture::new();
    f.file("docs/sub/a.txt", "alpha");
    let names = || -> Vec<_> {
        fs::read_dir(f.path(""))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect()
    };
    for policy in [crate::ConflictPolicy::Ask, crate::ConflictPolicy::Overwrite] {
        let mut journal = Journal::new();
        let mut rename = rename_options(Move::new(vec![f.loc("docs")], f.loc("Docs")));
        rename.options.copy_options.conflict_policy = policy;
        let outcome = f.record(&mut journal, rename, no_question);
        assert_eq!(outcome, Outcome::Ok);
        assert_eq!(names(), ["Docs"]);
        assert_eq!(f.read("Docs/sub/a.txt"), "alpha");
        let (outcome, states) = f.undo(&mut journal, no_question);
        assert_eq!(outcome, Outcome::Ok);
        assert_eq!(states, [StepState::Done]);
        assert_eq!(names(), ["docs"]);
        assert_eq!(f.read("docs/sub/a.txt"), "alpha");
    }
}

#[test]
fn moves_of_files_and_folders_across_folders_are_undone() {
    let f = Fixture::new();
    f.file("src/one.txt", "1");
    f.file("src/two.txt", "22");
    f.file("src/dir/inner.txt", "inner");
    fs::create_dir_all(f.path("dst")).unwrap();
    let mut journal = Journal::new();
    let outcome = f.record(
        &mut journal,
        Move::new(
            vec![f.loc("src/one.txt"), f.loc("src/two.txt"), f.loc("src/dir")],
            f.loc("dst"),
        ),
        no_question,
    );
    assert_eq!(outcome, Outcome::Ok);
    let entry = journal.last().unwrap();
    assert_eq!((entry.action, entry.items()), (Action::Move, 3));
    assert!(f.exists("dst/dir/inner.txt") && !f.exists("src/dir"));
    let (outcome, states) = f.undo(&mut journal, no_question);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(states, [StepState::Done; 3]);
    assert_eq!(f.read("src/one.txt"), "1");
    assert_eq!(f.read("src/two.txt"), "22");
    assert_eq!(f.read("src/dir/inner.txt"), "inner");
    assert!(!f.exists("dst/one.txt") && !f.exists("dst/dir"));
}

#[test]
fn repeated_undo_walks_back_through_the_history() {
    let f = Fixture::new();
    f.file("a.txt", "a");
    let mut journal = Journal::new();
    for (from, to) in [("a.txt", "b.txt"), ("b.txt", "c.txt")] {
        f.record(
            &mut journal,
            rename_options(Move::new(vec![f.loc(from)], f.loc(to))),
            no_question,
        );
    }
    assert_eq!(journal.len(), 2);
    f.undo(&mut journal, no_question);
    assert!(f.exists("b.txt") && !f.exists("c.txt"));
    f.undo(&mut journal, no_question);
    assert!(f.exists("a.txt") && !f.exists("b.txt"));
    assert!(journal.is_empty());
    assert!(journal.denial().is_some());
}

#[test]
fn trashing_is_undone_by_the_ids_it_produced() {
    let f = Fixture::new();
    // An older item with the same name is in the trash already: it must stay.
    f.file("old/doc.txt", "old");
    f.trash.take(&f.path("old/doc.txt")).unwrap();
    f.file("doc.txt", "new");
    f.file("dir/inner.txt", "inner");
    f.file("other.txt", "other");
    let mut journal = Journal::new();
    let outcome = f.record(
        &mut journal,
        Delete::trash(vec![f.loc("doc.txt"), f.loc("dir")]),
        no_question,
    );
    assert_eq!(outcome, Outcome::Ok);
    let entry = journal.last().unwrap();
    assert_eq!((entry.action, entry.items()), (Action::Trash, 2));
    assert!(!f.exists("doc.txt") && !f.exists("dir"));
    let (outcome, _) = f.undo(&mut journal, no_question);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(f.read("doc.txt"), "new");
    assert_eq!(f.read("dir/inner.txt"), "inner");
    // The older item is untouched.
    assert_eq!(f.trash.names(), ["doc.txt"]);
    assert_eq!(
        fs::read_to_string(f.dir.path().join(".trash/files/item-1000")).unwrap(),
        "old"
    );
}

#[test]
fn a_permanent_delete_records_nothing() {
    let f = Fixture::new();
    f.file("gone.txt", "x");
    let mut journal = Journal::new();
    f.record(
        &mut journal,
        Delete::permanent(vec![f.loc("gone.txt")]),
        no_question,
    );
    assert!(journal.is_empty());
}

#[test]
fn an_item_taken_out_of_the_trash_by_someone_else_is_dropped() {
    let f = Fixture::new();
    f.file("doc.txt", "x");
    let mut journal = Journal::new();
    f.record(
        &mut journal,
        Delete::trash(vec![f.loc("doc.txt")]),
        no_question,
    );
    // Someone restores it and deletes it for good.
    f.trash.items.lock().unwrap().clear();
    let (outcome, states) = f.undo(&mut journal, no_question);
    let gone = if cfg!(windows) {
        "no longer in the Recycle Bin"
    } else {
        "no longer in the trash"
    };
    assert!(error_text(&outcome).contains(gone));
    assert_eq!(states, [StepState::Dropped]);
    assert!(journal.is_empty());
}

#[test]
fn created_folders_files_links_and_copies_go_to_the_trash() {
    let f = Fixture::new();
    f.file("orig.txt", "data");
    f.file("tree/a.txt", "a");
    f.file("tree/sub/b.txt", "b");
    fs::create_dir_all(f.path("out")).unwrap();
    let mut journal = Journal::new();
    f.record(&mut journal, Mkdir::new(f.loc("newdir")), no_question);
    assert_eq!(journal.last().unwrap().action, Action::NewFolder);
    f.record(
        &mut journal,
        Copy::new(vec![f.loc("orig.txt"), f.loc("tree")], f.loc("out")),
        no_question,
    );
    assert_eq!(
        (
            journal.last().unwrap().action,
            journal.last().unwrap().items()
        ),
        (Action::Copy, 2)
    );
    #[cfg(unix)]
    {
        f.record(
            &mut journal,
            Link::new(
                vec![LinkItem {
                    target: f.path("orig.txt"),
                    link: f.path("orig.link"),
                }],
                LinkKind::Symbolic,
            ),
            no_question,
        );
        assert_eq!(journal.last().unwrap().action, Action::Link);
        let (outcome, _) = f.undo(&mut journal, no_question);
        assert_eq!(outcome, Outcome::Ok);
        assert!(!f.exists("orig.link"));
    }
    let (outcome, _) = f.undo(&mut journal, no_question);
    assert_eq!(outcome, Outcome::Ok);
    assert!(!f.exists("out/orig.txt") && !f.exists("out/tree"));
    // The originals stay, and the copies are in the trash, not deleted for good.
    assert_eq!(f.read("orig.txt"), "data");
    assert_eq!(f.read("tree/sub/b.txt"), "b");
    assert_eq!(f.trash.names().len(), if cfg!(unix) { 3 } else { 2 });
    let (outcome, _) = f.undo(&mut journal, no_question);
    assert_eq!(outcome, Outcome::Ok);
    assert!(!f.exists("newdir"));
    assert!(journal.is_empty());
}

/// What changes to a created item since the operation make undo refuse it.
#[test]
fn created_items_that_changed_are_refused() {
    type Change = fn(&Fixture);
    let table: &[(&str, Change, &str)] = &[
        (
            "a file with new content",
            |f| fs::write(f.path("out/file.txt"), "longer content").unwrap(),
            "was changed after it was created",
        ),
        (
            "a folder with a new file in it",
            |f| fs::write(f.path("out/tree/extra.txt"), "x").unwrap(),
            "was changed after it was created",
        ),
        (
            "a file that is gone",
            |f| fs::remove_file(f.path("out/file.txt")).unwrap(),
            "is no longer there",
        ),
    ];
    for (name, change, message) in table {
        let f = Fixture::new();
        f.file("file.txt", "content");
        f.file("tree/a.txt", "a");
        fs::create_dir_all(f.path("out")).unwrap();
        let mut journal = Journal::new();
        // The file case copies a file, the folder case a tree.
        let (source, victim) = if name.contains("folder") {
            ("tree", "out/tree")
        } else {
            ("file.txt", "out/file.txt")
        };
        f.record(
            &mut journal,
            Copy::new(vec![f.loc(source)], f.loc("out")),
            no_question,
        );
        change(&f);
        let (outcome, states) = f.undo(&mut journal, no_question);
        assert!(error_text(&outcome).contains(message), "{name}");
        assert_eq!(states, [StepState::Dropped], "{name}");
        assert!(journal.is_empty(), "{name}");
        assert!(f.trash.names().is_empty(), "{name}");
        assert!(f.exists(victim) || *name == "a file that is gone", "{name}");
    }
}

#[test]
fn a_copy_over_existing_data_is_not_journaled_but_a_renamed_copy_is() {
    let f = Fixture::new();
    f.file("a.txt", "new");
    f.file("out/a.txt", "old");
    let mut journal = Journal::new();
    let options = crate::CopyOptions {
        conflict_policy: crate::ConflictPolicy::Overwrite,
        ..crate::CopyOptions::default()
    };
    f.record(
        &mut journal,
        Copy::with_options(vec![f.loc("a.txt")], f.loc("out"), options),
        no_question,
    );
    assert!(journal.is_empty(), "the overwritten data cannot come back");
    f.record(
        &mut journal,
        Copy::new(vec![f.loc("a.txt")], f.loc("out")),
        |_| Answer::Rename(String::new()),
    );
    assert_eq!(journal.last().unwrap().items(), 1);
    f.undo(&mut journal, no_question);
    assert_eq!(f.read("out/a.txt"), "new");
    assert_eq!(fs::read_dir(f.path("out")).unwrap().count(), 1);
}

#[test]
fn renaming_the_existing_file_of_a_copy_is_undone_for_both_files() {
    let f = Fixture::new();
    f.file("a.txt", "new");
    f.file("out/a.txt", "old");
    let mut journal = Journal::new();
    let outcome = f.record(
        &mut journal,
        Copy::new(vec![f.loc("a.txt")], f.loc("out")),
        |_| Answer::RenameExisting(String::new()),
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(f.read("out/a.txt"), "new");
    assert_eq!(f.read("out/a (2).txt"), "old");
    let entry = journal.last().unwrap();
    assert_eq!((entry.action, entry.items()), (Action::Copy, 2));
    let (outcome, states) = f.undo(&mut journal, no_question);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(states, [StepState::Done; 2]);
    // The old file is back under its name, the copy is gone (trashed).
    assert_eq!(f.read("out/a.txt"), "old");
    assert!(!f.exists("out/a (2).txt"));
    assert_eq!(f.read("a.txt"), "new");
    assert!(journal.is_empty());
}

#[test]
fn renaming_the_existing_file_of_a_move_is_undone_for_both_files() {
    let f = Fixture::new();
    f.file("a.txt", "new");
    f.file("out/a.txt", "old");
    let mut journal = Journal::new();
    let outcome = f.record(
        &mut journal,
        Move::new(vec![f.loc("a.txt")], f.loc("out")),
        |_| Answer::RenameExisting("old.txt".into()),
    );
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(f.read("out/a.txt"), "new");
    assert_eq!(f.read("out/old.txt"), "old");
    assert!(!f.exists("a.txt"));
    assert_eq!(journal.last().unwrap().items(), 2);
    let (outcome, _) = f.undo(&mut journal, no_question);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(f.read("a.txt"), "new");
    assert_eq!(f.read("out/a.txt"), "old");
    assert!(!f.exists("out/old.txt"));
}

#[test]
fn a_partial_job_journals_only_what_happened() {
    let f = Fixture::new();
    f.file("one.txt", "1");
    f.file("two.txt", "2");
    f.file("three.txt", "3");
    f.file("dst/two.txt", "already there");
    let mut journal = Journal::new();
    // The middle source is skipped at the conflict; the others move.
    let outcome = f.record(
        &mut journal,
        Move::new(
            vec![f.loc("one.txt"), f.loc("two.txt"), f.loc("three.txt")],
            f.loc("dst"),
        ),
        |_| Answer::Skip,
    );
    assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
    assert_eq!(journal.last().unwrap().items(), 2);
    f.undo(&mut journal, no_question);
    assert!(f.exists("one.txt") && f.exists("two.txt") && f.exists("three.txt"));
    assert_eq!(f.read("dst/two.txt"), "already there");
    assert!(!f.exists("dst/one.txt") && !f.exists("dst/three.txt"));
}

#[test]
fn a_cancelled_job_journals_the_finished_steps() {
    let f = Fixture::new();
    f.file("one.txt", "1");
    f.file("two.txt", "2");
    f.file("dst/two.txt", "already there");
    let mut journal = Journal::new();
    // Aborting at the conflict cancels the job after the first item moved.
    let outcome = f.record(
        &mut journal,
        Move::new(vec![f.loc("one.txt"), f.loc("two.txt")], f.loc("dst")),
        |_| Answer::Abort,
    );
    assert_eq!(outcome, Outcome::Cancelled);
    assert_eq!(journal.last().unwrap().items(), 1);
    f.undo(&mut journal, no_question);
    assert!(f.exists("one.txt") && f.exists("two.txt"));
}

#[test]
fn a_cancelled_undo_keeps_exactly_the_steps_it_did_not_do() {
    let f = Fixture::new();
    f.file("one.txt", "1");
    f.file("two.txt", "2");
    fs::create_dir_all(f.path("dst")).unwrap();
    let mut journal = Journal::new();
    let outcome = f.record(
        &mut journal,
        Move::new(vec![f.loc("one.txt"), f.loc("two.txt")], f.loc("dst")),
        no_question,
    );
    assert_eq!(outcome, Outcome::Ok);
    // Newest first: two.txt goes back, then one.txt meets a taken name.
    f.file("one.txt", "new");
    let (_, undo, _) = journal.undo_last().unwrap();
    let route = undo.route().unwrap();
    assert_eq!(route.items, 2);
    assert_eq!(route.source, f.loc("dst/two.txt"));
    assert_eq!(route.destination, Some(f.loc("two.txt")));
    let (outcome, states) = f.undo(&mut journal, |_| Answer::Abort);
    assert_eq!(outcome, Outcome::Cancelled);
    assert_eq!(states, [StepState::Pending, StepState::Done]);
    assert_eq!(journal.last().unwrap().items(), 1);
    assert!(f.exists("two.txt") && f.exists("dst/one.txt"));
    let (outcome, _) = f.undo(&mut journal, |_| Answer::Overwrite);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(f.read("one.txt"), "1");
    assert!(journal.is_empty());
}

#[test]
fn a_taken_original_place_asks_and_never_overwrites_silently() {
    let f = Fixture::new();
    f.file("a.txt", "mine");
    let mut journal = Journal::new();
    f.record(
        &mut journal,
        rename_options(Move::new(vec![f.loc("a.txt")], f.loc("b.txt"))),
        no_question,
    );
    // Someone creates a new a.txt in the meantime.
    f.file("a.txt", "someone else's");
    let mut asked = 0;
    let (outcome, states) = f.undo(&mut journal, |question| {
        assert!(matches!(question, JobQuestion::Conflict { .. }));
        asked += 1;
        Answer::Skip
    });
    assert_eq!(asked, 1);
    assert!(matches!(outcome, Outcome::Partial { .. }));
    assert_eq!(states, [StepState::Kept]);
    assert_eq!(f.read("a.txt"), "someone else's");
    assert_eq!(f.read("b.txt"), "mine");
    // Skipped: the step stays, so a later undo can try again; renaming resolves it.
    assert_eq!(journal.len(), 1);
    let (outcome, states) = f.undo(&mut journal, |_| Answer::Rename(String::new()));
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(states, [StepState::Done]);
    assert_eq!(f.read("a.txt"), "someone else's");
    assert!(!f.exists("b.txt"));
    assert_eq!(fs::read_dir(f.path("")).unwrap().count(), 2);
    assert!(journal.is_empty());
}

#[test]
fn a_trashed_item_with_a_taken_original_place_asks_too() {
    let f = Fixture::new();
    f.file("a.txt", "mine");
    let mut journal = Journal::new();
    f.record(
        &mut journal,
        Delete::trash(vec![f.loc("a.txt")]),
        no_question,
    );
    f.file("a.txt", "someone else's");
    let (outcome, states) = f.undo(&mut journal, |_| Answer::Skip);
    assert!(matches!(outcome, Outcome::Partial { .. }));
    assert_eq!(states, [StepState::Kept]);
    assert_eq!(f.read("a.txt"), "someone else's");
    assert_eq!(journal.len(), 1);
}

/// Another program changing things between the operation and the undo.
/// Undoes with an answer for all, and counts the questions.
fn undo_for_all(f: &Fixture, journal: &mut Journal, answer: &Answer) -> (Outcome, usize) {
    let mut asked = 0;
    let (outcome, _) = f.undo(journal, |_| {
        asked += 1;
        Answer::ApplyToAll(Box::new(answer.clone()))
    });
    (outcome, asked)
}

/// Every trashed or moved item is a step of its own; the user answers once.
#[test]
fn an_answer_for_all_holds_for_the_whole_undo() {
    let names = ["a", "b", "c"];
    for trashed in [true, false] {
        for answer in [
            Answer::Skip,
            Answer::Overwrite,
            Answer::Rename(String::new()),
        ] {
            let f = Fixture::new();
            let mut journal = Journal::new();
            for name in names {
                f.file(name, "old");
            }
            let sources: Vec<_> = names.iter().map(|name| f.loc(name)).collect();
            if trashed {
                f.record(&mut journal, Delete::trash(sources), no_question);
            } else {
                f.file("dir/keep", "");
                f.record(&mut journal, Move::new(sources, f.loc("dir")), no_question);
            }
            for name in names {
                f.file(name, "taken");
            }

            let (outcome, asked) = undo_for_all(&f, &mut journal, &answer);
            assert_eq!(asked, 1, "{trashed} {answer:?}");
            for name in names {
                let expected = if answer == Answer::Overwrite {
                    "old"
                } else {
                    "taken"
                };
                assert_eq!(f.read(name), expected, "{trashed} {answer:?}");
                if matches!(answer, Answer::Rename(_)) {
                    assert_eq!(f.read(&format!("{name} (1)")), "old");
                }
            }
            if answer == Answer::Skip {
                assert!(matches!(outcome, Outcome::Partial { .. }));
                assert_eq!(journal.last().unwrap().items(), names.len());
            } else {
                assert_eq!(outcome, Outcome::Ok);
                assert!(journal.last().is_none());
            }
        }
    }
}

/// "Overwrite" for all does not fit a folder where a file is: asked once more.
#[test]
fn an_undo_asks_once_more_for_what_cannot_be_replaced() {
    let f = Fixture::new();
    let mut journal = Journal::new();
    let names = ["file1", "folder1", "folder2", "file2"];
    for name in names {
        if name.starts_with("folder") {
            f.file(&format!("{name}/in"), "old");
        } else {
            f.file(name, "old");
        }
    }
    let sources = names.iter().map(|name| f.loc(name)).collect();
    f.record(&mut journal, Delete::trash(sources), no_question);
    for name in names {
        f.file(name, "taken");
    }
    let mut asked = Vec::new();
    f.undo(&mut journal, |question| {
        let taken = matches!(question, JobQuestion::NameTaken { .. });
        asked.push(taken);
        Answer::ApplyToAll(Box::new(if taken {
            Answer::Skip
        } else {
            Answer::Overwrite
        }))
    });
    assert_eq!(asked, [false, true]);
    assert_eq!(f.read("file1"), "old");
    assert_eq!(f.read("file2"), "old");
    assert_eq!(f.read("folder1"), "taken");
    assert_eq!(f.read("folder2"), "taken");
}

#[test]
fn entries_invalidated_by_external_changes_are_dropped_with_a_reason() {
    type Change = fn(&Fixture);
    let table: &[(&str, Change, &str)] = &[
        (
            "the moved file was edited",
            |f| fs::write(f.path("dst/a.txt"), "edited and longer").unwrap(),
            "has changed since it was moved",
        ),
        (
            "the moved file was deleted",
            |f| fs::remove_file(f.path("dst/a.txt")).unwrap(),
            "is no longer where it was moved to",
        ),
        (
            "the moved file was replaced by a folder",
            |f| {
                fs::remove_file(f.path("dst/a.txt")).unwrap();
                fs::create_dir(f.path("dst/a.txt")).unwrap();
            },
            "has changed since it was moved",
        ),
        (
            "the original folder is gone",
            |f| fs::remove_dir_all(f.path("src")).unwrap(),
            "no longer exists",
        ),
    ];
    for (name, change, message) in table {
        let f = Fixture::new();
        f.file("src/a.txt", "alpha");
        fs::create_dir_all(f.path("dst")).unwrap();
        let mut journal = Journal::new();
        f.record(
            &mut journal,
            Move::new(vec![f.loc("src/a.txt")], f.loc("dst")),
            no_question,
        );
        change(&f);
        let (outcome, states) = f.undo(&mut journal, no_question);
        assert!(
            error_text(&outcome).contains(message),
            "{name}: {outcome:?}"
        );
        assert_eq!(states, [StepState::Dropped], "{name}");
        assert!(journal.is_empty(), "{name}: the entry can no longer apply");
        assert!(!f.exists("src/a.txt"), "{name}: nothing was moved back");
    }
}

#[test]
fn a_step_that_no_longer_applies_does_not_block_the_others() {
    let f = Fixture::new();
    f.file("one.txt", "1");
    f.file("two.txt", "2");
    fs::create_dir_all(f.path("dst")).unwrap();
    let mut journal = Journal::new();
    f.record(
        &mut journal,
        Move::new(vec![f.loc("one.txt"), f.loc("two.txt")], f.loc("dst")),
        no_question,
    );
    fs::remove_file(f.path("dst/two.txt")).unwrap();
    let (outcome, states) = f.undo(&mut journal, no_question);
    assert!(matches!(outcome, Outcome::Partial { .. }));
    // Steps run newest first: two.txt (index 1) failed, one.txt (index 0) went back.
    assert_eq!(states, [StepState::Done, StepState::Dropped]);
    assert_eq!(f.read("one.txt"), "1");
    assert!(journal.is_empty());
}

#[test]
fn the_history_is_bounded() {
    let mut journal = Journal::new();
    let step = |n: usize| Step::Trashed {
        original: Location::local(format!("/o/{n}")),
        item: Location::local(format!("/t/{n}")),
    };
    for n in 0..HISTORY_LIMIT + 5 {
        journal.push(Action::Trash, vec![step(n)]);
    }
    assert_eq!(journal.len(), HISTORY_LIMIT);
    assert_eq!(journal.last().unwrap().steps, [step(HISTORY_LIMIT + 4)]);
    // The oldest were forgotten.
    assert_eq!(journal.entries.front().unwrap().steps, [step(5)]);
    assert_eq!(journal.push(Action::Trash, Vec::new()), None);
}

#[test]
fn settle_keeps_only_steps_that_may_still_apply() {
    let mut journal = Journal::new();
    let step = |n: usize| Step::Trashed {
        original: Location::local(format!("/o/{n}")),
        item: Location::local(format!("/t/{n}")),
    };
    let id = journal
        .push(Action::Trash, (0..4).map(step).collect())
        .unwrap();
    let ends = |journal: &Journal, states: &[StepState]| {
        let (_, _, report) = journal.undo_last().unwrap();
        for (index, state) in states.iter().enumerate() {
            report.set(index, *state);
        }
        report
    };
    let states = [
        StepState::Done,
        StepState::Dropped,
        StepState::Kept,
        StepState::Pending,
    ];
    let report = ends(&journal, &states);
    journal.settle(id, &report);
    assert_eq!(journal.last().unwrap().steps, [step(2), step(3)]);
    let report = ends(&journal, &[StepState::Done, StepState::Done]);
    journal.settle(id, &report);
    assert!(journal.is_empty());
    // An unknown id is ignored.
    journal.settle(99, &report);
}

/// What was restored in another way is not offered any more, also while an undo
/// of the same entry runs.
#[test]
fn forgotten_trash_items_leave_the_journal() {
    let mut journal = Journal::new();
    let item = |n: usize| Location::local(format!("/t/{n}"));
    let step = |n: usize| Step::Trashed {
        original: Location::local(format!("/o/{n}")),
        item: item(n),
    };
    journal.push(Action::Trash, vec![step(0)]);
    let moved = Step::Moved {
        from: item(1),
        to: item(0),
        stamp: Stamp {
            kind: StampKind::Dir,
            size: None,
            modified: None,
        },
    };
    journal.push(Action::Move, vec![moved]);
    let id = journal
        .push(Action::Trash, (1..5).map(step).collect())
        .unwrap();
    assert!(!journal.forget_trashed(&[]));
    assert!(!journal.forget_trashed(&[item(9)]));

    let (_, _, report) = journal.undo_last().unwrap();
    // Items 0 and 2 leave the trash meanwhile; the entry of item 0 goes whole.
    assert!(journal.forget_trashed(&[item(0), item(2)]));
    assert_eq!(journal.len(), 2);
    assert_eq!(journal.last().unwrap().steps, [step(1), step(3), step(4)]);
    // The undo did the last step only.
    report.set(1, StepState::Dropped);
    report.set(3, StepState::Done);
    journal.settle(id, &report);
    assert_eq!(journal.last().unwrap().steps, [step(1), step(3)]);

    assert!(journal.forget_trashed(&[item(1), item(3)]));
    assert_eq!(journal.last().unwrap().action, Action::Move);
}

#[test]
fn nothing_to_undo_has_a_reason() {
    let journal = Journal::new();
    let denial = journal.denial().unwrap();
    assert_eq!(denial.code, DenialCode::NothingToUndo);
    assert!(denial.reason.starts_with("Nothing to undo"));
    assert!(journal.undo_last().is_none());
}

#[test]
fn forgetting_the_last_entry_only_applies_to_its_action() {
    let mut journal = Journal::new();
    let step = Step::Trashed {
        original: Location::local("/o"),
        item: Location::local("/t"),
    };
    journal.push(Action::MultiRename, vec![step.clone()]);
    journal.forget_last(Action::Trash);
    assert_eq!(journal.len(), 1);
    journal.forget_last(Action::MultiRename);
    assert!(journal.is_empty());
}

#[test]
fn archive_and_virtual_locations_are_not_recorded() {
    let f = Fixture::new();
    let archive = Location::Archive {
        container: Box::new(f.loc("a.zip")),
        inner: crate::location::ArchivePath(PathBuf::from("x")),
    };
    let virtual_folder = Location::Virtual { id: "v".into() };
    for location in [&archive, &virtual_folder] {
        assert!(moved_step(&f.registry, location, &f.loc("b")).is_none());
        assert!(moved_step(&f.registry, &f.loc("b"), location).is_none());
        assert!(created_step(&f.registry, &CancelToken::default(), location).is_none());
    }
}

#[test]
fn a_move_out_of_the_trash_is_not_recorded() {
    let f = Fixture::new();
    f.file("out/doc.txt", "x");
    // Undo could not move it back: nothing can be moved into the trash.
    let item = crate::trash::item_location("item-1", &[]);
    assert!(moved_step(&f.registry, &item, &f.loc("out/doc.txt")).is_none());
}

#[test]
fn a_folder_larger_than_the_limit_is_not_recorded() {
    let f = Fixture::new();
    for n in 0..=TREE_LIMIT {
        f.file(&format!("big/{n}"), "");
    }
    assert!(created_step(&f.registry, &CancelToken::default(), &f.loc("big")).is_none());
}

#[test]
fn masked_copies_and_moves_are_undone() {
    let f = Fixture::new();
    f.file("src/a.txt", "alpha");
    f.file("src/b.txt", "beta");
    fs::create_dir_all(f.path("dst")).unwrap();
    let mut journal = Journal::new();
    let mut copy = Copy::new(vec![f.loc("src/a.txt")], f.loc("dst"));
    copy.options.rename_mask = Some("*.bak".to_owned());
    assert_eq!(f.record(&mut journal, copy, no_question), Outcome::Ok);
    assert_eq!(f.read("dst/a.bak"), "alpha");
    let mut moved = Move::new(vec![f.loc("src/b.txt")], f.loc("dst"));
    moved.options.copy_options.rename_mask = Some("new_*".to_owned());
    assert_eq!(f.record(&mut journal, moved, no_question), Outcome::Ok);
    assert_eq!(f.read("dst/new_b.txt"), "beta");
    let (outcome, _) = f.undo(&mut journal, no_question);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(f.read("src/b.txt"), "beta");
    assert!(!f.exists("dst/new_b.txt"));
    let (outcome, _) = f.undo(&mut journal, no_question);
    assert_eq!(outcome, Outcome::Ok);
    assert!(!f.exists("dst/a.bak"));
    assert_eq!(f.read("src/a.txt"), "alpha");
}

/// The folder is recognised with its own permissions and time, and a private
/// folder is as private where it came from.
#[cfg(target_os = "linux")]
#[test]
fn copies_and_moves_of_folders_that_keep_their_attributes_are_undone() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o7777;
    let options = || crate::CopyOptions {
        preserve_permissions: true,
        ..crate::CopyOptions::default()
    };
    for wanted in [0o700, 0o755, 0o555] {
        let f = Fixture::new();
        f.file("dir/inner.txt", "inner");
        fs::create_dir_all(f.path("dst")).unwrap();
        let set = |relative: &str, mode| {
            fs::set_permissions(f.path(relative), fs::Permissions::from_mode(mode)).unwrap();
        };
        set("dir", wanted);
        let mut journal = Journal::new();
        let copy = Copy::with_options(vec![f.loc("dir")], f.loc("dst"), options());
        assert_eq!(f.record(&mut journal, copy, no_question), Outcome::Ok);
        assert_eq!(mode(&f.path("dst/dir")), wanted);
        let (outcome, _) = f.undo(&mut journal, no_question);
        assert_eq!(outcome, Outcome::Ok, "{wanted:o}");
        assert!(!f.exists("dst/dir"));
        if wanted == 0o555 {
            set("dir", 0o755);
            continue;
        }
        // A move by copying, there and back.
        let there = tempfile::tempdir_in("/dev/shm").unwrap();
        let mut operation = Move::new(vec![f.loc("dir")], Location::local(there.path()));
        operation.options.copy_options = options();
        assert_eq!(f.record(&mut journal, operation, no_question), Outcome::Ok);
        assert_eq!(mode(&there.path().join("dir")), wanted);
        assert_eq!(f.undo(&mut journal, no_question).0, Outcome::Ok);
        assert_eq!(mode(&f.path("dir")), wanted);
        assert_eq!(f.read("dir/inner.txt"), "inner");
    }
}

/// Files `f0`, `f1`, … as one job created them, and the names of the steps.
fn many_created(f: &Fixture, journal: &mut Journal, count: usize) {
    let steps = (0..count)
        .map(|n| {
            let name = format!("f{n}");
            f.file(&name, &name);
            created_step(&f.registry, &CancelToken::default(), &f.loc(&name)).unwrap()
        })
        .collect();
    journal.push(Action::Copy, steps);
}

fn errors(outcome: &Outcome) -> &[JobError] {
    match outcome {
        Outcome::Partial { errors, .. } => errors,
        other => panic!("expected a partial outcome, got {other:?}"),
    }
}

#[test]
fn many_created_items_go_to_the_trash_in_parts_and_changed_ones_stay() {
    let f = Fixture::new();
    let mut journal = Journal::new();
    many_created(&f, &mut journal, 250);
    f.file("f5", "edited since");
    fs::remove_file(f.path("f170")).unwrap();
    let (outcome, states) = f.undo(&mut journal, no_question);
    assert_eq!(*f.trash.calls.lock().unwrap(), [100, 100, 48]);
    for (index, state) in states.iter().enumerate() {
        let expected = if [5, 170].contains(&index) {
            StepState::Dropped
        } else {
            StepState::Done
        };
        assert_eq!(*state, expected, "f{index}");
    }
    let errors = errors(&outcome);
    assert_eq!(errors.len(), 2);
    assert_eq!(errors[0].location, f.loc("f170"));
    assert!(errors[0].message.contains("no longer there"));
    assert_eq!(errors[1].location, f.loc("f5"));
    assert!(
        errors[1]
            .message
            .contains("was changed after it was created")
    );
    assert_eq!(f.read("f5"), "edited since");
    assert!(!f.exists("f4") && !f.exists("f249"));
    assert_eq!(f.trash.names().len(), 248);
    assert!(journal.is_empty());
}

/// One item the trash refuses does not decide for the others of its part.
#[test]
fn an_item_the_trash_refuses_stays_and_the_rest_of_its_part_goes() {
    let f = Fixture::new();
    let mut journal = Journal::new();
    many_created(&f, &mut journal, 120);
    *f.trash.refused.lock().unwrap() = vec!["f60".into(), "f50".into()];
    let (outcome, states) = f.undo(&mut journal, no_question);
    let kept: Vec<_> = (0..120)
        .filter(|index| states[*index] == StepState::Failed)
        .collect();
    assert_eq!(kept, [50, 60]);
    assert!(states.iter().all(|state| *state != StepState::Pending));
    let errors = errors(&outcome);
    assert_eq!(errors.len(), 2);
    for (error, name) in errors.iter().zip(["f60", "f50"]) {
        assert_eq!(error.location, f.loc(name));
        assert!(error.message.contains(name), "{}", error.message);
        assert!(f.exists(name));
    }
    assert_eq!(f.trash.names().len(), 118);
    // The two can be undone again, once the trash takes them.
    f.trash.refused.lock().unwrap().clear();
    let (outcome, states) = f.undo(&mut journal, no_question);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(states, [StepState::Done; 2]);
    assert!(journal.is_empty());
    assert_eq!(f.trash.names().len(), 120);
}

#[test]
fn cancelling_an_undo_of_many_created_items_stops_after_the_part() {
    let f = Fixture::new();
    let mut journal = Journal::new();
    many_created(&f, &mut journal, 250);
    let (entered_tx, entered) = std::sync::mpsc::channel();
    let (go_on, go_on_rx) = std::sync::mpsc::channel();
    *f.trash.gate.lock().unwrap() = Some((entered_tx, go_on_rx));
    let (entry, undo, report) = journal.undo_last().unwrap();
    let events = f.manager.subscribe();
    let id = f.manager.submit(undo);
    entered.recv_timeout(Duration::from_secs(60)).unwrap();
    f.manager.cancel(id);
    go_on.send(()).unwrap();
    let mut counted = 0;
    let outcome = loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::State {
                state: JobState::Finished(outcome),
                ..
            } => break outcome,
            JobEvent::Progress { progress, .. } => counted = progress.files_done,
            _ => {}
        }
    };
    assert_eq!(outcome, Outcome::Cancelled);
    assert_eq!(counted, 100);
    assert_eq!(*f.trash.calls.lock().unwrap(), [100]);
    let states = report.states();
    assert!(
        states[..150]
            .iter()
            .all(|state| *state == StepState::Pending)
    );
    assert!(states[150..].iter().all(|state| *state == StepState::Done));
    journal.settle(entry, &report);
    *f.trash.gate.lock().unwrap() = None;
    let (outcome, _) = f.undo(&mut journal, no_question);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(f.trash.names().len(), 250);
    assert!(journal.is_empty());
}

/// A folder is compared once what was created in it later is gone, as when the
/// steps were undone one by one; and what went with its folder is not there.
#[test]
fn a_created_folder_and_what_was_created_in_it_are_not_in_one_part() {
    let step =
        |f: &Fixture, name: &str| created_step(&f.registry, &CancelToken::default(), &f.loc(name));
    let f = Fixture::new();
    let mut journal = Journal::new();
    fs::create_dir(f.path("dir")).unwrap();
    let dir = step(&f, "dir").unwrap();
    f.file("dir/inner.txt", "1");
    f.file("other.txt", "2");
    let steps = vec![
        dir,
        step(&f, "dir/inner.txt").unwrap(),
        step(&f, "other.txt").unwrap(),
    ];
    journal.push(Action::Copy, steps);
    let (outcome, _) = f.undo(&mut journal, no_question);
    assert_eq!(outcome, Outcome::Ok);
    assert_eq!(*f.trash.calls.lock().unwrap(), [2, 1]);
    assert_eq!(f.trash.names(), ["other.txt", "inner.txt", "dir"]);

    let f = Fixture::new();
    f.file("dir/inner.txt", "1");
    let steps = vec![step(&f, "dir/inner.txt").unwrap(), step(&f, "dir").unwrap()];
    journal.push(Action::Copy, steps);
    let (outcome, states) = f.undo(&mut journal, no_question);
    assert_eq!(states, [StepState::Dropped, StepState::Done]);
    assert!(error_text(&outcome).contains("no longer there"));
    assert_eq!(f.trash.names(), ["dir"]);
}

/// Moving very many files to the trash must not search all of them per file.
#[test]
fn trashed_items_pairs_very_many_sources_at_once() {
    let sources: Vec<Location> = (0..100_000)
        .map(|index| Location::local(format!("/nowhere/f{index}")))
        .collect();
    let fresh: Vec<(PathBuf, Location)> = (0..100_000)
        .map(|index| {
            (
                PathBuf::from(format!("/nowhere/f{index}")),
                Location::local(format!("/trash/f{index}")),
            )
        })
        .collect();
    let started = std::time::Instant::now();
    let pairs = trashed_items(&sources, &fresh);
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(pairs.len(), 100_000);
    assert_eq!(pairs[7], (&sources[7], &fresh[7].1));
}

/// A move out of the trash and a restore cannot be reversed. They are filed
/// all the same, so that Undo says so before it goes on to the older entry.
#[test]
fn moving_or_restoring_out_of_the_trash_is_filed_without_steps() {
    let f = Fixture::new();
    for name in ["a.txt", "b.txt", "c.txt"] {
        f.file(name, name);
    }
    fs::create_dir_all(f.path("out")).unwrap();
    let mut journal = Journal::new();
    f.record(
        &mut journal,
        Delete::trash(vec![f.loc("a.txt"), f.loc("b.txt"), f.loc("c.txt")]),
        no_question,
    );
    let entry = journal.last().unwrap().clone();
    let items: Vec<Location> = entry
        .steps
        .iter()
        .map(|step| match step {
            Step::Trashed { item, .. } => item.clone(),
            other => panic!("{other:?}"),
        })
        .collect();

    let moved = Move::new(vec![items[0].clone()], f.loc("out"));
    assert_eq!(f.record(&mut journal, moved, no_question), Outcome::Ok);
    assert_eq!(journal.len(), 2);
    assert_eq!(journal.entries[0].steps, entry.steps[1..]);
    let last = journal.last().unwrap();
    assert_eq!((last.action, last.items()), (Action::TrashExit, 0));
    // There is nothing to run, and the menu still has something to say.
    assert!(journal.undo_last().is_none());
    assert!(journal.denial().is_none());

    // One such entry is enough for several in a row.
    let restore = crate::ops::Restore::new(vec![items[1].clone()]);
    assert_eq!(f.record(&mut journal, restore, no_question), Outcome::Ok);
    assert_eq!(journal.len(), 2);

    journal.forget_last(Action::TrashExit);
    // Only what is still in the trash can be restored by Undo.
    let last = journal.last().unwrap();
    assert_eq!(
        (last.action, &last.steps[..]),
        (Action::Trash, &entry.steps[2..])
    );
    let restore = crate::ops::Restore::new(vec![items[2].clone()]);
    assert_eq!(f.record(&mut journal, restore, no_question), Outcome::Ok);
    assert_eq!(journal.last().unwrap().action, Action::TrashExit);
    // Nothing of the delete is left to undo.
    assert_eq!(journal.len(), 1);
}

/// A folder merged into the one that is there leaves what was kept in the
/// trash: Undo can still restore it.
#[test]
fn a_folder_restored_in_part_stays_in_the_journal() {
    let f = Fixture::new();
    f.file("dir/a.txt", "old");
    f.file("dir/b.txt", "b");
    let mut journal = Journal::new();
    f.record(&mut journal, Delete::trash(vec![f.loc("dir")]), no_question);
    let entry = journal.last().unwrap().clone();
    let Step::Trashed { item, .. } = entry.steps[0].clone() else {
        panic!("a trash step");
    };
    f.file("dir/a.txt", "a longer text");
    let restore = crate::ops::Restore::new(vec![item]);
    let outcome = f.record(&mut journal, restore, |_| Answer::OverwriteSmaller);
    assert!(matches!(outcome, Outcome::Partial { .. }), "{outcome:?}");
    assert_eq!(f.read("dir/a.txt"), "a longer text");
    assert_eq!(f.read("dir/b.txt"), "b");
    assert_eq!(f.trash.names(), ["dir"]);
    assert_eq!(journal.entries[0].steps, entry.steps);
}

#[test]
fn a_restore_that_is_skipped_files_nothing() {
    let f = Fixture::new();
    f.file("a.txt", "old");
    let mut journal = Journal::new();
    f.record(
        &mut journal,
        Delete::trash(vec![f.loc("a.txt")]),
        no_question,
    );
    let Step::Trashed { item, .. } = journal.last().unwrap().steps[0].clone() else {
        panic!("a trash step");
    };
    f.file("a.txt", "new");
    let restore = crate::ops::Restore::new(vec![item]);
    f.record(&mut journal, restore, |_| Answer::Skip);
    assert_eq!(journal.len(), 1);
    assert_eq!(journal.last().unwrap().action, Action::Trash);
}

//! The item count of job progress: it grows as each planned item is finished
//! (copied, skipped or failed), ends at the plan and never passes it.

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use super::copy::Copy;
use super::delete::Delete;
use super::move_op::Move;
use super::tests::RemoteTestVfs;
use super::{AddToArchive, CopyOptions, DeleteOptions, Pack, PackFormat, PackOptions, Unpack};
use crate::jobs::{
    Answer, ConflictPolicy, DeleteMode, JobEvent, JobManager, JobPhase, JobProgress, JobQuestion,
    JobState, Operation, Outcome,
};
use crate::{BasicPlatform, Location, Mask, VfsRegistry};

/// What a job reported: its outcome and every progress event.
struct Run {
    outcome: Outcome,
    reported: Vec<JobProgress>,
}

impl Run {
    fn last(&self) -> &JobProgress {
        self.reported.last().expect("progress")
    }

    /// The count never passes the total, never goes back and the total never
    /// changes (deleting a folder counts something else while it runs).
    fn assert_counts(&self) -> &Self {
        let total = self.reported[0].files_total;
        let mut before = 0;
        for progress in &self.reported {
            if progress.phase == JobPhase::Removing {
                continue;
            }
            assert_eq!(progress.files_total, total, "{:?}", self.counts());
            assert!(progress.files_done <= total, "{:?}", self.counts());
            assert!(progress.files_done >= before, "{:?}", self.counts());
            before = progress.files_done;
        }
        self
    }

    fn counts(&self) -> Vec<(u64, u64)> {
        self.reported
            .iter()
            .map(|progress| (progress.files_done, progress.files_total))
            .collect()
    }

    /// The job ended with every one of the `total` planned items counted.
    fn assert_all(&self, total: u64) {
        self.assert_counts();
        assert_eq!(
            (self.last().files_done, self.last().files_total),
            (total, total),
            "{:?} {:?}",
            self.outcome,
            self.counts()
        );
    }
}

fn run_with(
    registry: Arc<VfsRegistry>,
    operation: impl Operation + 'static,
    mut answer: impl FnMut(&JobQuestion) -> Answer,
) -> Run {
    let manager = JobManager::with_services(1, registry, Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(operation);
    let mut reported = Vec::new();
    loop {
        match events.recv_timeout(Duration::from_secs(60)).unwrap() {
            JobEvent::Progress { progress, .. } => reported.push(progress),
            JobEvent::Question {
                question, reply, ..
            } => reply.send(answer(&question)).unwrap(),
            JobEvent::State {
                id: finished,
                state: JobState::Finished(outcome),
            } if finished == id => return Run { outcome, reported },
            JobEvent::State { .. } => {}
        }
    }
}

fn run(operation: impl Operation + 'static) -> Run {
    run_with(Arc::default(), operation, |question| {
        panic!("unexpected question: {question:?}")
    })
}

fn write(root: &Path, name: &str, data: &[u8]) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
}

/// `tree` with 6 entries inside: 4 files and 2 folders.
fn tree(root: &Path) -> Location {
    write(root, "tree/a", b"a");
    write(root, "tree/sub/b", b"bb");
    write(root, "tree/sub/deeper/c", b"ccc");
    write(root, "tree/d", b"");
    Location::local(root.join("tree"))
}

fn target(root: &Path) -> Location {
    fs::create_dir_all(root.join("out")).unwrap();
    Location::local(root.join("out"))
}

#[test]
fn a_copied_folder_counts_every_entry_inside_as_it_is_finished() {
    let temp = tempfile::tempdir().unwrap();
    for verify in [false, true] {
        let out = temp.path().join(format!("out-{verify}"));
        fs::create_dir_all(&out).unwrap();
        let mut copy = Copy::new(vec![tree(temp.path())], Location::local(&out));
        copy.options.verify = verify;
        let done = run(copy);
        assert_eq!(done.outcome, Outcome::Ok);
        done.assert_all(6);
        // Counted on the way, not only at the end.
        assert!(
            done.reported
                .iter()
                .any(|progress| progress.files_done > 0 && progress.files_done < 6),
            "{:?}",
            done.counts()
        );
    }
}

#[test]
fn skipped_conflicts_are_counted() {
    let temp = tempfile::tempdir().unwrap();
    let out = target(temp.path());
    write(temp.path(), "one", b"new");
    write(temp.path(), "out/one", b"old");
    write(temp.path(), "out/tree/a", b"old");
    let sources = vec![tree(temp.path()), Location::local(temp.path().join("one"))];
    for mask in [None, Some(Mask::parse("*").unwrap())] {
        let mut copy = Copy::new(sources.clone(), out.clone());
        let total = if mask.is_some() { 5 } else { 7 };
        copy.options = CopyOptions {
            conflict_policy: ConflictPolicy::Skip,
            mask,
            ..CopyOptions::default()
        };
        run(copy).assert_all(total);
    }
}

#[cfg(unix)]
#[test]
fn a_failed_file_is_counted() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let source = tree(temp.path());
    write(temp.path(), "one", b"1");
    let locked = temp.path().join("tree/sub/b");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o0)).unwrap();
    let out = target(temp.path());
    for answer in [Answer::Skip, Answer::Retry] {
        let mut asked = 0;
        let mut copy = Copy::new(
            vec![source.clone(), Location::local(temp.path().join("one"))],
            out.clone(),
        );
        copy.options.conflict_policy = ConflictPolicy::Overwrite;
        let done = run_with(Arc::default(), copy, |_| {
            asked += 1;
            // Retried once, then left out.
            if asked == 1 {
                answer.clone()
            } else {
                Answer::Skip
            }
        });
        assert!(matches!(done.outcome, Outcome::Partial { .. }));
        // A retry counts the folder from its start again.
        assert_eq!(done.last().files_done, 7, "{:?}", done.counts());
        assert_eq!(done.last().files_total, 7);
        assert!(done.counts().iter().all(|(count, total)| count <= total));
    }
}

#[cfg(unix)]
#[test]
fn a_cancelled_job_counts_only_what_was_finished() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    write(temp.path(), "first", b"1");
    write(temp.path(), "locked", b"2");
    write(temp.path(), "last", b"3");
    fs::set_permissions(temp.path().join("locked"), fs::Permissions::from_mode(0o0)).unwrap();
    let sources = ["first", "locked", "last"]
        .map(|name| Location::local(temp.path().join(name)))
        .to_vec();
    let done = run_with(
        Arc::default(),
        Copy::new(sources, target(temp.path())),
        |_| Answer::Abort,
    );
    done.assert_counts();
    assert_eq!(done.last().files_total, 3);
    assert!(done.last().files_done <= 1, "{:?}", done.counts());
}

#[test]
fn a_move_within_one_file_system_counts_the_moved_items() {
    let temp = tempfile::tempdir().unwrap();
    write(temp.path(), "one", b"1");
    let sources = vec![tree(temp.path()), Location::local(temp.path().join("one"))];
    let done = run(Move::new(sources, target(temp.path())));
    assert_eq!(done.outcome, Outcome::Ok);
    done.assert_all(2);
    // Nothing is transferred, so the progress goes by the items.
    assert_eq!(done.last().bytes_total, 0);
}

fn remote(root: &Path) -> (Arc<VfsRegistry>, impl Fn(&str) -> Location) {
    let location = |path: &str| Location::Remote {
        uri: format!("test://host/{path}"),
    };
    let registry = Arc::new(VfsRegistry::default());
    let vfs = Arc::new(RemoteTestVfs {
        root: root.to_path_buf(),
        slow_writes: false,
        slow_close: false,
        fail_writes: false,
        corrupt_reads: false,
    });
    registry.register_scheme("test", vfs);
    (registry, location)
}

#[test]
fn a_move_that_copies_counts_like_a_copy() {
    let temp = tempfile::tempdir().unwrap();
    tree(&temp.path().join("from"));
    write(temp.path(), "from/one", b"1");
    fs::create_dir_all(temp.path().join("to")).unwrap();
    let (registry, location) = remote(temp.path());
    let done = run_with(
        registry,
        Move::new(
            vec![location("from/tree"), location("from/one")],
            location("to"),
        ),
        |question| panic!("unexpected question: {question:?}"),
    );
    assert_eq!(done.outcome, Outcome::Ok);
    done.assert_all(7);
    assert_eq!(done.last().bytes_total, 7);
    assert_eq!(done.last().bytes_done, 7);
}

#[test]
fn deleted_items_are_counted() {
    let temp = tempfile::tempdir().unwrap();
    write(temp.path(), "one", b"1");
    write(temp.path(), "two", b"2");
    let sources = vec![
        tree(temp.path()),
        Location::local(temp.path().join("one")),
        Location::local(temp.path().join("two")),
    ];
    let done = run(Delete::with_options(
        sources,
        DeleteOptions {
            recursive: true,
            mode: DeleteMode::Permanent,
        },
    ));
    assert_eq!(done.outcome, Outcome::Ok);
    done.assert_all(3);
}

/// Every small item used to publish at least two reports, more than the window
/// could show: with 100,000 files they waited for it by the hundred thousand.
#[test]
fn deleting_many_files_reports_now_and_then_not_for_each() {
    let temp = tempfile::tempdir().unwrap();
    let sources: Vec<_> = (0..500)
        .map(|index| {
            let name = format!("file{index}");
            write(temp.path(), &name, b"1");
            Location::local(temp.path().join(name))
        })
        .collect();
    let done = run(Delete::with_options(
        sources,
        DeleteOptions {
            recursive: true,
            mode: DeleteMode::Permanent,
        },
    ));
    assert_eq!(done.outcome, Outcome::Ok);
    done.assert_all(500);
    assert!(done.reported.len() < 250, "{} reports", done.reported.len());
}

/// `tree` packed as `format`; the archive and what the job reported.
fn pack(root: &Path, format: PackFormat, name: &str) -> (std::path::PathBuf, Run) {
    let archive = root.join(name);
    let options = PackOptions {
        format,
        ..PackOptions::default()
    };
    let done = run(Pack::new(vec![tree(root)], &archive, options));
    assert_eq!(done.outcome, Outcome::Ok);
    (archive, done)
}

#[test]
fn packing_and_unpacking_count_the_planned_members() {
    let temp = tempfile::tempdir().unwrap();
    for (format, name) in [(PackFormat::Zip, "t.zip"), (PackFormat::TarGz, "t.tar.gz")] {
        let (archive, packed) = pack(temp.path(), format, name);
        // The folder itself and what is inside.
        packed.assert_all(7);

        let out = temp.path().join(format!("unpacked-{name}"));
        let done = run(Unpack::new(&archive, &out));
        assert_eq!(done.outcome, Outcome::Ok);
        done.assert_all(4);
        assert!(done.reported.iter().all(|p| p.bytes_total == 6));

        // Again, onto what is there, leaving all of it.
        let mut unpack = Unpack::new(&archive, &out);
        unpack.conflict_policy = ConflictPolicy::Skip;
        run(unpack).assert_all(4);
    }
}

#[test]
fn adding_to_an_archive_counts_old_and_new_members() {
    let temp = tempfile::tempdir().unwrap();
    write(temp.path(), "extra", b"more");
    let extra = Location::local(temp.path().join("extra"));
    for (format, name) in [(PackFormat::Zip, "t.zip"), (PackFormat::TarGz, "t.tar.gz")] {
        let (archive, _) = pack(temp.path(), format, name);
        // Twice: the second time the addition replaces a member (ZIP).
        for _ in 0..2 {
            let add = AddToArchive::new(&archive, vec![extra.clone()], std::path::PathBuf::new())
                .with_conflict_policy(ConflictPolicy::Overwrite);
            let done = run(add);
            assert_eq!(done.outcome, Outcome::Ok);
            done.assert_all(done.last().files_total);
        }
    }
}

#[test]
fn deleting_from_an_archive_counts_its_members() {
    let temp = tempfile::tempdir().unwrap();
    for (format, name) in [(PackFormat::Zip, "t.zip"), (PackFormat::TarGz, "t.tar.gz")] {
        let (archive, packed) = pack(temp.path(), format, name);
        let members = crate::ops::archive::DeleteFromZip::new(&archive, vec!["nowhere".into()]);
        let nothing = run(members);
        assert_eq!(nothing.outcome, Outcome::Ok);
        let listed = packed.last().files_total;
        let vfs = crate::vfs::ArchiveVfs::default();
        let mut top = Vec::new();
        crate::Vfs::read_dir(
            &vfs,
            &Location::Archive {
                container: Box::new(Location::local(&archive)),
                inner: crate::location::ArchivePath(std::path::PathBuf::new()),
            },
            &crate::CancelToken::default(),
            &mut |part| top.extend(part.into_iter().map(|entry| entry.name.into())),
        )
        .unwrap();
        let done = run(crate::ops::archive::DeleteFromZip::new(&archive, top));
        assert_eq!(done.outcome, Outcome::Ok);
        done.assert_all(listed);
    }
}

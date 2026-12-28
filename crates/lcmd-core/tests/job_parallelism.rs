//! `JobManager::set_parallelism` (the `file_ops.max_parallel_jobs` setting)
//! applies to jobs that are already queued.

use std::sync::mpsc;
use std::time::Duration;

use lcmd_core::Location;
use lcmd_core::VfsError;
use lcmd_core::jobs::{JobCtx, JobKind, JobManager, Operation, Outcome, Plan};

const DEADLINE: Duration = Duration::from_secs(30);

/// Runs until released; touches its own folder only, so jobs never conflict.
struct Wait {
    folder: Location,
    started: mpsc::Sender<()>,
    release: mpsc::Receiver<()>,
}

impl Operation for Wait {
    fn kind(&self) -> JobKind {
        JobKind::Mkdir
    }
    fn locations(&self) -> Option<Vec<Location>> {
        Some(vec![self.folder.clone()])
    }
    fn plan(&mut self, _ctx: &JobCtx) -> Result<Plan, VfsError> {
        Ok(Plan::default())
    }
    fn run(&mut self, _ctx: &mut JobCtx) -> Outcome {
        self.started.send(()).unwrap();
        self.release.recv_timeout(DEADLINE).unwrap();
        Outcome::Ok
    }
}

#[test]
fn raising_and_lowering_the_limit_applies_to_queued_jobs() {
    let manager = JobManager::new(1);
    let (started_tx, started) = mpsc::channel();
    let mut releases = Vec::new();
    let mut submit = |name: &str| {
        let (release_tx, release) = mpsc::channel();
        releases.push(release_tx);
        manager.submit(Wait {
            folder: Location::local(format!("/lcmd-parallelism-{name}")),
            started: started_tx.clone(),
            release,
        });
    };
    submit("one");
    submit("two");
    started.recv_timeout(DEADLINE).unwrap();
    assert!(
        started.recv_timeout(Duration::from_millis(300)).is_err(),
        "the second job waits while the limit is 1"
    );

    manager.set_parallelism(2);
    assert_eq!(manager.parallelism(), 2);
    started
        .recv_timeout(DEADLINE)
        .expect("the queued job starts once the limit is raised");

    // Lowering below the running count lets running jobs finish and holds new ones.
    manager.set_parallelism(1);
    submit("three");
    assert!(started.recv_timeout(Duration::from_millis(300)).is_err());
    releases[0].send(()).unwrap();
    assert!(
        started.recv_timeout(Duration::from_millis(300)).is_err(),
        "one running job is still above the new limit of 1"
    );
    releases[1].send(()).unwrap();
    started
        .recv_timeout(DEADLINE)
        .expect("the third job starts when the running ones are done");
    releases[2].send(()).unwrap();
}

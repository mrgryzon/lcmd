//! Location reservations are shared by every `JobManager` in the process. The
//! unit tests give each manager its own table, so this is checked here, against
//! the library as the application links it.

use std::sync::mpsc;
use std::time::Duration;

use lcmd_core::Location;
use lcmd_core::VfsError;
use lcmd_core::jobs::{JobCtx, JobEvent, JobKind, JobManager, JobState, Operation, Outcome, Plan};

const DEADLINE: Duration = Duration::from_secs(60);

/// Reserves the whole engine and stays running until released.
struct Hold {
    started: mpsc::Sender<()>,
    release: mpsc::Receiver<()>,
}

impl Operation for Hold {
    fn kind(&self) -> JobKind {
        JobKind::Copy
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

struct Touch(Location);

impl Operation for Touch {
    fn kind(&self) -> JobKind {
        JobKind::Mkdir
    }
    fn locations(&self) -> Option<Vec<Location>> {
        Some(vec![self.0.clone()])
    }
    fn plan(&mut self, _ctx: &JobCtx) -> Result<Plan, VfsError> {
        Ok(Plan::default())
    }
    fn run(&mut self, _ctx: &mut JobCtx) -> Outcome {
        Outcome::Ok
    }
}

#[test]
fn a_reservation_in_one_manager_holds_back_jobs_in_another() {
    let first = JobManager::new(1);
    let second = JobManager::new(1);
    let events = second.subscribe();
    let (started_tx, started) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    first.submit(Hold {
        started: started_tx,
        release: release_rx,
    });
    started.recv_timeout(DEADLINE).unwrap();
    let id = second.submit(Touch(Location::local(std::env::temp_dir())));

    // It says that it waits, and nothing may start while the first manager's job
    // runs.
    for expected in [JobState::Preparing, JobState::Queued] {
        match events.recv_timeout(DEADLINE).unwrap() {
            JobEvent::State { state, .. } => assert_eq!(state, expected),
            _ => panic!("expected the state {expected:?}"),
        }
    }
    assert!(events.recv_timeout(Duration::from_millis(300)).is_err());

    release.send(()).unwrap();
    loop {
        if let JobEvent::State {
            id: event_id,
            state: JobState::Finished(outcome),
        } = events.recv_timeout(DEADLINE).unwrap()
            && event_id == id
        {
            assert_eq!(outcome, Outcome::Ok);
            break;
        }
    }
}

/// Reserves no location, as a command of a plugin.
struct Nothing;

impl Operation for Nothing {
    fn kind(&self) -> JobKind {
        JobKind::PluginCommand
    }
    fn locations(&self) -> Option<Vec<Location>> {
        Some(Vec::new())
    }
    fn plan(&mut self, _ctx: &JobCtx) -> Result<Plan, VfsError> {
        Ok(Plan::default())
    }
    fn run(&mut self, _ctx: &mut JobCtx) -> Outcome {
        Outcome::Ok
    }
}

#[test]
fn a_job_that_reserves_nothing_does_not_wait() {
    let first = JobManager::new(1);
    let second = JobManager::new(1);
    let events = second.subscribe();
    let (started_tx, started) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    // `Hold` reserves everything.
    first.submit(Hold {
        started: started_tx,
        release: release_rx,
    });
    started.recv_timeout(DEADLINE).unwrap();
    let job = second.submit(Nothing);
    loop {
        if let JobEvent::State {
            id,
            state: JobState::Finished(outcome),
        } = events.recv_timeout(DEADLINE).unwrap()
            && id == job
        {
            assert_eq!(outcome, Outcome::Ok);
            break;
        }
    }
    release.send(()).unwrap();
}

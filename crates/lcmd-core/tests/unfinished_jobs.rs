//! A cancelled job says what a backend stopped waiting for, instead of only
//! "cancelled".

use std::time::{Duration, Instant};

use lcmd_core::jobs::{JobCtx, JobKind, Operation, Plan};
use lcmd_core::{JobEvent, JobManager, JobState, Location, Outcome, VfsError, job_scope};

/// Cancels itself and, as a backend with a silent server would, leaves a
/// removal and a rename unfinished.
struct Stalls {
    removed_after_all: bool,
}

fn remote(name: &str) -> Location {
    Location::Remote {
        uri: format!("sftp://host/{name}"),
    }
}

impl Operation for Stalls {
    fn kind(&self) -> JobKind {
        JobKind::Copy
    }

    fn plan(&mut self, _ctx: &JobCtx) -> Result<Plan, VfsError> {
        Ok(Plan::default())
    }

    fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
        ctx.cancel.cancel();
        let job = job_scope::current().expect("on the job's thread");
        assert!(job.cancel().is_cancelled());
        job.leave_unfinished(&remote("part"), None);
        if self.removed_after_all {
            job.removed(&remote("part"));
        } else {
            job.leave_unfinished(&remote("old"), Some(&remote("new")));
        }
        Outcome::Cancelled
    }
}

fn outcome(operation: Stalls) -> Outcome {
    let manager = JobManager::new(1);
    let events = manager.subscribe();
    manager.submit(operation);
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        let left = end.saturating_duration_since(Instant::now());
        if let JobEvent::State {
            state: JobState::Finished(outcome),
            ..
        } = events.recv_timeout(left).expect("the job ends")
        {
            return outcome;
        }
    }
}

#[test]
fn a_cancelled_job_names_what_may_be_left_behind() {
    let Outcome::Partial { errors, .. } = outcome(Stalls {
        removed_after_all: false,
    }) else {
        panic!("only \"cancelled\"");
    };
    let places: Vec<_> = errors.iter().map(|error| error.location.clone()).collect();
    assert_eq!(places, [remote("part"), remote("old")]);
    assert!(errors[1].message.contains("sftp://host/new"));
}

#[test]
fn a_cancelled_job_that_cleaned_up_is_cancelled() {
    let done = outcome(Stalls {
        removed_after_all: true,
    });
    assert_eq!(done, Outcome::Cancelled);
}

//! What a job tells the backends it calls from its own thread. The blocking
//! calls of [`crate::Vfs`] (stat, rename, remove, …) take no cancel token; a
//! backend that can leave such a call behind (`GioVfs`, for a server that
//! stopped answering) finds the job's token here, and notes what it left
//! unfinished, which the job reports when it ends.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::{CancelToken, Location};

thread_local! {
    static CURRENT: RefCell<Option<Arc<JobScope>>> = const { RefCell::new(None) };
}

/// How long a server has to answer a call after its job was cancelled, before
/// the call is left behind: enough to remove a partial file or to put a file
/// back on a server that works.
pub const GRACE: Duration = Duration::from_secs(2);

/// How long one call of a job's thread is still waited for. Outside a job
/// for as long as it takes.
pub struct Patience {
    job: Option<Arc<JobScope>>,
    server: String,
    deadline: Option<Instant>,
}

impl Patience {
    /// For a call to `server` (any text that tells the servers apart).
    pub fn new(server: String) -> Self {
        Self {
            job: current(),
            server,
            deadline: None,
        }
    }

    /// Whether to stop waiting now: the job is cancelled and the server has
    /// not answered for [`GRACE`], or had already not answered before.
    /// To be asked every few moments.
    pub fn over(&mut self) -> bool {
        let Some(job) = &self.job else {
            return false;
        };
        if !job.cancel().is_cancelled() {
            return false;
        }
        let now = Instant::now();
        let patience = if job.is_stalled(&self.server) {
            Duration::ZERO
        } else {
            GRACE
        };
        if *self.deadline.get_or_insert(now + patience) > now {
            return false;
        }
        job.set_stalled(&self.server);
        true
    }
}

/// A change a backend stopped waiting for: it may or may not happen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unfinished {
    /// What was being written, removed, created or renamed.
    pub location: Location,
    /// The new name, for a rename.
    pub to: Option<Location>,
}

#[derive(Default)]
pub struct JobScope {
    cancel: CancelToken,
    stalled: Mutex<BTreeSet<String>>,
    unfinished: Mutex<Vec<Unfinished>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl JobScope {
    pub fn cancel(&self) -> &CancelToken {
        &self.cancel
    }

    /// Whether a call to `server` was left unanswered: there is no point in
    /// waiting for another one.
    pub fn is_stalled(&self, server: &str) -> bool {
        lock(&self.stalled).contains(server)
    }

    pub fn set_stalled(&self, server: &str) {
        lock(&self.stalled).insert(server.to_owned());
    }

    pub fn leave_unfinished(&self, location: &Location, to: Option<&Location>) {
        let change = Unfinished {
            location: location.clone(),
            to: to.cloned(),
        };
        let mut unfinished = lock(&self.unfinished);
        if !unfinished.contains(&change) {
            unfinished.push(change);
        }
    }

    /// `location` was removed after all: nothing of it is left behind.
    pub fn removed(&self, location: &Location) {
        lock(&self.unfinished).retain(|change| change.to.is_some() || change.location != *location);
    }

    pub fn take_unfinished(&self) -> Vec<Unfinished> {
        std::mem::take(&mut lock(&self.unfinished))
    }
}

/// Makes the calling thread the thread of a job until the guard is dropped.
#[must_use]
pub fn enter(cancel: CancelToken) -> Guard {
    let scope = Arc::new(JobScope {
        cancel,
        ..JobScope::default()
    });
    Guard {
        previous: CURRENT.replace(Some(Arc::clone(&scope))),
        scope,
    }
}

/// The job of the calling thread, if it is one.
pub fn current() -> Option<Arc<JobScope>> {
    CURRENT.with_borrow(Clone::clone)
}

pub struct Guard {
    scope: Arc<JobScope>,
    previous: Option<Arc<JobScope>>,
}

impl Guard {
    pub fn scope(&self) -> &JobScope {
        &self.scope
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        CURRENT.set(self.previous.take());
    }
}

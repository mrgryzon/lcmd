//! GIO calls that a job can leave behind. A call on a server that stopped
//! answering does not return, whatever its cancellable is told; in a job
//! (see [`lcmd_core::job_scope`]) it runs on a thread of its own, and a
//! cancelled job stops waiting for it.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use lcmd_core::{CancelToken, Location, VfsError, job_scope};

/// How often a wait for another thread looks at the cancel token.
const POLL: Duration = Duration::from_millis(50);

/// How long a server has to answer after its job was cancelled, before the
/// call is left behind: enough to remove a partial file on a server that
/// works.
pub(crate) const GRACE: Duration = Duration::from_secs(2);

/// What a call does, which decides what happens once nobody waits for it.
pub(crate) enum Call<'a> {
    /// Only reads: stopped, and not even made on a server that did not answer.
    Query,
    /// Changes something (and renames it to `to`): made even on a server
    /// that did not answer, without waiting for it.
    Change { to: Option<&'a Location> },
}

/// The server of `location`, as the job remembers which one does not answer.
pub(crate) fn server(location: &Location) -> String {
    let Location::Remote { uri } = location else {
        return String::new();
    };
    let start = uri.find("://").map_or(0, |at| at + 3);
    let end = uri[start..].find('/').map_or(uri.len(), |at| start + at);
    uri[..end].to_owned()
}

/// The answer of another thread, or `None` once `cancel` has been cancelled
/// for `patience`. `Err`: the thread is gone without an answer.
pub(crate) fn wait<T>(
    answer: &Receiver<T>,
    cancel: Option<&CancelToken>,
    patience: Duration,
) -> Result<Option<T>, mpsc::RecvError> {
    let Some(cancel) = cancel else {
        return answer.recv().map(Some);
    };
    let mut deadline = None;
    loop {
        match answer.recv_timeout(POLL) {
            Ok(value) => return Ok(Some(value)),
            Err(RecvTimeoutError::Disconnected) => return Err(mpsc::RecvError),
            Err(RecvTimeoutError::Timeout) => {
                if cancel.is_cancelled()
                    && *deadline.get_or_insert_with(|| Instant::now() + patience) <= Instant::now()
                {
                    return Ok(None);
                }
            }
        }
    }
}

/// Runs `run` for `location`. Outside a job it runs here; in a job, a
/// cancelled job gets [`VfsError::Cancelled`] when no answer comes.
pub(crate) fn call<T: Send + 'static>(
    location: &Location,
    kind: &Call<'_>,
    run: impl FnOnce(&gio::Cancellable) -> Result<T, VfsError> + Send + 'static,
) -> Result<T, VfsError> {
    use gio::prelude::CancellableExt as _;

    let cancellable = gio::Cancellable::new();
    let Some(job) = job_scope::current() else {
        return run(&cancellable);
    };
    let server = server(location);
    let stalled = job.is_stalled(&server);
    if stalled && matches!(kind, Call::Query) {
        return Err(VfsError::Cancelled);
    }
    let (reply, answer) = mpsc::sync_channel(1);
    let worker_cancellable = cancellable.clone();
    thread::Builder::new()
        .name("lcmd-gio-call".to_owned())
        .spawn(move || {
            let _ = reply.send(run(&worker_cancellable));
        })
        .map_err(|error| VfsError::from_io(&location, error))?;
    let patience = if stalled { Duration::ZERO } else { GRACE };
    match wait(&answer, Some(job.cancel()), patience) {
        Ok(Some(result)) => result,
        Ok(None) => {
            job.set_stalled(&server);
            match kind {
                Call::Query => cancellable.cancel(),
                Call::Change { to } => job.leave_unfinished(location, *to),
            }
            Err(VfsError::Cancelled)
        }
        Err(error) => Err(VfsError::Io {
            location: location.to_string(),
            source: std::io::Error::other(error.to_string()),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remote(uri: &str) -> Location {
        Location::Remote {
            uri: uri.to_owned(),
        }
    }

    /// A call that gets no answer until the returned sender is dropped.
    fn silent(
        location: &Location,
        kind: &Call<'_>,
    ) -> (mpsc::Sender<()>, Result<(), VfsError>, Duration) {
        let (release, held) = mpsc::channel::<()>();
        let start = Instant::now();
        let result = call(location, kind, move |_| {
            let _ = held.recv();
            Ok(())
        });
        (release, result, start.elapsed())
    }

    #[test]
    fn a_cancelled_job_leaves_a_call_without_answer_and_notes_the_change() {
        let cancel = CancelToken::default();
        let job = job_scope::enter(cancel.clone());
        let file = remote("sftp://host/dir/a");
        let other = remote("sftp://host/dir/b");
        cancel.cancel();

        // The first call waits for the server a while …
        let (_first, result, waited) = silent(&file, &Call::Change { to: Some(&other) });
        assert!(matches!(result, Err(VfsError::Cancelled)), "{result:?}");
        assert!(waited >= GRACE, "{waited:?}");
        // … the next change is sent but not waited for, and a query not made.
        let (_second, result, waited) = silent(&other, &Call::Change { to: None });
        assert!(matches!(result, Err(VfsError::Cancelled)));
        assert!(waited < GRACE, "{waited:?}");
        let asked: Result<(), _> = call(&file, &Call::Query, |_| panic!("the query was made"));
        assert!(matches!(asked, Err(VfsError::Cancelled)));
        // Another server is not held to it.
        call(&remote("sftp://other/a"), &Call::Query, |_| Ok(())).unwrap();

        let unfinished = job.scope().take_unfinished();
        assert_eq!(unfinished.len(), 2, "{unfinished:?}");
        assert_eq!(unfinished[0].to.as_ref(), Some(&other));
    }

    #[test]
    fn an_answer_that_comes_after_cancel_is_used() {
        let cancel = CancelToken::default();
        let job = job_scope::enter(cancel.clone());
        cancel.cancel();
        let answer = call(&remote("sftp://host/a"), &Call::Query, |_| {
            thread::sleep(Duration::from_millis(200));
            Ok(7)
        });
        assert_eq!(answer.unwrap(), 7);
        assert_eq!(job.scope().take_unfinished(), Vec::new());
    }

    #[test]
    fn the_server_is_scheme_and_authority() {
        assert_eq!(server(&remote("sftp://u@host:22/a/b")), "sftp://u@host:22");
        assert_eq!(server(&remote("smb://host")), "smb://host");
        assert_eq!(server(&Location::local("/a")), "");
    }
}

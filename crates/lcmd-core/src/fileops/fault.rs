//! Fault points of the local file operations, for tests: a test arms a rule for
//! the paths below its own folder, and the n-th time an operation reaches such a
//! point it fails with an error, runs a callback (another program at work) or
//! the process is killed. Outside the Linux tests a point is nothing.

use std::io;
use std::path::Path;

/// Where a job can be hit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Point {
    /// Before a new file is created.
    Create,
    /// Before a chunk of the source is read.
    Read,
    /// Before a chunk is written.
    Write,
    /// The file is complete and about to be closed.
    Close,
    Chmod,
    Utimes,
    Rename,
    /// Before a rename that must not replace anything: the file system may not
    /// know such a rename.
    NoReplace,
    /// Before the destination is made durable.
    Sync,
    /// Before a file that replaces another is flushed.
    Flush,
    /// After a rename over a file that is held, before the new entry is
    /// flushed and the old file let go.
    Named,
    /// Before a file system is synced at the end of a job.
    Settle,
    /// Before a source is removed.
    Unlink,
    /// Before the links in a path are resolved, to compare it with others. Cannot
    /// fail.
    Resolve,
}

#[cfg(not(all(test, target_os = "linux")))]
#[inline]
#[allow(clippy::unnecessary_wraps)]
pub(crate) fn hit(_point: Point, _path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
pub(crate) use armed::hit;
#[cfg(all(test, target_os = "linux"))]
pub(crate) use armed::{Action, Armed, arm, hits};

#[cfg(all(test, target_os = "linux"))]
mod armed {
    use super::{Path, Point, io};
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    #[derive(Clone)]
    pub(crate) enum Action {
        /// Fail with this error number.
        Fail(i32),
        /// Do something else at this moment, then go on.
        Call(Arc<dyn Fn(&Path) + Send + Sync>),
        /// SIGKILL the process.
        Kill,
    }

    struct Rule {
        id: u64,
        root: PathBuf,
        point: Point,
        nth: usize,
        action: Action,
        seen: usize,
    }

    static RULES: Mutex<(u64, Vec<Rule>)> = Mutex::new((0, Vec::new()));

    fn rules() -> std::sync::MutexGuard<'static, (u64, Vec<Rule>)> {
        RULES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A rule; disarmed when dropped.
    pub(crate) struct Armed(u64);

    impl Drop for Armed {
        fn drop(&mut self) {
            rules().1.retain(|rule| rule.id != self.0);
        }
    }

    /// Arms `action` at the `nth` (from 1) hit of `point` for a path below
    /// `root`.
    pub(crate) fn arm(root: &Path, point: Point, nth: usize, action: Action) -> Armed {
        let mut rules = rules();
        rules.0 += 1;
        let id = rules.0;
        rules.1.push(Rule {
            id,
            root: root.to_path_buf(),
            point,
            nth,
            action,
            seen: 0,
        });
        Armed(id)
    }

    /// How often the rule was reached (`nth` or more: it fired).
    pub(crate) fn hits(armed: &Armed) -> usize {
        rules()
            .1
            .iter()
            .find(|rule| rule.id == armed.0)
            .map_or(0, |rule| rule.seen)
    }

    pub(crate) fn hit(point: Point, path: &Path) -> io::Result<()> {
        let mut actions = Vec::new();
        for rule in &mut rules().1 {
            if rule.point == point && path.starts_with(&rule.root) {
                rule.seen += 1;
                if rule.seen == rule.nth {
                    actions.push(rule.action.clone());
                }
            }
        }
        // What happens meanwhile first, then what goes wrong.
        actions.sort_by_key(|action| !matches!(action, Action::Call(_)));
        for action in actions {
            match action {
                Action::Fail(errno) => return Err(io::Error::from_raw_os_error(errno)),
                Action::Call(call) => call(path),
                Action::Kill => {
                    #[cfg(unix)]
                    {
                        let _ = nix::sys::signal::kill(
                            nix::unistd::Pid::this(),
                            nix::sys::signal::Signal::SIGKILL,
                        );
                    }
                    std::process::abort()
                }
            }
        }
        Ok(())
    }
}

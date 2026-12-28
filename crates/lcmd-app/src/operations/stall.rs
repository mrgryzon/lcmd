//! A transfer that stopped moving: after a while its progress window says that
//! it waits, instead of a speed and a remaining time that no longer hold.

use std::time::{Duration, Instant};

use lcmd_core::{JobId, JobPhase, JobProgress, JobState, Location};

use super::{Job, Operations, moves_no_data, preparing};
use crate::i18n::{Fill, gettext};
use crate::window::slow_loads::host;

/// How long a transfer goes without progress before it says so.
const STALL_AFTER: Duration = Duration::from_secs(5);

/// Takes `progress` as the job's, noting when it last got anywhere.
pub(super) fn take_progress(job: &mut Job, progress: JobProgress) {
    let got_anywhere = |progress: &JobProgress| {
        (
            progress.phase,
            progress.bytes_done,
            progress.files_done,
            progress.current_bytes_done,
        )
    };
    if got_anywhere(&job.progress) != got_anywhere(&progress)
        || job.progress.current != progress.current
    {
        job.advanced = Instant::now();
    }
    job.progress = progress;
}

impl Operations {
    /// Waiting for the user's answer is not the server's silence.
    pub(super) fn hold_stall_clock(&self, id: JobId) {
        if self.question_open(id)
            && let Some(job) = self.jobs.borrow_mut().get_mut(&id)
        {
            job.advanced = Instant::now();
        }
    }
}

/// The details line of a transfer or removal that has been standing still,
/// also of a job that has not got to its first item on a server (making a
/// folder, looking the sources up).
pub(super) fn waiting_line(job: &Job, elapsed: &str) -> Option<String> {
    let progress = &job.progress;
    let started = matches!(
        job.state,
        JobState::Preparing | JobState::Scanning | JobState::Running
    );
    if !started
        || !matches!(progress.phase, JobPhase::Transferring | JobPhase::Removing)
        || job.advanced.elapsed() < STALL_AFTER
    {
        return None;
    }
    let source = progress.current.as_ref().or(progress.phase_target.as_ref());
    let mut name = server(source, job.destination.as_ref());
    if progress.phase == JobPhase::Transferring && preparing(progress) && progress.files_done == 0 {
        // Nothing is being read yet: the job asks the folders it works on.
        let folder = Some(&job.directory);
        name = server(folder, job.destination.as_ref());
        if folder.and_then(host).is_none() && job.destination.as_ref().and_then(host).is_none() {
            return None;
        }
    } else if job.state != JobState::Running {
        return None;
    } else if progress.phase == JobPhase::Removing || moves_no_data(progress) {
        // A removal and a job that counts items only move no bytes; on a disk
        // of this computer a long step of theirs is work, not waiting.
        name?;
    } else if progress.bytes_total == 0 && progress.current_bytes_total == 0 {
        return None;
    }
    Some(match name {
        // Translators: the line of a job that stopped moving; {elapsed} is a time such as "1:05", {name} a server name.
        Some(name) => gettext("Elapsed {elapsed} · Still waiting for {name}…")
            .fill(&[("elapsed", &elapsed), ("name", &name)]),
        // Translators: the line of a job that stopped moving; {elapsed} is a time such as "1:05".
        None => gettext("Elapsed {elapsed} · Still waiting…").fill(&[("elapsed", &elapsed)]),
    })
}

/// The server a transfer from `source` to `destination` waits for, when only
/// one can be meant.
fn server<'a>(source: Option<&'a Location>, destination: Option<&'a Location>) -> Option<&'a str> {
    match (source.and_then(host), destination.and_then(host)) {
        (Some(source), Some(destination)) => (source == destination).then_some(source),
        (source, destination) => source.or(destination),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_server_is_named_only_when_it_is_clear() {
        let remote = |uri: &str| Location::Remote {
            uri: uri.to_owned(),
        };
        let (nas, web) = (remote("sftp://u@nas/a"), remote("ftp://web/b"));
        let local = Location::local("/tmp/a");
        assert_eq!(server(Some(&nas), Some(&local)), Some("nas"));
        assert_eq!(server(Some(&local), Some(&web)), Some("web"));
        assert_eq!(server(Some(&nas), Some(&nas)), Some("nas"));
        assert_eq!(server(Some(&nas), Some(&web)), None);
        assert_eq!(server(Some(&local), None), None);
    }
}

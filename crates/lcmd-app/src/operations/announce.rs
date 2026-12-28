//! What a screen reader is told while a job runs, and how often.
//!
//! This file is plain logic with no widgets: [`Announcer`] decides from a
//! [`Snapshot`] of the job and a clock value (injected, so tests need no real
//! time) whether something is worth saying, and [`Cue::text`] words it. The
//! window code (`jobs.rs`) only feeds snapshots in and speaks the result with
//! `a11y::announce`.
//!
//! Rules, so a long job is followed without a flood:
//! - the first look at a job says that it started (or, when the user opens the
//!   progress window later, where it is);
//! - the percentage is said every [`PERCENT_STEP`] percent, and never sooner
//!   than [`MIN_INTERVAL`] after the previous percentage or phase message (a
//!   step reached too early is said later, once, with the current value;
//!   skipped steps are not repeated);
//! - each phase (looking for files, finishing the write, verifying) is said
//!   once per job, when it first appears;
//! - pausing and resuming, and the wait for the user's answer, are said at
//!   once (they follow the user's own action or need an answer);
//! - the end of the job (done, failed, cancelled) is worded by the caller from
//!   the same text as the summary toast.

use std::time::{Duration, Instant};

use lcmd_core::JobPhase;

use crate::i18n::{Fill, gettext, ngettext};

/// The percentage is said at multiples of this many percent.
pub(super) const PERCENT_STEP: u8 = 10;

/// The default least time between two percentage or phase messages of one job.
pub(super) const MIN_INTERVAL: Duration = Duration::from_secs(4);

/// What the job looks like now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Snapshot {
    pub(super) phase: JobPhase,
    /// Whole percent done, `None` while no total is known.
    pub(super) percent: Option<u8>,
    pub(super) paused: bool,
    pub(super) files_done: u64,
    pub(super) files_total: u64,
}

/// One thing to say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Cue {
    Started,
    Percent {
        percent: u8,
        files_done: u64,
        files_total: u64,
    },
    Phase(JobPhase),
    Paused,
    Resumed,
    WaitingForAnswer,
}

impl Cue {
    /// The sentence for `title`, the name of the job such as "Copy".
    pub(super) fn text(&self, title: &str) -> String {
        let title = &title;
        match self {
            // Translators: said by a screen reader when a job starts; {title} is its name such as "Copy".
            Cue::Started => gettext("Started: {title}").fill(&[("title", title)]),
            Cue::Percent {
                percent,
                files_done,
                files_total,
            } => {
                // Translators: said by a screen reader while a job runs; {title} is its name such as "Copy", {progress} how far it is such as "40% done, 4 of 10 items".
                gettext("{title}: {progress}").fill(&[
                    ("title", title),
                    ("progress", &value_text(*percent, *files_done, *files_total)),
                ])
            }
            Cue::Phase(phase) => match phase {
                // Translators: said by a screen reader when a job changes what it does; {title} is its name such as "Copy".
                JobPhase::Transferring => {
                    gettext("{title}: copying data").fill(&[("title", title)])
                }
                // Translators: said by a screen reader when a job changes what it does; {title} is its name such as "Copy".
                JobPhase::Finishing => {
                    gettext("{title}: waiting for the destination to commit the data")
                        .fill(&[("title", title)])
                }
                // Translators: said by a screen reader when a job changes what it does; {title} is its name such as "Copy".
                JobPhase::Verifying => {
                    gettext("{title}: comparing source and destination").fill(&[("title", title)])
                }
                // Translators: said by a screen reader when a job changes what it does; {title} is its name such as "Copy".
                JobPhase::Listing => {
                    gettext("{title}: looking for files").fill(&[("title", title)])
                }
                // Translators: said by a screen reader when a job changes what it does; {title} is its name such as "Delete".
                JobPhase::Removing => gettext("{title}: deleting").fill(&[("title", title)]),
                // Translators: said by a screen reader while a command of a plugin runs; {title} is its name.
                JobPhase::Command => gettext("{title}: working").fill(&[("title", title)]),
            },
            // Translators: said by a screen reader; {title} is the name of a job such as "Copy".
            Cue::Paused => gettext("{title} paused").fill(&[("title", title)]),
            // Translators: said by a screen reader; {title} is the name of a job such as "Copy".
            Cue::Resumed => gettext("{title} resumed").fill(&[("title", title)]),
            // Translators: said by a screen reader; {title} is the name of a job such as "Copy".
            Cue::WaitingForAnswer => {
                gettext("{title} is waiting for your answer").fill(&[("title", title)])
            }
        }
    }
}

/// How far a job is, as the value a screen reader reads for the progress bar
/// and the second half of a percentage message.
pub(super) fn value_text(percent: u8, files_done: u64, files_total: u64) -> String {
    if files_total == 0 {
        // Translators: how far a job is, read by a screen reader; {percent} is a number from 0 to 100.
        gettext("{percent}% done").fill(&[("percent", &percent)])
    } else {
        // Translators: how far a job is, read by a screen reader; {percent} is a number from 0 to 100, {done} the number of items finished, then the total of items.
        ngettext(
            "{percent}% done, {done} of 1 item",
            "{percent}% done, {done} of {n} items",
            files_total,
        )
        .fill(&[("percent", &percent), ("done", &files_done)])
    }
}

/// Whole percent of `done` in `total`, rounded down; `None` without a total.
pub(super) fn percent_of(done: u64, total: u64) -> Option<u8> {
    if total == 0 {
        return None;
    }
    let percent = u128::from(done).min(u128::from(total)) * 100 / u128::from(total);
    Some(u8::try_from(percent).unwrap_or(100))
}

/// The memory of what was said about one job.
#[derive(Debug)]
pub(super) struct Announcer {
    /// The least time between two percentage or phase messages.
    interval: Duration,
    started: bool,
    /// The step (percent rounded down to a multiple of [`PERCENT_STEP`]) said last.
    step: u8,
    /// When a percentage or phase was said last.
    spoken_at: Option<Instant>,
    /// Phases already said (bit per [`phase_bit`]); the first is implied.
    phases: u8,
    paused: bool,
}

fn phase_bit(phase: JobPhase) -> u8 {
    match phase {
        JobPhase::Transferring => 1,
        JobPhase::Finishing => 2,
        JobPhase::Verifying => 4,
        JobPhase::Listing => 8,
        JobPhase::Removing => 16,
        JobPhase::Command => 32,
    }
}

impl Default for Announcer {
    fn default() -> Self {
        Self::new(MIN_INTERVAL)
    }
}

impl Announcer {
    pub(super) fn new(interval: Duration) -> Self {
        Self {
            interval,
            started: false,
            step: 0,
            spoken_at: None,
            phases: 0,
            paused: false,
        }
    }

    /// The next thing worth saying about the job at time `now`, if any. Call
    /// it again for the next cue until it returns `None`; it normally gives
    /// one cue per call.
    pub(super) fn next(&mut self, now: Instant, job: &Snapshot) -> Option<Cue> {
        if !self.started {
            self.started = true;
            self.phases = phase_bit(job.phase);
            self.paused = job.paused;
            self.spoken_at = Some(now);
            return Some(match job.percent {
                Some(percent) if percent >= PERCENT_STEP => {
                    self.step = percent / PERCENT_STEP * PERCENT_STEP;
                    Cue::Percent {
                        percent,
                        files_done: job.files_done,
                        files_total: job.files_total,
                    }
                }
                _ => Cue::Started,
            });
        }
        if job.paused != self.paused {
            self.paused = job.paused;
            return Some(if job.paused {
                Cue::Paused
            } else {
                Cue::Resumed
            });
        }
        let due = self
            .spoken_at
            .is_none_or(|at| now.saturating_duration_since(at) >= self.interval);
        if !due || job.paused {
            return None;
        }
        if self.phases & phase_bit(job.phase) == 0 {
            self.phases |= phase_bit(job.phase);
            self.spoken_at = Some(now);
            return Some(Cue::Phase(job.phase));
        }
        // A step at 100 is the end of the job, said by the summary instead.
        let percent = job
            .percent
            .filter(|_| job.phase == JobPhase::Transferring)?;
        let step = percent / PERCENT_STEP * PERCENT_STEP;
        if step > self.step && percent < 100 {
            self.step = step;
            self.spoken_at = Some(now);
            return Some(Cue::Percent {
                percent,
                files_done: job.files_done,
                files_total: job.files_total,
            });
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(percent: Option<u8>) -> Snapshot {
        Snapshot {
            phase: JobPhase::Transferring,
            percent,
            paused: false,
            files_done: 3,
            files_total: 10,
        }
    }

    fn secs(base: Instant, n: u64) -> Instant {
        base + Duration::from_secs(n)
    }

    #[test]
    fn the_first_look_says_started_or_where_the_job_is() {
        let t0 = Instant::now();
        assert_eq!(
            Announcer::default().next(t0, &snap(Some(0))),
            Some(Cue::Started)
        );
        assert_eq!(
            Announcer::default().next(t0, &snap(None)),
            Some(Cue::Started)
        );
        assert!(matches!(
            Announcer::default().next(t0, &snap(Some(47))),
            Some(Cue::Percent { percent: 47, .. })
        ));
    }

    #[test]
    fn percentages_are_said_at_steps_and_not_too_often() {
        let t0 = Instant::now();
        let mut a = Announcer::default();
        a.next(t0, &snap(Some(0)));
        // Step 10 reached after one second: too early.
        assert_eq!(a.next(secs(t0, 1), &snap(Some(12))), None);
        // Said once the interval has passed, with the current value.
        assert!(matches!(
            a.next(secs(t0, 4), &snap(Some(15))),
            Some(Cue::Percent { percent: 15, .. })
        ));
        // Same step again: silent however late.
        assert_eq!(a.next(secs(t0, 30), &snap(Some(19))), None);
        // A jump over steps is one message.
        assert!(matches!(
            a.next(secs(t0, 40), &snap(Some(63))),
            Some(Cue::Percent { percent: 63, .. })
        ));
        assert_eq!(a.next(secs(t0, 90), &snap(Some(64))), None);
    }

    #[test]
    fn the_end_of_the_range_is_left_to_the_summary() {
        let t0 = Instant::now();
        let mut a = Announcer::default();
        a.next(t0, &snap(Some(0)));
        assert!(a.next(secs(t0, 5), &snap(Some(99))).is_some());
        assert_eq!(a.next(secs(t0, 20), &snap(Some(100))), None);
    }

    #[test]
    fn a_long_job_makes_a_bounded_number_of_messages() {
        let t0 = Instant::now();
        let mut a = Announcer::default();
        let mut said = 0;
        // 1 000 progress events, every 100 ms, from 0 to 99 percent.
        for i in 0..1000u64 {
            let now = t0 + Duration::from_millis(i * 100);
            let percent = u8::try_from(i / 10).unwrap_or(99);
            if a.next(now, &snap(Some(percent))).is_some() {
                said += 1;
            }
        }
        // One start and at most nine steps.
        assert!((2..=10).contains(&said), "{said}");
    }

    #[test]
    fn each_phase_is_said_once() {
        let t0 = Instant::now();
        let mut a = Announcer::default();
        a.next(t0, &snap(Some(0)));
        let finishing = Snapshot {
            phase: JobPhase::Finishing,
            ..snap(Some(5))
        };
        assert_eq!(a.next(secs(t0, 1), &finishing), None);
        assert_eq!(
            a.next(secs(t0, 5), &finishing),
            Some(Cue::Phase(JobPhase::Finishing))
        );
        // Back and forth per file: silent.
        assert_eq!(a.next(secs(t0, 10), &snap(Some(5))), None);
        assert_eq!(a.next(secs(t0, 20), &finishing), None);
        let verifying = Snapshot {
            phase: JobPhase::Verifying,
            ..snap(Some(100))
        };
        assert_eq!(
            a.next(secs(t0, 30), &verifying),
            Some(Cue::Phase(JobPhase::Verifying))
        );
    }

    #[test]
    fn pause_and_resume_are_said_at_once() {
        let t0 = Instant::now();
        let mut a = Announcer::default();
        a.next(t0, &snap(Some(0)));
        let paused = Snapshot {
            paused: true,
            ..snap(Some(20))
        };
        assert_eq!(a.next(secs(t0, 0), &paused), Some(Cue::Paused));
        assert_eq!(a.next(secs(t0, 60), &paused), None);
        assert_eq!(a.next(secs(t0, 61), &snap(Some(20))), Some(Cue::Resumed));
    }

    #[test]
    fn a_job_opened_while_paused_is_not_told_as_paused_twice() {
        let t0 = Instant::now();
        let mut a = Announcer::default();
        let paused = Snapshot {
            paused: true,
            ..snap(Some(0))
        };
        assert_eq!(a.next(t0, &paused), Some(Cue::Started));
        assert_eq!(a.next(secs(t0, 9), &paused), None);
    }

    #[test]
    fn percent_is_rounded_down_and_needs_a_total() {
        assert_eq!(percent_of(1, 3), Some(33));
        assert_eq!(percent_of(2, 3), Some(66));
        assert_eq!(percent_of(5, 3), Some(100));
        assert_eq!(percent_of(0, 0), None);
        assert_eq!(percent_of(u64::MAX, u64::MAX), Some(100));
    }

    #[test]
    fn the_sentences_name_the_job_and_count_items() {
        let started = Cue::Started.text("Copied items");
        assert!(started.contains("Copied items"), "{started}");
        let text = Cue::Percent {
            percent: 40,
            files_done: 4,
            files_total: 10,
        }
        .text("Copied items");
        assert_eq!(text, "Copied items: 40% done, 4 of 10 items");
        let one = Cue::Percent {
            percent: 50,
            files_done: 0,
            files_total: 1,
        }
        .text("Moved items");
        assert_eq!(one, "Moved items: 50% done, 0 of 1 item");
        let unknown = Cue::Percent {
            percent: 50,
            files_done: 0,
            files_total: 0,
        }
        .text("Moved items");
        assert_eq!(unknown, "Moved items: 50% done");
        for cue in [
            Cue::Paused,
            Cue::Resumed,
            Cue::WaitingForAnswer,
            Cue::Phase(JobPhase::Verifying),
            Cue::Phase(JobPhase::Listing),
            Cue::Phase(JobPhase::Finishing),
            Cue::Phase(JobPhase::Transferring),
        ] {
            assert!(cue.text("X job").contains("X job"));
        }
    }
}

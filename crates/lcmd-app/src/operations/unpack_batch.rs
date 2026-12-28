//! Unpacking several archives at once is one thing to the user: the jobs, one
//! per archive, end in a single notice with one place that lists what went
//! wrong with each archive, by name.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use lcmd_core::{Location, Outcome};

use super::Operations;
use super::failure_details::{self, Failure};
use crate::i18n::{Fill, gettext, ngettext};
use crate::window::LcmdWindow;
use crate::window::notice::Notice;

/// The unpacks of one batch.
pub(super) struct Batch {
    archives: Vec<PathBuf>,
    /// Where they go: what "Show" leads to when all went well.
    destination: Location,
    /// How each ended, in the order of `archives`; and how many names were
    /// changed, in all of them.
    ended: RefCell<(Vec<Option<Outcome>>, u64)>,
}

/// One job of a [`Batch`]: the archive it unpacks.
pub(super) struct Member {
    batch: Rc<Batch>,
    index: usize,
}

impl Batch {
    pub(super) fn new(archives: &[PathBuf], destination: Location) -> Rc<Self> {
        Rc::new(Self {
            archives: archives.to_vec(),
            destination,
            ended: RefCell::new((vec![None; archives.len()], 0)),
        })
    }

    pub(super) fn member(self: &Rc<Self>, index: usize) -> Member {
        Member {
            batch: self.clone(),
            index,
        }
    }

    /// The name of `archive` in the list: its file name, or its whole path
    /// when another archive of the batch has the same name.
    fn name(&self, archive: &Path) -> String {
        let name = archive.file_name();
        let same = self
            .archives
            .iter()
            .filter(|other| other.file_name() == name);
        match name {
            Some(name) if same.count() == 1 => name.to_string_lossy().into_owned(),
            _ => archive.display().to_string(),
        }
    }
}

/// How many archives of a batch ended in each way.
#[derive(Debug, Default, PartialEq, Eq)]
struct Counts {
    /// Their files are there, all of them or not.
    unpacked: u64,
    /// Of `unpacked`: something in them failed or was left out.
    incomplete: u64,
    failed: u64,
    /// Not unpacked at all, as when its password was not given.
    left_out: u64,
    cancelled: u64,
}

impl Counts {
    fn of(archives: &[PathBuf], outcomes: &[Option<Outcome>]) -> Self {
        let mut counts = Self::default();
        for (archive, outcome) in archives.iter().zip(outcomes) {
            match outcome {
                Some(Outcome::Failed(_)) => counts.failed += 1,
                Some(Outcome::Cancelled) => counts.cancelled += 1,
                Some(Outcome::Partial { skipped, .. })
                    if skipped.contains(&Location::local(archive)) =>
                {
                    counts.left_out += 1;
                }
                Some(Outcome::Partial { .. }) => {
                    counts.unpacked += 1;
                    counts.incomplete += 1;
                }
                Some(Outcome::Ok | Outcome::NoMatches) | None => counts.unpacked += 1,
            }
        }
        counts
    }

    fn problems(&self) -> bool {
        self.incomplete + self.failed + self.left_out + self.cancelled > 0
    }

    /// The notice of the batch, without the names changed.
    fn summary(&self) -> String {
        let mut parts = vec![if self.unpacked == 0 {
            gettext("No archives were unpacked")
        } else {
            // Translators: toast after unpacking several archives at once; {count} is how many were unpacked.
            ngettext(
                "Unpacked {count} archive",
                "Unpacked {count} archives",
                self.unpacked,
            )
            .fill(&[("count", &self.unpacked)])
        }];
        if self.incomplete > 0 {
            // Translators: part of the toast after unpacking several archives: how many were unpacked only in part.
            parts.push(ngettext("1 incomplete", "{n} incomplete", self.incomplete));
        }
        if self.failed > 0 {
            // Translators: how many items of a job failed.
            parts.push(ngettext("1 failed", "{n} failed", self.failed));
        }
        if self.left_out > 0 {
            // Translators: part of the toast after unpacking several archives: how many were not unpacked at all, as when no password was given for them.
            parts.push(ngettext("1 left out", "{n} left out", self.left_out));
        }
        if self.cancelled > 0 {
            // Translators: part of the toast after unpacking several archives: how many the user cancelled.
            parts.push(ngettext("1 cancelled", "{n} cancelled", self.cancelled));
        }
        parts.join(" · ")
    }
}

impl Operations {
    /// Takes note of how the job of `member` ended; the last one of its batch
    /// reports them all.
    pub(super) fn batch_job_finished(
        &self,
        window: &LcmdWindow,
        member: &Member,
        outcome: &Outcome,
        renamed: u64,
    ) {
        let batch = &member.batch;
        {
            let mut ended = batch.ended.borrow_mut();
            ended.0[member.index] = Some(outcome.clone());
            ended.1 += renamed;
            if ended.0.iter().any(Option::is_none) {
                return;
            }
        }
        let ended = batch.ended.borrow();
        let (outcomes, renamed) = (&ended.0, ended.1);
        let counts = Counts::of(&batch.archives, outcomes);
        let summary = counts.summary();
        let mut message = summary.clone();
        if renamed > 0 {
            // Translators: a finished job's message {summary} (such as "Copied items · 3 items"), followed by how many files got another name because the destination could not hold theirs.
            message = ngettext(
                "{summary} · 1 name changed",
                "{summary} · {n} names changed",
                renamed,
            )
            .fill(&[("summary", &message)]);
        }
        crate::a11y::announce(window, &message);
        let mut notice = Notice::new(message).anywhere();
        if counts.problems() {
            let report = Rc::new(report(batch, outcomes, &counts, summary));
            // What the user cancelled or chose to skip is not a problem to
            // come back to.
            let wrong = outcomes.iter().flatten().any(|outcome| {
                matches!(outcome, Outcome::Failed(_))
                    || matches!(outcome, Outcome::Partial { errors, links, .. }
                        if !errors.is_empty() || !links.is_empty())
            });
            if wrong {
                crate::window::quit::job_unseen(notice.text.clone());
            }
            if wrong || counts.incomplete + counts.left_out > 0 {
                self.keep_problem(&report);
            }
            notice = notice.high().action(gettext("Show"), move |window| {
                failure_details::present(std::slice::from_ref(&report), window);
            });
        } else {
            let destination = batch.destination.clone();
            notice = notice.action(gettext("Show"), move |window| {
                window.show_result(&destination, None);
            });
        }
        window.notify(notice);
    }
}

/// What "Show" lists: each archive with problems, by name.
fn report(
    batch: &Batch,
    outcomes: &[Option<Outcome>],
    counts: &Counts,
    summary: String,
) -> Failure {
    let title = gettext("Unpack");
    let sections = batch
        .archives
        .iter()
        .zip(outcomes)
        .filter_map(|(archive, outcome)| {
            let outcome = outcome.as_ref()?;
            let section = match outcome {
                Outcome::Cancelled => {
                    // Translators: what happened to one archive of a batch.
                    Failure::text(&title, gettext("Cancelled"))
                }
                Outcome::Partial {
                    errors, skipped, ..
                } if errors.is_empty() && skipped.contains(&Location::local(archive)) => {
                    // Translators: what happened to one archive of a batch: it was not unpacked, as when no password was given for it.
                    Failure::text(&title, gettext("Skipped, as it is locked"))
                }
                _ => Failure::of(&title, outcome)?,
            };
            Some((batch.name(archive), section))
        })
        .collect();
    let heading = if counts.unpacked == 0 && counts.failed > 0 {
        gettext("{title} failed")
    } else {
        gettext("{title} incomplete")
    };
    Failure::batch(heading.fill(&[("title", &title)]), summary, sections)
}

#[cfg(test)]
mod tests {
    use lcmd_core::LeftOutLinks;

    use super::*;

    fn skipped(path: &str) -> Outcome {
        Outcome::Partial {
            errors: Vec::new(),
            skipped: vec![Location::local(path)],
            links: LeftOutLinks::default(),
        }
    }

    #[test]
    fn a_batch_is_summed_up_in_one_line() {
        let archives: Vec<PathBuf> = ["/x/a.zip", "/x/b.zip", "/x/c.zip", "/x/d.zip", "/x/e.zip"]
            .map(PathBuf::from)
            .to_vec();
        let outcomes = vec![
            Some(Outcome::Ok),
            Some(skipped("/x/b.zip!member")),
            Some(Outcome::Failed("broken".to_owned().into())),
            Some(skipped("/x/d.zip")),
            Some(Outcome::Cancelled),
        ];
        assert_eq!(
            Counts::of(&archives, &outcomes).summary(),
            "Unpacked 2 archives · 1 incomplete · 1 failed · 1 left out · 1 cancelled"
        );
        let none = vec![Some(Outcome::Cancelled); 5];
        assert_eq!(
            Counts::of(&archives, &none).summary(),
            "No archives were unpacked · 5 cancelled"
        );
    }

    #[test]
    fn the_report_names_each_archive_and_tells_same_names_apart() {
        let batch = Batch::new(
            &["/x/a.zip", "/y/a.zip", "/y/b.zip"].map(PathBuf::from),
            Location::local("/out"),
        );
        let outcomes = vec![
            Some(Outcome::Failed("broken".to_owned().into())),
            Some(Outcome::Ok),
            Some(Outcome::Cancelled),
        ];
        let counts = Counts::of(&batch.archives, &outcomes);
        let report = report(&batch, &outcomes, &counts, counts.summary());
        assert_eq!(report.list(10), "/x/a.zip\nbroken\n\nb.zip\nCancelled\n");
    }
}

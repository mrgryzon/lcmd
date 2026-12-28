use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::undo::StepState;
use lcmd_core::{JobEvent, JobId, JobPhase, JobProgress, JobState, Msg, Outcome, Side};
use libadwaita as adw;

use super::announce::{Announcer, Cue, Snapshot, percent_of, value_text};
use super::failure_details::{
    self, Failure, KEPT_ITEMS, KEPT_REPORTS, full_item_name, item_name, item_reason, short_failure,
};
use super::job_route::RouteText;
use super::{
    Job, JobRow, Operations, PROGRESS_LABEL_CHARS, SKIPPED_NAMES_SHOWN, current_label,
    details_label, fraction, moves_no_data, ratio,
};
use crate::i18n::{Fill, gettext, ngettext};

/// The text of a job's progress bar: how many of its items are done. None
/// while a folder is deleted, when the count is of everything inside it and
/// the total only of the items chosen ("1760 / 1 item"), and when the job
/// does not know how many there are ("0 / 0 items").
fn items_text(progress: &JobProgress) -> Option<String> {
    (progress.phase != JobPhase::Removing && progress.files_total > 0).then(|| {
        // Translators: progress of a job; {done} is the number of items finished, the total follows.
        ngettext(
            "{done} / 1 item",
            "{done} / {n} items",
            progress.files_total,
        )
        .fill(&[("done", &progress.files_done)])
    })
}

/// What happened to a job, without the error texts (they may name files).
fn outcome_kind(outcome: &Outcome) -> &'static str {
    match outcome {
        Outcome::Ok => "ok",
        Outcome::NoMatches => "no matches",
        Outcome::Failed(_) => "failed",
        Outcome::Cancelled => "cancelled",
        Outcome::Partial { .. } => "partly done with errors",
    }
}

fn state_kind(state: &JobState) -> &'static str {
    match state {
        JobState::Queued => "queued",
        JobState::Preparing => "preparing",
        JobState::Scanning => "scanning",
        JobState::Running => "running",
        JobState::Paused => "paused",
        JobState::WaitingForUser => "waiting for the user",
        JobState::Finished(_) => "finished",
    }
}

/// How long an undo may run before its progress window comes up, so that a
/// quick one shows nothing.
const PROGRESS_DELAY: Duration = Duration::from_secs(1);

/// The width a text of the job list asks for, in characters: with more, the
/// list would not fit a narrow window.
const LIST_LABEL_CHARS: i32 = 24;

/// The lines of a job's row that say where from and where to; `open` is the
/// row's button, which is read with the whole route.
fn route_labels(route: &RouteText, open: &gtk::Button) -> gtk::Box {
    let lines = gtk::Box::new(gtk::Orientation::Vertical, 0);
    for line in &route.lines {
        let label = gtk::Label::new(Some(line));
        label.set_widget_name("job-route");
        label.set_xalign(0.0);
        // Wrapped, not cut off: the parts are short already.
        label.set_wrap(true);
        label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        label.set_max_width_chars(LIST_LABEL_CHARS);
        label.set_tooltip_text(Some(&route.full));
        lines.append(&label);
    }
    open.update_property(&[gtk::accessible::Property::Description(&route.full)]);
    lines
}

/// The message of a cancelled undo or restore: what it had done stays done.
fn cancelled_after(title: &str, done: u64, total: u64) -> String {
    // Translators: toast after an undo or restore that was cancelled; {title} is its name such as "Restore", {done} how many of the items were finished before, the total follows.
    ngettext(
        "{title} cancelled · {done} of 1 item done",
        "{title} cancelled · {done} of {n} items done",
        total,
    )
    .fill(&[("title", &title), ("done", &done)])
}

/// The message of a cancelled move that had moved some items already.
fn cancelled_move(title: &str, moved: u64) -> String {
    // Translators: toast after a move that was cancelled; {title} is its name such as "Move", {n} how many items had been moved before.
    ngettext(
        "{title} cancelled · 1 item moved",
        "{title} cancelled · {n} items moved",
        moved,
    )
    .fill(&[("title", &title)])
}

/// The first few names of `items`, of which there are `count`.
fn first_names<'a>(
    items: impl Iterator<Item = &'a lcmd_core::location::Location>,
    count: u64,
) -> String {
    let mut names: Vec<String> = items.take(SKIPPED_NAMES_SHOWN).map(item_name).collect();
    if count > names.len() as u64 {
        names.push("…".to_owned());
    }
    names.join(", ")
}

/// Which unfinished file stayed, and where.
fn stayed_part(location: &lcmd_core::location::Location) -> String {
    let name = full_item_name(location);
    let folder = lcmd_core::parent_location(location)
        .map_or_else(|| location.to_string(), |folder| folder.to_string());
    // Translators: part of a toast after a job; {name} is the name of an unfinished file that could not be removed, {folder} the folder or address it is in.
    gettext("the unfinished file {name} may still be in {folder}")
        .fill(&[("name", &name), ("folder", &folder)])
}

/// "2 skipped (a, b)".
fn skipped_part(skipped: &[lcmd_core::location::Location]) -> String {
    let names = first_names(skipped.iter(), skipped.len() as u64);
    // Translators: part of a toast after a job; {n} is the number of skipped items, {names} the first few of their names, separated by commas.
    ngettext(
        "1 skipped ({names})",
        "{n} skipped ({names})",
        skipped.len() as u64,
    )
    .fill(&[("names", &names)])
}

/// Whether items were skipped and nothing failed or was left out.
fn only_skipped(outcome: &Outcome) -> bool {
    matches!(outcome, Outcome::Partial { errors, skipped, links }
        if errors.is_empty() && links.is_empty() && !skipped.is_empty())
}

/// The message of a job that left out only what the user chose to skip:
/// `result` is what it did, such as "Copied items".
fn skipped_message(result: &str, outcome: &Outcome) -> String {
    let Outcome::Partial { skipped, .. } = outcome else {
        return result.to_owned();
    };
    // Translators: toast after a finished job; {title} is its name such as "Copied items", {items} a count such as "3 items".
    gettext("{title} · {items}").fill(&[("title", &result), ("items", &skipped_part(skipped))])
}

/// The name a finished job's message starts with: only a job that succeeded
/// did what its result name says.
pub(super) fn end_name<'a>(action: &'a str, result: &'a str, outcome: &Outcome) -> &'a str {
    if matches!(outcome, Outcome::Ok) {
        result
    } else {
        action
    }
}

impl Operations {
    pub(super) fn event(self: &Rc<Self>, event: JobEvent) {
        match event {
            JobEvent::Progress { id, progress } => {
                if let Some(job) = self.jobs.borrow_mut().get_mut(&id) {
                    super::stall::take_progress(job, progress);
                }
                self.render_all_jobs();
                self.update_progress(id);
                self.announce_job(id);
            }
            JobEvent::Question {
                id,
                question,
                reply,
            } => {
                // Before the question hides the progress window.
                self.announce_cue(id, &Cue::WaitingForAnswer);
                self.question(id, &question, reply);
            }
            JobEvent::State {
                id,
                state: JobState::Finished(outcome),
            } => {
                crate::diagnostics::breadcrumb(
                    lcmd_core::diagnostics::Kind::Job,
                    &format!("job {id:?} finished: {}", outcome_kind(&outcome)),
                );
                self.finish_in_order(id, outcome);
            }
            JobEvent::State { id, state } => {
                crate::diagnostics::breadcrumb(
                    lcmd_core::diagnostics::Kind::Job,
                    &format!("job {id:?} {}", state_kind(&state)),
                );
                if let Some(job) = self.jobs.borrow_mut().get_mut(&id) {
                    job.state = state;
                    // A resumed job has not been standing still.
                    job.advanced = std::time::Instant::now();
                }
                self.render_all_jobs();
                self.announce_job(id);
            }
        }
    }

    /// Whether the user has this job's progress window or a job list open:
    /// only then is a screen reader told about it (never from the panels).
    fn is_watched(&self, id: JobId) -> bool {
        let progress_shown = self
            .progress
            .borrow()
            .as_ref()
            .is_some_and(|(current, dialog)| *current == id && dialog.is_visible());
        progress_shown
            || self.live_operations().iter().any(|operations| {
                operations.window.upgrade().is_some_and(|window| {
                    window
                        .operation_widgets()
                        .1
                        .popover()
                        .is_some_and(|popover| popover.is_visible())
                })
            })
    }

    /// Says `text` to a screen reader as part of the job's progress, from the
    /// progress window where it is shown (the window the user is in), else
    /// from the main window.
    fn say(&self, id: JobId, text: &str) {
        let dialog = self
            .progress
            .borrow()
            .as_ref()
            .filter(|(current, dialog)| *current == id && dialog.is_visible())
            .map(|(_, dialog)| dialog.clone());
        if let Some(dialog) = dialog {
            crate::a11y::announce(&dialog, text);
        } else if let Some(window) = self.window.upgrade() {
            crate::a11y::announce(&window, text);
        }
    }

    fn announce_cue(&self, id: JobId, cue: &Cue) {
        if !self.is_watched(id) {
            return;
        }
        let title = self.jobs.borrow().get(&id).map(|job| job.title.clone());
        if let Some(title) = title {
            self.say(id, &cue.text(&title));
        }
    }

    /// Tells a screen reader what changed in job `id` since last time (see
    /// [`super::announce`] for the rules), when the user watches the job.
    pub(super) fn announce_job(&self, id: JobId) {
        if !self.is_watched(id) {
            return;
        }
        let (title, snapshot) = {
            let jobs = self.jobs.borrow();
            let Some(job) = jobs.get(&id) else { return };
            if job.state == JobState::Queued {
                return;
            }
            let progress = &job.progress;
            let percent = if progress.phase == JobPhase::Transferring {
                if progress.bytes_total > 0 {
                    percent_of(progress.bytes_done, progress.bytes_total)
                } else {
                    percent_of(progress.files_done, progress.files_total)
                }
            } else {
                None
            };
            (
                job.title.clone(),
                Snapshot {
                    phase: progress.phase,
                    percent,
                    paused: job.paused || job.state == JobState::Paused,
                    files_done: progress.files_done,
                    files_total: progress.files_total,
                },
            )
        };
        let interval = self.announce_interval.get();
        let cue = self
            .announcers
            .borrow_mut()
            .entry(id)
            .or_insert_with(|| Announcer::new(interval))
            .next(std::time::Instant::now(), &snapshot);
        if let Some(cue) = cue {
            self.say(id, &cue.text(&title));
        }
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn finished(
        self: &Rc<Self>,
        id: JobId,
        outcome: &Outcome,
        rows: &super::undo::Rows,
    ) {
        let Some(job) = self.jobs.borrow_mut().remove(&id) else {
            return;
        };
        let failed = self.after_failure.borrow_mut().remove(&id);
        let reason = match outcome {
            Outcome::Failed(error) => Some(error.plain()),
            Outcome::Partial { errors, .. } => errors.first().map(|error| error.message.plain()),
            _ => None,
        };
        self.pending_questions.borrow_mut().remove(&id);
        // One of several archives unpacked together: reported once, at the end.
        let batched = self.unpack_batches.borrow_mut().remove(&id);
        // Only the user's own "Skip" left something out: the job did what it
        // was told to, which is not "incomplete".
        let by_answer = job.skips_are_answers && only_skipped(outcome);
        // What a job did that did only that: nothing, when all was skipped.
        let done_title = match (&job.all_skipped, outcome) {
            (Some(all), Outcome::Partial { skipped, .. })
                if by_answer && all.covered_by(skipped) =>
            {
                &all.title
            }
            _ => &job.result_title,
        };
        // Kept first: several kinds of jobs report in their own way below.
        let failure = Failure::of(end_name(&job.title, &job.result_title, outcome), outcome)
            .filter(|_| batched.is_none())
            .map(|failure| {
                if by_answer {
                    failure.headed(done_title.clone())
                } else {
                    failure
                }
            })
            .map(Rc::new);
        if let Some(failure) = &failure {
            self.keep_problem(failure);
        }
        // What the user chose to skip is not news to them.
        if batched.is_none()
            && (matches!(outcome, Outcome::Failed(_))
                || matches!(outcome, Outcome::Partial { errors, links, .. }
                    if !errors.is_empty() || !links.is_empty()))
        {
            crate::window::quit::job_unseen(Self::outcome_message(
                end_name(&job.title, &job.result_title, outcome),
                job.count.unwrap_or(job.keys.len().max(1)),
                outcome,
            ));
        }
        let pending = self.open_after.borrow_mut().remove(&id);
        let done = self.after_success.borrow_mut().remove(&id);
        if let Some(done) = done.filter(|_| outcome.is_success()) {
            done();
        }
        let watched = self.is_watched(id);
        self.announcers.borrow_mut().remove(&id);
        if let Some(alert) = self
            .questions
            .borrow_mut()
            .remove(&id)
            .and_then(|weak| weak.upgrade())
        {
            alert.close();
        }
        let is_visible_job = self
            .progress
            .borrow()
            .as_ref()
            .is_some_and(|(current, _)| *current == id);
        if is_visible_job {
            self.close_progress();
        }
        self.render_all_jobs();
        if self.plugin_job_finished(id, &job, outcome) {
            // Translators: shown in the "Quit lcmd?" question after a job has ended with something to read.
            crate::window::quit::job_unseen(gettext(
                "A finished file operation has results to look at.",
            ));
            return;
        }
        let Some(window) = self.window.upgrade() else {
            return;
        };
        if let Some(pending) = pending {
            if let Some(path) = outcome
                .is_success()
                .then(|| crate::archives::archive_open::extracted_file(&pending.dir))
                .flatten()
            {
                pending.open(&window, &path);
            } else {
                let _ = std::fs::remove_dir_all(&pending.dir);
            }
        }
        let undoable = self.job_journaled(id, &job, rows);
        let renaming = self.settle_rename_job(id, outcome);
        self.results_drop_moved(&job.moved);
        // Results lists of hidden tabs, and lists the job was not started in.
        let touched = job
            .keys
            .iter()
            .map(|key| key.location.clone())
            .chain(job.moved.iter().cloned())
            .chain(
                job.sync_roots
                    .iter()
                    .flat_map(|(left, right)| [left.clone(), right.clone()]),
            )
            .collect();
        crate::panel::results_check::after_operation(&window, touched);
        // The panels the job's results are shown in (marks, cursor, search
        // results) are those of the window it was started from; if that is
        // closed, this window only refreshes what it shows.
        let is_origin = job.origin.upgrade().as_ref() == Some(&window);
        if is_origin {
            if job.sync_roots.is_none() {
                self.refresh_unwatched_panels(None);
            }
            Self::refresh_sync_roots(&window, &job);
            if outcome.is_success() {
                window.operation_succeeded(job.side, &job.directory, &job.marks);
                if window.location(job.side) == job.directory
                    && let Some(location) = job.select.clone()
                {
                    window.select_job_result(job.side, location);
                }
            }
            if let Some(archive) = &job.archive {
                window.refresh_archive_panels(archive);
            }
            window.refresh_virtual_after_operation(job.side, &job.directory, &job.keys);
            if renaming.is_some() {
                Self::refresh_after_rename(&window, &job);
            }
            if outcome.is_success()
                && let Some(folder) = &job.reveal
            {
                window.select_location_where_shown(folder.clone());
            }
            window.refresh_trash_panels();
        } else {
            self.refresh_after_job(&job);
        }
        window.update_local_space_info();
        window.check_shown_folders();
        // Every other window that shows the affected folders reloads them too.
        for other in self.live_operations() {
            if !Rc::ptr_eq(&other, self) {
                other.refresh_after_job(&job);
            }
        }
        // The question about leftover parts comes with the usual summary.
        self.split_job_finished(id, outcome);
        if job.quiet_success && matches!(outcome, Outcome::Ok) {
            return;
        }
        if self.checksum_job_finished(id, outcome)
            || self.duplicates_job_finished(id, outcome)
            || self.join_job_finished(id, outcome)
        {
            return;
        }
        if let Some(member) = batched {
            self.batch_job_finished(&window, &member, outcome, job.progress.renamed);
            return;
        }
        let name = end_name(&job.title, &job.result_title, outcome);
        let count = job.count.unwrap_or(job.keys.len().max(1));
        let mut message =
            erased_message(name, count, job.progress.erased, outcome).unwrap_or_else(|| {
                if by_answer {
                    skipped_message(done_title, outcome)
                } else {
                    Self::outcome_message(name, count, outcome)
                }
            });
        if job.says_progress && *outcome == Outcome::Cancelled {
            let (done, total) = match &job.undo {
                Some((_, report)) => {
                    let states = report.states();
                    let done = states.iter().filter(|state| **state == StepState::Done);
                    (done.count() as u64, states.len() as u64)
                }
                None => (job.progress.files_done, job.progress.files_total),
            };
            // Cancelled before it was planned, it knows of no items.
            if total > 0 {
                message = cancelled_after(name, done, total);
            }
        }
        if *outcome == Outcome::Cancelled && job.undo.is_none() && job.progress.moved > 0 {
            message = cancelled_move(name, job.progress.moved);
        }
        if job.progress.renamed > 0 {
            // Translators: a finished job's message {summary} (such as "Copied items · 3 items"), followed by how many files and folders got another name because the destination could not hold theirs (or, unpacking, because Windows does not allow theirs).
            message = ngettext(
                "{summary} · 1 name changed",
                "{summary} · {n} names changed",
                job.progress.renamed,
            )
            .fill(&[("summary", &message)]);
        }
        if let Some(renaming) = renaming {
            let report = match renaming.tell() {
                // The tool shows it; of the comments it knows nothing.
                Ok(complete) if !complete || failure.is_none() => return,
                Ok(_) => None,
                Err(report) => report,
            };
            if let Some(report) = report.filter(|_| failure.is_none()) {
                message = report;
            }
        }
        // A failure is said with its reason whether or not the job was watched.
        if watched || failure.is_some() {
            crate::a11y::announce(&window, &message);
        }
        // A job summary may arrive while the user looks elsewhere: it can go to
        // the system. Failures are high priority and offer the whole story.
        let mut notice = crate::window::notice::Notice::new(message).anywhere();
        if let Some(failure) = failure {
            notice = Failure::attach(failure, notice);
        }
        // Renames come one after the other: only the newest one is of interest.
        if job.renames && outcome.is_success() {
            notice = notice.replacing(crate::window::notice::RENAMED_NOTICE);
        }
        // A message has one button. After a move, rename or move to the trash it
        // is Undo, unless there are problems to read.
        if let Some(entry) = undoable.filter(|_| by_answer || notice.action.is_none()) {
            notice = notice.action(gettext("Undo"), move |window| {
                window.operations().undo_entry(entry);
            });
        }
        // Show only makes sense for a finished job that produced something.
        if outcome.is_success()
            && notice.action.is_none()
            && let Some(target) = job.show.clone()
        {
            notice = notice
                .action(gettext("Show"), move |window| {
                    window.show_result(&target.directory, target.select.clone());
                })
                .reveals_panels();
        }
        window.notify(notice);
        if let (Some(failed), Some(reason)) = (failed, reason) {
            failed(reason);
        }
    }

    /// Remembers the report of a job with problems for "Show last problems".
    pub(super) fn keep_problem(&self, failure: &Rc<Failure>) {
        let mut problems = self.problems.borrow_mut();
        problems.push_back(Failure::kept(failure, KEPT_ITEMS));
        while problems.len() > KEPT_REPORTS {
            problems.pop_front();
        }
    }

    /// The command "Show last problems": the details of the newest failed or
    /// incomplete job of this session, and of those before it.
    pub(crate) fn show_last_problems(&self) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let reports: Vec<_> = self.problems.borrow().iter().cloned().collect();
        if reports.is_empty() {
            window.notify(crate::window::notice::Notice::new(gettext(
                "No job has had problems so far",
            )));
            return;
        }
        failure_details::present(&reports, &window);
    }

    /// Refreshes the panels of this window that the finished `job` may have
    /// changed and that have no file watcher: folders without change
    /// notifications, the roots of a synchronization, archives rewritten and the
    /// trash. Local folders are watched and follow by themselves.
    fn refresh_after_job(&self, job: &Job) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        if job.sync_roots.is_none() {
            self.refresh_unwatched_panels(None);
        }
        Self::refresh_sync_roots(&window, job);
        if let Some(archive) = &job.archive {
            window.refresh_archive_panels(archive);
        }
        window.refresh_trash_panels();
        window.update_local_space_info();
        window.check_shown_folders();
    }

    /// After a synchronization: reloads the panels showing either root.
    fn refresh_sync_roots(window: &crate::window::LcmdWindow, job: &Job) {
        let Some((left, right)) = &job.sync_roots else {
            return;
        };
        let active = window.active();
        for side in [Side::Left, Side::Right] {
            let location = window.location(side);
            if location == *left || location == *right {
                window.dispatch(Msg::SwitchActiveTo(side));
                window.dispatch(Msg::Refresh);
            }
        }
        window.dispatch(Msg::SwitchActiveTo(active));
    }

    pub(super) fn outcome_message(title: &str, count: usize, outcome: &Outcome) -> String {
        match outcome {
            Outcome::Ok => {
                let items = ngettext("1 item", "{n} items", count as u64);
                // Translators: toast after a finished job; {title} is its name such as "Copied items", {items} a count such as "3 items".
                gettext("{title} · {items}").fill(&[("title", &title), ("items", &items)])
            }
            // Translators: toast after a job; {title} is its name such as "Copy".
            Outcome::NoMatches => gettext("{title} · no matching files").fill(&[("title", &title)]),
            // Translators: toast after a job; {title} is its name such as "Copy".
            Outcome::Cancelled => gettext("{title} cancelled").fill(&[("title", &title)]),
            // Translators: toast after a job; {title} is its name such as "Copy", {error} the error message.
            Outcome::Failed(error) => gettext("{title} failed: {error}")
                .fill(&[("title", &title), ("error", &short_failure(error))]),
            Outcome::Partial {
                errors,
                skipped,
                links,
            } => {
                // The reason comes first: a toast is cut off at its end.
                let mut details = Vec::new();
                // Links Windows did not let the user create are one fact, said
                // once for all of them.
                let privilege = lcmd_core::link_privilege_message();
                let mut errors: Vec<&lcmd_core::JobError> = errors.iter().collect();
                let links_refused = errors.iter().filter(|e| e.message == privilege).count();
                if links_refused > 1 {
                    errors.retain(|error| error.message != privilege);
                    details.push(
                        // Translators: part of a toast after a job; {n} is the number of symbolic links, {reason} a sentence that says why Windows refused them.
                        ngettext(
                            "{n} symbolic link not created. {reason}",
                            "{n} symbolic links not created. {reason}",
                            links_refused as u64,
                        )
                        .fill(&[("reason", &privilege)]),
                    );
                }
                // A file that stayed is named, not counted as one more error.
                let stayed: Vec<&lcmd_core::JobError> = errors
                    .iter()
                    .copied()
                    .filter(|error| lcmd_core::is_leftover(error))
                    .collect();
                errors.retain(|error| !lcmd_core::is_leftover(error));
                if let Some(first) = errors.first() {
                    details.push(item_reason(first));
                }
                if errors.len() > 1 {
                    // Translators: part of a toast after a job, after the reason the first item failed.
                    details.push(ngettext(
                        "1 more error",
                        "{n} more errors",
                        errors.len() as u64 - 1,
                    ));
                }
                details.extend(stayed.iter().map(|error| stayed_part(&error.location)));
                if !links.is_empty() {
                    let mut items = links.listed().iter().map(|link| &link.location);
                    let names = first_names(&mut items, links.count());
                    // Translators: part of a toast after unpacking an archive; {n} is the number of links that lead outside the destination and were therefore not created, {names} the first few of their names, separated by commas.
                    details.push(
                        ngettext(
                            "1 unsafe link left out ({names})",
                            "{n} unsafe links left out ({names})",
                            links.count(),
                        )
                        .fill(&[("names", &names)]),
                    );
                }
                if !skipped.is_empty() {
                    details.push(skipped_part(skipped));
                }
                // Translators: toast after a job that did not finish everything; {title} is its name such as "Copy", {details} a list such as "2 skipped; permission denied".
                gettext("{title} incomplete: {details}")
                    .fill(&[("title", &title), ("details", &details.join("; "))])
            }
        }
    }

    /// Shows the progress window of the background job `id` if it is still
    /// running after [`PROGRESS_DELAY`] and no other one is shown.
    pub(super) fn show_progress_later(self: &Rc<Self>, id: JobId) {
        let this = Rc::downgrade(self);
        glib::timeout_add_local(PROGRESS_DELAY, move || {
            let Some(this) = this.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if !this.jobs.borrow().contains_key(&id) {
                return glib::ControlFlow::Break;
            }
            // The window would cover the question: once it is answered.
            if this.question_open(id) {
                return glib::ControlFlow::Continue;
            }
            if this.progress.borrow().is_none() {
                this.show_progress(id);
            }
            glib::ControlFlow::Break
        });
    }

    /// Makes Escape in the progress window of the job `id` cancel it.
    pub(super) fn cancel_with_escape(&self, id: JobId) {
        if let Some(job) = self.jobs.borrow_mut().get_mut(&id) {
            job.escape_cancels = true;
        }
    }

    /// Brings the progress window of a background job back: the one running
    /// job directly, the job list when there are several.
    pub(crate) fn show_background_jobs(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let only = {
            let jobs = self.jobs.borrow();
            match jobs.len() {
                0 => None,
                1 => jobs.keys().next().copied().map(Some),
                _ => Some(None),
            }
        };
        match only {
            None => window.notify(crate::window::notice::Notice::new(gettext(
                "There are no background jobs",
            ))),
            Some(Some(id)) => self.show_progress(id),
            Some(None) => window.operation_widgets().1.popup(),
        }
    }

    /// The text under a job's name in the job list.
    pub(super) fn job_status(job: &Job) -> String {
        if job.paused || job.state == JobState::Paused {
            gettext("Paused")
        } else if job.state == JobState::Queued {
            gettext("Waiting in the queue")
        } else {
            current_label(&job.progress)
        }
    }

    pub(super) fn job_title(job: &Job) -> String {
        // Translators: a job in the job list; {title} is its name such as "Copy", {percent} a number from 0 to 100.
        gettext("{title} — {percent}%").fill(&[
            ("title", &job.title),
            (
                "percent",
                &format!("{:.0}", fraction(&job.progress) * 100.0),
            ),
        ])
    }

    /// Fills the job list of every window's header: the queue is the
    /// application's, so each window lists all jobs.
    pub(super) fn render_all_jobs(&self) {
        for operations in self.live_operations() {
            operations.render_jobs();
        }
        crate::window::quit::jobs_changed();
    }

    /// Fills the job list of this window's header. The rows are rebuilt only when a job
    /// comes, goes or changes its state; progress updates the widgets in
    /// place, so a click or the keyboard focus is never lost to a new row.
    pub(super) fn render_jobs(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let (_, button, count, list) = window.operation_widgets();
        let jobs = self.jobs.borrow();
        button.set_visible(!jobs.is_empty());
        count.set_label(&jobs.len().to_string());
        let signature = |job: &Job| (job.paused, job.state == JobState::Queued);
        let unchanged = {
            let rows = self.job_rows.borrow();
            rows.len() == jobs.len()
                && jobs.iter().all(|(id, job)| {
                    rows.get(id)
                        .is_some_and(|row| row.signature == signature(job))
                })
        };
        if unchanged {
            for (id, job) in jobs.iter() {
                if let Some(row) = self.job_rows.borrow().get(id) {
                    row.open.set_label(&Self::job_title(job));
                    row.status.set_label(&Self::job_status(job));
                    row.bar.set_fraction(fraction(&job.progress));
                }
            }
            return;
        }
        while let Some(child) = list.first_child() {
            list.remove(&child);
        }
        let mut rows = BTreeMap::new();
        for (&id, job) in jobs.iter() {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let summary = gtk::Box::new(gtk::Orientation::Vertical, 4);
            summary.set_hexpand(true);
            let open = gtk::Button::with_label(&Self::job_title(job));
            open.add_css_class("flat");
            open.set_hexpand(true);
            open.set_tooltip_text(Some(&gettext("Show progress")));
            if let Some(label) = open.child().and_downcast::<gtk::Label>() {
                label.set_xalign(0.0);
                // A long name in another language must not widen the list.
                label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            }
            let reveal = gtk::Button::from_icon_name("go-next-symbolic");
            reveal.set_valign(gtk::Align::Center);
            reveal.set_tooltip_text(Some(&gettext("Show progress")));
            crate::a11y::label(&reveal, &gettext("Show progress"));
            let show = {
                let this = self.clone();
                move |_: &gtk::Button| {
                    this.show_progress_of(id);
                    if let Some(window) = this.window.upgrade()
                        && let Some(popover) = window.operation_widgets().1.popover()
                    {
                        popover.popdown();
                    }
                }
            };
            open.connect_clicked(show.clone());
            reveal.connect_clicked(show);
            let route = job.route.as_ref().map(|route| route_labels(route, &open));
            let status = gtk::Label::new(Some(&Self::job_status(job)));
            status.add_css_class("dim-label");
            status.set_xalign(0.0);
            status.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            status.set_max_width_chars(LIST_LABEL_CHARS);
            let cancel = gtk::Button::from_icon_name("process-stop-symbolic");
            cancel.set_valign(gtk::Align::Center);
            cancel.set_tooltip_text(Some(&gettext("Cancel job")));
            crate::a11y::label(&cancel, &gettext("Cancel job"));
            let this = self.clone();
            cancel.connect_clicked(move |_| this.manager.cancel(id));
            let bar = gtk::ProgressBar::new();
            bar.set_fraction(fraction(&job.progress));
            summary.append(&open);
            if let Some(route) = &route {
                summary.append(route);
            }
            summary.append(&status);
            summary.append(&bar);
            row.append(&summary);
            row.append(&reveal);
            row.append(&cancel);
            list.append(&row);
            rows.insert(
                id,
                JobRow {
                    signature: signature(job),
                    open,
                    status,
                    bar,
                },
            );
        }
        if !jobs.is_empty() && !self.problems.borrow().is_empty() {
            list.append(&self.problems_button());
        }
        *self.job_rows.borrow_mut() = rows;
    }

    /// The button under the job list that opens the last problems.
    fn problems_button(self: &Rc<Self>) -> gtk::Button {
        let button = gtk::Button::with_label(&gettext("Show last problems"));
        button.set_widget_name("jobs-problems");
        button.add_css_class("flat");
        let this = self.clone();
        button.connect_clicked(move |_| {
            if let Some(window) = this.window.upgrade()
                && let Some(popover) = window.operation_widgets().1.popover()
            {
                popover.popdown();
            }
            this.show_last_problems();
        });
        button
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn show_progress(self: &Rc<Self>, id: JobId) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        // Already shown (from the job list or the command): bring it forward.
        let shown = self
            .progress
            .borrow()
            .as_ref()
            .filter(|(current, _)| *current == id)
            .map(|(_, dialog)| dialog.clone());
        if let Some(dialog) = shown {
            dialog.present();
            return;
        }
        self.close_progress();
        let title = self
            .jobs
            .borrow()
            .get(&id)
            .map(|j| j.title.clone())
            .unwrap_or_default();
        let dialog = gtk::Window::builder()
            .title(&title)
            .transient_for(&window)
            .destroy_with_parent(true)
            .modal(false)
            .default_width(crate::dialogs::dialog_defaults::FORM_WIDTH)
            .build();
        let this = Rc::downgrade(self);
        dialog.connect_close_request(move |_| {
            if let Some(this) = this.upgrade() {
                let current = this
                    .progress
                    .borrow()
                    .as_ref()
                    .is_some_and(|(current, _)| *current == id);
                if current {
                    this.progress.borrow_mut().take();
                }
            }
            glib::Propagation::Proceed
        });
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.add_css_class("dialog-content");
        dialog.set_child(Some(&content));
        let current = gtk::Label::new(None);
        current.set_widget_name("job-current");
        // One ellipsized line that never asks for width from its text: a long
        // path must not resize the window while the job runs.
        current.set_wrap(false);
        current.set_single_line_mode(true);
        current.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        current.set_width_chars(PROGRESS_LABEL_CHARS);
        current.set_max_width_chars(PROGRESS_LABEL_CHARS);
        current.set_xalign(0.0);
        content.append(&current);
        let bar = gtk::ProgressBar::new();
        bar.set_widget_name("job-progress");
        bar.set_show_text(true);
        crate::a11y::label(&bar, &gettext("Progress of the whole job"));
        content.append(&bar);
        let file_bar = gtk::ProgressBar::new();
        file_bar.set_visible(!self.is_plugin_job(id));
        file_bar.set_widget_name("job-file-progress");
        crate::a11y::label(&file_bar, &gettext("Progress of the current file"));
        content.append(&file_bar);
        let details = gtk::Label::new(None);
        details.set_widget_name("job-details");
        details.set_ellipsize(gtk::pango::EllipsizeMode::End);
        details.set_width_chars(PROGRESS_LABEL_CHARS);
        details.set_max_width_chars(PROGRESS_LABEL_CHARS);
        content.append(&details);
        let buttons = crate::dialogs::dialog_defaults::button_row();
        let paused = self.jobs.borrow().get(&id).is_some_and(|job| job.paused);
        let pause = gtk::Button::with_label(&if paused {
            gettext("Resume")
        } else {
            gettext("Pause")
        });
        // A plugin cannot be paused.
        pause.set_visible(!self.is_plugin_job(id));
        let cancel = gtk::Button::with_label(&gettext("Cancel"));
        let background = gtk::Button::with_label(&gettext("Background"));
        let this = self.clone();
        pause.connect_clicked(move |button| {
            if let Some(job) = this.jobs.borrow_mut().get_mut(&id) {
                job.paused = !job.paused;
                if job.paused {
                    this.manager.pause(id);
                    button.set_label(&gettext("Resume"));
                } else {
                    this.manager.resume(id);
                    button.set_label(&gettext("Pause"));
                }
            }
            // No progress arrives from a paused job to redraw the lines.
            this.update_progress(id);
            this.announce_job(id);
        });
        let this = self.clone();
        cancel.connect_clicked(move |_| this.manager.cancel(id));
        let this = Rc::downgrade(self);
        background.connect_clicked(move |_| {
            if let Some(this) = this.upgrade() {
                this.close_progress();
            }
        });
        buttons.append(&pause);
        buttons.append(&background);
        buttons.append(&cancel);
        content.append(&buttons);
        if self
            .jobs
            .borrow()
            .get(&id)
            .is_some_and(|job| job.escape_cancels)
        {
            let keys = gtk::EventControllerKey::new();
            let this = Rc::downgrade(self);
            keys.connect_key_pressed(move |_, key, _, _| {
                let Some(this) = this.upgrade().filter(|_| key == gtk::gdk::Key::Escape) else {
                    return glib::Propagation::Proceed;
                };
                this.manager.cancel(id);
                glib::Propagation::Stop
            });
            dialog.add_controller(keys);
        }
        *self.progress.borrow_mut() = Some((id, dialog.clone()));
        self.update_progress(id);
        dialog.present();
        self.announce_job(id);
        // Keeps the elapsed time ticking and the bars pulsing while a phase
        // sends no progress events (flushing a slow destination).
        let this = Rc::downgrade(self);
        glib::timeout_add_local(Duration::from_millis(250), move || {
            let Some(this) = this.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let showing = this
                .progress
                .borrow()
                .as_ref()
                .is_some_and(|(current, _)| *current == id);
            if showing && this.jobs.borrow().contains_key(&id) {
                this.update_progress(id);
                this.announce_job(id);
                glib::ControlFlow::Continue
            } else {
                glib::ControlFlow::Break
            }
        });
    }

    /// Sends the shown progress window to the background and returns its job,
    /// for [`Self::restore_progress`].
    pub(crate) fn hide_progress(&self) -> Option<JobId> {
        let id = self.progress.borrow().as_ref().map(|(id, _)| *id);
        self.close_progress();
        id
    }

    /// Shows the progress window of `id` again, if the job is still there.
    pub(crate) fn restore_progress(self: &Rc<Self>, id: JobId) {
        if self.jobs.borrow().contains_key(&id) {
            self.show_progress(id);
        }
    }

    pub(super) fn close_progress(&self) {
        let progress = self.progress.borrow_mut().take();
        if let Some((_, window)) = progress {
            window.close();
        }
    }

    pub(super) fn update_progress(&self, id: JobId) {
        self.hold_stall_clock(id);
        let jobs = self.jobs.borrow();
        let Some(job) = jobs.get(&id) else { return };
        let progress = self.progress.borrow();
        let Some((current_id, dialog)) = progress.as_ref() else {
            return;
        };
        if *current_id != id {
            return;
        }
        if let Some(content) = dialog.child().and_downcast::<gtk::Box>() {
            let mut child = content.first_child();
            while let Some(widget) = child {
                match widget.widget_name().as_str() {
                    "job-current" => {
                        if let Ok(label) = widget.clone().downcast::<gtk::Label>() {
                            // A job behind another has nothing to prepare yet.
                            label.set_label(&if job.state == JobState::Queued {
                                gettext("Waiting in the queue")
                            } else {
                                current_label(&job.progress)
                            });
                            label.set_tooltip_text(
                                job.progress
                                    .phase_target
                                    .as_ref()
                                    .or(job.progress.current.as_ref())
                                    .map(ToString::to_string)
                                    .as_deref(),
                            );
                        }
                    }
                    "job-progress" => {
                        if let Ok(bar) = widget.clone().downcast::<gtk::ProgressBar>() {
                            if job.progress.phase == JobPhase::Transferring
                                || (job.progress.phase == JobPhase::Command
                                    && job.progress.bytes_total > 0)
                            {
                                bar.set_fraction(fraction(&job.progress));
                            } else {
                                // Indeterminate: no byte progress is available.
                                bar.set_pulse_step(0.15);
                                bar.pulse();
                            }
                            let percent = percent_of(
                                if job.progress.bytes_total > 0 {
                                    job.progress.bytes_done
                                } else {
                                    job.progress.files_done
                                },
                                if job.progress.bytes_total > 0 {
                                    job.progress.bytes_total
                                } else {
                                    job.progress.files_total
                                },
                            );
                            // What a screen reader reads for the bar (its value
                            // as a fraction is set by the bar itself), and
                            // whose job it is.
                            let value = match percent {
                                Some(percent) if job.progress.phase == JobPhase::Transferring => {
                                    value_text(
                                        percent,
                                        job.progress.files_done,
                                        job.progress.files_total,
                                    )
                                }
                                _ => current_label(&job.progress),
                            };
                            bar.update_property(&[
                                gtk::accessible::Property::ValueText(&value),
                                gtk::accessible::Property::Description(&job.title),
                            ]);
                            let count = items_text(&job.progress);
                            bar.set_show_text(count.is_some());
                            bar.set_text(count.as_deref());
                        }
                    }
                    "job-details" => {
                        if let Ok(label) = widget.clone().downcast::<gtk::Label>() {
                            label.set_label(&details_label(job));
                        }
                    }
                    "job-file-progress" => {
                        if let Ok(bar) = widget.clone().downcast::<gtk::ProgressBar>() {
                            bar.set_visible(
                                !self.is_plugin_job(id) && !moves_no_data(&job.progress),
                            );
                            if job.progress.phase == JobPhase::Transferring {
                                bar.set_fraction(ratio(
                                    job.progress.current_bytes_done,
                                    job.progress.current_bytes_total,
                                ));
                            } else {
                                bar.set_pulse_step(0.15);
                                bar.pulse();
                            }
                        }
                    }
                    _ => {}
                }
                child = widget.next_sibling();
            }
        }
    }
}

/// The message of a delete to the trash that deleted `erased` of its `count`
/// items for good; `None` when it deleted none so.
pub(super) fn erased_message(
    name: &str,
    count: usize,
    erased: u64,
    outcome: &Outcome,
) -> Option<String> {
    if erased == 0 {
        return None;
    }
    let in_trash = count.saturating_sub(usize::try_from(erased).unwrap_or(usize::MAX));
    if *outcome == Outcome::Ok && in_trash == 0 {
        return Some(Operations::outcome_message(
            // Translators: names a finished job in a notice: the items were deleted for good, not moved to the trash.
            &gettext("Deleted permanently"),
            count,
            outcome,
        ));
    }
    let summary = Operations::outcome_message(name, in_trash, outcome);
    Some(
        // Translators: a finished job's message {summary} (such as "Moved to trash · 3 items"), followed by how many other items were deleted for good.
        ngettext(
            "{summary} · 1 deleted permanently",
            "{summary} · {n} deleted permanently",
            erased,
        )
        .fill(&[("summary", &summary)]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_that_moves_no_data_claims_no_rate_and_no_remaining_time() {
        let mut progress = JobProgress {
            files_done: 3,
            files_total: 4,
            ..JobProgress::default()
        };
        assert!(moves_no_data(&progress));
        assert_eq!(
            super::super::transfer_details(&progress, "0:04"),
            "Elapsed 0:04"
        );
        progress.bytes_total = 100;
        assert!(!moves_no_data(&progress));
        progress.current = Some(lcmd_core::Location::local("/a"));
        assert!(super::super::transfer_details(&progress, "0:04").contains("ETA"));
    }

    #[test]
    fn a_job_that_is_still_preparing_claims_no_rate() {
        let progress = JobProgress {
            bytes_total: 100,
            files_total: 4,
            ..JobProgress::default()
        };
        assert_eq!(
            super::super::transfer_details(&progress, "0:04"),
            "Elapsed 0:04"
        );
    }

    #[test]
    fn a_folder_being_deleted_shows_no_count_of_the_chosen_items() {
        let mut progress = JobProgress {
            files_done: 3,
            files_total: 4,
            ..JobProgress::default()
        };
        assert_eq!(items_text(&progress).as_deref(), Some("3 / 4 items"));
        progress.phase = JobPhase::Removing;
        progress.files_done = 1760;
        progress.files_total = 1;
        assert_eq!(items_text(&progress), None);
        // Unknown total (a test of a TAR archive): no "0 / 0 items".
        progress.phase = JobPhase::Transferring;
        progress.files_total = 0;
        assert_eq!(items_text(&progress), None);
    }
}

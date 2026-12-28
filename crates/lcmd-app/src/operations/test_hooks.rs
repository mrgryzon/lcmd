use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::{JobEvent, JobId, JobPhase, JobProgress, JobState, Location, Side};
use libadwaita as adw;

use super::{Job, Operations, QuestionDialog, StartGate, click, descendants};
use crate::i18n::gettext;

/// The free space the platform reports to jobs instead of the real one
/// (`u64::MAX`: the real one). Every GUI test runs in its own process.
static FREE_SPACE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);

/// The real platform, except that the free space can be set by a test.
pub(crate) struct HookedPlatform;

impl lcmd_core::PlatformServices for HookedPlatform {
    fn volumes(&self) -> Result<Vec<lcmd_core::Volume>, lcmd_core::VfsError> {
        lcmd_gio::GioPlatform.volumes()
    }
    fn user_dirs(&self) -> lcmd_core::UserDirs {
        lcmd_gio::GioPlatform.user_dirs()
    }
    fn free_space(&self, loc: &Location) -> Result<lcmd_core::FreeSpace, lcmd_core::VfsError> {
        match FREE_SPACE.load(std::sync::atomic::Ordering::Relaxed) {
            u64::MAX => lcmd_gio::GioPlatform.free_space(loc),
            available => Ok(lcmd_core::FreeSpace {
                available,
                total: 1 << 40,
            }),
        }
    }
    fn open_default(&self, loc: &Location) -> Result<(), lcmd_core::VfsError> {
        lcmd_gio::GioPlatform.open_default(loc)
    }
    fn trash(&self, locs: &[Location]) -> Result<(), lcmd_core::VfsError> {
        lcmd_gio::GioPlatform.trash(locs)
    }
    fn reveal(&self, loc: &Location) -> Result<(), lcmd_core::VfsError> {
        lcmd_gio::GioPlatform.reveal(loc)
    }
    fn capabilities(&self) -> lcmd_core::Capabilities {
        lcmd_gio::GioPlatform.capabilities()
    }
    fn set_attributes(
        &self,
        loc: &Location,
        unix_mode: Option<u32>,
        windows_flags: Option<u32>,
    ) -> Result<(), lcmd_core::VfsError> {
        lcmd_gio::GioPlatform.set_attributes(loc, unix_mode, windows_flags)
    }
}

impl Operations {
    /// Makes jobs see `available` bytes free on every destination (`None`: the
    /// real free space).
    #[cfg(test)]
    #[allow(clippy::unused_self)]
    pub(crate) fn test_set_free_space(&self, available: Option<u64>) {
        FREE_SPACE.store(
            available.unwrap_or(u64::MAX),
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    #[cfg(test)]
    pub(crate) fn test_has_form(&self) -> bool {
        self.form.upgrade().is_some()
    }

    #[cfg(test)]
    pub(crate) fn close_form_for_test(&self) {
        if let Some(form) = self.form.upgrade() {
            form.force_close();
        }
    }

    #[cfg(test)]
    pub(crate) fn test_form(&self) -> Option<adw::Dialog> {
        self.form.upgrade()
    }

    #[cfg(test)]
    pub(crate) fn test_last_follow_symlinks(&self) -> Option<bool> {
        self.last_follow_symlinks.get()
    }

    #[cfg(test)]
    pub(crate) fn test_has_alert(&self) -> bool {
        self.alert.upgrade().is_some()
    }

    #[cfg(test)]
    pub(crate) fn test_submit_copy(&self) {
        let form = self.form.upgrade().expect("copy dialog");
        click(&descendants(&form), "Copy").expect("copy button");
    }

    #[cfg(test)]
    pub(crate) fn test_submit_move(&self) {
        let form = self.form.upgrade().expect("move dialog");
        click(&descendants(&form), "Move").expect("move button");
    }

    #[cfg(test)]
    pub(crate) fn test_confirm_delete(&self) {
        let alert = self.alert.upgrade().expect("delete dialog");
        alert.emit_by_name::<()>("response", &[&"delete"]);
    }

    #[cfg(test)]
    pub(crate) fn test_parallelism(&self) -> usize {
        self.manager.parallelism()
    }

    #[cfg(test)]
    pub(crate) fn test_question(&self) -> Option<QuestionDialog> {
        self.questions
            .borrow()
            .values()
            .find_map(glib::WeakRef::upgrade)
    }

    /// The application-wide part of the operations (the same in every window).
    #[cfg(test)]
    pub(crate) fn test_shared(&self) -> Rc<super::AppJobs> {
        Rc::clone(&self.shared)
    }

    /// Asks `question` as the job `id` would (over this window) and returns the
    /// channel the answer arrives on.
    #[cfg(test)]
    pub(crate) fn test_ask(
        self: &Rc<Self>,
        id: JobId,
        question: &lcmd_core::JobQuestion,
    ) -> std::sync::mpsc::Receiver<lcmd_core::Answer> {
        let (sender, receiver) = std::sync::mpsc::channel();
        self.question(id, question, sender);
        receiver
    }

    /// The dialog of a password or certificate question that is open over `window`.
    #[cfg(test)]
    pub(crate) fn test_prompt_over(
        &self,
        window: &crate::window::LcmdWindow,
    ) -> Option<adw::Dialog> {
        self.pending_questions
            .borrow()
            .values()
            .filter_map(|pending| pending.dialog().and_then(|weak| weak.upgrade()))
            .find(|dialog| dialog.root().as_ref() == Some(window.upcast_ref::<gtk::Root>()))
    }

    /// Clicks Cancel in the progress window, as the user does.
    #[cfg(test)]
    pub(crate) fn test_click_progress_cancel(&self) {
        let window = self.test_progress_window().expect("progress window");
        click(&descendants(&window), "Cancel").expect("cancel button");
    }

    /// The progress window of the running job, while it is shown.
    #[cfg(test)]
    pub(crate) fn test_progress_window(&self) -> Option<gtk::Window> {
        self.progress
            .borrow()
            .as_ref()
            .map(|(_, window)| window.clone())
    }

    /// Reports `current` as the file a made-up listing job is looking at, and
    /// shows the job's progress window when it is not shown yet.
    #[cfg(test)]
    pub(crate) fn test_progress_update(self: &Rc<Self>, side: Side, current: &Location) {
        const FAKE: JobId = 9_000_000;
        self.test_insert_job(FAKE, &gettext("Found duplicate files"), side);
        if self.test_progress_window().is_none() {
            self.show_progress(FAKE);
        }
        self.event(JobEvent::Progress {
            id: FAKE,
            progress: JobProgress {
                phase: JobPhase::Listing,
                current: Some(current.clone()),
                ..JobProgress::default()
            },
        });
    }

    /// Adds a made-up running job `id` (the job manager does not know it).
    #[cfg(test)]
    pub(crate) fn test_insert_job(self: &Rc<Self>, id: JobId, title: &str, side: Side) {
        let window = self.window.upgrade().expect("window");
        self.jobs.borrow_mut().entry(id).or_insert_with(|| Job {
            origin: window.downgrade(),
            title: title.to_string(),
            result_title: title.to_string(),
            side,
            directory: window.location(side),
            keys: Vec::new(),
            moved: Vec::new(),
            marks: Vec::new(),
            select: None,
            progress: JobProgress::default(),
            paused: false,
            state: JobState::Running,
            sync_roots: None,
            quiet_success: false,
            renames: false,
            escape_cancels: false,
            skips_are_answers: false,
            all_skipped: None,
            started: Instant::now(),
            advanced: Instant::now(),
            destination: None,
            show: None,
            archive: None,
            recorder: lcmd_core::undo::UndoRecorder::new(),
            undo: None,
            count: None,
            says_progress: false,
            route: None,
            reveal: None,
        });
        self.render_all_jobs();
    }

    /// Removes a made-up job.
    #[cfg(test)]
    pub(crate) fn test_remove_job(self: &Rc<Self>, id: JobId) {
        self.jobs.borrow_mut().remove(&id);
        self.render_all_jobs();
    }

    /// The jobs whose thread still works.
    #[cfg(all(test, not(windows)))]
    pub(crate) fn test_unfinished_jobs(&self) -> usize {
        self.shared.manager.unfinished()
    }

    /// The id of the job whose progress window is shown.
    #[cfg(test)]
    pub(crate) fn test_progress_id(&self) -> Option<JobId> {
        self.progress.borrow().as_ref().map(|(id, _)| *id)
    }

    /// Holds every job submitted from now on at its start until
    /// [`Self::test_release_jobs`], so that a real job can be inspected.
    #[cfg(test)]
    pub(crate) fn test_hold_jobs(&self) {
        *self.start_gate.borrow_mut() = Some(StartGate::default());
    }

    /// Lets the held jobs run.
    #[cfg(test)]
    pub(crate) fn test_release_jobs(&self) {
        if let Some(gate) = self.start_gate.borrow_mut().take() {
            gate.open();
        }
    }

    /// The ids of the jobs in the list, oldest first.
    #[cfg(test)]
    pub(crate) fn test_job_ids(&self) -> Vec<JobId> {
        self.jobs.borrow().keys().copied().collect()
    }

    /// Reports `current` as the item job `id` is looking at.
    #[cfg(test)]
    pub(crate) fn test_report_current(self: &Rc<Self>, id: JobId, current: &Location) {
        self.event(JobEvent::Progress {
            id,
            progress: JobProgress {
                phase: JobPhase::Listing,
                current: Some(current.clone()),
                ..JobProgress::default()
            },
        });
    }

    #[cfg(test)]
    pub(crate) fn test_jobs_idle(&self) -> bool {
        self.jobs.borrow().is_empty()
    }

    /// Sets the least time between two percentage messages to a screen reader.
    #[cfg(test)]
    pub(crate) fn test_set_announce_interval(&self, interval: Duration) {
        self.announce_interval.set(interval);
    }

    /// Reports `progress` for job `id` as the job manager would.
    #[cfg(test)]
    pub(crate) fn test_progress_event(self: &Rc<Self>, id: JobId, progress: JobProgress) {
        self.event(JobEvent::Progress { id, progress });
    }

    /// Ends job `id` with `outcome` as the job manager would.
    #[cfg(test)]
    pub(crate) fn test_finish_job(self: &Rc<Self>, id: JobId, outcome: lcmd_core::Outcome) {
        self.event(JobEvent::State {
            id,
            state: JobState::Finished(outcome),
        });
    }

    /// Shows the progress window of job `id`.
    #[cfg(test)]
    pub(crate) fn test_show_progress(self: &Rc<Self>, id: JobId) {
        self.show_progress(id);
    }
}

//! What all main windows of the application share: the job queue and
//! everything keyed to its jobs.
//!
//! One [`AppJobs`] exists per `adw::Application` (see [`AppJobs::for_application`]).
//! Every window's [`Operations`] holds an `Rc` to it and dereferences to it, so
//! `self.manager`, `self.jobs`, `self.journal` and the like in the operations code
//! are the application's, not the window's. A job remembers the window it was
//! started from ([`super::Job::origin`]); the events of the queue go to the
//! `Operations` of that window, or of the active main window when it is gone.
//!
//! Why a per-application registry and not a subclass of `adw::Application` or
//! `GObject` data: the application is a plain `adw::Application` (every test builds
//! its own), and attaching Rust data to a `GObject` needs `unsafe`, which the project
//! forbids. The registry is a thread-local list of weak references (GTK runs on
//! one thread); an entry dies with its application or with its last window.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::{JobEvent, JobId, JobManager, Location, RenameLog, VfsRegistry};
use libadwaita as adw;

use super::failure_details::Failure;
use super::{Job, LcmdWindow, Operations, announce, duplicates};

pub struct AppJobs {
    app: glib::WeakRef<adw::Application>,
    pub(super) manager: JobManager,
    /// The file-system registry of the jobs (and of every window).
    pub(super) registry: Arc<VfsRegistry>,
    /// The `Operations` of the open main windows, oldest first.
    windows: RefCell<Vec<Weak<Operations>>>,
    /// Every job of the application, whatever window started it.
    pub(super) jobs: RefCell<BTreeMap<JobId, Job>>,
    /// The histories of the Copy, Unpack and Pack dialogs (most recent first).
    pub(super) history: RefCell<Vec<String>>,
    pub(super) unpack_history: RefCell<Vec<String>>,
    pub(super) pack_history: RefCell<Vec<String>>,
    /// Recently used select, deselect and filter patterns (most recent
    /// first), the history of the pattern dialog in every window.
    pattern_history: RefCell<Vec<lcmd_core::Pattern>>,
    /// What was said to a screen reader about each running job.
    pub(super) announcers: RefCell<BTreeMap<JobId, announce::Announcer>>,
    /// The least time between two percentage messages (tests shorten it).
    pub(super) announce_interval: Cell<Duration>,
    pub(super) questions: RefCell<BTreeMap<JobId, glib::WeakRef<super::QuestionDialog>>>,
    pub(super) rename_log: RefCell<RenameLog>,
    /// The multi-renames that are queued or running, and their undo.
    pub(super) rename_jobs: RefCell<BTreeMap<JobId, super::multi_rename_jobs::RenameJob>>,
    /// What can be undone (memory only; see [`lcmd_core::undo`]): one stack for
    /// the whole application, so Undo in any window reverses the newest operation.
    pub(super) journal: RefCell<lcmd_core::undo::Journal>,
    /// The job reversing the newest journal entry, while it runs.
    pub(super) undoing: Cell<Option<JobId>>,
    /// Reports of running checksum verifications, shown when the job finishes.
    pub(super) checksum_reports: RefCell<BTreeMap<JobId, lcmd_core::checksum::SharedReport>>,
    /// Running duplicate searches, shown when the job finishes.
    pub(super) duplicate_runs: RefCell<BTreeMap<JobId, duplicates::Run>>,
    /// Running joins of split files: the verification result is reported when the job finishes.
    pub(super) join_reports: RefCell<BTreeMap<JobId, lcmd_core::split::SharedJoinReport>>,
    /// Of running splits: the name of the file, the folder of the parts and
    /// what the job finds there.
    pub(super) split_reports:
        RefCell<BTreeMap<JobId, (String, Location, lcmd_core::split::SharedSplitReport)>>,
    /// Questions shown and not yet answered, to show them again over another
    /// window when the one they are over is closed.
    pub(super) pending_questions: RefCell<BTreeMap<JobId, super::questions::PendingQuestion>>,
    /// Members of archives being extracted to be opened, by job.
    pub(super) open_after: RefCell<BTreeMap<JobId, crate::archives::archive_open::AfterCopy>>,
    /// The jobs that run commands of plugins.
    pub(super) plugin_jobs: RefCell<BTreeMap<JobId, super::plugin_command::PluginJob>>,
    /// To run when a job has succeeded, by job.
    pub(super) after_success: RefCell<BTreeMap<JobId, super::OnSuccess>>,
    /// What runs when a job fails (a form that asks again).
    pub(super) after_failure: RefCell<BTreeMap<JobId, super::OnFailure>>,
    /// The unpacks of several archives that are running, by job: they end in
    /// one summary.
    pub(super) unpack_batches: RefCell<BTreeMap<JobId, super::unpack_batch::Member>>,
    /// The jobs that have ended and are not dealt with yet, in their order.
    pub(super) finishing: RefCell<VecDeque<(JobId, lcmd_core::Outcome)>>,
    /// The rows of results lists that the first of them changed are being read.
    pub(super) reading_rows: Cell<bool>,
    /// The reports of the last jobs with problems, oldest first.
    pub(super) problems: RefCell<VecDeque<Rc<Failure>>>,
}

thread_local! {
    static APPLICATIONS: RefCell<Vec<(glib::WeakRef<adw::Application>, Weak<AppJobs>)>> =
        const { RefCell::new(Vec::new()) };
}

impl AppJobs {
    /// The jobs of `application`: made by the first window, found by the others.
    /// The parallelism and the registry (built from `config`) are those of the
    /// first window; later changes arrive through the settings.
    pub(crate) fn for_application(
        application: &adw::Application,
        config: &lcmd_core::Config,
        parallelism: usize,
    ) -> Rc<Self> {
        let found = APPLICATIONS.with_borrow_mut(|list| {
            list.retain(|(app, shared)| app.upgrade().is_some() && shared.strong_count() > 0);
            list.iter()
                .find(|(app, _)| app.upgrade().as_ref() == Some(application))
                .and_then(|(_, shared)| shared.upgrade())
        });
        if let Some(shared) = found {
            return shared;
        }
        let registry = crate::window::build_registry(config);
        // Tests may replace the free space the platform reports.
        #[cfg(test)]
        let platform = Arc::new(super::test_hooks::HookedPlatform);
        #[cfg(not(test))]
        let platform = Arc::new(lcmd_gio::GioPlatform);
        let manager = JobManager::with_services(parallelism, registry.clone(), platform);
        // Job events wake the main loop; nothing polls while no job runs.
        let (wake_tx, wake_rx) = async_channel::bounded::<()>(1);
        let receiver = manager.subscribe_with_wake({
            let wake_tx = wake_tx.clone();
            move || {
                let _ = wake_tx.try_send(());
            }
        });
        let shared = Rc::new(Self {
            app: application.downgrade(),
            manager,
            registry,
            windows: RefCell::new(Vec::new()),
            jobs: RefCell::new(BTreeMap::new()),
            history: RefCell::new(Vec::new()),
            unpack_history: RefCell::new(Vec::new()),
            pack_history: RefCell::new(Vec::new()),
            pattern_history: RefCell::new(Vec::new()),
            announcers: RefCell::new(BTreeMap::new()),
            announce_interval: Cell::new(announce::MIN_INTERVAL),
            questions: RefCell::new(BTreeMap::new()),
            rename_log: RefCell::new(RenameLog::default()),
            rename_jobs: RefCell::default(),
            finishing: RefCell::default(),
            reading_rows: Cell::new(false),
            journal: RefCell::new(lcmd_core::undo::Journal::new()),
            undoing: Cell::new(None),
            checksum_reports: RefCell::new(BTreeMap::new()),
            duplicate_runs: RefCell::new(BTreeMap::new()),
            join_reports: RefCell::new(BTreeMap::new()),
            split_reports: RefCell::new(BTreeMap::new()),
            open_after: RefCell::new(BTreeMap::new()),
            plugin_jobs: RefCell::default(),
            after_success: RefCell::new(BTreeMap::new()),
            after_failure: RefCell::new(BTreeMap::new()),
            unpack_batches: RefCell::default(),
            problems: RefCell::default(),
            pending_questions: RefCell::new(BTreeMap::new()),
        });
        APPLICATIONS.with_borrow_mut(|list| {
            list.push((application.downgrade(), Rc::downgrade(&shared)));
        });
        let weak = Rc::downgrade(&shared);
        glib::spawn_future_local(async move {
            while wake_rx.recv().await.is_ok() {
                let Some(shared) = weak.upgrade() else {
                    return;
                };
                let mut handled = 0;
                for event in receiver.try_iter().take(200) {
                    shared.dispatch(event);
                    handled += 1;
                }
                if handled == 200 {
                    // Maybe more: come back after the main loop had a turn.
                    let _ = wake_tx.try_send(());
                }
            }
        });
        shared
    }

    /// The pattern history of the application (saved once in the session).
    pub(crate) fn pattern_history(&self) -> Vec<lcmd_core::Pattern> {
        self.pattern_history.borrow().clone()
    }

    pub(crate) fn set_pattern_history(&self, history: Vec<lcmd_core::Pattern>) {
        *self.pattern_history.borrow_mut() = history;
    }

    pub(crate) fn pattern_history_edit(&self, edit: impl FnOnce(&mut Vec<lcmd_core::Pattern>)) {
        edit(&mut self.pattern_history.borrow_mut());
    }

    /// The file-system registry every window and job uses.
    pub(crate) fn registry(&self) -> Arc<VfsRegistry> {
        self.registry.clone()
    }

    /// Adds a window's `Operations` (the window is built).
    pub(super) fn register(&self, operations: &Rc<Operations>) {
        self.windows.borrow_mut().push(Rc::downgrade(operations));
    }

    /// Removes a closed window's `Operations`. The jobs go on while another
    /// window is open; with the last window gone they are cancelled.
    pub(super) fn unregister(&self, operations: &Operations) {
        self.windows.borrow_mut().retain(|other| {
            other
                .upgrade()
                .is_some_and(|other| !std::ptr::eq(Rc::as_ptr(&other), operations))
        });
        if self.windows.borrow().is_empty() {
            self.manager.cancel_all();
        }
    }

    /// The number of jobs queued, running or waiting for an answer.
    pub(crate) fn job_count(&self) -> usize {
        self.jobs.borrow().len()
    }

    /// What the jobs are called ("Copy"), oldest first.
    pub(crate) fn job_titles(&self) -> Vec<String> {
        self.jobs
            .borrow()
            .values()
            .map(|job| job.title.clone())
            .collect()
    }

    /// Answers every open question with "abort" and cancels all jobs, before
    /// the application quits.
    pub(crate) fn cancel_for_quit(&self) {
        let open: Vec<_> = self
            .questions
            .borrow()
            .values()
            .filter_map(glib::WeakRef::upgrade)
            .collect();
        self.manager.cancel_all();
        for dialog in open {
            dialog.respond("abort");
        }
    }

    /// [`Self::cancel_for_quit`], then blocks until the jobs have stopped, at
    /// most `limit`. For an end that cannot run the main loop any more.
    pub(crate) fn cancel_and_wait(&self, limit: std::time::Duration) {
        if self.manager.unfinished() == 0 {
            return;
        }
        self.cancel_for_quit();
        let started = std::time::Instant::now();
        while self.manager.unfinished() > 0 && started.elapsed() < limit {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// The `Operations` of the open main windows, oldest first.
    pub(super) fn live_operations(&self) -> Vec<Rc<Operations>> {
        self.windows
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|operations| operations.window.upgrade().is_some())
            .collect()
    }

    /// The `Operations` that handle job `id`: those of the window it was started
    /// from, else of the active main window, else of the oldest open one.
    pub(super) fn operations_for(&self, id: JobId) -> Option<Rc<Operations>> {
        let live = self.live_operations();
        let origin = self
            .jobs
            .borrow()
            .get(&id)
            .and_then(|job| job.origin.upgrade());
        let is_window = |operations: &Rc<Operations>, window: &LcmdWindow| {
            operations.window.upgrade().as_ref() == Some(window)
        };
        if let Some(origin) = origin
            && let Some(found) = live.iter().find(|ops| is_window(ops, &origin))
        {
            return Some(found.clone());
        }
        let active = self
            .app
            .upgrade()
            .and_then(|app| crate::application::main_window(&app));
        if let Some(active) = active
            && let Some(found) = live.iter().find(|ops| is_window(ops, &active))
        {
            return Some(found.clone());
        }
        live.into_iter().next()
    }

    fn dispatch(&self, event: JobEvent) {
        let id = match &event {
            JobEvent::State { id, .. }
            | JobEvent::Progress { id, .. }
            | JobEvent::Question { id, .. } => *id,
        };
        let Some(operations) = self.operations_for(id) else {
            // No window left to show anything: nothing may wait for an answer.
            self.manager.cancel_all();
            if let JobEvent::Question { reply, .. } = event {
                let _ = reply.send(lcmd_core::Answer::Abort);
            }
            return;
        };
        operations.event(event);
    }

    /// Shows the progress window of job `id` over the window that handles it.
    pub(super) fn show_progress_of(&self, id: JobId) {
        if let Some(operations) = self.operations_for(id) {
            operations.show_progress(id);
        }
    }
}

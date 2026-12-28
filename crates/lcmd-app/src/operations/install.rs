use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::ConflictPolicy;

use super::{AppJobs, LcmdWindow, Operations};

impl Operations {
    /// Makes the operations of `window` and registers them with the
    /// application's jobs `shared`.
    pub fn install(window: &LcmdWindow, shared: &Rc<AppJobs>) {
        let operations = Rc::new(Self {
            window: window.downgrade(),
            shared: Rc::clone(shared),
            progress: RefCell::new(None),
            job_rows: RefCell::new(BTreeMap::new()),
            form: glib::WeakRef::new(),
            alert: glib::WeakRef::new(),
            next_count: Cell::new(None),
            next_moved: RefCell::default(),
            next_without_comments: Cell::new(false),
            next_route: RefCell::new(None),
            force_userspace_copy: Cell::new(false),
            start_gate: RefCell::new(None),
            next_show: RefCell::new(None),
            next_archive: RefCell::new(None),
            next_success: RefCell::new(None),
            next_failure: RefCell::new(None),
            #[cfg(test)]
            last_verify: Cell::new(None),
            #[cfg(test)]
            last_follow_symlinks: Cell::new(None),
            #[cfg(test)]
            last_buffer_size: Cell::new(0),
        });
        shared.register(&operations);
        window.install_operations(operations.clone());
        // A closed window may stay alive for a while (something holds a reference
        // to it, and "destroy" comes only with the last one), so closing is
        // what counts; the destroy handler covers a window destroyed otherwise.
        window.connect_close_request({
            let operations = Rc::downgrade(&operations);
            move |window| {
                if let Some(operations) = operations.upgrade() {
                    operations.window_closed(window);
                }
                glib::Propagation::Proceed
            }
        });
        window.connect_destroy({
            let operations = Rc::downgrade(&operations);
            move |window| {
                if let Some(operations) = operations.upgrade() {
                    operations.window_closed(window);
                }
            }
        });
        // A window opened later shows the journal of the others (Undo's label).
        if shared.journal.borrow().last().is_some() {
            operations.journal_changed();
        }
        // This window's job list shows the jobs that are already running.
        operations.render_jobs();
    }

    /// The window is asked to close: if another main window exists, the
    /// questions open over this one move there now, so that closing a dialog
    /// with the window does not answer them (the jobs go on). Over the last
    /// window the question about the jobs being cancelled is asked instead.
    /// True when the dialog that was asked to close is taken care of.
    pub(crate) fn window_closing(self: &Rc<Self>, window: &LcmdWindow) -> bool {
        let other = self
            .shared
            .live_operations()
            .into_iter()
            .find(|other| !Rc::ptr_eq(other, self));
        match other {
            Some(other) => self.move_questions(window, &other) > 0,
            None => !crate::window::quit::may_close(window),
        }
    }

    /// The window was closed: its jobs go on (their questions and notices move
    /// to another window) unless it was the last window, which cancels them.
    fn window_closed(self: &Rc<Self>, window: &LcmdWindow) {
        self.shared.unregister(self);
        // Another main window takes over the questions open over this one (the
        // jobs go on); with none left the questions are answered "abort".
        let successor = self.shared.operations_for(0);
        if let Some(successor) = successor {
            self.move_questions(window, &successor);
        } else {
            let open: Vec<_> = self
                .questions
                .borrow()
                .values()
                .filter_map(glib::WeakRef::upgrade)
                .filter(|dialog| dialog.root().as_ref() == Some(window.upcast_ref::<gtk::Root>()))
                .collect();
            for dialog in open {
                dialog.respond("abort");
            }
        }
        self.close_progress();
        // The other windows list the jobs without this one's rows.
        self.render_all_jobs();
    }

    /// Reads `file_ops.native_copy` now, so a change applies to the next
    /// operation without a restart.
    pub(super) fn native_copy(&self) -> bool {
        !self.force_userspace_copy.get()
            && self
                .window
                .upgrade()
                .is_none_or(|window| window.config_snapshot().file_ops.native_copy)
    }

    /// The conflict policy `file_ops.conflict_policy` preselects in the Copy,
    /// Move and Synchronize dialogs, read when a dialog opens; Copy into a ZIP
    /// or TAR archive has no dialog and follows it.
    pub(super) fn default_policy(&self) -> ConflictPolicy {
        self.window.upgrade().map_or(ConflictPolicy::Ask, |window| {
            ConflictPolicy::parse(&window.config_snapshot().file_ops.conflict_policy)
        })
    }

    /// Applies `file_ops.max_parallel_jobs` to the job queue.
    pub(crate) fn apply_parallelism(&self, jobs: u32) {
        self.manager.set_parallelism(jobs as usize);
    }

    /// Reads `file_ops.buffer_size_kib` now (live), as bytes.
    pub(super) fn buffer_size(&self) -> usize {
        self.window
            .upgrade()
            .map_or(lcmd_core::ops::DEFAULT_BUFFER_SIZE, |window| {
                lcmd_core::ops::clamp_buffer_size(window.config_snapshot().file_ops.buffer_size_kib)
            })
    }

    /// Reads `file_ops.verify_after_copy` now (live), for copies started without
    /// the dialog and as the dialog checkbox's initial state.
    pub(super) fn verify_after_copy(&self) -> bool {
        self.window
            .upgrade()
            .is_some_and(|window| window.config_snapshot().file_ops.verify_after_copy)
    }

    /// Reads `file_ops.follow_symlinks` now (live), for copies started without
    /// the dialog and as the dialog checkbox's initial state.
    pub(super) fn follow_symlinks(&self) -> bool {
        self.window
            .upgrade()
            .is_some_and(|window| window.config_snapshot().file_ops.follow_symlinks)
    }

    pub fn set_history(&self, history: Vec<String>) {
        *self.history.borrow_mut() = history;
    }
    pub fn history(&self) -> Vec<String> {
        self.history.borrow().clone()
    }
    /// The histories of the Unpack and Pack dialogs (most recent first).
    pub fn set_dialog_histories(&self, unpack: Vec<String>, pack: Vec<String>) {
        *self.unpack_history.borrow_mut() = unpack;
        *self.pack_history.borrow_mut() = pack;
    }
    pub fn unpack_history(&self) -> Vec<String> {
        self.unpack_history.borrow().clone()
    }
    pub fn pack_history(&self) -> Vec<String> {
        self.pack_history.borrow().clone()
    }
}

//! The jobs of the commands of plugins (see `plugins::commands`): they are in
//! the job list like any other, with their own progress and no Pause.

use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};

use lcmd_core::plugin_command::{CommandAnswer, PluginCommandRun};
use lcmd_core::{JobId, Outcome, Side};

use super::{Job, JobName, Operations};

/// What is kept about a job that runs a command.
pub(super) struct PluginJob {
    plugin: String,
    answer: Arc<Mutex<Option<CommandAnswer>>>,
}

impl Operations {
    /// Runs a command in the job list, without a progress window.
    pub(crate) fn run_plugin_command(
        self: &Rc<Self>,
        run: PluginCommandRun,
        plugin: &str,
        title: &str,
        side: Side,
    ) {
        let answer = run.answer();
        let id = self.submit_with(
            run,
            JobName::same(title.to_owned()),
            side,
            Vec::new(),
            None,
            true,
            false,
        );
        self.plugin_jobs.borrow_mut().insert(
            id,
            PluginJob {
                plugin: plugin.to_owned(),
                answer,
            },
        );
    }

    /// Cancels the commands of `plugins`, which are being turned off.
    pub(crate) fn cancel_plugin_commands(&self, plugins: &BTreeSet<String>) {
        let ids: Vec<JobId> = self
            .plugin_jobs
            .borrow()
            .iter()
            .filter(|(_, job)| plugins.contains(&job.plugin))
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.manager.cancel(id);
        }
    }

    pub(super) fn is_plugin_job(&self, id: JobId) -> bool {
        self.plugin_jobs.borrow().contains_key(&id)
    }

    /// Carries out what the command answered; `false` when `id` is no command
    /// or did not end well, so that it is reported like any job.
    pub(super) fn plugin_job_finished(&self, id: JobId, job: &Job, outcome: &Outcome) -> bool {
        let Some(command) = self.plugin_jobs.borrow_mut().remove(&id) else {
            return false;
        };
        // The window it was started from, or this one when that is closed.
        let window = job.origin.upgrade().or_else(|| self.window.upgrade());
        // Also when the command failed after its form was accepted.
        if let Some(window) = &window {
            crate::plugins::settings::keep_answers(window);
        }
        if !matches!(outcome, Outcome::Ok) {
            return false;
        }
        let answer = command
            .answer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .unwrap_or_default();
        if let Some(window) = window {
            crate::plugins::commands::show_answer(
                &window,
                job.side,
                &job.directory,
                &job.title,
                answer,
            );
        }
        true
    }
}

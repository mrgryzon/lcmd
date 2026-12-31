//! Undo (Ctrl+Z): files what finished jobs did in the journal ([`lcmd_core::undo`])
//! and reverses the newest entry as a job in the queue.
//!
//! The journal is in memory and belongs to the application, not to a window
//! (one stack for all main windows: Ctrl+Z in any window reverses the newest
//! operation, whichever window did it); it holds the last 20 operations. Moves, renames, moves to the trash, copies and new folders, files
//! and links can be undone; permanent deletes, overwrites, attribute changes and
//! archive operations cannot. A multi-rename batch is reversed by the multi-rename
//! tool's own log.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use gio::prelude::*;
use lcmd_core::undo::{Action, JournalEntry, Step};
use lcmd_core::{Denial, Entry, EntryKey, Location, Outcome, Side};

use super::{Job, JobId, JobName, Operations};
use crate::i18n::{Fill, gettext, ngettext};
use crate::window::LcmdWindow;

/// How long the rows of results lists may take to read after a job; then they only
/// get their new names.
const ROWS_LIMIT: Duration = Duration::from_secs(2);

/// Items as they are now, by where they are.
pub(super) type Rows = HashMap<Location, Entry>;

/// The menu text of the entry that Undo would reverse.
fn menu_label(entry: &JournalEntry) -> String {
    let n = entry.items() as u64;
    match entry.action {
        Action::Move => ngettext("Undo move of 1 item", "Undo move of {n} items", n),
        Action::Rename => ngettext("Undo rename of 1 item", "Undo rename of {n} items", n),
        Action::Trash => ngettext(
            "Undo moving 1 item to the trash",
            "Undo moving {n} items to the trash",
            n,
        ),
        Action::Copy => ngettext("Undo copy of 1 item", "Undo copy of {n} items", n),
        Action::NewFolder => ngettext("Undo new folder", "Undo {n} new folders", n),
        Action::NewFile => ngettext("Undo new file", "Undo {n} new files", n),
        Action::Link => ngettext("Undo new link", "Undo {n} new links", n),
        Action::MultiRename => ngettext(
            "Undo multi-rename of 1 item",
            "Undo multi-rename of {n} items",
            n,
        ),
        Action::TrashExit => gettext("Undo"),
    }
}

/// The name of the finished undo job, as the summary toast shows it.
fn job_title(action: Action) -> String {
    match action {
        // Translators: the result of a finished undo job, followed by a count, e.g. "Move undone · 3 items".
        Action::Move => gettext("Move undone"),
        // Translators: the result of a finished undo job, followed by a count.
        Action::Rename => gettext("Rename undone"),
        // Translators: the result of a finished undo job, followed by a count.
        Action::Trash => gettext("Move to trash undone"),
        // Translators: the result of a finished undo job, followed by a count.
        Action::Copy => gettext("Copy undone"),
        // Translators: the result of a finished undo job, followed by a count.
        Action::NewFolder => gettext("New folder undone"),
        // Translators: the result of a finished undo job, followed by a count.
        Action::NewFile => gettext("New file undone"),
        // Translators: the result of a finished undo job, followed by a count.
        Action::Link => gettext("New link undone"),
        // Translators: the result of a finished undo job, followed by a count.
        Action::MultiRename => gettext("Multi-rename undone"),
        // Never run: there is nothing to reverse.
        Action::TrashExit => gettext("Undo"),
    }
}

/// Replaces the label of the menu item bound to `action` (anywhere below
/// `model`); returns whether the item was found.
fn relabel(model: &gio::MenuModel, action: &str, label: &str) -> bool {
    for index in 0..model.n_items() {
        let bound = model
            .item_attribute_value(index, "action", None)
            .and_then(|value| value.str().map(str::to_owned));
        if bound.as_deref() == Some(action)
            && let Some(menu) = model.downcast_ref::<gio::Menu>()
        {
            let current = model
                .item_attribute_value(index, "label", None)
                .and_then(|value| value.str().map(str::to_owned));
            if current.as_deref() != Some(label) {
                let item = gio::MenuItem::from_model(menu, index);
                item.set_label(Some(label));
                menu.remove(index);
                menu.insert_item(index, &item);
            }
            return true;
        }
        for link in ["submenu", "section"] {
            if let Some(child) = model.item_link(index, link)
                && relabel(&child, action, label)
            {
                return true;
            }
        }
    }
    false
}

impl Operations {
    /// Why Undo is not available now; `None` when it is.
    pub(crate) fn undo_denial(&self) -> Option<Denial> {
        self.journal.borrow().denial()
    }

    /// The id of the newest journal entry; ids only grow.
    pub(crate) fn journal_last_id(&self) -> Option<u64> {
        self.journal.borrow().last().map(|entry| entry.id)
    }

    /// The id of the newest journal entry of `action`.
    pub(crate) fn journal_newest(&self, action: Action) -> Option<u64> {
        self.journal.borrow().newest(action)
    }

    /// What the finished job `id` renamed or moved, from and to, for search results
    /// that list it, and what an undo put back where it was, for results lists that
    /// dropped it.
    fn moved_by(&self, id: JobId, job: &Job) -> (Vec<(Location, Location)>, Vec<Location>) {
        let mut renames = self.rename_undo_moves(id);
        let mut returned = Vec::new();
        if let Some((_, report)) = &job.undo {
            for (step, state) in report.steps().iter().zip(report.states()) {
                if state != lcmd_core::undo::StepState::Done {
                    continue;
                }
                match step {
                    Step::Moved { from, to, .. } => {
                        renames.push((to.clone(), from.clone()));
                        returned.push(from.clone());
                    }
                    Step::Trashed { original, .. } => returned.push(original.clone()),
                    Step::Created { .. } => {}
                }
            }
        }
        renames.extend(job.recorder.moves());
        (renames, returned)
    }

    /// The local items whose rows in results lists the finished job `id` changed:
    /// what [`Self::job_journaled`] needs to know of them.
    fn changed_rows(&self, id: JobId) -> Vec<Location> {
        let Some(window) = self.window.upgrade() else {
            return Vec::new();
        };
        let (renames, returned) = {
            let jobs = self.jobs.borrow();
            let Some(job) = jobs.get(&id) else {
                return Vec::new();
            };
            self.moved_by(id, job)
        };
        let mut wanted = Vec::new();
        if !renames.is_empty() {
            for results in crate::search::search_form::results_locations() {
                let mut rows =
                    crate::panel::results_view::read(&window, &results).unwrap_or_default();
                let asked = RefCell::new(Vec::new());
                lcmd_core::vfs::follow_renames(&mut rows, &renames, |location| {
                    asked.borrow_mut().push(location.clone());
                    None
                });
                wanted.extend(asked.into_inner());
            }
        }
        if !returned.is_empty() {
            wanted.extend(crate::panel::results_view::dropped_rows(&window, &returned));
        }
        // No server is asked: such a row only gets its new name.
        wanted.retain(|location| matches!(location, Location::Local(_)));
        wanted
    }

    /// Deals with the finished jobs one after the other. The rows of results lists
    /// that a job changed are read on a worker thread first (the disk may not
    /// answer); what ended after it waits, as it may be about the same items.
    pub(super) fn finish_in_order(self: &Rc<Self>, id: JobId, outcome: Outcome) {
        self.finishing.borrow_mut().push_back((id, outcome));
        if !self.reading_rows.get() {
            self.finish_next();
        }
    }

    fn finish_next(self: &Rc<Self>) {
        loop {
            let Some((id, outcome)) = self.finishing.borrow_mut().pop_front() else {
                return;
            };
            let this = self.operations_for(id).unwrap_or_else(|| self.clone());
            let wanted = this.changed_rows(id);
            if wanted.is_empty() {
                this.finished(id, &outcome, &Rows::new());
                continue;
            }
            self.reading_rows.set(true);
            let registry = self.registry.clone();
            let reading = gio::spawn_blocking(move || {
                wanted
                    .into_iter()
                    .filter_map(|location| {
                        let row = registry.resolve(&location).stat(&location).ok()?;
                        Some((location, row))
                    })
                    .collect::<Rows>()
            });
            glib::spawn_future_local(async move {
                let rows = glib::future_with_timeout(ROWS_LIMIT, reading).await;
                let rows = rows.ok().and_then(Result::ok).unwrap_or_default();
                this.reading_rows.set(false);
                // The window may have been closed meanwhile.
                let current = this.operations_for(id).unwrap_or_else(|| this.clone());
                current.finished(id, &outcome, &rows);
                current.finish_next();
            });
            return;
        }
    }

    /// Files what a finished job recorded, and settles the journal after an undo job.
    /// `rows` are the [`Self::changed_rows`] as they are now.
    ///
    /// Returns the journal entry of a move, rename or move to the trash, for
    /// the Undo button of the job's message.
    pub(super) fn job_journaled(&self, id: JobId, job: &Job, rows: &Rows) -> Option<u64> {
        let mut filed = None;
        let mut changed = false;
        let (renames, returned) = self.moved_by(id, job);
        if let Some((entry, report)) = &job.undo {
            self.journal.borrow_mut().settle(*entry, report);
            if self.undoing.get() == Some(id) {
                self.undoing.set(None);
            }
            changed = true;
        }
        // What left the trash cannot be restored by an older entry any more.
        let gone = job.recorder.take_gone();
        changed |= !gone.is_empty() && self.journal.borrow_mut().forget_trashed(&gone);
        // Nor can one be reversed whose result this job replaced: before its
        // own steps are filed.
        let replaced = job.recorder.take_replaced();
        changed |= !replaced.is_empty() && self.journal.borrow_mut().forget_replaced(&replaced);
        if let Some((action, steps)) = job.recorder.take() {
            let entry = self.journal.borrow_mut().push(action, steps);
            filed =
                entry.filter(|_| matches!(action, Action::Move | Action::Rename | Action::Trash));
            changed = true;
        }
        if changed {
            self.journal_changed();
        }
        self.results_follow_renames(&renames, rows);
        if !returned.is_empty() {
            self.results_take_back(&returned, job.origin.upgrade().as_ref(), rows);
        }
        filed
    }

    /// The Undo button of a finished job's message: reverses the journal entry
    /// `entry` as Ctrl+Z does, and no other. When something came after it, or it
    /// is undone already or can no longer be, only says so.
    pub(crate) fn undo_entry(self: &Rc<Self>, entry: u64) {
        let (latest, known, undone) = {
            let journal = self.journal.borrow();
            (
                journal.last().is_some_and(|last| last.id == entry),
                journal.entry(entry).is_some(),
                journal.was_undone(entry),
            )
        };
        if latest {
            self.undo();
        } else if let Some(window) = self.window.upgrade() {
            window.notify(crate::window::notice::Notice::new(if known {
                gettext("Not undone: there are newer operations. Undo those first")
            } else if undone {
                gettext("This is undone already")
            } else {
                gettext("This can no longer be undone")
            }));
        }
    }

    /// After a move by drop or paste: the results lists shown in any window
    /// drop the rows of what has gone, as they do after Move (F6).
    pub(super) fn results_drop_moved(&self, moved: &[Location]) {
        if moved.is_empty() {
            return;
        }
        for operations in self.live_operations() {
            let Some(window) = operations.window.upgrade() else {
                continue;
            };
            for side in [Side::Left, Side::Right] {
                let shown = window.location(side);
                if crate::panel::results_view::origin(&shown).is_none() {
                    continue;
                }
                let keys: Vec<EntryKey> =
                    if let Some(root) = crate::tools::branch_view::root(&shown) {
                        // Scanned again as a whole: no keys needed.
                        if !any_below(moved, &root) {
                            continue;
                        }
                        Vec::new()
                    } else {
                        let keys: Vec<EntryKey> = if crate::tools::usage_view::is_usage(&shown) {
                            // An item of any folder of the tree, by its location.
                            moved
                                .iter()
                                .map(|location| EntryKey {
                                    location: location.clone(),
                                    name: std::ffi::OsString::new(),
                                })
                                .collect()
                        } else {
                            let moved: HashSet<&Location> = moved.iter().collect();
                            crate::panel::results_view::read(&window, &shown)
                                .unwrap_or_default()
                                .iter()
                                .filter(|row| moved.contains(&row.location))
                                .map(lcmd_core::Entry::key)
                                .collect()
                        };
                        if keys.is_empty() {
                            continue;
                        }
                        keys
                    };
                window.refresh_virtual_after_operation(side, &shown, &keys);
            }
        }
    }

    /// After an undo: results lists show the returned items again, and the
    /// cursor of the results panel it was asked in goes to the first of them.
    fn results_take_back(
        &self,
        returned: &[Location],
        origin: Option<&LcmdWindow>,
        looked_up: &Rows,
    ) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let restored = crate::panel::results_view::bring_back(&window, returned, looked_up);
        for list in &restored {
            crate::tools::duplicates_view::rows_put_back(list);
        }
        let usage = crate::tools::usage_view::restored(returned);
        crate::panel::results_check::items_returned();
        for list in &restored {
            crate::panel::results_check::refresh_tabs(list);
        }
        for operations in self.live_operations() {
            let Some(window) = operations.window.upgrade() else {
                continue;
            };
            for side in [Side::Left, Side::Right] {
                let shown = window.location(side);
                if (usage && crate::tools::usage_view::is_usage(&shown))
                    || crate::tools::branch_view::root(&shown)
                        .is_some_and(|root| any_below(returned, &root))
                {
                    window.refresh_shown(&shown);
                }
            }
        }
        if let Some(window) = origin {
            select_returned(window, returned);
        }
    }

    /// Lists renamed items under their new names in search results, which are
    /// a snapshot that nothing else brings up to date.
    fn results_follow_renames(&self, renames: &[(Location, Location)], rows: &Rows) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        if renames.is_empty() {
            return;
        }
        let registry = window.registry();
        for results in crate::search::search_form::results_locations() {
            let mut entries = Vec::new();
            let listed = registry.resolve(&results).read_dir(
                &results,
                &lcmd_core::CancelToken::default(),
                &mut |batch| entries.extend(batch),
            );
            let changed = listed.is_ok()
                && lcmd_core::vfs::follow_renames(&mut entries, renames, |location| {
                    // Without it the entry only gets its new name.
                    rows.get(location).cloned()
                });
            if !changed {
                continue;
            }
            registry.register(
                results.clone(),
                std::sync::Arc::new(lcmd_core::MemoryVfs::new(entries)),
            );
            crate::panel::results_check::refresh_tabs(&results);
        }
    }

    /// Files a step recorded outside a job (a new file made by a dialog).
    pub(crate) fn record_step(&self, action: Action, step: Option<Step>) {
        if let Some(step) = step {
            self.journal.borrow_mut().push(action, vec![step]);
            self.journal_changed();
        }
    }

    /// Updates what depends on the journal: whether the Undo action is enabled
    /// (with the reason as tooltip) and the text of its menu item.
    pub(crate) fn journal_changed(&self) {
        let label = self
            .journal
            .borrow()
            .last()
            .map_or_else(|| gettext("Undo"), menu_label);
        // Every window shows the one journal.
        for operations in self.live_operations() {
            let Some(window) = operations.window.upgrade() else {
                continue;
            };
            if let Some(model) = window.imp_main_menu_model() {
                // A removal from the settings newer than the journal is what
                // Undo takes back; it has its own toast to name it.
                if window.removal_is_newest() {
                    relabel(&model, "win.undo", &gettext("Undo"));
                } else {
                    relabel(&model, "win.undo", &label);
                }
            }
            window.refresh_policy_actions();
        }
    }

    /// Ctrl+Z: reverses the newest operation that can still be undone.
    pub fn undo(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        if let Some(denial) = self.undo_denial() {
            window.show_denial(&denial);
            return;
        }
        if self.undoing.get().is_some() {
            window.notify(crate::window::notice::Notice::new(gettext(
                "An undo is already running",
            )));
            return;
        }
        let Some((action, items)) = self
            .journal
            .borrow()
            .last()
            .map(|entry| (entry.action, entry.items()))
        else {
            return;
        };
        if action == Action::TrashExit {
            self.say_trash_exit_stays(&window);
            return;
        }
        if action == Action::MultiRename {
            self.undo_multi_rename_entry(&window);
            return;
        }
        let Some((entry, operation, report)) = self.journal.borrow().undo_last() else {
            return;
        };
        self.next_count.set(Some(items));
        let id = self.submit_with(
            operation,
            JobName::new(gettext("Undo"), job_title(action)),
            window.active(),
            Vec::new(),
            None,
            true,
            false,
        );
        if let Some(job) = self.jobs.borrow_mut().get_mut(&id) {
            job.undo = Some((entry, report));
            self.undoing.set(Some(id));
        }
        self.show_progress_later(id);
    }

    /// The newest entry is a restore or a move out of the trash: says that it
    /// cannot be undone, and what Undo does next, instead of doing that at
    /// once.
    fn say_trash_exit_stays(&self, window: &crate::window::LcmdWindow) {
        self.journal.borrow_mut().forget_last(Action::TrashExit);
        self.journal_changed();
        let next = self.journal.borrow().last().map(menu_label);
        let message = match next {
            // Translators: {action} is the text of the Undo menu item, such as "Undo copy of 2 items".
            Some(action) => gettext(
                "Restoring or moving out of the trash cannot be undone. Undo again for “{action}”.",
            )
            .fill(&[("action", &action)]),
            None => gettext("Restoring or moving out of the trash cannot be undone"),
        };
        window.notify(
            crate::window::notice::Notice::new(message)
                .high()
                .timeout(8),
        );
    }

    /// The newest entry is a multi-rename batch: the tool's log reverses it when
    /// it is still the log's newest batch, else the entry is stale.
    fn undo_multi_rename_entry(self: &Rc<Self>, window: &crate::window::LcmdWindow) {
        let current = {
            let log = self.rename_log.borrow();
            let journal = self.journal.borrow();
            match (log.last_record(), journal.last()) {
                (Some(record), Some(entry)) => entry.is_multi_rename(&record.changes),
                _ => false,
            }
        };
        let message = if current {
            self.start_rename_undo(true, None).err()
        } else {
            self.journal.borrow_mut().forget_last(Action::MultiRename);
            self.journal_changed();
            Some(gettext("That multi-rename was already undone"))
        };
        if let Some(message) = message {
            window.notify(crate::window::notice::Notice::new(message));
        }
    }
}

/// Whether one of `locations` lies below `root`.
fn any_below(locations: &[Location], root: &Location) -> bool {
    locations.iter().any(|location| {
        std::iter::successors(Some(location.clone()), lcmd_core::parent_location)
            .any(|folder| folder == *root)
    })
}

/// Puts the cursor on the first of the `returned` items that a results panel
/// shows, the active one first.
fn select_returned(window: &LcmdWindow, returned: &[Location]) {
    for side in [window.active(), window.active().other()] {
        let shown = window.location(side);
        if crate::panel::results_view::origin(&shown).is_none() {
            continue;
        }
        let found = if crate::tools::branch_view::is_branch(&shown) {
            // Read again in the background; it is found when it is listed.
            returned.last().cloned()
        } else {
            let rows: HashSet<Location> = crate::panel::results_view::read(window, &shown)
                .unwrap_or_default()
                .into_iter()
                .map(|row| row.location)
                .collect();
            // The journal has the last item first.
            returned
                .iter()
                .rev()
                .find(|location| rows.contains(location))
                .cloned()
        };
        if let Some(location) = found {
            window.select_job_result(side, location);
            return;
        }
    }
}

#[cfg(test)]
impl Operations {
    /// How many items Undo would reverse.
    pub(crate) fn test_undo_items(&self) -> Option<usize> {
        self.journal.borrow().last().map(JournalEntry::items)
    }

    /// Clicks the button `label` of the form the last command opened.
    pub(crate) fn test_submit_form(&self, label: &str) {
        let form = self.form.upgrade().expect("dialog");
        super::click(&super::descendants(&form), label).expect("button");
    }
}

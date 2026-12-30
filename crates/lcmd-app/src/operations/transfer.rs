use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use crate::archives::archive_open::AfterCopy;
use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::{
    ConflictPolicy, CopyOptions, Entry, EntryKey, JobId, JobProgress, JobState, Location, Mask,
    Operation, Side,
};
use libadwaita as adw;

use super::destination::{Confirmation, show_live};
use super::job_route::RouteText;
use super::{
    AllSkipped, COPY_POLICIES, Gated, Job, JobName, Operations, ShowTarget, Transfer,
    conflict_policy_dropdown, mask_selection, missing_folder, resolve_mask_target,
    resolve_transfer_target, select_policy, selected_policy, transfer_default, verified_title,
};
use crate::dialogs::history_entry::{HistoryEntry, remember};
use crate::dialogs::question_dialog::wrapping_check;
use crate::i18n::{Fill, gettext, ngettext};
use crate::places::navigation::{LOCAL_ANSWER, answer_within};

/// The names of a copy or move started without its dialog.
fn transfer_name(moving: bool, verify: bool) -> JobName {
    let action = if moving {
        gettext("Move")
    } else {
        gettext("Copy")
    };
    let result = if verify {
        verified_title(moving)
    } else if moving {
        // Translators: the result of a finished move job, followed by a count, e.g. "Moved items · 3 items".
        gettext("Moved items")
    } else {
        // Translators: the result of a finished copy job, followed by a count, e.g. "Copied items · 3 items".
        gettext("Copied items")
    };
    JobName::new(action, result)
}

/// What the message of a copy, move or delete starts with when the user
/// skipped everything it was given.
fn nothing_done_title(kind: lcmd_core::jobs::JobKind) -> String {
    match kind {
        // Translators: the result of a copy job whose items the user all skipped, followed by a count, e.g. "Nothing copied · 1 skipped (a)".
        lcmd_core::jobs::JobKind::Copy => gettext("Nothing copied"),
        // Translators: the result of a move job whose items the user all skipped, followed by a count, e.g. "Nothing moved · 1 skipped (a)".
        lcmd_core::jobs::JobKind::Move => gettext("Nothing moved"),
        lcmd_core::jobs::JobKind::Delete {
            mode: lcmd_core::jobs::DeleteMode::Trash,
            // Translators: the result of a move to the trash whose items the user all skipped, followed by a count, e.g. "Nothing moved to the trash · 1 skipped (a)".
        } => gettext("Nothing moved to the trash"),
        // Translators: the result of a delete job whose items the user all skipped, followed by a count, e.g. "Nothing deleted · 1 skipped (a)".
        _ => gettext("Nothing deleted"),
    }
}

/// What [`resolve_mask_target`] makes of the typed destination.
type TypedMask = Option<Result<(Location, String), String>>;

impl Operations {
    pub(crate) fn transfer_locations(
        self: &Rc<Self>,
        sources: Vec<Location>,
        destination: Location,
        moving: bool,
        side: Side,
    ) {
        self.transfer_as(sources, destination, moving, Some(side), true, true);
    }

    /// Copies or moves `sources` into `destination` with the normal job
    /// (conflict questions, undo). `side` is the panel that shows the
    /// destination, whose file system the policy asks; without one (a user
    /// command script naming another folder) only local and remote
    /// destinations are accepted and the job checks the rest. Without a panel
    /// `is_dir` says whether the destination is a folder, which the caller
    /// looks up off the main thread; a panel's is one.
    pub(crate) fn transfer_to(
        self: &Rc<Self>,
        sources: Vec<Location>,
        destination: Location,
        moving: bool,
        panel: Option<Side>,
        is_dir: bool,
    ) {
        self.transfer_as(sources, destination, moving, panel, false, is_dir);
    }

    /// [`Self::transfer_to`]; with `duplicate`, a copy of an item into its own
    /// folder gets a free name instead of a question (paste and drop).
    fn transfer_as(
        self: &Rc<Self>,
        sources: Vec<Location>,
        destination: Location,
        moving: bool,
        panel: Option<Side>,
        duplicate: bool,
        is_dir: bool,
    ) {
        if sources.is_empty() {
            return;
        }
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let side = panel.unwrap_or_else(|| window.active());
        if panel.is_none() && !matches!(destination, Location::Local(_) | Location::Remote { .. }) {
            window.notify(crate::window::notice::Notice::new(gettext(
                "Items can be copied or moved only into a local or remote folder here",
            )));
            return;
        }
        if matches!(destination, Location::Archive { .. }) && !self.changed_in_place(side) {
            self.add_pasted(&window, sources, &destination, moving, side);
            return;
        }
        // The destination panel's file system decides. Until its info is known only the structural
        // kinds (local, remote) are accepted. A results list is no file system: a folder of one of
        // its rows is such a kind.
        let real_folder_of_a_list = !matches!(destination, Location::Virtual { .. })
            && panel.is_some_and(|side| matches!(window.location(side), Location::Virtual { .. }));
        match panel
            .filter(|_| !real_folder_of_a_list)
            .and_then(|side| window.panel_fs_info(side))
        {
            Some(info) => {
                let op = if moving {
                    lcmd_core::FsOperation::Move
                } else {
                    lcmd_core::FsOperation::Copy
                };
                if let Err(denial) =
                    lcmd_core::policy::check(op, &lcmd_core::OpContext::new().target(&info))
                {
                    window.show_denial(&denial);
                    return;
                }
            }
            None if !matches!(destination, Location::Local(_) | Location::Remote { .. }) => {
                return;
            }
            None => {}
        }
        let directory_target = (sources.len() > 1
            && matches!(destination, Location::Remote { .. }))
        .then(|| destination.clone());
        let native_copy = self.native_copy();
        let verify = self.verify_after_copy();
        let follow_symlinks = self.follow_symlinks();
        let buffer_size = self.buffer_size();
        #[cfg(test)]
        {
            self.last_verify.set(Some(verify));
            self.last_follow_symlinks.set(Some(follow_symlinks));
            self.last_buffer_size.set(buffer_size);
        }
        let name = transfer_name(moving, verify);
        // The completion message counts the items: no panel row stands for them.
        self.next_count.set(Some(sources.len()));
        // A panel shows the destination, or the drop was on a folder: it is
        // one. Else the caller looked, off this thread (`is_dir`).
        let is_dir = panel.is_some() || is_dir;
        self.show_after(Some(ShowTarget::transfer(&sources, &destination, is_dir)));
        if moving {
            self.next_moved.replace(sources.clone());
            self.submit(
                Transfer {
                    operation: {
                        let mut op = lcmd_core::Move::new(sources, destination);
                        op.options.copy_options.native_copy = native_copy;
                        op.options.copy_options.verify = verify;
                        op.options.copy_options.follow_symlinks = follow_symlinks;
                        op.options.copy_options.buffer_size = buffer_size;
                        op
                    },
                    directory_target,
                },
                name,
                side,
                Vec::new(),
                None,
                true,
            );
        } else {
            self.submit(
                Transfer {
                    operation: {
                        let mut op = lcmd_core::Copy::new(sources, destination);
                        op.options.duplicate_in_place = duplicate;
                        op.options.native_copy = native_copy;
                        op.options.verify = verify;
                        op.options.follow_symlinks = follow_symlinks;
                        op.options.buffer_size = buffer_size;
                        op
                    },
                    directory_target,
                },
                name,
                side,
                Vec::new(),
                None,
                true,
            );
        }
    }

    /// Pastes or drops `sources` into an archive that is rewritten as a whole:
    /// what Copy (F5) into it does, with the same refusals. Whether the archive
    /// can be changed is read from the file, which is therefore asked first off
    /// the main thread.
    fn add_pasted(
        self: &Rc<Self>,
        window: &crate::window::LcmdWindow,
        sources: Vec<Location>,
        destination: &Location,
        moving: bool,
        side: Side,
    ) {
        let Some(info) = window.panel_fs_info(side) else {
            return;
        };
        let operations = Rc::clone(self);
        let destination = destination.clone();
        let container = lcmd_core::ops::archive::archive_container(&destination)
            .map(|(container, _)| container.to_path_buf());
        crate::launch::slow_lookup::after_lookup(
            window,
            Some(format!("paste into {destination} {sources:?}")),
            &gettext("Pasting…"),
            move || {
                if let Some(container) = container {
                    lcmd_core::vfs::archive::update_refusal(&container);
                }
            },
            move |window, ()| {
                if let Some(denial) = crate::operations::policy_ui::add_to_archive_denial(
                    &window.registry(),
                    &sources,
                    moving,
                    &destination,
                    &info,
                ) {
                    window.show_denial(&denial);
                    return;
                }
                // Asks, as every paste and drop does.
                operations.add_to_archive(
                    sources,
                    &destination,
                    side,
                    Vec::new(),
                    ConflictPolicy::Ask,
                );
            },
        );
    }

    /// Submits the job that adds the local `sources` to the ZIP or TAR archive
    /// folder `destination`; `policy` is for names that are taken there.
    fn add_to_archive(
        self: &Rc<Self>,
        sources: Vec<Location>,
        destination: &Location,
        side: Side,
        keys: Vec<EntryKey>,
        policy: ConflictPolicy,
    ) {
        let Some((archive, directory)) = lcmd_core::ops::archive::archive_container(destination)
        else {
            return;
        };
        self.show_after(Some(ShowTarget {
            directory: destination.clone(),
            select: None,
        }));
        *self.next_archive.borrow_mut() = Some(archive.to_path_buf());
        self.next_count.set(Some(sources.len()));
        self.submit(
            lcmd_core::AddToArchive::new(archive, sources, directory.to_path_buf())
                .with_conflict_policy(policy),
            // Translators: the result of packing into an archive that exists;
            // the number of items follows it, as in "Added to archive · 3 items".
            JobName::new(gettext("Pack"), gettext("Added to archive")),
            side,
            keys,
            None,
            true,
        );
    }

    /// Extracts the archive member `entry` into the existing folder `dir` with
    /// the ordinary copy job (progress, cancel, passwords, the extraction
    /// checks) and opens the extracted file when it succeeds. Nothing is journaled for
    /// undo and a success shows no toast.
    pub(crate) fn extract_for_open(
        self: &Rc<Self>,
        entry: &lcmd_core::Entry,
        dir: &Path,
        side: Side,
        opener: crate::archives::archive_open::Opener,
        asked: bool,
    ) {
        let copy = lcmd_core::Copy::new(vec![entry.location.clone()], Location::local(dir));
        let pending = crate::archives::archive_open::Pending {
            entry: entry.clone(),
            dir: dir.to_path_buf(),
            opener,
            asked,
        };
        self.submit_for_open(copy, dir, side, AfterCopy::One(Box::new(pending)));
    }

    /// [`Operations::extract_for_open`] for several files of servers: one job
    /// copies them all.
    pub(crate) fn copy_several_for_open(
        self: &Rc<Self>,
        side: Side,
        several: crate::archives::archive_open::Several,
    ) {
        let sources = several
            .entries
            .iter()
            .map(|entry| entry.location.clone())
            .collect();
        let dir = several.dir.clone();
        let mut copy = lcmd_core::Copy::new(sources, Location::local(&dir));
        // Two files of one name both arrive, without a question.
        copy.options.conflict_policy = lcmd_core::ConflictPolicy::AutoRename;
        self.submit_for_open(copy, &dir, side, AfterCopy::Several(several));
    }

    /// Submits `operation`, which copies into `dir` what `after` then opens.
    fn submit_for_open(
        self: &Rc<Self>,
        mut operation: lcmd_core::Copy,
        dir: &Path,
        side: Side,
        after: AfterCopy,
    ) {
        operation.options.buffer_size = self.buffer_size();
        let from_server = operation
            .sources
            .iter()
            .all(|source| matches!(source, Location::Remote { .. }));
        // What is opened is the file a link leads to, not a link.
        operation.options.follow_symlinks = from_server;
        let name = if from_server {
            // Translators: the name of the job that copies a file of a server to open it, in toasts such as "{title} failed: {error}".
            gettext("Opening from server")
        } else {
            // Translators: the name of the job that extracts a file from an archive to open it, in toasts such as "{title} failed: {error}".
            gettext("Opening from archive")
        };
        // Nothing but the file goes to the temporary folder: no comment file.
        self.next_without_comments.set(true);
        let id = self.submit_with(
            Transfer {
                operation,
                directory_target: None,
            },
            JobName::same(name),
            side,
            Vec::new(),
            None,
            false,
            true,
        );
        if id == 0 {
            let _ = std::fs::remove_dir_all(dir);
            return;
        }
        if let Some(job) = self.jobs.borrow_mut().get_mut(&id) {
            // A copy into a temporary folder is not something to undo.
            job.recorder = lcmd_core::undo::UndoRecorder::new();
        }
        self.open_after.borrow_mut().insert(id, after);
    }

    /// Runs `done` when the next submitted job has succeeded without skipping
    /// anything; `None` takes back what no job has claimed.
    pub(crate) fn after_next_success(&self, done: Option<super::OnSuccess>) {
        *self.next_success.borrow_mut() = done;
    }

    /// Runs `failed` with the reason when the next submitted job fails.
    pub(super) fn after_next_failure(&self, failed: super::OnFailure) {
        *self.next_failure.borrow_mut() = Some(failed);
    }

    /// Sets where Show leads for the next submitted job.
    pub(super) fn show_after(&self, target: Option<ShowTarget>) {
        *self.next_show.borrow_mut() = target;
    }

    pub(super) fn submit(
        self: &Rc<Self>,
        operation: impl Operation + 'static,
        name: JobName,
        side: Side,
        keys: Vec<EntryKey>,
        select: Option<Location>,
        background: bool,
    ) {
        self.submit_with(operation, name, side, keys, select, background, false);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn submit_with(
        self: &Rc<Self>,
        operation: impl Operation + 'static,
        name: JobName,
        side: Side,
        keys: Vec<EntryKey>,
        select: Option<Location>,
        background: bool,
        quiet_success: bool,
    ) -> JobId {
        let show = self.next_show.borrow_mut().take();
        let archive = self.next_archive.borrow_mut().take();
        let count = self.next_count.take();
        let moved = self.next_moved.take();
        let Some(window) = self.window.upgrade() else {
            return 0;
        };
        let mut operation = operation;
        let says_progress = matches!(
            operation.kind(),
            lcmd_core::jobs::JobKind::Undo
                | lcmd_core::jobs::JobKind::Restore
                | lcmd_core::jobs::JobKind::MultiRename
        );
        let route = self
            .next_route
            .borrow_mut()
            .take()
            .or_else(|| operation.route());
        let skips_are_answers = matches!(
            operation.kind(),
            lcmd_core::jobs::JobKind::Copy
                | lcmd_core::jobs::JobKind::Move
                | lcmd_core::jobs::JobKind::Delete { .. }
        ) && !route
            .iter()
            .map(|route| &route.source)
            .chain(keys.iter().map(|key| &key.location))
            .any(|source| matches!(source, Location::Archive { .. }));
        let all_skipped = skips_are_answers.then(|| AllSkipped {
            sources: operation.sources().to_vec(),
            title: nothing_done_title(operation.kind()),
        });
        let recorder = lcmd_core::undo::UndoRecorder::new();
        // Comments follow the files of copies, moves, renames and deletes.
        if !self.next_without_comments.take()
            && let Some(sync) =
                lcmd_core::comments::CommentSync::from_config(&window.config_snapshot().comments)
        {
            operation.set_comment_sync(sync);
        }
        let mut operation = Gated {
            inner: operation,
            gate: self.start_gate.borrow().clone(),
            recorder: recorder.clone(),
        };
        operation.set_undo(recorder.clone());
        let id = self.manager.submit(operation);
        if let Some(done) = self.next_success.borrow_mut().take() {
            self.after_success.borrow_mut().insert(id, done);
        }
        if let Some(failed) = self.next_failure.borrow_mut().take() {
            self.after_failure.borrow_mut().insert(id, failed);
        }
        let destination = route.as_ref().and_then(|route| route.destination.clone());
        let marks = window.operation_marks(side, &keys);
        self.jobs.borrow_mut().insert(
            id,
            Job {
                origin: window.downgrade(),
                title: name.action,
                result_title: name.result,
                side,
                directory: window.location(side),
                keys,
                moved,
                marks,
                select,
                progress: JobProgress::default(),
                paused: false,
                state: JobState::Queued,
                sync_roots: None,
                quiet_success,
                renames: false,
                escape_cancels: false,
                skips_are_answers,
                all_skipped,
                started: Instant::now(),
                advanced: Instant::now(),
                destination,
                show,
                archive,
                recorder,
                undo: None,
                count,
                says_progress,
                route: route.as_ref().map(RouteText::of),
                reveal: None,
            },
        );
        self.render_all_jobs();
        if !background {
            self.show_progress(id);
        }
        id
    }

    pub(crate) fn synchronize(
        self: &Rc<Self>,
        steps: Vec<lcmd_core::SyncStep>,
        roots: (Location, Location),
        files: u64,
        bytes: u64,
    ) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let side = window.active();
        let rows = lcmd_core::SyncStep::rows(&steps);
        let roots_shown = roots.clone();
        let recorder = lcmd_core::undo::UndoRecorder::new();
        let id = self.manager.submit(Gated {
            inner: lcmd_core::SyncRun::new(steps, roots.clone(), files, bytes),
            gate: None,
            recorder: recorder.clone(),
        });
        self.jobs.borrow_mut().insert(
            id,
            Job {
                origin: window.downgrade(),
                title: gettext("Synchronize folders"),
                // Translators: the result of a finished synchronization job.
                result_title: gettext("Synchronized folders"),
                side,
                directory: window.location(side),
                keys: Vec::new(),
                moved: Vec::new(),
                marks: Vec::new(),
                select: None,
                progress: JobProgress::default(),
                paused: false,
                state: JobState::Queued,
                sync_roots: Some(roots),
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
                recorder,
                undo: None,
                count: Some(rows),
                says_progress: false,
                route: Some(RouteText::between(&roots_shown.0, &roots_shown.1)),
                reveal: None,
            },
        );
        self.render_all_jobs();
        self.show_progress(id);
    }

    /// Copy (F5) or Move (F6) of the active panel: the box, or at once to the
    /// folder of the other panel where the user switched the box off.
    pub fn transfer(self: &Rc<Self>, moving: bool) {
        self.start_transfer(moving, false);
    }

    /// The same with the box, whatever the settings say.
    pub fn transfer_with_options(self: &Rc<Self>, moving: bool) {
        self.start_transfer(moving, true);
    }

    #[allow(clippy::too_many_lines)]
    fn start_transfer(self: &Rc<Self>, moving: bool, with_box: bool) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let side = window.active();
        let mut entries = window.operation_entries(side);
        // A copy keeps them: from a branch view it also flattens what is marked.
        if moving {
            entries = crate::window::without_nested(entries);
        }
        if entries.is_empty() {
            return;
        }
        let destination = window.location(side.other());
        // The policy (file systems of both panels) decides, with the reason.
        if self.refuse(
            &window,
            if moving { "move" } else { "copy" },
            &if moving {
                vec![destination.clone(), window.location(side)]
            } else {
                vec![destination.clone()]
            },
        ) {
            return;
        }
        // Folders among files that would have to be deleted here afterwards.
        if moving && let Some(denial) = window.folders_kept_denial(side, &entries, true) {
            window.show_denial(&denial);
            return;
        }
        if lcmd_core::ops::archive::archive_container(&destination).is_some()
            && !self.changed_in_place(side.other())
        {
            // Structural fallbacks for panels whose info is not known yet; the
            // policy refused these with a reason otherwise.
            if moving {
                return;
            }
            let sources = entries
                .iter()
                .map(|entry| entry.location.clone())
                .collect::<Vec<_>>();
            if !sources
                .iter()
                .all(|source| matches!(source, Location::Local(_)))
            {
                return;
            }
            let keys = entries.iter().map(|entry| entry.key()).collect();
            // There is no dialog to choose in: the preference holds.
            self.add_to_archive(sources, &destination, side, keys, self.default_policy());
            return;
        }
        // Structural: the dialog below needs a local or remote destination, or
        // an archive changed in place (the policy has no say about virtual
        // folders whose info is unknown).
        let in_place_target = self.changed_in_place(side.other());
        if !matches!(destination, Location::Local(_) | Location::Remote { .. }) && !in_place_target
        {
            return;
        }
        if moving
            && matches!(window.location(side), Location::Archive { .. })
            && !self.changed_in_place(side)
        {
            return;
        }
        let base = transfer_base(&window.location(side), &destination);
        // Whether the items could go to the other panel's folder with nothing
        // left to say: that folder is on screen, it is another one than the
        // items are in, and no archive is read or written.
        let other_on_screen = window.layout().shown_side().is_none()
            && crate::viewer::viewer_integration::quick_view_side(&window) != Some(side.other());
        let source = window.location(side);
        let can_go_at_once = other_on_screen
            && matches!(destination, Location::Local(_) | Location::Remote { .. })
            && !matches!(source, Location::Archive { .. })
            && source != destination
            && !entries.iter().any(|entry| {
                lcmd_core::parent_location(&entry.location).as_ref() == Some(&destination)
            });
        let config = window.config_snapshot();
        let asks = if moving {
            config.file_ops.confirm_move
        } else {
            config.file_ops.confirm_copy
        };
        if can_go_at_once && !asks && !with_box {
            self.transfer_at_once(moving, side, entries, destination);
            return;
        }
        // The box offers to stop asking only where that would have meant
        // something.
        let offer_to_stop_asking = asks && can_go_at_once;
        self.transfer_box(
            &window,
            moving,
            side,
            entries,
            destination,
            base,
            offer_to_stop_asking,
        );
    }

    /// Copies or moves `entries` into `destination`, the folder of the other
    /// panel, with the options of the settings. The folder is looked at first,
    /// off this thread; when it is gone, or does not answer in time, the box
    /// opens instead, which says why and waits.
    #[allow(clippy::needless_pass_by_value)]
    fn transfer_at_once(
        self: &Rc<Self>,
        moving: bool,
        side: Side,
        entries: Vec<Arc<Entry>>,
        destination: Location,
    ) {
        let options = CopyOptions {
            preserve_permissions: true,
            preserve_times: true,
            verify: self.verify_after_copy(),
            follow_symlinks: self.follow_symlinks(),
            conflict_policy: self.default_policy(),
            native_copy: self.native_copy(),
            buffer_size: self.buffer_size(),
            ..CopyOptions::default()
        };
        #[cfg(test)]
        {
            self.last_verify.set(Some(options.verify));
            self.last_follow_symlinks.set(Some(options.follow_symlinks));
            self.last_buffer_size.set(options.buffer_size);
        }
        // What the box proposes: the folder itself, or for one item moved to a
        // server its path there.
        let target = match &destination {
            Location::Local(_) => destination.clone(),
            _ => transfer_default(&destination, moving, &entries[0].name, entries.len()),
        };
        let folder = match &destination {
            Location::Local(path) => Some(path.clone()),
            _ => None,
        };
        let too_late = Rc::new(Cell::new(false));
        let open_box = {
            let this = self.clone();
            let entries = entries.clone();
            let destination = destination.clone();
            move || {
                let Some(window) = this.window.upgrade() else {
                    return;
                };
                let base = transfer_base(&window.location(side), &destination);
                this.transfer_box(&window, moving, side, entries, destination, base, false);
            }
        };
        let answered = {
            let this = self.clone();
            let too_late = too_late.clone();
            let open_box = open_box.clone();
            answer_within(
                LOCAL_ANSWER,
                move || {
                    super::destination::held();
                    folder.is_none_or(|folder| folder.is_dir())
                },
                move |is_dir| {
                    if too_late.get() {
                        return;
                    }
                    if is_dir {
                        this.submit_transfer(moving, side, &entries, target, options, true, false);
                    } else {
                        open_box();
                    }
                },
            )
        };
        if !answered {
            too_late.set(true);
            open_box();
        }
    }

    /// The job of a copy or move from the box or without it.
    #[allow(clippy::too_many_arguments)]
    fn submit_transfer(
        self: &Rc<Self>,
        moving: bool,
        side: Side,
        selected: &[Arc<Entry>],
        target: Location,
        options: CopyOptions,
        is_dir: bool,
        background: bool,
    ) {
        let name = transfer_name(moving, options.verify);
        let locations: Vec<Location> = selected.iter().map(|e| e.location.clone()).collect();
        let keys = selected.iter().map(|e| e.key()).collect();
        // `docs` moved to `Docs` where case is ignored is found as a folder,
        // but is the item's new name: shown where it is, not from inside.
        let renamed = moving
            && locations.len() == 1
            && self.window.upgrade().is_some_and(|window| {
                window
                    .panel_fs_info(side)
                    .is_some_and(|info| differs_in_case_only(&locations[0], &target, &info))
            });
        self.show_after(Some(ShowTarget::transfer(
            &locations,
            &target,
            is_dir && !renamed,
        )));
        let directory_target = (selected.len() > 1 && matches!(target, Location::Remote { .. }))
            .then(|| target.clone());
        if moving {
            let mut op = lcmd_core::Move::new(locations, target);
            op.options.copy_options = options;
            self.submit(
                Transfer {
                    operation: op,
                    directory_target,
                },
                name,
                side,
                keys,
                None,
                background,
            );
        } else {
            self.submit(
                Transfer {
                    operation: lcmd_core::Copy::with_options(locations, target, options),
                    directory_target,
                },
                name,
                side,
                keys,
                None,
                background,
            );
        }
    }

    #[allow(
        clippy::too_many_lines,
        clippy::too_many_arguments,
        clippy::needless_pass_by_value
    )]
    fn transfer_box(
        self: &Rc<Self>,
        window: &crate::window::LcmdWindow,
        moving: bool,
        side: Side,
        entries: Vec<Arc<Entry>>,
        destination: Location,
        base: Location,
        offer_to_stop_asking: bool,
    ) {
        let action = if moving {
            // Translators: the button that starts the move.
            gettext("Move")
        } else {
            // Translators: the button that starts the copy.
            gettext("Copy")
        };
        let title = if moving {
            ngettext("Move 1 item to", "Move {n} items to", entries.len() as u64)
        } else {
            ngettext("Copy 1 item to", "Copy {n} items to", entries.len() as u64)
        };
        // In a low window the fields scroll and the buttons stay in view.
        let (dialog, content, footer) = crate::dialogs::dialog_defaults::scrolled_form(
            &title,
            crate::dialogs::dialog_defaults::FORM_WIDTH,
        );
        let target_field = HistoryEntry::new(&self.history.borrow());
        let target = target_field.entry().clone();
        let default = transfer_default(&destination, moving, &entries[0].name, entries.len());
        // A place of a plugin with the name of its connection, which can be
        // typed back.
        let default_text = crate::plugins::places::shown(&default.to_string())
            .unwrap_or_else(|| default.to_string());
        target.set_text(&default_text);
        target.set_widget_name("transfer-target");
        target.set_placeholder_text(Some(&gettext("Destination path")));
        content.append(target_field.widget());
        let target_hint = gtk::Label::new(Some(&gettext(
            "Use * and ? in the last part to rename, e.g. /backup/*.bak",
        )));
        target_hint.set_widget_name("transfer-target-hint");
        target_hint.set_wrap(true);
        target_hint.set_xalign(0.0);
        target_hint.add_css_class("dim-label");
        content.append(&target_hint);
        let target_error = gtk::Label::new(None);
        target_error.set_widget_name("transfer-target-error");
        target_error.set_wrap(true);
        target_error.set_xalign(0.0);
        target_error.add_css_class("error");
        target_error.set_visible(false);
        content.append(&target_error);
        // With a folder among them the total is not known without reading it.
        let selected = if entries.iter().any(|entry| entry.is_dir()) {
            ngettext("1 selected", "{n} selected", entries.len() as u64)
                .fill(&[("n", &entries.len())])
        } else {
            let bytes: u64 = entries.iter().filter_map(|entry| entry.size).sum();
            // Translators: {size} is a total size such as "1.5 MB".
            ngettext(
                "1 selected · {size}",
                "{n} selected · {size}",
                entries.len() as u64,
            )
            .fill(&[("size", &crate::appearance::size_format::format(bytes))])
        };
        let selected = gtk::Label::new(Some(&selected));
        selected.set_xalign(0.0);
        selected.set_wrap(true);
        content.append(&selected);
        let mask = gtk::Entry::new();
        mask.set_placeholder_text(Some(&gettext("Only files matching (e.g. *.txt)")));
        content.append(&mask);
        let mask_hint = gtk::Label::new(Some(&gettext(
            "Masks match filenames recursively. Empty folders are omitted; moves leave unmatched files and source folders.",
        )));
        mask_hint.set_wrap(true);
        mask_hint.set_xalign(0.0);
        mask_hint.add_css_class("dim-label");
        content.append(&mask_hint);
        // Read with the field it is about; a screen reader would otherwise
        // read the whole of it with the dialog's title when the dialog opens.
        mask.update_relation(&[gtk::accessible::Relation::DescribedBy(&[
            mask_hint.upcast_ref()
        ])]);
        let mask_error = gtk::Label::new(None);
        mask_error.set_xalign(0.0);
        mask_error.set_wrap(true);
        mask_error.add_css_class("error");
        mask_error.set_visible(false);
        content.append(&mask_error);
        // The check boxes of the operation, in one group so that more options
        // (keeping the owner, extended attributes) can join them.
        let options_group = gtk::Box::new(gtk::Orientation::Vertical, 4);
        options_group.set_widget_name("transfer-options");
        let preserve = gtk::CheckButton::with_label(&gettext("Preserve permissions & times"));
        preserve.set_active(true);
        options_group.append(&preserve);
        let verify = gtk::CheckButton::with_label(&gettext("Verify after copy"));
        // Only the initial state comes from Preferences; toggling is per operation.
        verify.set_active(self.verify_after_copy());
        options_group.append(&verify);
        let follow = gtk::CheckButton::with_label(&gettext("Copy what symbolic links point to"));
        follow.set_widget_name("transfer-follow-symlinks");
        follow.set_tooltip_text(Some(&gettext(
            "Off: a symbolic link is copied as a link. On: the file or folder it points to is copied instead.",
        )));
        follow.set_active(self.follow_symlinks());
        options_group.append(&follow);
        content.append(&options_group);
        let policies = conflict_policy_dropdown(COPY_POLICIES);
        select_policy(&policies, COPY_POLICIES, self.default_policy());
        // Translators: label of the choice what to do when a file already exists at the destination.
        content.append(&crate::dialogs::dialog_defaults::caption(
            &gettext("Overwrite"),
            &policies,
        ));
        content.append(&policies);
        let stop_asking = offer_to_stop_asking.then(|| {
            let check = wrapping_check(&if moving {
                gettext("Always move to the other panel and don't ask again")
            } else {
                gettext("Always copy to the other panel and don't ask again")
            });
            check.set_widget_name("transfer-dont-ask");
            content.append(&check);
            check
        });
        let buttons = crate::dialogs::dialog_defaults::button_row();
        let cancel = gtk::Button::with_label(&gettext("Cancel"));
        let queue = gtk::Button::with_label(&gettext("Queue (F2)"));
        let submit = gtk::Button::with_label(&action);
        submit.add_css_class("suggested-action");
        buttons.append(&cancel);
        buttons.append(&queue);
        buttons.append(&submit);
        footer.append(&buttons);
        let close = dialog.downgrade();
        cancel.connect_clicked(move |_| {
            if let Some(dialog) = close.upgrade() {
                dialog.close();
            }
        });
        let confirmation = Confirmation::new(&dialog, &target, &[&submit, &queue]);
        // A mask changed while the disk is waited for: confirm again.
        mask.connect_changed({
            let confirmation = confirmation.clone();
            move |_| confirmation.give_up()
        });
        // A mask whose folder does not exist: the field shows why and the
        // buttons wait.
        let show_problem: Rc<dyn Fn(Option<String>)> = {
            let target = target.downgrade();
            let target_error = target_error.clone();
            let buttons = [submit.downgrade(), queue.downgrade()];
            Rc::new(move |problem: Option<String>| {
                let Some(target) = target.upgrade() else {
                    return;
                };
                target_error.set_label(problem.as_deref().unwrap_or_default());
                target_error.set_visible(problem.is_some());
                if problem.is_some() {
                    target.add_css_class("error");
                } else {
                    target.remove_css_class("error");
                }
                for button in buttons.iter().filter_map(glib::WeakRef::upgrade) {
                    button.set_sensitive(problem.is_none());
                }
            })
        };
        // What is typed as a mask target, when it is not the proposed text.
        let typed_mask: Rc<dyn Fn() -> TypedMask> = {
            let target = target.downgrade();
            let base = base.clone();
            let default_text = default_text.clone();
            Rc::new(move || {
                let text = target.upgrade()?.text();
                if text.as_str() == default_text {
                    return None;
                }
                resolve_mask_target(&base, &text)
            })
        };
        let check_target = {
            let busy = Rc::default();
            let typed_folder: Rc<dyn Fn() -> Option<std::path::PathBuf>> = {
                let typed_mask = Rc::clone(&typed_mask);
                Rc::new(move || match typed_mask() {
                    Some(Ok((Location::Local(path), _))) => Some(path),
                    _ => None,
                })
            };
            let show_found: Rc<dyn Fn(bool)> = {
                let show_problem = Rc::clone(&show_problem);
                let target = target.downgrade();
                Rc::new(move |is_dir| {
                    if let Some(target) = target.upgrade() {
                        show_problem((!is_dir).then(|| missing_folder(&target.text())));
                    }
                })
            };
            let show_problem = Rc::clone(&show_problem);
            move || {
                show_problem(typed_mask().and_then(Result::err));
                show_live(
                    Rc::clone(&busy),
                    Rc::clone(&typed_folder),
                    std::sync::Arc::new(Path::is_dir),
                    Rc::clone(&show_found),
                );
            }
        };
        check_target();
        target.connect_changed(move |_| check_target());
        let default_button = submit.clone();
        for (button, background) in [(submit, false), (queue.clone(), true)] {
            let this = self.clone();
            let entries = entries.clone();
            let target = target.clone();
            let mask = mask.clone();
            let mask_error = mask_error.clone();
            let preserve = preserve.clone();
            let verify = verify.clone();
            let follow = follow.clone();
            let policies = policies.clone();
            let dialog = dialog.downgrade();
            let base = base.clone();
            let default = default.clone();
            let default_text = default_text.clone();
            let destination = destination.clone();
            let confirmation = confirmation.clone();
            let show_problem = Rc::clone(&show_problem);
            let stop_asking = stop_asking.clone();
            button.connect_clicked(move |_| {
                let selected = match mask_selection(&entries, &mask.text()) {
                    Ok(selected) => selected,
                    Err(error) => {
                        mask.add_css_class("error");
                        mask_error.set_label(&error);
                        mask_error.set_visible(true);
                        return;
                    }
                };
                mask.remove_css_class("error");
                mask_error.set_visible(false);
                let text = target.text();
                if text.trim().is_empty() {
                    target.add_css_class("error");
                    return;
                }
                // The proposed destination as it was (a folder inside an
                // archive has no path to type).
                let mut rename_mask = None;
                let resolved = if text.as_str() == default_text {
                    // Moving one item proposes its path in the other folder.
                    // Left as it is, it means that folder under the same name:
                    // were the path taken by a folder, it would be moved into
                    // it without a question.
                    Some(match &destination {
                        Location::Local(_) if moving => destination.clone(),
                        _ => default.clone(),
                    })
                } else {
                    match resolve_mask_target(&base, &text) {
                        Some(Ok((folder, mask))) => {
                            rename_mask = Some(mask);
                            Some(folder)
                        }
                        Some(Err(_)) => None,
                        None => resolve_transfer_target(&base, &text),
                    }
                };
                let Some(target_location) = resolved else {
                    target.add_css_class("error");
                    return;
                };
                target.remove_css_class("error");
                let options = CopyOptions {
                    preserve_permissions: preserve.is_active(),
                    preserve_times: preserve.is_active(),
                    verify: verify.is_active(),
                    follow_symlinks: follow.is_active(),
                    mask: if mask.text().trim().is_empty() {
                        None
                    } else {
                        Some(Mask::parse(&mask.text()).expect("validated mask"))
                    },
                    conflict_policy: selected_policy(&policies, COPY_POLICIES),
                    rename_mask,
                    native_copy: this.native_copy(),
                    buffer_size: this.buffer_size(),
                    ..CopyOptions::default()
                };
                #[cfg(test)]
                {
                    this.last_verify.set(Some(options.verify));
                    this.last_follow_symlinks.set(Some(options.follow_symlinks));
                    this.last_buffer_size.set(options.buffer_size);
                }
                // The disk is asked off this thread: the destination may be on
                // a computer that does not answer.
                let folder = match &target_location {
                    Location::Local(path) => Some(path.clone()),
                    _ => None,
                };
                let this = this.clone();
                let stop_asking = stop_asking.clone();
                let text = text.clone();
                let close = dialog.clone();
                let show_problem = Rc::clone(&show_problem);
                confirmation.run(
                    move || folder.is_none_or(|folder| folder.is_dir()),
                    move |is_dir| {
                        let local = matches!(target_location, Location::Local(_));
                        // Several items, a name mask, or a file sent to a
                        // name ending in a separator: all name a folder.
                        if local
                            && !is_dir
                            && (options.rename_mask.is_some()
                                || selected.len() > 1
                                || (text.ends_with(std::path::is_separator)
                                    && selected.iter().any(|entry| !entry.is_dir())))
                        {
                            show_problem(Some(missing_folder(&text)));
                            return;
                        }
                        if stop_asking
                            .as_ref()
                            .is_some_and(gtk::CheckButton::is_active)
                            && let Some(window) = this.window.upgrade()
                        {
                            let key = if moving {
                                "file_ops.confirm_move"
                            } else {
                                "file_ops.confirm_copy"
                            };
                            if let Err(error) = window.save_config_setting(key, &false) {
                                window.show_setting_error(&error);
                            }
                        }
                        remember(&this.history, &text);
                        this.submit_transfer(
                            moving,
                            side,
                            &selected,
                            target_location,
                            options,
                            is_dir,
                            background,
                        );
                        if let Some(dialog) = close.upgrade() {
                            dialog.close();
                        }
                    },
                );
            });
        }
        let shortcuts = gtk::ShortcutController::new();
        shortcuts.add_shortcut(gtk::Shortcut::new(
            gtk::ShortcutTrigger::parse_string("F2"),
            Some(gtk::CallbackAction::new(move |_, _| {
                queue.emit_clicked();
                glib::Propagation::Stop
            })),
        ));
        dialog.add_controller(shortcuts);
        crate::dialogs::dialog_defaults::set_dialog_default(&dialog, &default_button);
        self.form.set(Some(&dialog));
        dialog.present(Some(window));
    }
}

/// Whether `target` is the path of `source` with another case of its name, on a
/// file system that ignores case.
fn differs_in_case_only(source: &Location, target: &Location, info: &lcmd_core::FsInfo) -> bool {
    let (Location::Local(source), Location::Local(target)) = (source, target) else {
        return false;
    };
    match (source.file_name(), target.file_name()) {
        (Some(name), Some(new_name)) => {
            name != new_name
                && source.parent() == target.parent()
                && lcmd_core::policy::same_name(name, new_name, info)
        }
        _ => false,
    }
}

/// The folder a destination typed in the box is relative to.
fn transfer_base(source: &Location, destination: &Location) -> Location {
    match (source, destination) {
        (_, Location::Remote { .. }) => destination.clone(),
        (Location::Local(base), _) => Location::Local(base.clone()),
        _ => destination.clone(),
    }
}

#[cfg(test)]
mod tests {
    use lcmd_core::{CaseSensitivity, Vfs};

    use super::*;

    #[test]
    fn only_a_new_case_of_the_own_name_is_a_rename() {
        let mut info = lcmd_core::LocalVfs.info(&Location::local("/"));
        info.traits.case = CaseSensitivity::InsensitivePreserving;
        let source = Location::local("/a/docs");
        let renames = |target: &str, info: &lcmd_core::FsInfo| {
            differs_in_case_only(&source, &Location::local(target), info)
        };
        assert!(renames("/a/Docs", &info));
        assert!(!renames("/a/docs", &info), "the folder to move into");
        assert!(!renames("/b/Docs", &info), "another folder");
        assert!(!renames("/a/other", &info), "another name");
        info.traits.case = CaseSensitivity::Sensitive;
        assert!(
            !renames("/a/Docs", &info),
            "another folder where case counts"
        );
    }
}

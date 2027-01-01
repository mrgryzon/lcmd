use std::cell::Cell;
use std::rc::Rc;

use crate::window::msg_channel::MsgReceiver;
use std::time::{Duration, Instant};

use glib::subclass::prelude::*;
use gtk::prelude::*;
use lcmd_core::{CancelToken, Effect, Location, Msg, Side};

use super::LcmdWindow;
use super::configure_tab_mode;
#[cfg(target_os = "linux")]
use super::start_remote_watcher;
use crate::i18n::{Fill, gettext};

/// How long the watcher's changes wait after a delta that took `took` to
/// apply and show; none after a quick one.
///
/// Without it a job writing into a folder of 100,000 files on show sorted and
/// rebuilt the listing again as soon as it was done with it, and keys waited
/// behind that for seconds.
fn delta_rest(took: Duration) -> Option<Duration> {
    rest(took, Duration::from_secs(2))
}

/// The same after the folder was read again, which took `took` in all: a
/// program that writes without end makes the system lose changes over and over.
fn rescan_rest(took: Duration) -> Option<Duration> {
    rest(took, Duration::from_secs(10))
}

fn rest(took: Duration, longest: Duration) -> Option<Duration> {
    (took > Duration::from_millis(40)).then(|| took.saturating_mul(4).min(longest))
}

impl LcmdWindow {
    /// Handles the messages of worker threads in the main loop. It sleeps until
    /// a sender wakes it (no timer polls the queue while idle).
    pub(super) fn start_receiver(&self, receiver: MsgReceiver) {
        /// How long one run handles messages before the frame may be drawn.
        const BUDGET: Duration = Duration::from_millis(8);
        let weak = self.downgrade();
        let MsgReceiver { messages, wake } = receiver;
        let messages = Rc::new(messages);
        let draining = Rc::new(Cell::new(false));
        // Handles messages for at most `BUDGET` (at least one); true when it
        // stopped with the queue not known to be empty.
        let drain = {
            let weak = weak.clone();
            move || {
                let Some(window) = weak.upgrade() else {
                    return false;
                };
                let started = std::time::Instant::now();
                while let Ok(message) = messages.try_recv() {
                    window.dispatch(message);
                    if started.elapsed() >= BUDGET {
                        return true;
                    }
                }
                false
            }
        };
        // Below redraw priority: a long run of expensive messages (large listing chunks)
        // would otherwise keep this always-due source ahead of painting.
        glib::MainContext::default().spawn_local_with_priority(
            glib::Priority::DEFAULT_IDLE,
            async move {
                while wake.recv().await.is_ok() {
                    if weak.upgrade().is_none() {
                        return;
                    }
                    // A long queue (the chunks of a big folder) goes on in idle
                    // time instead of waiting for the next wake-up, which let a
                    // listing of 100,000 entries take seconds longer than the
                    // reading did; painting stays ahead of it.
                    if drain() && !draining.replace(true) {
                        let draining = draining.clone();
                        let drain = drain.clone();
                        glib::idle_add_local_full(glib::Priority::DEFAULT_IDLE, move || {
                            if drain() {
                                glib::ControlFlow::Continue
                            } else {
                                draining.set(false);
                                glib::ControlFlow::Break
                            }
                        });
                    }
                }
            },
        );
    }

    #[allow(clippy::too_many_lines)]
    pub fn dispatch(&self, msg: Msg) {
        // A real address of a location with a key file goes through its
        // SSH alias (what is saved names the real host).
        let msg = match msg {
            Msg::Navigate(Location::Remote { uri }) => Msg::Navigate(Location::Remote {
                uri: lcmd_core::network::ssh_alias::to_mount_uri(&uri),
            }),
            other => other,
        };
        if matches!(msg, Msg::GoParent)
            && let Some(msg) = crate::tools::usage_view::leave_archive_without_view(self)
        {
            self.dispatch(msg);
            return;
        }
        crate::window::session_autosave::changed();
        let started = std::time::Instant::now();
        let controller = self.controller();
        if let Msg::WatchChanged {
            side,
            tab_id,
            r#gen,
            paths,
            rescan,
        } = msg
        {
            let store = controller.store.borrow();
            let Some(tab) = store
                .state()
                .panel(side)
                .tabs
                .iter()
                .find(|tab| tab.id == tab_id)
            else {
                return;
            };
            if tab.listing.generation != r#gen {
                return;
            }
            if matches!(
                tab.load,
                lcmd_core::LoadState::Loading { .. } | lcmd_core::LoadState::Loaded { .. }
            ) {
                {
                    let mut pending = controller.pending.borrow_mut();
                    let changes = pending.entry((side, tab_id, r#gen)).or_default();
                    changes.paths.extend(paths);
                    changes.rescan |= rescan;
                }
                if matches!(tab.load, lcmd_core::LoadState::Loaded { .. }) {
                    self.schedule_delta(side, tab_id, r#gen, &tab.location);
                }
            }
            return;
        }
        if matches!(msg, Msg::SwapPanels) {
            for token in controller
                .tokens
                .borrow_mut()
                .drain()
                .map(|(_, token)| token)
            {
                token.cancel();
            }
            controller.watchers.borrow_mut().clear();
            controller.pending.borrow_mut().clear();
            controller.delta_in_flight.borrow_mut().clear();
            controller.rescans.borrow_mut().clear();
        }
        // A tab moved by a message that names it (a drive went away, a plugin
        // was turned off): the active tab of a side is shown like after
        // `Navigate`, a background one is only rendered.
        let navigate_tab = match &msg {
            Msg::NavigateTab { side, tab_id, .. }
            | Msg::FolderGone { side, tab_id, .. }
            | Msg::SavedFolderGone { side, tab_id, .. }
            | Msg::FolderBack { side, tab_id, .. }
            | Msg::LeaveArchive { side, tab_id, .. }
            | Msg::LeavePlace { side, tab_id, .. } => Some((
                *side,
                *tab_id,
                controller
                    .store
                    .borrow()
                    .state()
                    .panel(*side)
                    .active_tab()
                    .id
                    == *tab_id,
            )),
            _ => None,
        };
        let navigate_active = navigate_tab.is_some_and(|(_, _, active)| active);
        let render_side = match &msg {
            Msg::NavigateTab { side, .. }
            | Msg::FolderGone { side, .. }
            | Msg::SavedFolderGone { side, .. }
            | Msg::FolderBack { side, .. }
            | Msg::LeaveArchive { side, .. }
            | Msg::LeavePlace { side, .. }
                if navigate_active =>
            {
                Some(*side)
            }
            Msg::CancelLoad { side, .. }
            | Msg::ToggleMarks { side, .. }
            | Msg::MarkKeys { side, .. }
            | Msg::ListingChunk { side, .. }
            | Msg::ListingDone { side, .. }
            | Msg::ListingFailed { side, .. }
            | Msg::ListingNeedsPassword { side, .. }
            | Msg::ArchivePasswordAnswered { side, .. }
            | Msg::ListingDelta { side, .. }
            | Msg::SetPanelSort { side, .. }
            | Msg::TogglePanelHidden(side)
            | Msg::SetPanelViewMode { side, .. }
            | Msg::SetQuickFilter { side, .. }
            | Msg::SetMarks { side, .. }
            | Msg::DisableQuickFilter(side)
            | Msg::SelectTab { side, .. }
            | Msg::AdoptTab { side, .. }
            | Msg::DetachTab { side, .. }
            | Msg::CloseTab { side, .. } => Some(*side),
            Msg::Navigate(_)
            | Msg::GoParent
            | Msg::HistoryBack
            | Msg::HistoryForward
            | Msg::HistoryJump { .. }
            | Msg::Refresh
            | Msg::ToggleMark
            | Msg::ToggleMarkEntry(_)
            | Msg::ClearMarks
            | Msg::SetSort(_)
            | Msg::MarkMask { .. }
            | Msg::MarkMatching(_)
            | Msg::InvertMarks
            | Msg::MarkRange(_)
            | Msg::SetFilter(_)
            | Msg::ToggleHidden
            | Msg::QuickSearch(_)
            | Msg::SetViewMode(_)
            | Msg::OpenTab
            | Msg::OpenTabAt(_)
            | Msg::OpenAt { .. }
            | Msg::ReopenClosedTab => Some(self.active()),
            Msg::TargetEqualsSource => Some(self.active().other()),
            _ => None,
        };
        // Git status and comments are asked for after every change of the
        // folder and are mostly the same as before: the panel, which would be
        // rendered row by row, is left alone then.
        let same_as_shown = {
            let store = controller.store.borrow();
            let tab = |side: Side, id: u64| {
                store
                    .state()
                    .panel(side)
                    .tabs
                    .iter()
                    .find(|tab| tab.id == id)
            };
            matches!(&msg, Msg::SetGitView { side, tab_id, location, view }
                if tab(*side, *tab_id)
                    .is_some_and(|tab| tab.location == *location && tab.git == *view))
        };
        let render_tab = match &msg {
            Msg::ListingChunk { side, tab_id, .. }
            | Msg::ListingDone { side, tab_id, .. }
            | Msg::ListingFailed { side, tab_id, .. }
            | Msg::ListingNeedsPassword { side, tab_id, .. }
            | Msg::ListingDelta { side, tab_id, .. }
            | Msg::SetGitView { side, tab_id, .. }
            | Msg::RestoreTabView { side, tab_id, .. }
            | Msg::SetComments { side, tab_id, .. }
            | Msg::ListingWaiting { side, tab_id, .. }
            | Msg::FolderVanished { side, tab_id, .. } => Some((*side, *tab_id)),
            Msg::NavigateTab { side, tab_id, .. }
            | Msg::FolderGone { side, tab_id, .. }
            | Msg::SavedFolderGone { side, tab_id, .. }
            | Msg::FolderBack { side, tab_id, .. }
            | Msg::LeaveArchive { side, tab_id, .. }
            | Msg::LeavePlace { side, tab_id, .. }
                if !navigate_active =>
            {
                Some((*side, *tab_id))
            }
            _ => None,
        };
        // A chunk of a listing that arrives faster than it can be shown waits
        // for a later render (see `ChunkRender`).
        let chunk_key = match &msg {
            Msg::ListingChunk {
                side,
                tab_id,
                r#gen,
                ..
            } => Some((*side, *tab_id, *r#gen)),
            _ => None,
        };
        // A chunk of the fresh read behind a cached listing changes nothing on
        // show: it waits in the state until the read is done.
        let buffered_chunk = chunk_key.is_some_and(|(side, tab_id, _)| {
            controller
                .store
                .borrow()
                .state()
                .panel(side)
                .tabs
                .iter()
                .any(|tab| tab.id == tab_id && tab.fresh.is_some())
        });
        let (render_side, render_tab) = match chunk_key {
            Some(_) if buffered_chunk => (None, None),
            Some(key) if !self.chunk_render_due(key) => (None, None),
            _ if same_as_shown => (None, None),
            _ => (render_side, render_tab),
        };
        let render_started = Instant::now();
        let cursor_only = matches!(msg, Msg::SetCursor(_));
        let comment_event = crate::tools::comments_ui::Event::of(&msg);
        let account_names = matches!(msg, Msg::SetAccountNames(_));
        let delta = matches!(msg, Msg::ListingDelta { .. });
        let render_both = matches!(
            msg,
            Msg::SwapPanels
                | Msg::SetCustomColumns(_)
                | Msg::SetAccountNames(_)
                | Msg::SetNameOrder(_)
        ) || matches!(msg, Msg::MoveTab { from, to, .. } if from != to);
        #[cfg(target_os = "linux")]
        let swapped = matches!(msg, Msg::SwapPanels);
        let sync_both_tabs = render_both
            && !matches!(
                msg,
                Msg::SetCustomColumns(_) | Msg::SetAccountNames(_) | Msg::SetNameOrder(_)
            );
        let sync_tab_side = match &msg {
            Msg::OpenTab
            | Msg::OpenTabAt(_)
            | Msg::OpenAt { .. }
            | Msg::ToggleTabLock(_)
            | Msg::ReopenClosedTab => Some(self.active()),
            Msg::CloseTab { side, .. }
            | Msg::SelectTab { side, .. }
            | Msg::AdoptTab { side, .. }
            | Msg::DetachTab { side, .. }
            | Msg::NavigateTab { side, .. }
            | Msg::FolderGone { side, .. }
            | Msg::SavedFolderGone { side, .. }
            | Msg::LeaveArchive { side, .. }
            | Msg::LeavePlace { side, .. }
            | Msg::CancelLoad { side, .. }
            | Msg::MoveTab { from: side, .. } => Some(*side),
            _ => None,
        };
        let update_navigation = navigate_active
            || matches!(
                msg,
                Msg::Navigate(_)
                    | Msg::CancelLoad { .. }
                    | Msg::ListingNeedsPassword { .. }
                    | Msg::ArchivePasswordAnswered { .. }
                    | Msg::GoParent
                    | Msg::HistoryBack
                    | Msg::HistoryForward
                    | Msg::HistoryJump { .. }
                    | Msg::TargetEqualsSource
                    | Msg::SwapPanels
                    | Msg::Refresh
                    | Msg::SelectTab { .. }
                    | Msg::OpenTab
                    | Msg::OpenTabAt(_)
                    | Msg::OpenAt { .. }
                    | Msg::CloseTab { .. }
                    | Msg::ReopenClosedTab
                    | Msg::AdoptTab { .. }
                    | Msg::DetachTab { .. }
                    | Msg::MoveTab { .. }
            );
        // The folder changed under a panel that stays: its Git status may have too.
        let git_refresh = match &msg {
            Msg::ListingDelta { side, tab_id, .. } => Some((*side, *tab_id)),
            _ => None,
        };
        // [`Self::update_space_info`] waited for it.
        let listed = match &msg {
            Msg::ListingDone { side, tab_id, .. } => Some((*side, *tab_id)),
            _ => None,
        };
        // How long the folder took to be read again, if this is what it read.
        let mut rescan_took = None;
        let completed = match &msg {
            Msg::ListingDone {
                side,
                tab_id,
                r#gen,
            } => Some((*side, *tab_id, *r#gen)),
            Msg::ListingDelta {
                side,
                tab_id,
                r#gen,
                ..
            } => {
                controller
                    .delta_in_flight
                    .borrow_mut()
                    .remove(&(*side, *tab_id, *r#gen));
                rescan_took = controller
                    .rescans
                    .borrow_mut()
                    .remove(&(*side, *tab_id, *r#gen))
                    .map(|started| started.elapsed());
                Some((*side, *tab_id, *r#gen))
            }
            _ => None,
        };
        if let Msg::ListingDone {
            side,
            tab_id,
            r#gen,
        }
        | Msg::ListingFailed {
            side,
            tab_id,
            r#gen,
            ..
        }
        | Msg::ListingNeedsPassword {
            side,
            tab_id,
            r#gen,
            ..
        } = &msg
        {
            controller
                .tokens
                .borrow_mut()
                .remove(&(*side, *tab_id, *r#gen));
            controller
                .chunk_renders
                .borrow_mut()
                .remove(&(*side, *tab_id, *r#gen));
        }
        // A navigation of a locked tab opens a tab next to it: the tab bar
        // follows whenever the number of tabs changes.
        let tab_counts = |store: &lcmd_core::Store| {
            [Side::Left, Side::Right].map(|side| store.state().panel(side).tabs.len())
        };
        let counts_before = tab_counts(&controller.store.borrow());
        let shown_tabs = |store: &lcmd_core::Store| {
            [Side::Left, Side::Right].map(|side| {
                let tab = store.state().panel(side).active_tab();
                (tab.id, tab.location.clone())
            })
        };
        let shown_before = shown_tabs(&controller.store.borrow());
        let effects = controller.store.borrow_mut().dispatch(msg);
        let counts_after = tab_counts(&controller.store.borrow());
        // A results list that comes on show is looked at again.
        let shown_after = shown_tabs(&controller.store.borrow());
        for (before, after) in shown_before.iter().zip(&shown_after) {
            if before != after && crate::panel::results_check::is_checked(&after.1) {
                let (weak, list) = (self.downgrade(), after.1.clone());
                glib::idle_add_local_once(move || {
                    if let Some(window) = weak.upgrade() {
                        use crate::panel::results_check::{Why, check};
                        check(&window, list, Why::Shown);
                    }
                });
            }
        }
        let tabs_changed = [Side::Left, Side::Right]
            .into_iter()
            .filter(|side| counts_before[side.index()] != counts_after[side.index()])
            .collect::<Vec<_>>();
        for effect in effects {
            match effect {
                Effect::CancelListing {
                    side,
                    tab_id,
                    r#gen,
                } => {
                    if let Some(token) = controller
                        .tokens
                        .borrow_mut()
                        .remove(&(side, tab_id, r#gen))
                    {
                        token.cancel();
                    }
                    controller.watchers.borrow_mut().remove(&(side, tab_id));
                    controller
                        .pending
                        .borrow_mut()
                        .retain(|(s, id, generation), _| {
                            *s != side || *id != tab_id || *generation != r#gen
                        });
                }
                Effect::WatchFolder {
                    side,
                    tab_id,
                    location,
                    r#gen,
                } => self.watch_again(side, tab_id, &location, r#gen),
                Effect::CheckFolder {
                    side,
                    tab_id,
                    location,
                    seen_gone,
                } => self.check_folder(side, tab_id, location, seen_gone),
                Effect::NotifyFolderGone { gone } => self.notify_folder_gone(&gone),
                Effect::AskArchivePassword {
                    side,
                    tab_id,
                    r#gen,
                    archive,
                    wrong,
                } => self.ask_listing_password(side, tab_id, r#gen, &archive, wrong),
                Effect::LoadListing {
                    side,
                    tab_id,
                    location,
                    r#gen,
                } => {
                    controller.watchers.borrow_mut().remove(&(side, tab_id));
                    controller
                        .pending
                        .borrow_mut()
                        .retain(|(s, id, _), _| *s != side || *id != tab_id);
                    controller
                        .delta_in_flight
                        .borrow_mut()
                        .retain(|(s, id, _)| *s != side || *id != tab_id);
                    controller
                        .rescans
                        .borrow_mut()
                        .retain(|(s, id, _), _| *s != side || *id != tab_id);
                    // The elevation helper has no file watcher (no WATCH
                    // capability): its panels refresh after operations and
                    // with Ctrl+R. The worker below starts it, before it
                    // reads: a hung mount must not hold the window.
                    let watched = match &location {
                        Location::Local(path) if !controller.registry.is_elevated() => {
                            Some(path.clone())
                        }
                        _ => None,
                    };
                    self.watch_remote(side, tab_id, &location, r#gen);
                    self.request_git_status(side, tab_id, &location);
                    // A place of a plugin shown (a restored tab) with no plugin
                    // on: the host is needed to say why it cannot be opened.
                    if crate::plugins::places::is_place(&location)
                        && crate::plugins::made_systems().is_none()
                    {
                        crate::plugins::systems(&self.config_snapshot().plugins);
                    }
                    let token = CancelToken::default();
                    controller
                        .tokens
                        .borrow_mut()
                        .insert((side, tab_id, r#gen), token.clone());
                    if matches!(location, Location::Archive { .. }) {
                        self.poll_load_progress(side, tab_id, r#gen, token.clone());
                    }
                    self.watch_progress(side, tab_id, r#gen, &location, token.clone());
                    let sender = controller.sender.clone();
                    let vfs = controller.registry.resolve(&location);
                    let window: glib::SendWeakRef<Self> = self.downgrade().into();
                    let stamps = controller.trash_stamps.clone();
                    std::thread::spawn(move || {
                        if let Some(path) = watched {
                            crate::window::slow_loads::watch_local(
                                window,
                                sender.clone(),
                                &path,
                                side,
                                tab_id,
                                r#gen,
                            );
                        }
                        let mut gone = false;
                        super::listing::note_trash_stamp(
                            &stamps,
                            vfs.as_ref(),
                            side,
                            tab_id,
                            &location,
                        );
                        let result = vfs.read_dir(&location, &token, &mut |entries| {
                            token.tick();
                            if !token.is_cancelled() {
                                let _ = sender.send(Msg::ListingChunk {
                                    side,
                                    tab_id,
                                    r#gen,
                                    entries,
                                });
                            }
                        });
                        if result.is_err() || token.is_cancelled() {
                            super::listing::forget_trash_stamp(&stamps, side, tab_id);
                        }
                        let message = match result {
                            Ok(()) => Msg::ListingDone {
                                side,
                                tab_id,
                                r#gen,
                            },
                            Err(error) => {
                                gone = error.is_not_found();
                                let mut message =
                                    lcmd_core::vfs::error_message(vfs.as_ref(), &location, &error);
                                if let Some(line) = lcmd_core::vfs::plugin::last_error_line(&error)
                                {
                                    message.push_str("\n\n");
                                    message.push_str(
                                        // Translators: {line} is what a plugin wrote last before it failed, in its own words.
                                        &crate::i18n::gettext(
                                            "The plugin’s last error output: {line}",
                                        )
                                        .fill(&[("line", &line)]),
                                    );
                                }
                                match error.password() {
                                    // An archive whose names are encrypted: ask.
                                    Some(problem) => Msg::ListingNeedsPassword {
                                        side,
                                        tab_id,
                                        r#gen,
                                        archive: problem.archive.clone(),
                                        wrong: problem.wrong,
                                        message,
                                    },
                                    None => Msg::ListingFailed {
                                        side,
                                        tab_id,
                                        r#gen,
                                        message,
                                        diagnosis: error.diagnosis().cloned(),
                                        denied: error.is_permission_denied(),
                                        unconnected: error.is_unconnected(),
                                    },
                                }
                            }
                        };
                        let _ = sender.send(message);
                        if gone && !token.is_cancelled() {
                            let _ = sender.send(Msg::FolderVanished {
                                side,
                                tab_id,
                                location: location.clone(),
                            });
                        }
                        // Off the GTK thread and after the listing, so a slow
                        // `info` (a GVfs cache miss) never delays the entries. The
                        // panel keeps it for the operation policy checks.
                        if !token.is_cancelled() {
                            let _ = sender.send(Msg::ListingInfo {
                                side,
                                tab_id,
                                r#gen,
                                info: std::sync::Arc::new(vfs.info(&location)),
                            });
                        }
                    });
                }
            }
        }
        #[cfg(target_os = "linux")]
        if swapped {
            let store = controller.store.borrow();
            for side in [Side::Left, Side::Right] {
                for tab in &store.state().panel(side).tabs {
                    if matches!(&tab.location, Location::Remote { uri }
                        if !lcmd_core::network::is_cloud_uri(uri)
                            && !lcmd_core::vfs::plugin::is_plugin_uri(uri))
                        && matches!(tab.load, lcmd_core::LoadState::Loaded { .. })
                        && !controller.watchers.borrow().contains_key(&(side, tab.id))
                    {
                        let watcher = start_remote_watcher(
                            tab.location.clone(),
                            controller.sender.clone(),
                            side,
                            tab.id,
                            tab.listing.generation,
                        );
                        controller
                            .watchers
                            .borrow_mut()
                            .insert((side, tab.id), Box::new(watcher));
                    }
                }
            }
        }
        if sync_both_tabs {
            for side in [Side::Left, Side::Right] {
                self.sync_panel_tabs(side);
            }
        } else if let Some(side) = sync_tab_side {
            self.sync_panel_tabs(side);
        }
        let mut extra_synced = false;
        for side in tabs_changed {
            if !sync_both_tabs && sync_tab_side != Some(side) {
                self.sync_panel_tabs(side);
                extra_synced = true;
            }
        }
        if sync_both_tabs || sync_tab_side.is_some() || extra_synced {
            self.update_panel_bars();
        }
        if !cursor_only {
            self.sync_git_watches();
        }
        let store = controller.store.borrow();
        // Moving the cursor changes neither a location, nor a view, nor the
        // file systems the operations are checked against: the work below
        // that follows them (several allocations each) is left out.
        if !cursor_only {
            if let Some(command_line) = self.imp().command_line.get() {
                command_line.update_location(&store.state().active_tab().location);
            }
            if let Location::Local(directory) = &store.state().active_tab().location {
                self.imp().directories.borrow_mut().observe(directory);
            }
            #[cfg(embedded_terminal)]
            self.follow_terminal_location(&store.state().active_tab().location);
            // The inline viewer owns the title while it covers the panels.
            if !crate::window::inline_host::any_active(self) {
                self.set_title(Some(&gettext("lcmd — {location}").fill(&[(
                    "location",
                    &lcmd_core::shown_name(&crate::network::ssh_alias::shown_location(
                        &store.state().active_tab().location,
                    )),
                )])));
            }
        }
        for side in [Side::Left, Side::Right] {
            self.panel(side).set_active(store.state().active == side);
            // A tab never shown has no view to bring up to date.
            if render_tab.is_some_and(|(of, tab_id)| {
                of == side
                    && self
                        .panel(side)
                        .tab_page(tab_id)
                        .is_some_and(|(slot, _)| slot.content().is_none())
            }) {
                continue;
            }
            if let Some((render_side, tab_id)) = render_tab
                && render_side == side
                && let Some(tab) = store
                    .state()
                    .panel(side)
                    .tabs
                    .iter()
                    .find(|tab| tab.id == tab_id)
                && let Some(panel) = self.panel(side).tab_content(tab_id)
            {
                let mut modes = controller.view_modes.borrow_mut();
                let previous = panel.configured_mode();
                if previous != tab.view_mode
                    && let Some(mode) = modes.iter_mut().find(|mode| mode.id == previous)
                    && mode.kind == "columns"
                {
                    panel.save_column_widths(mode);
                }
                configure_tab_mode(&panel, tab, &modes);
                if delta {
                    panel.render_delta(tab);
                } else {
                    panel.render(tab);
                }
                self.panel(side).refresh_tab_label(tab);
            } else if render_side == Some(side) || render_both {
                let tab = store.state().panel(side).active_tab();
                let panel = self.panel(side);
                let content = panel.tab_content(tab.id).unwrap_or_else(|| panel.clone());
                let mut modes = controller.view_modes.borrow_mut();
                let previous = content.configured_mode();
                if previous != tab.view_mode
                    && let Some(mode) = modes.iter_mut().find(|mode| mode.id == previous)
                    && mode.kind == "columns"
                {
                    content.save_column_widths(mode);
                }
                configure_tab_mode(&content, tab, &modes);
                content.render(tab);
                panel.refresh_tab_label(tab);
                if update_navigation {
                    controller.navigation.borrow()[side.index()].update(
                        self,
                        side,
                        store.state().panel(side).active_tab(),
                    );
                    self.update_space_info(side, &store.state().panel(side).active_tab().location);
                }
            }
        }
        self.follow_marked_cursor(store.state());
        if let Some(key) = chunk_key
            && render_side.is_some()
        {
            let mut renders = controller.chunk_renders.borrow_mut();
            let state = renders.entry(key).or_default();
            state.last = Some((Instant::now(), render_started.elapsed()));
        }
        if let Some((side, tab_id, r#gen)) = completed {
            let tab = store
                .state()
                .panel(side)
                .tabs
                .iter()
                .find(|tab| tab.id == tab_id);
            if tab.is_some_and(|tab| tab.load == (lcmd_core::LoadState::Loaded { r#gen })) {
                let tab = tab.unwrap();
                // A delta that was slow to show (a folder of very many files
                // being written to) is followed by a rest, and so is a folder
                // that was slow to read again.
                let rest = delta_rest(started.elapsed())
                    .filter(|_| git_refresh.is_some())
                    .max(rescan_took.and_then(rescan_rest));
                match rest {
                    Some(rest) => self.schedule_delta_after(rest, side, tab_id, r#gen),
                    None => self.schedule_delta(side, tab_id, r#gen, &tab.location),
                }
            }
        }
        if let Some((side, tab_id)) = listed {
            let tab = store.state().panel(side).active_tab();
            if tab.id == tab_id && Self::space_info_follows_listing(&tab.location) {
                self.update_space_info(side, &tab.location);
            }
        }
        let git_location = git_refresh.and_then(|(side, tab_id)| {
            store
                .state()
                .panel(side)
                .tabs
                .iter()
                .find(|tab| tab.id == tab_id)
                .map(|tab| (side, tab_id, tab.location.clone()))
        });
        drop(store);
        if let Some((side, tab_id, location)) = git_location {
            self.request_git_status(side, tab_id, &location);
        }
        crate::viewer::viewer_integration::update_quick_view(self);
        self.comments_after(comment_event);
        if account_names {
            for side in [Side::Left, Side::Right] {
                self.panel(side).refresh_owners();
            }
        }
        if !cursor_only {
            self.sync_field_sorts(git_refresh.is_some());
            self.refresh_owner_names();
            self.refresh_panel_actions();
            self.refresh_policy_actions();
        } else if [Side::Left, Side::Right].into_iter().any(|side| {
            self.panel_fs_info(side)
                .is_some_and(|info| info.allows(lcmd_core::vfs::VfsCaps::KEEPS_FOLDERS))
        }) {
            // Whether Delete and Move are allowed there depends on the item.
            self.refresh_policy_actions();
        }
    }

    /// Watches the remote folder of a listing, where its backend can.
    #[cfg_attr(not(target_os = "linux"), allow(clippy::unused_self, unused_variables))]
    fn watch_remote(&self, side: Side, tab_id: u64, location: &Location, r#gen: u64) {
        // Object stores cannot be watched: their panels are refreshed after
        // operations instead.
        #[cfg(target_os = "linux")]
        // GIO's monitor would mount through GVfs: not for cloud storage or the
        // built-in SFTP and FTP clients.
        if matches!(location, Location::Remote { uri }
            if !lcmd_core::network::is_cloud_uri(uri)
                && !lcmd_core::vfs::plugin::is_plugin_uri(uri)
                && !crate::network::builtin::handles(uri))
        {
            let controller = self.controller();
            let watcher = start_remote_watcher(
                location.clone(),
                controller.sender.clone(),
                side,
                tab_id,
                r#gen,
            );
            controller
                .watchers
                .borrow_mut()
                .insert((side, tab_id), Box::new(watcher));
        }
    }

    /// [`Effect::WatchFolder`].
    fn watch_again(&self, side: Side, tab_id: u64, location: &Location, r#gen: u64) {
        if let Location::Local(path) = location
            && !self.controller().registry.is_elevated()
        {
            let (path, sender) = (path.clone(), self.controller().sender.clone());
            let window: glib::SendWeakRef<Self> = self.downgrade().into();
            std::thread::spawn(move || {
                crate::window::slow_loads::watch_local_again(
                    window, &sender, &path, side, tab_id, r#gen,
                );
            });
        }
        // It looks for changes by itself as it starts.
        self.watch_remote(side, tab_id, location, r#gen);
    }
}

#[cfg(test)]
mod delta_rest_tests {
    use super::*;

    #[test]
    fn the_rest_after_reading_again_grows_with_the_time_it_took() {
        assert_eq!(rescan_rest(Duration::from_millis(40)), None);
        assert_eq!(
            rescan_rest(Duration::from_millis(900)),
            Some(Duration::from_millis(3600))
        );
        assert_eq!(
            rescan_rest(Duration::from_secs(30)),
            Some(Duration::from_secs(10))
        );
    }

    #[test]
    fn a_slow_delta_is_followed_by_a_rest_and_a_quick_one_is_not() {
        assert_eq!(delta_rest(Duration::from_millis(5)), None);
        assert_eq!(delta_rest(Duration::from_millis(40)), None);
        assert_eq!(
            delta_rest(Duration::from_millis(200)),
            Some(Duration::from_millis(800))
        );
        assert_eq!(
            delta_rest(Duration::from_secs(30)),
            Some(Duration::from_secs(2))
        );
    }
}

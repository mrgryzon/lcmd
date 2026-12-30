use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use std::time::Duration;

use glib::subclass::prelude::*;
use gtk::prelude::*;
use lcmd_core::{CancelToken, Location, Msg, Side, VfsRegistry};
use libadwaita as adw;

use super::LcmdWindow;
use super::remote_is_watched;
use crate::i18n::{Fill, gettext};

/// By tab that shows the trash, what was seen when it was read.
pub(crate) type TrashStamps = Arc<Mutex<HashMap<(Side, lcmd_core::TabId), TrashRead>>>;

/// See [`note_trash_stamp`].
#[derive(Debug)]
pub(crate) struct TrashRead {
    /// The folder of the trash that was read.
    location: Location,
    /// What the trash looked like ([`lcmd_core::Vfs::change_stamp`]).
    stamp: u64,
    /// Whether it had been left alone for a while: whoever lists it for us has
    /// then seen all of it.
    settled: bool,
}

/// How long the trash has to be left alone before a read of it is sure to show
/// its last change: `GVfs` lists what its daemon has noticed.
const TRASH_SETTLED: Duration = Duration::from_secs(2);

/// How long after a job the panels of the trash are looked at: longer than the
/// watcher waits before it reports a change.
const TRASH_LOOK_AFTER: Duration = Duration::from_millis(400);

/// Notes, on the worker that is about to read `location` for a tab, what the
/// trash looks like. Before the read, so that a later change is not missed.
/// `true` when the tab has read it just like this already, after it had settled:
/// reading it again would show the same.
pub(super) fn note_trash_stamp(
    stamps: &TrashStamps,
    vfs: &dyn lcmd_core::Vfs,
    side: Side,
    tab_id: lcmd_core::TabId,
    location: &Location,
) -> bool {
    if !lcmd_core::trash::is_trash(location) {
        return false;
    }
    let now = vfs.change_stamp(location);
    let mut stamps = stamps.lock().unwrap_or_else(PoisonError::into_inner);
    let Some((stamp, latest)) = now else {
        stamps.remove(&(side, tab_id));
        return false;
    };
    let read = TrashRead {
        location: location.clone(),
        stamp,
        settled: latest.elapsed().is_ok_and(|age| age >= TRASH_SETTLED),
    };
    let before = stamps.insert((side, tab_id), read);
    before.is_some_and(|before| {
        before.settled && before.stamp == stamp && before.location == *location
    })
}

/// The read [`note_trash_stamp`] announced did not get to the panel (it failed
/// or was given up), so the next one is not to be left out.
pub(super) fn forget_trash_stamp(stamps: &TrashStamps, side: Side, tab_id: lcmd_core::TabId) {
    stamps
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&(side, tab_id));
}

impl LcmdWindow {
    /// The entries a drag that starts now carries: the marked rows when the
    /// pressed row is one of them, otherwise only the pressed row (the cursor
    /// follows a press only after the drag decision was taken, so the cursor
    /// row is not necessarily the one under the pointer).
    pub fn drag_entries(&self, side: Side) -> Vec<std::sync::Arc<lcmd_core::Entry>> {
        let entries = self.operation_entries(side);
        let crate::panel::Press::On(pressed) = self.panel(side).take_press() else {
            return entries;
        };
        let marked = !self.operation_marks_of(side).is_empty();
        match pressed {
            Some(key) if marked && entries.iter().any(|entry| entry.key() == key) => entries,
            Some(key) => {
                let store = self.controller().store.borrow();
                let tab = store.state().panel(side).active_tab();
                tab.listing
                    .entries
                    .iter()
                    .find(|entry| entry.key() == key)
                    .cloned()
                    .into_iter()
                    .collect()
            }
            None if marked => entries,
            None => Vec::new(),
        }
    }

    /// The names the folder of `side` lists, hidden ones included.
    pub(crate) fn listed_names(&self, side: Side) -> Vec<std::ffi::OsString> {
        let store = self.controller().store.borrow();
        let tab = store.state().panel(side).active_tab();
        tab.listing
            .entries
            .iter()
            .map(|entry| entry.name.clone())
            .collect()
    }

    pub fn operation_entries(&self, side: Side) -> Vec<std::sync::Arc<lcmd_core::Entry>> {
        let store = self.controller().store.borrow();
        let tab = store.state().panel(side).active_tab();
        // The context menu of an unmarked row acts on that row only.
        let only = self
            .imp()
            .interactions
            .get()
            .and_then(|interactions| interactions.cursor_only(side));
        // Marked items a filter or the hidden-files switch hides are not on
        // screen, so no command acts on them.
        let marked: Vec<_> = tab
            .visible_entries()
            .filter(|entry| match &only {
                Some(key) => entry.key() == *key,
                None => tab.marks.contains(&entry.key()),
            })
            .cloned()
            .collect();
        if marked.is_empty() {
            // The summary "Others" row of a usage view is never operated on.
            self.panel(side)
                .selected_entry()
                .filter(|entry| !crate::tools::usage_view::is_others_entry(entry))
                .into_iter()
                .collect()
        } else {
            marked
        }
    }

    /// The id of the tab `side` shows.
    pub(crate) fn active_tab_id(&self, side: Side) -> lcmd_core::TabId {
        let store = self.controller().store.borrow();
        store.state().panel(side).active_tab().id
    }

    /// The marked items of `side` that are on screen.
    pub(crate) fn marked_entries(&self, side: Side) -> Vec<std::sync::Arc<lcmd_core::Entry>> {
        let store = self.controller().store.borrow();
        let tab = store.state().panel(side).active_tab();
        tab.visible_entries()
            .filter(|entry| tab.marks.contains(&entry.key()))
            .cloned()
            .collect()
    }

    pub fn operation_marks(
        &self,
        side: Side,
        keys: &[lcmd_core::EntryKey],
    ) -> Vec<lcmd_core::EntryKey> {
        let store = self.controller().store.borrow();
        let marks = &store.state().panel(side).active_tab().marks;
        keys.iter()
            .filter(|key| marks.contains(key))
            .cloned()
            .collect()
    }

    /// Reloads the tabs showing something inside `archive` after a job rewrote
    /// the file (archives have no file watcher), background tabs included. The
    /// tab's folder itself is covered by its watcher.
    pub(crate) fn refresh_archive_panels(&self, archive: &std::path::Path) {
        let stale: Vec<(Side, lcmd_core::TabId)> = {
            let controller = self.controller();
            let store = controller.store.borrow();
            let state = store.state();
            [Side::Left, Side::Right]
                .into_iter()
                .flat_map(|side| {
                    state
                        .panel(side)
                        .tabs
                        .iter()
                        .filter(|tab| {
                            lcmd_core::ops::archive::archive_root(&tab.location) == Some(archive)
                        })
                        .map(move |tab| (side, tab.id))
                })
                .collect()
        };
        for (side, tab_id) in stale {
            self.dispatch(Msg::RefreshTab { side, tab_id });
        }
    }

    /// Reloads the background tabs (not the shown one of a panel) whose remote
    /// folder sends no change notifications, after an operation changed
    /// something there. A tab that is shown again would otherwise list the
    /// folder as it was when the tab was hidden.
    pub(crate) fn refresh_hidden_remote_tabs(&self) {
        let stale: Vec<(Side, lcmd_core::TabId)> = {
            let controller = self.controller();
            let store = controller.store.borrow();
            let state = store.state();
            [Side::Left, Side::Right]
                .into_iter()
                .flat_map(|side| {
                    let panel = state.panel(side);
                    let shown = panel.active_tab;
                    panel
                        .tabs
                        .iter()
                        .enumerate()
                        .filter(move |(index, _)| *index != shown)
                        .filter(|(_, tab)| {
                            // Those of the trash: `refresh_trash_panels`.
                            !lcmd_core::trash::is_trash(&tab.location)
                                && matches!(&tab.location, Location::Remote { uri } if !remote_is_watched(uri))
                        })
                        .map(move |(_, tab)| (side, tab.id))
                })
                .collect()
        };
        for (side, tab_id) in stale {
            self.dispatch(Msg::RefreshTab { side, tab_id });
        }
    }

    pub fn operation_succeeded(
        &self,
        side: Side,
        location: &Location,
        keys: &[lcmd_core::EntryKey],
    ) {
        if self.location(side) != *location {
            return;
        }
        // All at once: one message a file rendered the whole listing each
        // time, which froze the window for minutes after a big copy.
        let marked: Vec<_> = {
            let store = self.controller().store.borrow();
            let marks = &store.state().panel(side).active_tab().marks;
            keys.iter()
                .filter(|key| marks.contains(key))
                .cloned()
                .collect()
        };
        if !marked.is_empty() {
            self.dispatch(Msg::ToggleMarks { side, keys: marked });
        }
    }

    /// The toast's Show button: brings `directory` into view with the cursor on
    /// `select`. Uses the active panel when it already shows `directory`, else
    /// the inactive one (the usual copy/move target, navigated there if needed).
    pub fn show_result(&self, directory: &Location, select: Option<Location>) {
        let active = self.active();
        let side = if self.location(active) == *directory {
            active
        } else {
            active.other()
        };
        self.dispatch(Msg::SwitchActiveTo(side));
        if self.location(side) != *directory {
            self.dispatch(Msg::Navigate(directory.clone()));
        }
        if let Some(select) = select {
            self.select_location_when_loaded(side, select);
        }
    }

    /// Puts the cursor on `location` in the panel that shows its folder, if
    /// one does, without making that panel the active one.
    pub(crate) fn select_location_where_shown(&self, location: Location) {
        let Some(parent) = lcmd_core::parent_location(&location) else {
            return;
        };
        let active = self.active();
        for side in [active, active.other()] {
            if self.location(side) == parent {
                self.select_location(side, location, true);
                return;
            }
        }
    }

    pub fn select_location_when_loaded(&self, side: Side, location: Location) {
        self.select_location(side, location, false);
    }

    /// As [`Self::select_location_when_loaded`], for the result of a job: the
    /// panel the user is in by then stays the active one.
    pub(crate) fn select_job_result(&self, side: Side, location: Location) {
        self.select_location(side, location, true);
    }

    fn select_location(&self, side: Side, location: Location, keep_active: bool) {
        // Renders put the cursor on `location` as soon as it is listed.
        self.panel(side).set_follow_target(Some(location.clone()));
        let content = self.panel(side).active_content().downgrade();
        // Callers navigate first: the folder shown now is the one to wait in.
        let directory = self.location(side);
        let weak = self.downgrade();
        let mut attempts = 0;
        glib::timeout_add_local(Duration::from_millis(100), move || {
            let Some(window) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            // The user went elsewhere before it was listed: give up, or the
            // cursor would jump to it when they come back.
            if window.location(side) != directory {
                window.panel(side).set_follow_target(None);
                return glib::ControlFlow::Break;
            }
            // So did the user who moved the cursor in the meantime, and a later
            // result takes the place of this one.
            if !content
                .upgrade()
                .is_some_and(|content| content.follows(&location))
            {
                return glib::ControlFlow::Break;
            }
            attempts += 1;
            let selection = window.panel(side).selection();
            let found = (0..selection.n_items()).find_map(|index| {
                let entry = selection
                    .item(index)
                    .and_downcast::<crate::panel::entry_object::EntryObject>()
                    .and_then(|object| object.entry())?;
                (entry.location == location).then_some((index, entry))
            });
            if let Some((position, entry)) = found {
                selection.set_selected(position);
                // The render may already have selected it silently: make
                // sure the store's cursor follows too.
                let active = window.active();
                window.dispatch(Msg::SwitchActiveTo(side));
                window.dispatch(Msg::SetCursor(Some(entry.key())));
                if keep_active {
                    window.dispatch(Msg::SwitchActiveTo(active));
                }
                window.panel(side).set_follow_target(None);
                // Bring the row into view, and keep the focus ring on it,
                // not on "..".
                window.panel(side).reveal_cursor_row();
                return glib::ControlFlow::Break;
            }
            if window.is_filtered_out(side, &location) {
                window.panel(side).set_follow_target(None);
                let name = lcmd_core::location_name(&location).unwrap_or_default();
                window.notify(crate::window::notice::Notice::new(
                    // Translators: {name} is a file name. It exists, but the
                    // panel hides it, so the cursor cannot be put on it.
                    gettext("{name} is not shown because it is hidden or filtered out")
                        .fill(&[("name", &name.to_string_lossy())]),
                ));
                return glib::ControlFlow::Break;
            }
            // Give up after 5 s, but not while the listing is still being read
            // (a slow disk or network folder): the cursor follows once it is
            // listed. The hard limit only guards against a load that never ends.
            let loading = matches!(
                window
                    .controller()
                    .store
                    .borrow()
                    .state()
                    .panel(side)
                    .active_tab()
                    .load,
                lcmd_core::LoadState::Loading { .. }
            );
            if attempts >= if loading { 1800 } else { 50 } {
                window.panel(side).set_follow_target(None);
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }
    /// Whether the read folder on `side` has `location` but the panel does
    /// not show it (hidden files off, name mask or quick filter).
    fn is_filtered_out(&self, side: Side, location: &Location) -> bool {
        let controller = self.controller();
        let store = controller.store.borrow();
        let tab = store.state().panel(side).active_tab();
        matches!(tab.load, lcmd_core::LoadState::Loaded { .. })
            && tab
                .listing
                .entries
                .iter()
                .any(|entry| entry.location == *location)
            && !tab
                .visible_entries()
                .any(|entry| entry.location == *location)
    }

    pub fn location(&self, side: Side) -> Location {
        self.controller()
            .store
            .borrow()
            .state()
            .panel(side)
            .active_tab()
            .location
            .clone()
    }
    /// Whether the active tab on `side` shows hidden entries.
    pub(crate) fn show_hidden(&self, side: Side) -> bool {
        self.controller()
            .store
            .borrow()
            .state()
            .panel(side)
            .active_tab()
            .filter
            .show_hidden
    }
    /// The banner that says the window works with administrator rights.
    pub(crate) fn elevation_banner(&self) -> adw::Banner {
        self.imp().elevation_banner.get()
    }

    pub(crate) fn registry(&self) -> Arc<VfsRegistry> {
        self.controller().registry.clone()
    }

    /// What each tab's file comments were read from (`comments_ui`).
    pub(crate) fn comment_sources(&self) -> &crate::tools::comments_ui::Sources {
        &self.controller().comment_sources
    }

    /// A sender of messages for the store, for worker threads.
    pub(crate) fn msg_sender(&self) -> crate::window::msg_channel::MsgSender {
        self.controller().sender.clone()
    }

    /// Whether the view mode `id` shows the column `column` in the panel on
    /// `side`: switched on, and with room at the panel's width.
    pub(crate) fn view_mode_shows(&self, side: Side, id: &str, column: &str) -> bool {
        let width = self.panel(side).panel_width();
        if self.panel(side).narrowed_away(column) {
            return false;
        }
        self.controller()
            .view_modes
            .borrow()
            .iter()
            .find(|mode| mode.id == id)
            .is_some_and(|mode| {
                mode.columns.iter().any(|candidate| {
                    candidate.id == column
                        && candidate.visible
                        && lcmd_core::column_fits(column, candidate.hide_below, width)
                })
            })
    }

    /// Columns of the panel on `side` were shown or hidden by its width: those
    /// that came back need what they show.
    pub(super) fn columns_fit_changed(&self, side: Side) {
        // After the layout that noticed it.
        let weak = self.downgrade();
        glib::idle_add_local_once(move || {
            if let Some(window) = weak.upgrade() {
                let tab_id = window.with_state(|state| state.panel(side).active_tab().id);
                window.refresh_comments(side, tab_id, false);
                window.refresh_owner_names();
                crate::settings::columns_fit_changed();
            }
        });
    }

    /// Forgets every archive password kept in memory: encrypted archives ask
    /// again.
    pub(crate) fn forget_archive_passwords(&self) {
        self.registry().archives().forget_passwords();
        self.notify(
            crate::window::notice::Notice::new(gettext("Archive passwords forgotten"))
                .high()
                .timeout(3),
        );
    }

    /// The listing of a tab needs the password of `archive` (its names are
    /// encrypted): asks for it, remembers it and lists the tab again, or goes
    /// back where the tab was when the user cancels.
    pub(super) fn ask_listing_password(
        &self,
        side: Side,
        tab_id: lcmd_core::TabId,
        r#gen: u64,
        archive: &Location,
        wrong: bool,
    ) {
        let registry = self.registry();
        let check = crate::archives::archive_password::archive_check(&registry, archive);
        let weak = self.downgrade();
        let unlocked_archive = archive.clone();
        crate::archives::archive_password::ask(
            self,
            archive,
            wrong,
            Some(check),
            move |password| {
                let unlocked = password.is_some();
                if let Some(password) = password {
                    registry
                        .archives()
                        .remember_password(&unlocked_archive, password);
                }
                if let Some(window) = weak.upgrade() {
                    window.dispatch(Msg::ArchivePasswordAnswered {
                        side,
                        tab_id,
                        r#gen,
                        unlocked,
                    });
                }
            },
        );
    }
    /// Runs `f` on the active tab of `side` (borrowing the store, so `f` must
    /// not dispatch).
    pub(crate) fn with_active_tab<R>(
        &self,
        side: Side,
        f: impl FnOnce(&lcmd_core::TabState) -> R,
    ) -> R {
        f(self
            .controller()
            .store
            .borrow()
            .state()
            .panel(side)
            .active_tab())
    }
    /// Records where a tab's list was scrolled to when it left `location`.
    /// Straight into the state: it changes nothing on show, so none of the
    /// work of a full `dispatch` (focus, actions, title) runs for it.
    pub(crate) fn remember_view_top(
        &self,
        tab_id: u64,
        location: Location,
        top_key: Option<lcmd_core::EntryKey>,
        top_index: usize,
    ) {
        let _effects = self
            .controller()
            .store
            .borrow_mut()
            .dispatch(Msg::RememberViewTop {
                tab_id,
                location,
                top_key: top_key.map(Box::new),
                top_index,
            });
    }

    /// Renders every tab of both panels again from the current state.
    pub(crate) fn rerender_all_tabs(&self) {
        let tabs: Vec<(Side, u64)> = {
            let controller = self.controller();
            let store = controller.store.borrow();
            let state = store.state();
            [Side::Left, Side::Right]
                .into_iter()
                .flat_map(|side| state.panel(side).tabs.iter().map(move |tab| (side, tab.id)))
                .collect()
        };
        for (side, tab_id) in tabs {
            self.rerender_tab(side, tab_id);
        }
    }

    /// Renders tab `tab_id` of `side` again from the current state.
    pub(crate) fn rerender_tab(&self, side: Side, tab_id: u64) {
        let store = self.controller().store.borrow();
        if let Some(tab) = store
            .state()
            .panel(side)
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            && let Some(panel) = self.panel(side).tab_content(tab_id)
        {
            panel.render(tab);
            self.panel(side).refresh_tab_label(tab);
        }
    }

    /// Reloads every tab of both panels, background ones included (the rights
    /// of the session changed: administrator mode entered or left).
    pub(crate) fn refresh_all_tabs(&self) {
        let tabs: Vec<(Side, lcmd_core::TabId)> = {
            let controller = self.controller();
            let store = controller.store.borrow();
            let state = store.state();
            [Side::Left, Side::Right]
                .into_iter()
                .flat_map(|side| state.panel(side).tabs.iter().map(move |tab| (side, tab.id)))
                .collect()
        };
        for (side, tab_id) in tabs {
            self.dispatch(Msg::RefreshTab { side, tab_id });
        }
    }

    /// After a job: re-reads the tabs that show the trash, if it has changed
    /// since they were read (the GIO watcher cannot see a trash another backend
    /// manages, and the crate's trash has none). Calls close together are one
    /// look, and the trash is not listed for it.
    pub(crate) fn refresh_trash_panels(&self) {
        if self.trash_tabs().is_empty() || self.controller().trash_check_due.replace(true) {
            return;
        }
        let window = self.downgrade();
        // Time for the watcher to report the change, and to read for it.
        glib::timeout_add_local_once(TRASH_LOOK_AFTER, move || {
            let Some(window) = window.upgrade() else {
                return;
            };
            window.controller().trash_check_due.set(false);
            let root = lcmd_core::trash::root();
            let vfs = window.registry().resolve(&root);
            let window = window.downgrade();
            glib::spawn_future_local(async move {
                let stamp = gtk::gio::spawn_blocking(move || {
                    vfs.change_stamp(&root).map(|(stamp, _)| stamp)
                })
                .await;
                if let Some(window) = window.upgrade() {
                    window.refresh_changed_trash_tabs(stamp.ok().flatten());
                }
            });
        });
    }

    /// The tabs that show the trash, or a folder in it.
    fn trash_tabs(&self) -> Vec<(Side, lcmd_core::TabId, Location)> {
        self.with_state(|state| {
            [Side::Left, Side::Right]
                .into_iter()
                .flat_map(|side| {
                    state
                        .panel(side)
                        .tabs
                        .iter()
                        .filter(|tab| lcmd_core::trash::is_trash(&tab.location))
                        .map(move |tab| (side, tab.id, tab.location.clone()))
                })
                .collect()
        })
    }

    fn refresh_changed_trash_tabs(&self, stamp: Option<u64>) {
        for (side, tab_id, location) in self.trash_tabs() {
            let changed = self
                .controller()
                .trash_stamps
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&(side, tab_id))
                .is_none_or(|read| read.location != location || Some(read.stamp) != stamp);
            if changed {
                self.dispatch(Msg::RefreshTab { side, tab_id });
            }
        }
    }

    /// Re-reads the panels that show `location`.
    pub(crate) fn refresh_shown(&self, location: &Location) {
        let active = self.active();
        for side in [Side::Left, Side::Right] {
            if self.location(side) == *location {
                self.dispatch(Msg::SwitchActiveTo(side));
                self.dispatch(Msg::Refresh);
            }
        }
        self.dispatch(Msg::SwitchActiveTo(active));
    }

    pub(crate) fn refresh_virtual_after_operation(
        &self,
        side: Side,
        location: &Location,
        keys: &[lcmd_core::EntryKey],
    ) {
        if !matches!(location, Location::Virtual { .. }) || self.location(side) != *location {
            return;
        }
        if crate::tools::usage_view::is_usage(location) {
            crate::tools::usage_view::after_operation(self, location, keys);
            return;
        }
        if crate::tools::duplicates_view::is_results(location) {
            // Deleted rows leave, and so do the groups they leave without a twin.
            crate::tools::duplicates_view::refresh(self, side);
            return;
        }
        if crate::tools::branch_view::is_branch(location) {
            // Branch views are rescanned in the background rather than re-read here.
            let active = self.active();
            self.dispatch(Msg::SwitchActiveTo(side));
            self.dispatch(Msg::Refresh);
            self.dispatch(Msg::SwitchActiveTo(active));
            return;
        }
        let mut entries = Vec::new();
        if let Err(error) = self.registry().resolve(location).read_dir(
            location,
            &CancelToken::default(),
            &mut |batch| {
                entries.extend(batch);
            },
        ) {
            eprintln!("Could not refresh search results: {error}");
            self.notify(
                crate::window::notice::Notice::new(
                    gettext("Could not refresh search results: {error}").fill(&[("error", &error)]),
                )
                .anywhere()
                .high(),
            );
            return;
        }
        let registry = self.registry();
        let mut gone = Vec::new();
        entries.retain(|entry| {
            if !keys.contains(&entry.key()) {
                return true;
            }
            match registry.resolve(&entry.location).stat(&entry.location) {
                Ok(_) => true,
                Err(missing) if missing.is_not_found() => {
                    gone.push(entry.clone());
                    false
                }
                Err(error) => {
                    eprintln!("Could not refresh {}: {error}", entry.location);
                    // Translators: {location} is a file or folder address.
                    self.notify(
                        crate::window::notice::Notice::new(
                            gettext("Could not refresh {location}: {error}")
                                .fill(&[("location", &entry.location), ("error", &error)]),
                        )
                        .anywhere()
                        .high(),
                    );
                    true
                }
            }
        });
        crate::panel::results_view::keep_dropped(location, gone);
        self.registry().register(
            location.clone(),
            Arc::new(lcmd_core::MemoryVfs::new(entries)),
        );
        crate::panel::results_check::refresh_tabs(location);
    }
    pub fn tab_settings(&self, side: Side) -> (lcmd_core::SortSpec, String) {
        let store = self.controller().store.borrow();
        let tab = store.state().panel(side).active_tab();
        (tab.sort.clone(), tab.view_mode.clone())
    }
    pub fn set_view_modes(&self, modes: Vec<lcmd_core::ViewModeConfig>) {
        *self.controller().view_modes.borrow_mut() = modes;
        self.leave_removed_views();
        self.refresh_view_menu();
        for side in [Side::Left, Side::Right] {
            let panel = self.panel(side);
            panel.invalidate_mode();
            let id = self.tab_settings(side).1;
            let modes = self.controller().view_modes.borrow();
            panel.configure_mode(&id, modes.iter().find(|mode| mode.id == id));
        }
        // A newly shown Comment column needs its comments.
        for side in [Side::Left, Side::Right] {
            let tab_id = self.with_state(|state| state.panel(side).active_tab().id);
            self.refresh_comments(side, tab_id, false);
        }
        // And a newly shown Owner column its names.
        self.refresh_owner_names();
        // Preferences says which columns have no room.
        crate::settings::columns_fit_changed();
    }
    /// The custom column definitions changed: compile them, rebuild the custom
    /// columns of every tab and sort again where a custom column is the sort key.
    pub(super) fn apply_custom_columns(&self, config: &lcmd_core::Config) {
        let columns = crate::panel::custom_columns::compile(&config.custom_columns);
        let modes = self.controller().view_modes.borrow().clone();
        let state = self.state_snapshot();
        for side in [Side::Left, Side::Right] {
            self.panel(side).refresh_custom_columns(&modes, &|tab_id| {
                state
                    .panel(side)
                    .tabs
                    .iter()
                    .find(|tab| tab.id == tab_id)
                    .map(|tab| tab.view_mode.clone())
            });
        }
        self.dispatch(Msg::SetCustomColumns(columns));
    }

    /// Fills the custom columns again after the fields of plugins changed.
    pub(crate) fn refresh_field_columns(&self) {
        self.forget_field_sorts();
        self.apply_custom_columns(&self.config_snapshot());
    }

    pub fn view_modes(&self) -> Vec<lcmd_core::ViewModeConfig> {
        let mut modes = self.controller().view_modes.borrow_mut();
        for side in [self.active().other(), self.active()] {
            let panel = self.panel(side);
            if let Some(mode) = modes
                .iter_mut()
                .find(|mode| mode.id == panel.configured_mode())
                && mode.kind == "columns"
            {
                panel.save_column_widths(mode);
            }
        }
        modes.clone()
    }
    /// The pattern history is the application's, shared by every window.
    pub fn set_pattern_history(&self, history: Vec<lcmd_core::Pattern>) {
        self.operations().set_pattern_history(history);
    }
    pub fn pattern_history(&self) -> Vec<lcmd_core::Pattern> {
        self.operations().pattern_history()
    }
    pub(crate) fn pattern_history_edit(&self, edit: impl FnOnce(&mut Vec<lcmd_core::Pattern>)) {
        self.operations().pattern_history_edit(edit);
    }
    pub fn custom_view(&self) {
        self.custom_view_for(self.active());
    }
    /// Shows the first custom view in `side`, or the next one when a custom
    /// view is shown there already.
    pub(crate) fn custom_view_for(&self, side: Side) {
        let current = self.tab_settings(side).1;
        let next = lcmd_core::next_custom_view(&self.controller().view_modes.borrow(), &current)
            .map(str::to_owned);
        if let Some(mode) = next {
            self.dispatch(Msg::SetPanelViewMode { side, mode });
        } else {
            self.show_setting_error(&gettext("No custom view is configured"));
        }
    }
    /// Tabs that show a custom view which is not configured (any more) go back
    /// to Full: background and closed tabs of the session included.
    fn leave_removed_views(&self) {
        let kept: Vec<String> = self
            .controller()
            .view_modes
            .borrow()
            .iter()
            .map(|mode| mode.id.clone())
            .collect();
        let removed = |id: &str| lcmd_core::is_custom_view(id) && !kept.iter().any(|k| k == id);
        for side in [Side::Left, Side::Right] {
            if removed(&self.tab_settings(side).1) {
                self.dispatch(Msg::SetPanelViewMode {
                    side,
                    mode: "full".to_owned(),
                });
            }
        }
        let others = self.with_state(|state| {
            state.panels.iter().any(|panel| {
                panel
                    .tabs
                    .iter()
                    .chain(&panel.closed_tabs)
                    .any(|tab| removed(&tab.view_mode))
            })
        });
        if others {
            self.dispatch(Msg::DropViewModes { kept });
        }
    }
    /// Whether a view mode `id` is configured.
    pub(crate) fn has_view_mode(&self, id: &str) -> bool {
        self.controller()
            .view_modes
            .borrow()
            .iter()
            .any(|mode| mode.id == id)
    }
    /// Lists the custom views by name in the Left and Right menus.
    pub(crate) fn refresh_view_menu(&self) {
        let custom: Vec<(String, String)> = self
            .controller()
            .view_modes
            .borrow()
            .iter()
            .filter(|mode| lcmd_core::is_custom_view(&mode.id))
            .map(|mode| (mode.id.clone(), mode.name.clone()))
            .collect();
        if let Some(model) = self.imp().main_menu_button.menu_model() {
            lcmd_app::command_surfaces::refresh_view_menu(&model, &custom);
        }
    }
    pub fn is_loading(&self) -> bool {
        self.controller()
            .store
            .borrow()
            .state()
            .panels
            .iter()
            .any(|panel| {
                matches!(
                    panel.active_tab().load,
                    lcmd_core::LoadState::Loading { .. }
                )
            })
    }

    pub fn listing_error(&self) -> Option<String> {
        self.controller()
            .store
            .borrow()
            .state()
            .panels
            .iter()
            .find_map(|panel| match &panel.active_tab().load {
                lcmd_core::LoadState::Failed { message, .. } => Some(message.clone()),
                _ => None,
            })
    }
}

/// `entries` without those inside a folder that is among them (rows of a
/// branch view or of search results): a move or deletion of the folder takes
/// them along, and on their own they would be gone when their turn comes.
pub(crate) fn without_nested(
    mut entries: Vec<std::sync::Arc<lcmd_core::Entry>>,
) -> Vec<std::sync::Arc<lcmd_core::Entry>> {
    // A link to a folder takes nothing along.
    let folders: std::collections::HashSet<Location> = entries
        .iter()
        .filter(|entry| entry.kind == lcmd_core::EntryKind::Dir)
        .map(|entry| entry.location.clone())
        .collect();
    if !folders.is_empty() {
        entries.retain(|entry| {
            !std::iter::successors(
                lcmd_core::parent_location(&entry.location),
                lcmd_core::parent_location,
            )
            .any(|folder| folders.contains(&folder))
        });
    }
    entries
}

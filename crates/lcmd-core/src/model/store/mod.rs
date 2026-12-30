use std::collections::HashSet;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};

use crate::{
    Entry, EntryKey, Location, Mask, SortKey, SortSpec,
    state::{
        AppState, LoadState, Side, TabId, TabLock, TabState,
        tab::{QuickFilterMode, QuickFilterState},
    },
};

/// What [`Msg::MarkMatching`] marks (boxed: the message stays small).
#[derive(Clone, Debug)]
pub struct MarkMatching {
    pub mask: Mask,
    pub conditions: Arc<crate::MarkConditions>,
    /// The calculated folder totals.
    pub folder_sizes: Arc<std::collections::HashMap<EntryKey, u64>>,
    /// What "in the last N days" counts back from.
    pub now: std::time::SystemTime,
    pub marked: bool,
}

#[derive(Clone, Debug)]
pub enum Msg {
    Navigate(Location),
    /// Show `location` in a specific tab (also a background one), e.g. when
    /// the drive it shows is unmounted. Does nothing if the tab is gone.
    NavigateTab {
        side: Side,
        tab_id: TabId,
        location: Location,
    },
    /// Take a tab (also a background one) out of the archive `container`, which
    /// it shows from inside: to the folder holding it, with the cursor on it,
    /// e.g. when the plugin that reads it is turned off.
    LeaveArchive {
        side: Side,
        tab_id: TabId,
        container: Location,
    },
    /// Leaves the places of the plugins `plugins` that a tab shows (also from
    /// inside an archive there): to where it was before, or to `home` when its
    /// history has no other place. For a plugin that is turned off.
    LeavePlace {
        side: Side,
        tab_id: TabId,
        plugins: std::collections::BTreeSet<String>,
        home: Location,
    },
    /// Reload a specific tab (also a background one) at its own location, keeping
    /// its cursor and marks, e.g. when the archive it shows was rewritten. Does
    /// nothing if the tab is gone.
    RefreshTab {
        side: Side,
        tab_id: TabId,
    },
    GoParent,
    HistoryBack,
    HistoryForward,
    HistoryJump {
        backwards: bool,
        steps: usize,
    },
    Refresh,
    SwapPanels,
    TargetEqualsSource,
    WatchChanged {
        side: Side,
        tab_id: TabId,
        r#gen: u64,
        paths: Vec<std::path::PathBuf>,
    },
    ListingDelta {
        side: Side,
        tab_id: TabId,
        r#gen: u64,
        removed: Vec<EntryKey>,
        upserted: Vec<Entry>,
    },
    ListingChunk {
        side: Side,
        tab_id: TabId,
        r#gen: u64,
        entries: Vec<Entry>,
    },
    ListingDone {
        side: Side,
        tab_id: TabId,
        r#gen: u64,
    },
    ListingFailed {
        side: Side,
        tab_id: TabId,
        r#gen: u64,
        message: String,
        /// The details of a volume or disk image that cannot be browsed.
        diagnosis: Option<Arc<crate::vfs::archive::vdisk::VolumeDiagnosis>>,
        /// The location could not be read for lack of permission.
        denied: bool,
        /// The server of the location is not connected (any more).
        unconnected: bool,
    },
    /// The [`crate::FsInfo`] of the location being listed, resolved by the listing
    /// worker (where `Vfs::info` may block) and stored in
    /// [`crate::state::TabState::fs_info`] for the policy checks of the UI.
    ListingInfo {
        side: Side,
        tab_id: TabId,
        r#gen: u64,
        info: Arc<crate::FsInfo>,
    },
    /// The Git status of a tab's folder, found off the main thread
    /// ([`crate::git::GitService`]); `None` when it is not in a working tree (or
    /// the Git column is switched off). Ignored when the tab is gone or shows
    /// another location by now.
    SetGitView {
        side: Side,
        tab_id: TabId,
        location: Location,
        view: Option<crate::git::GitView>,
    },
    /// The comments of a tab's folder, read off the main thread
    /// ([`crate::comments`]). With `covered` (comments read file by file: the
    /// names the answer was read for) they replace only what the tab knew
    /// about those names; without it they replace everything. Ignored when the
    /// tab is gone or shows another location by now.
    SetComments {
        side: Side,
        tab_id: TabId,
        location: Location,
        comments: Option<Arc<crate::comments::FolderComments>>,
        covered: Option<Vec<String>>,
    },
    MoveCursor(isize),
    SetCursor(Option<EntryKey>),
    SwitchActive,
    SwitchActiveTo(Side),
    ToggleMark,
    ToggleMarkEntry(EntryKey),
    /// Toggles the marks of many entries of a panel's active tab as one change
    /// (entries that are not listed or cannot be marked are ignored).
    ToggleMarks {
        side: Side,
        keys: Vec<EntryKey>,
    },
    /// Marks or unmarks every one of `keys` (entries of the listing of the
    /// panel's active tab that can be marked; the others are ignored).
    MarkKeys {
        side: Side,
        keys: Vec<EntryKey>,
        marked: bool,
    },
    ClearMarks,
    /// Replaces the marks of a panel's active tab with `keys` (entries of its
    /// listing that can be marked; the others are ignored).
    SetMarks {
        side: Side,
        keys: Vec<EntryKey>,
    },
    SetSort(SortSpec),
    /// The order of names changed ([`crate::name_order`]): every tab follows it
    /// and its listing is sorted again.
    SetNameOrder(crate::name_order::NameOrder),
    /// The custom columns changed (config loaded or edited): listings sorted by a
    /// custom column are sorted again, and a sort by a column that no longer exists
    /// falls back to the default sort.
    SetCustomColumns(Arc<crate::CustomColumns>),
    /// Names of accounts of this computer, looked up off the main thread for
    /// the Owner column ([`crate::owner`]). Tabs sorted by it are sorted again.
    SetAccountNames(crate::owner::AccountNames),
    SetPanelSort {
        side: Side,
        sort: SortSpec,
    },
    MarkMask {
        mask: Mask,
        marked: bool,
    },
    /// Marks or unmarks the visible entries whose name `mask` matches and that
    /// meet the conditions. `folder_sizes` are the calculated folder totals (a
    /// folder without one fails a size condition); `now` is what "in the last
    /// N days" counts back from.
    MarkMatching(Box<MarkMatching>),
    InvertMarks,
    MarkRange(EntryKey),
    SetFilter(Mask),
    ToggleHidden,
    TogglePanelHidden(Side),
    QuickSearch(String),
    SetQuickFilter {
        side: Side,
        query: String,
        mode: QuickFilterMode,
    },
    DisableQuickFilter(Side),
    SetViewMode(String),
    /// The configured view modes changed: every tab, closed ones included, that
    /// shows a custom view which is not in `kept` goes back to Full. The window
    /// renders the active tabs itself (`SetPanelViewMode`).
    DropViewModes {
        kept: Vec<String>,
    },
    SetPanelViewMode {
        side: Side,
        mode: String,
    },
    /// Gives a tab, shown or closed, back what removing a view mode or a
    /// custom column took from it, unless it was changed since: the view (it
    /// was sent to Full) and the sort order (it was reset to the default).
    RestoreTabView {
        side: Side,
        tab_id: TabId,
        view_mode: Option<String>,
        sort: Option<SortSpec>,
    },
    /// The app reports the first visible entry of a folder its tab is leaving
    /// (the scroll position to come back to).
    RememberViewTop {
        tab_id: TabId,
        location: Location,
        // Boxed: `Msg` must stay small (the `Err` of a channel send).
        top_key: Option<Box<EntryKey>>,
        top_index: usize,
    },
    OpenTab,
    OpenTabAt(Location),
    /// Locks the active tab of the active panel in the given way, or unlocks
    /// it when it is locked that way already (`TabLock::Unlocked` unlocks).
    /// A locked tab keeps its folder (see [`crate::state::TabLock`]).
    ToggleTabLock(TabLock),
    /// Puts a tab that came from another window into a panel at `position`
    /// (its folder is listed again; history, sort, view mode, marks and lock
    /// stay); with `replace` it replaces the panel's tabs.
    AdoptTab {
        side: Side,
        // Boxed: `Msg` must stay small.
        tab: Box<TabState>,
        position: usize,
        replace: bool,
    },
    /// Takes a tab out of a panel because it moves to another window; unlike
    /// closing it, nothing is remembered for "Reopen tab" and a lock does not
    /// prevent it.
    DetachTab {
        side: Side,
        tab_id: TabId,
    },
    /// Show `location` in the active panel (a new tab when `new_tab`), with the
    /// cursor on `cursor` once it is listed. Used for "reveal" requests.
    OpenAt {
        location: Location,
        cursor: Option<EntryKey>,
        new_tab: bool,
    },
    CloseTab {
        side: Side,
        tab_id: TabId,
    },
    SelectTab {
        side: Side,
        index: usize,
    },
    MoveTab {
        from: Side,
        to: Side,
        tab_id: TabId,
        position: usize,
    },
    ReopenClosedTab,
    /// The listing of a tab failed because the archive `archive` needs a password
    /// (its names are encrypted) or refused the one given (`wrong`). The tab shows
    /// `message` and the app asks for the password ([`Effect::AskArchivePassword`]).
    ListingNeedsPassword {
        side: Side,
        tab_id: TabId,
        r#gen: u64,
        archive: Location,
        wrong: bool,
        message: String,
    },
    /// Cancels the read of a tab and goes back to what it showed before.
    CancelLoad {
        side: Side,
        tab_id: TabId,
    },
    /// The read of a tab has made no progress for a while (until the next
    /// entries arrive).
    ListingWaiting {
        side: Side,
        tab_id: TabId,
        r#gen: u64,
    },
    /// The folder a tab shows was seen missing (watcher, or a read that did not
    /// find it).
    FolderVanished {
        side: Side,
        tab_id: TabId,
        location: Location,
    },
    /// The answer to [`Effect::CheckFolder`]: `location` is gone, `parent` is
    /// the nearest folder above it that exists.
    FolderGone {
        side: Side,
        tab_id: TabId,
        location: Location,
        parent: Location,
    },
    /// A start found the folder of a restored tab gone: it shows `parent`,
    /// without the gone folder in its history
    /// ([`crate::model::saved_folder`]).
    SavedFolderGone {
        side: Side,
        tab_id: TabId,
        location: Location,
        parent: Location,
    },
    /// The answer to [`Effect::CheckFolder`]: the folder that was seen missing
    /// is there (again): read it anew.
    FolderBack {
        side: Side,
        tab_id: TabId,
        location: Location,
    },
    /// The answer to [`Effect::AskArchivePassword`]: `unlocked` lists the tab's
    /// location again (the password is remembered by then); otherwise the tab goes
    /// back to where it was before (its history, else the archive's folder).
    /// Ignored when the tab shows something else by now.
    ArchivePasswordAnswered {
        side: Side,
        tab_id: TabId,
        r#gen: u64,
        unlocked: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    LoadListing {
        side: Side,
        tab_id: TabId,
        location: Location,
        r#gen: u64,
    },
    CancelListing {
        side: Side,
        tab_id: TabId,
        r#gen: u64,
    },
    /// Ask for the password of `archive` (shown in the active tab of `side`), then
    /// answer with [`Msg::ArchivePasswordAnswered`].
    AskArchivePassword {
        side: Side,
        tab_id: TabId,
        r#gen: u64,
        archive: Location,
        wrong: bool,
    },
    /// Watch the folder of a listing that is on show again without reading it
    /// (a cancelled navigation returned to it).
    WatchFolder {
        side: Side,
        tab_id: TabId,
        location: Location,
        r#gen: u64,
    },
    /// Look off the main thread, after a moment, whether the folder a tab
    /// shows is still there: answer with [`Msg::FolderGone`], or (only when
    /// `seen_gone`) [`Msg::FolderBack`].
    CheckFolder {
        side: Side,
        tab_id: TabId,
        location: Location,
        seen_gone: bool,
    },
    /// Say that the folder `gone`, which a panel showed, no longer exists.
    NotifyFolderGone { gone: Location },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StateChange {
    Navigated {
        side: Side,
        tab_id: TabId,
    },
    ListingChanged {
        side: Side,
        tab_id: TabId,
    },
    CursorMoved {
        side: Side,
        tab_id: TabId,
    },
    ActivePanelChanged {
        active: Side,
    },
    MarksChanged {
        side: Side,
        tab_id: TabId,
    },
    SortChanged {
        side: Side,
        tab_id: TabId,
    },
    /// The tab's [`crate::state::TabState::fs_info`] changed: re-evaluate which
    /// operations are allowed.
    FsInfoChanged {
        side: Side,
        tab_id: TabId,
    },
    /// The tab's [`crate::state::TabState::git`] changed.
    GitChanged {
        side: Side,
        tab_id: TabId,
    },
    /// [`crate::state::AppState::account_names`] grew.
    AccountNamesChanged,
    /// The tab's [`crate::state::TabState::comments`] changed.
    CommentsChanged {
        side: Side,
        tab_id: TabId,
    },
}

#[derive(Default)]
pub struct Store {
    state: AppState,
    subscribers: Vec<Sender<StateChange>>,
}

impl Store {
    pub fn new(state: AppState) -> Self {
        Self {
            state,
            subscribers: Vec::new(),
        }
    }

    pub fn state(&self) -> &AppState {
        &self.state
    }

    pub fn subscribe(&mut self) -> Receiver<StateChange> {
        let (sender, receiver) = mpsc::channel();
        self.subscribers.push(sender);
        receiver
    }

    pub fn dispatch(&mut self, message: Msg) -> Vec<Effect> {
        let (effects, change) = reduce(&mut self.state, message);
        if let Some(change) = change {
            self.subscribers
                .retain(|subscriber| subscriber.send(change.clone()).is_ok());
        }
        effects
    }
}

/// Sets the marks of `keys` to `marked`, or toggles each (`None`).
fn change_marks(
    state: &mut AppState,
    side: Side,
    keys: &[EntryKey],
    marked: Option<bool>,
) -> (Vec<Effect>, Option<StateChange>) {
    let tab = state.panel_mut(side).active_tab_mut();
    let wanted: std::collections::HashSet<&EntryKey> = keys.iter().collect();
    let names: std::collections::HashSet<&std::ffi::OsStr> =
        keys.iter().map(|key| key.name.as_os_str()).collect();
    let present: Vec<EntryKey> = tab
        .listing
        .entries
        .iter()
        .filter(|entry| markable(entry) && names.contains(entry.name.as_os_str()))
        .map(|entry| entry.key())
        .filter(|key| wanted.contains(key))
        .collect();
    if present.is_empty() {
        return (Vec::new(), None);
    }
    for key in present {
        match marked {
            Some(marked) => tab.marks.set(key, marked),
            None => {
                tab.marks.toggle(key);
            }
        }
    }
    (
        Vec::new(),
        Some(StateChange::MarksChanged {
            side,
            tab_id: tab.id,
        }),
    )
}

/// Whether an entry can carry a mark: the summary "Others" row of a disk usage listing
/// stands for many items and cannot be marked.
fn markable(entry: &Entry) -> bool {
    !matches!(
        entry.extra.get(crate::disk_usage::APP_USAGE_OTHERS),
        Some(crate::PropertyValue::Bool(true))
    )
}

pub fn update(state: &mut AppState, message: Msg) -> Vec<Effect> {
    reduce(state, message).0
}

fn reduce(state: &mut AppState, message: Msg) -> (Vec<Effect>, Option<StateChange>) {
    let shown = slow::shown_tabs(state);
    let (mut effects, change) = reduce_message(state, message);
    effects.extend(slow::checks_for_shown(state, shown));
    (effects, change)
}

fn reduce_message(state: &mut AppState, message: Msg) -> (Vec<Effect>, Option<StateChange>) {
    match message {
        Msg::CancelLoad { side, tab_id } => slow::cancel_load(state, side, tab_id),
        Msg::ListingWaiting {
            side,
            tab_id,
            r#gen,
        } => slow::listing_waiting(state, side, tab_id, r#gen),
        Msg::FolderVanished {
            side,
            tab_id,
            location,
        } => slow::folder_vanished(state, side, tab_id, &location),
        Msg::FolderGone {
            side,
            tab_id,
            location,
            parent,
        } => slow::folder_gone(state, side, tab_id, &location, parent),
        Msg::SavedFolderGone {
            side,
            tab_id,
            location,
            parent,
        } => slow::saved_folder_gone(state, side, tab_id, &location, parent),
        Msg::FolderBack {
            side,
            tab_id,
            location,
        } => slow::folder_back(state, side, tab_id, &location),
        Msg::RememberViewTop {
            tab_id,
            location,
            top_key,
            top_index,
        } => {
            for panel in &mut state.panels {
                if let Some(tab) = panel.tabs.iter_mut().find(|tab| tab.id == tab_id) {
                    let top_key = top_key.map(|key| *key);
                    tab.history.set_top(&location, top_key.clone(), top_index);
                    tab.view_memory.set_top(&location, top_key, top_index);
                    break;
                }
            }
            (Vec::new(), None)
        }
        Msg::Navigate(location) => {
            let side = state.active;
            let mut effects = if state.active_tab().location == location {
                Vec::new()
            } else {
                divert_from_locked(state, side)
            };
            let (more, change) = navigate(state, side, location, true, None);
            effects.extend(more);
            (effects, change)
        }
        Msg::NavigateTab {
            side,
            tab_id,
            location,
        } => {
            match state
                .panel(side)
                .tabs
                .iter()
                .position(|tab| tab.id == tab_id)
            {
                Some(index) => navigate_tab(state, side, index, location, true, None, false),
                None => (Vec::new(), None),
            }
        }
        Msg::LeaveArchive {
            side,
            tab_id,
            container,
        } => leave_archive(state, side, tab_id, &container),
        Msg::LeavePlace {
            side,
            tab_id,
            plugins,
            home,
        } => leave_place(state, side, tab_id, &plugins, home),
        Msg::RefreshTab { side, tab_id } => {
            match state
                .panel(side)
                .tabs
                .iter()
                .position(|tab| tab.id == tab_id)
            {
                Some(index) => {
                    let tab = &state.panel(side).tabs[index];
                    let (location, cursor) = (tab.location.clone(), tab.cursor.clone());
                    navigate_tab(state, side, index, location, false, cursor, false)
                }
                None => (Vec::new(), None),
            }
        }
        Msg::OpenTab => {
            let side = state.active;
            let source = unlocked_copy(state.active_tab());
            open_tab(state, side, source, None)
        }
        Msg::OpenTabAt(location) => {
            let side = state.active;
            let source = unlocked_copy(state.active_tab());
            open_tab(state, side, source, Some(location))
        }
        Msg::ToggleTabLock(lock) => {
            let tab = state.panel_mut(state.active).active_tab_mut();
            if lock == TabLock::Unlocked || tab.lock == lock {
                tab.lock = TabLock::Unlocked;
                tab.lock_home = None;
            } else {
                tab.lock = lock;
                tab.lock_home = Some(tab.location.clone());
            }
            let (side, tab_id) = (state.active, state.active_tab().id);
            (Vec::new(), Some(StateChange::Navigated { side, tab_id }))
        }
        Msg::AdoptTab {
            side,
            tab,
            position,
            replace,
        } => adopt_tab(state, side, *tab, position, replace),
        Msg::DetachTab { side, tab_id } => detach_tab(state, side, tab_id),
        Msg::OpenAt {
            location,
            cursor,
            new_tab,
        } => {
            let side = state.active;
            if new_tab {
                let source = unlocked_copy(state.active_tab());
                let result = open_tab(state, side, source, Some(location));
                state.panel_mut(side).active_tab_mut().cursor = cursor;
                result
            } else {
                let mut effects = if state.active_tab().location == location {
                    Vec::new()
                } else {
                    divert_from_locked(state, side)
                };
                let (more, change) = navigate(state, side, location, true, cursor);
                effects.extend(more);
                (effects, change)
            }
        }
        Msg::CloseTab { side, tab_id } => close_tab(state, side, tab_id),
        Msg::SelectTab { side, index } => {
            state.active = side;
            let selected = {
                let panel = state.panel_mut(side);
                if index >= panel.tabs.len() || index == panel.active_tab {
                    None
                } else {
                    panel.active_tab = index;
                    let tab = panel.active_tab();
                    // A tab locked with "folder changes allowed" returns to its
                    // folder when it is switched to again.
                    let location = match (&tab.lock, &tab.lock_home) {
                        (TabLock::Roaming, Some(home)) => home.clone(),
                        _ => tab.location.clone(),
                    };
                    Some((tab.load == LoadState::Idle, location, tab.id))
                }
            };
            let Some((load_idle, location, tab_id)) = selected else {
                return (Vec::new(), None);
            };
            if state.panel(side).active_tab().location != location {
                return navigate(state, side, location, false, None);
            }
            if load_idle {
                return navigate(state, side, location, false, None);
            }
            (Vec::new(), Some(StateChange::Navigated { side, tab_id }))
        }
        Msg::MoveTab {
            from,
            to,
            tab_id,
            position,
        } => move_tab(state, from, to, tab_id, position),
        Msg::ReopenClosedTab => {
            let side = state.active;
            let Some(mut tab) = state.panel_mut(side).closed_tabs.pop() else {
                return (Vec::new(), None);
            };
            tab.id = next_tab_id(state);
            open_tab(state, side, tab, None)
        }
        Msg::GoParent => {
            let side = state.active;
            let tab = state.panel(side).active_tab();
            let current = tab.location.clone();
            // The root of an archive entered from a virtual view leads back to it.
            let back_to_view = match (&current, &tab.archive_return) {
                (Location::Archive { container, inner }, Some(back))
                    if inner.0.as_os_str().is_empty() && **container == back.archive =>
                {
                    Some(back.from.clone())
                }
                _ => None,
            };
            let Some(parent) = back_to_view.or_else(|| parent_location(&current)) else {
                return (Vec::new(), None);
            };
            let cursor = Some(entry_key_in_parent(&current));
            let mut effects = divert_from_locked(state, side);
            let (more, change) = navigate(state, side, parent, true, cursor);
            effects.extend(more);
            (effects, change)
        }
        Msg::HistoryBack => history_navigate(state, true),
        Msg::HistoryForward => history_navigate(state, false),
        Msg::HistoryJump { backwards, steps } => {
            let side = state.active;
            let jump_possible = {
                let history = &state.panel(side).active_tab().history;
                steps > 0
                    && if backwards {
                        history.can_go_back()
                    } else {
                        history.can_go_forward()
                    }
            };
            let mut effects = if jump_possible {
                divert_from_locked(state, side)
            } else {
                Vec::new()
            };
            let tab = state.panel_mut(side).active_tab_mut();
            let before = tab.history.clone();
            let mut current = tab.location.clone();
            let mut view = tab.view_memory.view_of(&current, tab.cursor.clone());
            let mut history = tab.history.clone();
            let mut moved = false;
            for step in 0..steps {
                let destination = if backwards {
                    history.back_step(&current, view.clone(), step == 0)
                } else {
                    history.forward_step(&current, view.clone(), step == 0)
                };
                let Some((destination, destination_view)) = destination else {
                    break;
                };
                current = destination;
                view = destination_view;
                moved = true;
            }
            if moved {
                tab.history = history;
                let (more, change) = arrive_by_history(state, side, current, view);
                slow::keep_history(state, side, before);
                effects.extend(more);
                (effects, change)
            } else {
                (effects, None)
            }
        }
        Msg::SwapPanels => {
            state.panels.swap(0, 1);
            state.active = state.active.other();
            let mut effects = Vec::new();
            for side in [Side::Left, Side::Right] {
                let tab = state.panel_mut(side).active_tab_mut();
                let location = tab.location.clone();
                let cursor = tab.cursor.clone();
                effects.extend(navigate(state, side, location, false, cursor).0);
            }
            (
                effects,
                Some(StateChange::ActivePanelChanged {
                    active: state.active,
                }),
            )
        }
        Msg::TargetEqualsSource => {
            let side = state.active.other();
            let location = state.active_tab().location.clone();
            navigate(state, side, location, true, None)
        }
        Msg::WatchChanged { .. } => (Vec::new(), None),
        Msg::ListingDelta {
            side,
            tab_id,
            r#gen,
            removed,
            upserted,
        } => {
            let columns = Arc::clone(&state.custom_columns);
            let owners = Arc::clone(&state.account_names);
            let Some(tab) = find_tab_mut(state, side, tab_id) else {
                return (Vec::new(), None);
            };
            if tab.load != (LoadState::Loaded { r#gen })
                // The trash, read again for a change that was none: nothing to
                // show anew of what may be very many rows.
                || (removed.is_empty()
                    && upserted.is_empty()
                    && crate::trash::is_trash(&tab.location))
            {
                return (Vec::new(), None);
            }
            apply_delta(tab, &columns, &owners, &removed, upserted);
            let (listing, sort) = (Arc::clone(&tab.listing), tab.sort.clone());
            state.listing_cache.follow_shrunk(&listing, &sort);
            (
                Vec::new(),
                Some(StateChange::ListingChanged { side, tab_id }),
            )
        }
        Msg::Refresh => {
            let side = state.active;
            let location = state.panel(side).active_tab().location.clone();
            let cursor = state.panel(side).active_tab().cursor.clone();
            navigate(state, side, location, false, cursor)
        }
        Msg::ListingChunk {
            side,
            tab_id,
            r#gen,
            entries,
        } => {
            let columns = Arc::clone(&state.custom_columns);
            let owners = Arc::clone(&state.account_names);
            let Some(tab) = find_tab_mut(state, side, tab_id) else {
                return (Vec::new(), None);
            };
            if tab.load != (LoadState::Loading { r#gen }) {
                return (Vec::new(), None);
            }
            let waited = std::mem::take(&mut tab.waiting);
            let added: Vec<Arc<Entry>> = entries.into_iter().map(Arc::new).collect();
            if let Some(fresh) = tab.fresh.as_mut() {
                // The cached listing stays on show; the chunk waits for the swap.
                add_chunk(
                    &fresh.sort,
                    &tab.location,
                    &columns,
                    tab.git.as_ref(),
                    tab.comments.as_deref(),
                    &owners,
                    &mut fresh.entries,
                    added,
                );
                // The note that it waits goes away.
                let change = waited.then_some(StateChange::ListingChanged { side, tab_id });
                return (Vec::new(), change);
            }
            // In place: the listing is copied only while something else
            // (a snapshot of the state) still shares it.
            let listing = Arc::make_mut(&mut tab.listing);
            add_chunk(
                &tab.sort,
                &tab.location,
                &columns,
                tab.git.as_ref(),
                tab.comments.as_deref(),
                &owners,
                &mut listing.entries,
                added,
            );
            listing.generation = r#gen;
            listing.complete = false;
            (
                Vec::new(),
                Some(StateChange::ListingChanged {
                    side,
                    tab_id: tab.id,
                }),
            )
        }
        Msg::ListingDone {
            side,
            tab_id,
            r#gen,
        } => {
            let columns = Arc::clone(&state.custom_columns);
            let owners = Arc::clone(&state.account_names);
            let Some(tab) = find_tab_mut(state, side, tab_id) else {
                return (Vec::new(), None);
            };
            if tab.load != (LoadState::Loading { r#gen }) {
                return (Vec::new(), None);
            }
            let listing = Arc::make_mut(&mut tab.listing);
            if let Some(mut fresh) = tab.fresh.take() {
                // The fresh read replaces the cached listing in one step.
                if fresh.sort != tab.sort
                    || matches!(
                        tab.sort.key,
                        SortKey::Git | SortKey::Comment | SortKey::Owner | SortKey::Custom(_)
                    )
                {
                    sort_listing(
                        &tab.sort,
                        &tab.location,
                        &mut fresh.entries,
                        &columns,
                        tab.git.as_ref(),
                        tab.comments.as_deref(),
                        &owners,
                    );
                }
                listing.entries = fresh.entries;
            }
            listing.generation = r#gen;
            listing.complete = true;
            tab.load = LoadState::Loaded { r#gen };
            tab.origin = None;
            tab.waiting = false;
            tab.vanished = false;
            if tab.listed.as_ref() != Some(&tab.location) {
                tab.listed = Some(tab.location.clone());
            }
            let refresh_keys = std::mem::take(&mut tab.refresh_keys);
            if !refresh_keys.is_empty()
                && tab
                    .cursor
                    .as_ref()
                    .is_some_and(|key| !tab.visible_entries().any(|entry| entry.has_key(key)))
            {
                let listed: HashSet<_> = tab.visible_entries().map(|entry| entry.key()).collect();
                tab.cursor_hint = refresh_keys
                    .iter()
                    .position(|key| !listed.contains(key))
                    .or(tab.cursor_hint);
            }
            if !tab.marks.is_empty() {
                let listed: std::collections::HashSet<_> = tab
                    .listing
                    .entries
                    .iter()
                    .map(|entry| entry.key())
                    .collect();
                tab.marks.retain(|key| listed.contains(key));
            }
            if tab.cursor.is_some() || !tab.filter.quick_filter.query().is_empty() {
                ensure_visible_cursor(tab);
            }
            tab.cursor_hint = None;
            let cached = (
                Arc::clone(&tab.listing),
                tab.sort.clone(),
                tab.cursor.clone(),
            );
            state.listing_cache.insert(cached.0, cached.1, cached.2);
            (
                Vec::new(),
                Some(StateChange::ListingChanged { side, tab_id }),
            )
        }
        Msg::ListingFailed {
            side,
            tab_id,
            r#gen,
            message,
            diagnosis,
            denied,
            unconnected,
        } => {
            let Some(tab) = find_tab_mut(state, side, tab_id) else {
                return (Vec::new(), None);
            };
            if tab.load != (LoadState::Loading { r#gen }) {
                return (Vec::new(), None);
            }
            tab.load = LoadState::Failed {
                r#gen,
                message,
                diagnosis,
                denied,
                unconnected,
            };
            tab.origin = None;
            tab.waiting = false;
            tab.fresh = None;
            // Neither cached entries nor those that arrived before the error
            // stay under it: nothing may take them for the folder.
            Arc::make_mut(&mut tab.listing).entries.clear();
            let location = tab.location.clone();
            state.listing_cache.remove(&location);
            (
                Vec::new(),
                Some(StateChange::ListingChanged { side, tab_id }),
            )
        }
        Msg::ListingNeedsPassword {
            side,
            tab_id,
            r#gen,
            archive,
            wrong,
            message,
        } => {
            let columns = Arc::clone(&state.custom_columns);
            let owners = Arc::clone(&state.account_names);
            let Some(tab) = find_tab_mut(state, side, tab_id) else {
                return (Vec::new(), None);
            };
            if tab.load != (LoadState::Loading { r#gen }) {
                return (Vec::new(), None);
            }
            let ask = Effect::AskArchivePassword {
                side,
                tab_id,
                r#gen,
                archive,
                wrong,
            };
            let location = &tab.location;
            if let Some(origin) = tab.origin.take_if(|origin| origin.location != *location) {
                // Keep the previous content while the prompt is open: the
                // navigation waits in `password_pending`, nothing is committed.
                tab.password_pending = Some(Box::new(crate::state::PasswordPending {
                    r#gen,
                    target: tab.location.clone(),
                    history: tab.history.clone(),
                    cursor: tab.cursor.clone(),
                }));
                let origin = *origin;
                tab.location = origin.location;
                tab.history = origin.history;
                tab.listing = origin.listing;
                tab.load = origin.load;
                tab.marks = origin.marks;
                tab.cursor = origin.cursor;
                tab.cursor_hint = None;
                tab.refresh_keys.clear();
                tab.fresh = None;
                tab.fs_info = origin.fs_info;
                tab.git = origin.git;
                tab.comments = origin.comments;
                tab.archive_return = origin.archive_return;
                // The sort may have been changed while the new folder was
                // read; a delta relies on the listing being in it.
                sort_listing(
                    &tab.sort,
                    &tab.location,
                    &mut Arc::make_mut(&mut tab.listing).entries,
                    &columns,
                    tab.git.as_ref(),
                    tab.comments.as_deref(),
                    &owners,
                );
                return (vec![ask], Some(StateChange::Navigated { side, tab_id }));
            }
            // Nothing to go back to (a refresh, a restored tab): show the failure.
            tab.load = LoadState::Failed {
                r#gen,
                message,
                diagnosis: None,
                denied: false,
                unconnected: false,
            };
            (
                vec![ask],
                Some(StateChange::ListingChanged { side, tab_id }),
            )
        }
        Msg::ArchivePasswordAnswered {
            side,
            tab_id,
            r#gen,
            unlocked,
        } => {
            let tab = state.panel_mut(side).active_tab_mut();
            let pending = if tab.id == tab_id {
                tab.password_pending
                    .take_if(|pending| pending.r#gen == r#gen)
            } else {
                None
            };
            if let Some(pending) = pending {
                if unlocked {
                    let (effects, change) =
                        navigate(state, side, pending.target, false, pending.cursor);
                    // The history entry the navigation would have made.
                    state.panel_mut(side).active_tab_mut().history = pending.history;
                    return (effects, change);
                }
                // Cancelled: the tab shows what it did; list it again so the
                // folder is watched again.
                let location = tab.location.clone();
                let cursor = tab.cursor.clone();
                return navigate(state, side, location, false, cursor);
            }
            let tab = state.panel(side).active_tab();
            if tab.id != tab_id
                || !matches!(tab.load, LoadState::Failed { r#gen: failed, .. } if failed == r#gen)
            {
                return (Vec::new(), None);
            }
            let location = tab.location.clone();
            if unlocked {
                return navigate(state, side, location, false, None);
            }
            let (effects, change) = history_navigate_on(state, side, true);
            if change.is_some() {
                return (effects, change);
            }
            // Opened straight into the archive: show the folder holding it.
            let mut outside = location.clone();
            while let Location::Archive { container, .. } = &outside {
                outside = (**container).clone();
            }
            match parent_location(&outside) {
                Some(parent) => {
                    let cursor = Some(entry_key_in_parent(&outside));
                    navigate(state, side, parent, false, cursor)
                }
                None => (Vec::new(), None),
            }
        }
        Msg::ListingInfo {
            side,
            tab_id,
            r#gen,
            info,
        } => {
            let Some(tab) = find_tab_mut(state, side, tab_id) else {
                return (Vec::new(), None);
            };
            let current = match tab.load {
                LoadState::Loading { r#gen: current }
                | LoadState::Loaded { r#gen: current }
                | LoadState::Failed { r#gen: current, .. } => current == r#gen,
                LoadState::Idle => false,
            };
            if !current || tab.fs_info.as_deref() == Some(&*info) {
                return (Vec::new(), None);
            }
            tab.fs_info = Some(info);
            (
                Vec::new(),
                Some(StateChange::FsInfoChanged {
                    side,
                    tab_id: tab.id,
                }),
            )
        }
        Msg::SetGitView {
            side,
            tab_id,
            location,
            view,
        } => {
            let columns = Arc::clone(&state.custom_columns);
            let owners = Arc::clone(&state.account_names);
            let Some(tab) = find_tab_mut(state, side, tab_id) else {
                return (Vec::new(), None);
            };
            if tab.location != location || tab.git == view {
                return (Vec::new(), None);
            }
            tab.git = view;
            if tab.sort.key == SortKey::Git {
                let mut listing = (*tab.listing).clone();
                sort_listing(
                    &tab.sort,
                    &tab.location,
                    &mut listing.entries,
                    &columns,
                    tab.git.as_ref(),
                    tab.comments.as_deref(),
                    &owners,
                );
                tab.listing = Arc::new(listing);
            }
            (
                Vec::new(),
                Some(StateChange::GitChanged {
                    side,
                    tab_id: tab.id,
                }),
            )
        }
        Msg::SetComments {
            side,
            tab_id,
            location,
            comments,
            covered,
        } => {
            let columns = Arc::clone(&state.custom_columns);
            let owners = Arc::clone(&state.account_names);
            let Some(tab) = find_tab_mut(state, side, tab_id) else {
                return (Vec::new(), None);
            };
            if tab.location != location {
                return (Vec::new(), None);
            }
            let merged = match (covered, comments, tab.comments.as_deref()) {
                (Some(covered), found, previous) => {
                    let found = found.unwrap_or_default();
                    let base = previous.cloned().unwrap_or_default();
                    Some(Arc::new(base.updated(&covered, &found)))
                }
                (None, found, _) => found,
            };
            let merged = merged.filter(|comments| !comments.is_empty());
            if tab.comments == merged {
                return (Vec::new(), None);
            }
            tab.comments = merged;
            if tab.sort.key == SortKey::Comment {
                let mut listing = (*tab.listing).clone();
                sort_listing(
                    &tab.sort,
                    &tab.location,
                    &mut listing.entries,
                    &columns,
                    tab.git.as_ref(),
                    tab.comments.as_deref(),
                    &owners,
                );
                tab.listing = Arc::new(listing);
            }
            (
                Vec::new(),
                Some(StateChange::CommentsChanged {
                    side,
                    tab_id: tab.id,
                }),
            )
        }
        Msg::SetCursor(cursor) => {
            let side = state.active;
            let tab = state.active_tab_mut();
            if cursor
                .as_ref()
                .is_some_and(|key| !tab.visible_entries().any(|entry| entry.has_key(key)))
            {
                return (Vec::new(), None);
            }
            tab.cursor = cursor;
            tab.cursor_hint = None;
            (
                Vec::new(),
                Some(StateChange::CursorMoved {
                    side,
                    tab_id: tab.id,
                }),
            )
        }
        Msg::MoveCursor(delta) => {
            let side = state.active;
            let tab = state.active_tab_mut();
            let entries: Vec<_> = tab.visible_entries().cloned().collect();
            if entries.is_empty() {
                return (Vec::new(), None);
            }
            let current = tab
                .cursor
                .as_ref()
                .and_then(|key| entries.iter().position(|entry| entry.key() == *key));
            let last = entries.len() - 1;
            let target = match (current, delta.cmp(&0)) {
                (Some(index), std::cmp::Ordering::Less) => {
                    index.saturating_sub(delta.unsigned_abs())
                }
                (Some(index), std::cmp::Ordering::Greater) => {
                    index.saturating_add(delta.unsigned_abs())
                }
                (Some(index), std::cmp::Ordering::Equal) => index,
                (None, std::cmp::Ordering::Less) => {
                    entries.len().saturating_sub(delta.unsigned_abs())
                }
                (None, std::cmp::Ordering::Greater) => delta.unsigned_abs().saturating_sub(1),
                (None, std::cmp::Ordering::Equal) => 0,
            }
            .min(last);
            tab.cursor = Some(entries[target].key());
            (
                Vec::new(),
                Some(StateChange::CursorMoved {
                    side,
                    tab_id: tab.id,
                }),
            )
        }
        Msg::SwitchActive => {
            state.active = state.active.other();
            (
                Vec::new(),
                Some(StateChange::ActivePanelChanged {
                    active: state.active,
                }),
            )
        }
        Msg::SwitchActiveTo(side) => {
            if state.active == side {
                return (Vec::new(), None);
            }
            state.active = side;
            (
                Vec::new(),
                Some(StateChange::ActivePanelChanged { active: side }),
            )
        }
        Msg::ToggleMark => {
            let side = state.active;
            let tab = state.active_tab_mut();
            let Some(cursor) = tab.cursor.clone() else {
                return (Vec::new(), None);
            };
            if tab
                .listing
                .entries
                .iter()
                .any(|entry| entry.key() == cursor && !markable(entry))
            {
                return (Vec::new(), None);
            }
            tab.marks.toggle(cursor);
            (
                Vec::new(),
                Some(StateChange::MarksChanged {
                    side,
                    tab_id: tab.id,
                }),
            )
        }
        Msg::ToggleMarkEntry(key) => {
            let side = state.active;
            let tab = state.active_tab_mut();
            if !tab
                .listing
                .entries
                .iter()
                .any(|entry| entry.key() == key && markable(entry))
            {
                return (Vec::new(), None);
            }
            tab.marks.toggle(key);
            (
                Vec::new(),
                Some(StateChange::MarksChanged {
                    side,
                    tab_id: tab.id,
                }),
            )
        }
        Msg::ToggleMarks { side, keys } => change_marks(state, side, &keys, None),
        Msg::MarkKeys { side, keys, marked } => change_marks(state, side, &keys, Some(marked)),
        Msg::ClearMarks => {
            let side = state.active;
            let tab = state.active_tab_mut();
            if tab.marks.is_empty() {
                return (Vec::new(), None);
            }
            tab.marks.clear();
            (
                Vec::new(),
                Some(StateChange::MarksChanged {
                    side,
                    tab_id: tab.id,
                }),
            )
        }
        Msg::SetMarks { side, keys } => {
            let tab = state.panel_mut(side).active_tab_mut();
            let wanted: std::collections::HashSet<EntryKey> = keys.into_iter().collect();
            let present: Vec<EntryKey> = tab
                .listing
                .entries
                .iter()
                .filter(|entry| markable(entry))
                .map(|entry| entry.key())
                .filter(|key| wanted.contains(key))
                .collect();
            tab.marks.clear();
            for key in present {
                tab.marks.set(key, true);
            }
            (
                Vec::new(),
                Some(StateChange::MarksChanged {
                    side,
                    tab_id: tab.id,
                }),
            )
        }
        Msg::SetSort(sort) => reduce(
            state,
            Msg::SetPanelSort {
                side: state.active,
                sort,
            },
        ),
        Msg::SetNameOrder(order) => {
            let columns = Arc::clone(&state.custom_columns);
            let owners = Arc::clone(&state.account_names);
            let mut changed = None;
            let active_side = state.active;
            for side in [Side::Left, Side::Right] {
                let active_id = state.panel(side).active_tab().id;
                for tab in &mut state.panel_mut(side).tabs {
                    if tab.sort.names == order {
                        continue;
                    }
                    tab.sort.names = order.clone();
                    let mut listing = (*tab.listing).clone();
                    sort_listing(
                        &tab.sort,
                        &tab.location,
                        &mut listing.entries,
                        &columns,
                        tab.git.as_ref(),
                        tab.comments.as_deref(),
                        &owners,
                    );
                    tab.listing = Arc::new(listing);
                    if tab.id == active_id && (side == active_side || changed.is_none()) {
                        changed = Some(StateChange::SortChanged {
                            side,
                            tab_id: tab.id,
                        });
                    }
                }
            }
            (Vec::new(), changed)
        }
        Msg::SetCustomColumns(columns) => {
            state.custom_columns = Arc::clone(&columns);
            let owners = Arc::clone(&state.account_names);
            let mut changed = None;
            let active_side = state.active;
            for side in [Side::Left, Side::Right] {
                let active_id = state.panel(side).active_tab().id;
                for tab in &mut state.panel_mut(side).tabs {
                    let SortKey::Custom(id) = &tab.sort.key else {
                        continue;
                    };
                    if columns.get(id).is_none() {
                        let default = SortSpec::default();
                        tab.sort.key = default.key;
                        tab.sort.ascending = default.ascending;
                    }
                    let mut listing = (*tab.listing).clone();
                    sort_listing(
                        &tab.sort,
                        &tab.location,
                        &mut listing.entries,
                        &columns,
                        tab.git.as_ref(),
                        tab.comments.as_deref(),
                        &owners,
                    );
                    tab.listing = Arc::new(listing);
                    if tab.id == active_id && (side == active_side || changed.is_none()) {
                        changed = Some(StateChange::SortChanged {
                            side,
                            tab_id: tab.id,
                        });
                    }
                }
            }
            (Vec::new(), changed)
        }
        Msg::SetAccountNames(found) => {
            if found
                .iter()
                .all(|(uid, name)| state.account_names.get(uid) == Some(name))
            {
                return (Vec::new(), None);
            }
            Arc::make_mut(&mut state.account_names).extend(found);
            let owners = Arc::clone(&state.account_names);
            let columns = Arc::clone(&state.custom_columns);
            for side in [Side::Left, Side::Right] {
                for tab in &mut state.panel_mut(side).tabs {
                    if tab.sort.key != SortKey::Owner {
                        continue;
                    }
                    let mut listing = (*tab.listing).clone();
                    sort_listing(
                        &tab.sort,
                        &tab.location,
                        &mut listing.entries,
                        &columns,
                        tab.git.as_ref(),
                        tab.comments.as_deref(),
                        &owners,
                    );
                    tab.listing = Arc::new(listing);
                }
            }
            (Vec::new(), Some(StateChange::AccountNamesChanged))
        }
        Msg::SetPanelSort { side, sort } => {
            let columns = Arc::clone(&state.custom_columns);
            let owners = Arc::clone(&state.account_names);
            let tab = state.panel_mut(side).active_tab_mut();
            tab.sort = sort;
            let mut listing = (*tab.listing).clone();
            sort_listing(
                &tab.sort,
                &tab.location,
                &mut listing.entries,
                &columns,
                tab.git.as_ref(),
                tab.comments.as_deref(),
                &owners,
            );
            tab.listing = Arc::new(listing);
            (
                Vec::new(),
                Some(StateChange::SortChanged {
                    side,
                    tab_id: tab.id,
                }),
            )
        }
        Msg::MarkMask { mask, marked } => {
            let side = state.active;
            let tab = state.active_tab_mut();
            let keys: Vec<_> = tab
                .visible_entries()
                .filter(|entry| markable(entry) && mask.matches(&entry.name.to_string_lossy()))
                .map(|entry| entry.key())
                .collect();
            for key in keys {
                tab.marks.set(key, marked);
            }
            (
                Vec::new(),
                Some(StateChange::MarksChanged {
                    side,
                    tab_id: tab.id,
                }),
            )
        }
        Msg::MarkMatching(matching) => {
            let MarkMatching {
                mask,
                conditions,
                folder_sizes,
                now,
                marked,
            } = *matching;
            let side = state.active;
            let tab = state.active_tab_mut();
            let keys: Vec<_> = conditions
                .select(tab.visible_entries(), &mask, &folder_sizes, now)
                .filter(|entry| markable(entry))
                .map(|entry| entry.key())
                .collect();
            for key in keys {
                tab.marks.set(key, marked);
            }
            (
                Vec::new(),
                Some(StateChange::MarksChanged {
                    side,
                    tab_id: tab.id,
                }),
            )
        }
        Msg::InvertMarks => {
            let side = state.active;
            let tab = state.active_tab_mut();
            let keys: Vec<_> = tab
                .visible_entries()
                .filter(|entry| markable(entry))
                .map(|entry| entry.key())
                .collect();
            for key in keys {
                tab.marks.toggle(key);
            }
            (
                Vec::new(),
                Some(StateChange::MarksChanged {
                    side,
                    tab_id: tab.id,
                }),
            )
        }
        Msg::MarkRange(target) => {
            let side = state.active;
            let tab = state.active_tab_mut();
            let keys: Vec<_> = tab
                .visible_entries()
                .filter(|entry| markable(entry))
                .map(|entry| entry.key())
                .collect();
            let Some(end) = keys.iter().position(|key| *key == target) else {
                return (Vec::new(), None);
            };
            let start = tab
                .cursor
                .as_ref()
                .and_then(|key| keys.iter().position(|k| k == key))
                .unwrap_or(end);
            for key in &keys[start.min(end)..=start.max(end)] {
                tab.marks.set(key.clone(), true);
            }
            tab.cursor = Some(target);
            (
                Vec::new(),
                Some(StateChange::MarksChanged {
                    side,
                    tab_id: tab.id,
                }),
            )
        }
        Msg::SetFilter(mask) => {
            let side = state.active;
            let tab = state.active_tab_mut();
            tab.filter.mask = mask;
            ensure_visible_cursor(tab);
            (
                Vec::new(),
                Some(StateChange::ListingChanged {
                    side,
                    tab_id: tab.id,
                }),
            )
        }
        Msg::ToggleHidden => reduce(state, Msg::TogglePanelHidden(state.active)),
        Msg::TogglePanelHidden(side) => {
            let tab = state.panel_mut(side).active_tab_mut();
            tab.filter.show_hidden = !tab.filter.show_hidden;
            ensure_visible_cursor(tab);
            (
                Vec::new(),
                Some(StateChange::ListingChanged {
                    side,
                    tab_id: tab.id,
                }),
            )
        }
        Msg::QuickSearch(query) => {
            let side = state.active;
            let tab = state.active_tab_mut();
            tab.filter.quick_search = query;
            let query = tab.filter.quick_search.to_lowercase();
            if !query.is_empty() {
                let found = tab
                    .visible_entries()
                    .find(|entry| {
                        entry
                            .name
                            .to_string_lossy()
                            .to_lowercase()
                            .starts_with(&query)
                    })
                    .map(|entry| entry.key());
                if found.is_some() {
                    tab.cursor = found;
                }
            }
            (
                Vec::new(),
                Some(StateChange::CursorMoved {
                    side,
                    tab_id: tab.id,
                }),
            )
        }
        Msg::SetQuickFilter { side, query, mode } => {
            let panel = state.panel_mut(side);
            let filter = QuickFilterState::new(query, mode);
            // Mirror the panel's filter on its tabs so visible_entries remains self-contained.
            for tab in &mut panel.tabs {
                tab.filter.quick_filter = filter.clone();
                ensure_visible_cursor(tab);
            }
            (
                Vec::new(),
                Some(StateChange::ListingChanged {
                    side,
                    tab_id: panel.active_tab().id,
                }),
            )
        }
        Msg::DisableQuickFilter(side) => {
            let panel = state.panel_mut(side);
            for tab in &mut panel.tabs {
                tab.filter.quick_filter = QuickFilterState::default();
                ensure_visible_cursor(tab);
            }
            (
                Vec::new(),
                Some(StateChange::ListingChanged {
                    side,
                    tab_id: panel.active_tab().id,
                }),
            )
        }
        Msg::DropViewModes { kept } => {
            for panel in &mut state.panels {
                for tab in panel.tabs.iter_mut().chain(&mut panel.closed_tabs) {
                    if crate::is_custom_view(&tab.view_mode) && !kept.contains(&tab.view_mode) {
                        "full".clone_into(&mut tab.view_mode);
                    }
                }
            }
            (Vec::new(), None)
        }
        Msg::RestoreTabView {
            side,
            tab_id,
            view_mode,
            sort,
        } => {
            let columns = Arc::clone(&state.custom_columns);
            let owners = Arc::clone(&state.account_names);
            let panel = state.panel_mut(side);
            let Some(tab) = panel
                .tabs
                .iter_mut()
                .chain(&mut panel.closed_tabs)
                .find(|tab| tab.id == tab_id)
            else {
                return (Vec::new(), None);
            };
            if let Some(mode) = view_mode
                && tab.view_mode == "full"
            {
                tab.view_mode = mode;
            }
            let default = SortSpec::default();
            if let Some(sort) = sort
                && tab.sort.key == default.key
                && tab.sort.ascending == default.ascending
            {
                tab.sort.key = sort.key;
                tab.sort.ascending = sort.ascending;
                let mut listing = (*tab.listing).clone();
                sort_listing(
                    &tab.sort,
                    &tab.location,
                    &mut listing.entries,
                    &columns,
                    tab.git.as_ref(),
                    tab.comments.as_deref(),
                    &owners,
                );
                tab.listing = Arc::new(listing);
            }
            (
                Vec::new(),
                Some(StateChange::ListingChanged { side, tab_id }),
            )
        }
        Msg::SetViewMode(mode) => reduce(
            state,
            Msg::SetPanelViewMode {
                side: state.active,
                mode,
            },
        ),
        Msg::SetPanelViewMode { side, mode } => {
            let tab = state.panel_mut(side).active_tab_mut();
            tab.view_mode = mode;
            (
                Vec::new(),
                Some(StateChange::ListingChanged {
                    side,
                    tab_id: tab.id,
                }),
            )
        }
    }
}

#[cfg(test)]
mod delta_tests;
mod listing;
#[cfg(test)]
mod listing_cache_tests;
#[cfg(test)]
mod locked_tab_tests;
mod navigate;
mod slow;
#[cfg(test)]
mod tests;

use listing::{add_chunk, apply_delta, ensure_visible_cursor, sort_listing};
use navigate::{
    adopt_tab, arrive_by_history, close_tab, detach_tab, divert_from_locked, entry_key_in_parent,
    find_tab_mut, history_navigate, history_navigate_on, leave_archive, leave_place, move_tab,
    navigate, navigate_tab, next_tab_id, open_tab, unlocked_copy,
};
pub use navigate::{location_name, parent_location};
pub use slow::{GIVE_UP_AFTER, STILL_WAITING_AFTER, Stall, stall};

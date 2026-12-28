//! Reads that take long, and folders that disappear while they are shown.

use std::time::Duration;

use super::navigate::{cursor_toward, find_tab_mut, navigate_tab};
use super::{Effect, StateChange, sort_listing};
use crate::{
    Location,
    i18n::gettext,
    state::{AppState, LoadState, Side, TabId, TabState},
};

/// A read without any progress for this long says that it is still waiting.
pub const STILL_WAITING_AFTER: Duration = Duration::from_secs(10);

/// A read that shows nothing and makes no progress for this long is given up,
/// unless its backend has a limit of its own.
pub const GIVE_UP_AFTER: Duration = Duration::from_secs(60);

/// How a read that has made no progress for a while is treated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stall {
    Fine,
    Waiting,
    GiveUp,
}

/// What a read of `location` without progress for `quiet` calls for. Only
/// folders and places that answer (or not) are watched: archives and virtual
/// listings are read for as long as their work takes. A read that shows rows is
/// never given up: they stay usable. Neither is one whose backend gives up by
/// itself (`own_limit`: the built-in FTP and SFTP clients, cloud storage,
/// plugins), so that only one limit ever applies.
pub fn stall(location: &Location, quiet: Duration, shows_rows: bool, own_limit: bool) -> Stall {
    if !matches!(location, Location::Local(_) | Location::Remote { .. }) {
        Stall::Fine
    } else if quiet >= GIVE_UP_AFTER && !shows_rows && !own_limit {
        Stall::GiveUp
    } else if quiet >= STILL_WAITING_AFTER {
        Stall::Waiting
    } else {
        Stall::Fine
    }
}

/// [`crate::Msg::CancelLoad`].
pub(super) fn cancel_load(
    state: &mut AppState,
    side: Side,
    tab_id: TabId,
) -> (Vec<Effect>, Option<StateChange>) {
    let columns = std::sync::Arc::clone(&state.custom_columns);
    let owners = std::sync::Arc::clone(&state.account_names);
    let Some(tab) = find_tab_mut(state, side, tab_id) else {
        return (Vec::new(), None);
    };
    let LoadState::Loading { r#gen } = tab.load else {
        return (Vec::new(), None);
    };
    let mut effects = vec![Effect::CancelListing {
        side,
        tab_id,
        r#gen,
    }];
    let sort_changed = tab.fresh.take().map(|fresh| fresh.sort != tab.sort);
    tab.waiting = false;
    tab.password_pending = None;
    tab.cursor_hint = None;
    tab.refresh_keys.clear();
    if let Some(origin) = tab.origin.take() {
        let origin = *origin;
        tab.location = origin.location;
        tab.history = origin.history;
        tab.listing = origin.listing;
        tab.load = origin.load;
        tab.marks = origin.marks;
        tab.cursor = origin.cursor;
        tab.fs_info = origin.fs_info;
        tab.git = origin.git;
        tab.comments = origin.comments;
        tab.archive_return = origin.archive_return;
        // The sort may have been changed while the new folder was read.
        let listing = std::sync::Arc::make_mut(&mut tab.listing);
        if sort_changed != Some(false) {
            sort_listing(
                &tab.sort,
                &tab.location,
                &mut listing.entries,
                &columns,
                tab.git.as_ref(),
                tab.comments.as_deref(),
                &owners,
            );
        }
        if let LoadState::Loaded { r#gen } = tab.load {
            effects.push(Effect::WatchFolder {
                side,
                tab_id,
                location: tab.location.clone(),
                r#gen,
            });
        }
    } else {
        std::sync::Arc::make_mut(&mut tab.listing).entries.clear();
        tab.load = LoadState::Failed {
            r#gen,
            message: gettext("Reading was cancelled"),
            diagnosis: None,
            denied: false,
            unconnected: false,
        };
    }
    (effects, Some(StateChange::Navigated { side, tab_id }))
}

/// [`crate::Msg::ListingWaiting`].
pub(super) fn listing_waiting(
    state: &mut AppState,
    side: Side,
    tab_id: TabId,
    r#gen: u64,
) -> (Vec<Effect>, Option<StateChange>) {
    let Some(tab) = find_tab_mut(state, side, tab_id) else {
        return (Vec::new(), None);
    };
    if tab.load != (LoadState::Loading { r#gen }) || tab.waiting {
        return (Vec::new(), None);
    }
    tab.waiting = true;
    (
        Vec::new(),
        Some(StateChange::ListingChanged { side, tab_id }),
    )
}

/// Whether `tab` showed the folder `location`, the one it is at.
fn showed(tab: &TabState, location: &Location) -> bool {
    tab.location == *location && tab.listed.as_ref() == Some(location)
}

fn index_of(state: &AppState, side: Side, tab_id: TabId) -> Option<usize> {
    state
        .panel(side)
        .tabs
        .iter()
        .position(|tab| tab.id == tab_id)
}

/// Reads the folder of the tab at `index` again, keeping its cursor.
fn read_again(
    state: &mut AppState,
    side: Side,
    index: usize,
) -> (Vec<Effect>, Option<StateChange>) {
    let tab = &state.panel(side).tabs[index];
    let (location, cursor) = (tab.location.clone(), tab.cursor.clone());
    navigate_tab(state, side, index, location, false, cursor, false)
}

/// [`crate::Msg::FolderVanished`].
pub(super) fn folder_vanished(
    state: &mut AppState,
    side: Side,
    tab_id: TabId,
    location: &Location,
) -> (Vec<Effect>, Option<StateChange>) {
    let Some(index) = index_of(state, side, tab_id) else {
        return (Vec::new(), None);
    };
    let panel = state.panel_mut(side);
    let active = panel.active_tab == index;
    let tab = &mut panel.tabs[index];
    if !showed(tab, location) {
        return (Vec::new(), None);
    }
    if tab.lock.is_locked() {
        // A locked tab keeps its folder; reading it shows that it is gone.
        return match tab.load {
            LoadState::Loaded { .. } => read_again(state, side, index),
            _ => (Vec::new(), None),
        };
    }
    if !active {
        tab.vanished = true;
        return (Vec::new(), None);
    }
    (
        vec![Effect::CheckFolder {
            side,
            tab_id,
            location: location.clone(),
            seen_gone: true,
        }],
        None,
    )
}

/// [`crate::Msg::FolderGone`].
pub(super) fn folder_gone(
    state: &mut AppState,
    side: Side,
    tab_id: TabId,
    location: &Location,
    parent: Location,
) -> (Vec<Effect>, Option<StateChange>) {
    let Some(index) = index_of(state, side, tab_id) else {
        return (Vec::new(), None);
    };
    let panel = state.panel(side);
    let tab = &panel.tabs[index];
    if panel.active_tab != index || !showed(tab, location) || tab.lock.is_locked() {
        return (Vec::new(), None);
    }
    // Where the gone folder was in its parent: the cursor stays there.
    let cursor = cursor_toward(location, &parent);
    let show_hidden = tab.filter.show_hidden;
    let hint = cursor.as_ref().and_then(|key| {
        state
            .listing_cache
            .get(&parent)?
            .listing
            .entries
            .iter()
            .filter(|entry| show_hidden || !entry.attrs.hidden)
            .position(|entry| entry.has_key(key))
    });
    state.listing_cache.remove(&parent);
    let (mut effects, change) = navigate_tab(state, side, index, parent, false, cursor, false);
    state.listing_cache.remove(location);
    let tab = &mut state.panel_mut(side).tabs[index];
    tab.cursor_hint = hint;
    tab.origin = None;
    tab.listed = None;
    effects.push(Effect::NotifyFolderGone {
        gone: location.clone(),
    });
    (effects, change)
}

/// [`crate::Msg::SavedFolderGone`].
pub(super) fn saved_folder_gone(
    state: &mut AppState,
    side: Side,
    tab_id: TabId,
    location: &Location,
    parent: Location,
) -> (Vec<Effect>, Option<StateChange>) {
    let Some(index) = index_of(state, side, tab_id) else {
        return (Vec::new(), None);
    };
    let tab = &state.panel(side).tabs[index];
    if tab.location != *location
        || tab.lock.is_locked()
        || matches!(tab.load, LoadState::Loaded { .. })
    {
        return (Vec::new(), None);
    }
    let cursor = cursor_toward(location, &parent);
    let (effects, change) = navigate_tab(state, side, index, parent, false, cursor, false);
    let tab = &mut state.panel_mut(side).tabs[index];
    tab.origin = None;
    tab.listed = None;
    (effects, change)
}

/// [`crate::Msg::FolderBack`].
pub(super) fn folder_back(
    state: &mut AppState,
    side: Side,
    tab_id: TabId,
    location: &Location,
) -> (Vec<Effect>, Option<StateChange>) {
    let Some(index) = index_of(state, side, tab_id) else {
        return (Vec::new(), None);
    };
    let tab = &mut state.panel_mut(side).tabs[index];
    if !showed(tab, location) {
        return (Vec::new(), None);
    }
    // Once: a backend whose folder is there but cannot be found when read must
    // not be read over and over.
    tab.listed = None;
    read_again(state, side, index)
}

/// The history a navigation by history started from, for cancelling it: the
/// history has moved by the time the navigation remembers what it leaves.
pub(super) fn keep_history(state: &mut AppState, side: Side, before: crate::state::NavHistory) {
    let tab = state.panel_mut(side).active_tab_mut();
    let current = &tab.location;
    if let Some(origin) = tab.origin.as_mut()
        && matches!(tab.load, LoadState::Loading { .. })
        && origin.location != *current
    {
        origin.history = before;
    }
}

/// The tabs on show.
pub(super) fn shown_tabs(state: &AppState) -> [TabId; 2] {
    [Side::Left, Side::Right].map(|side| state.panel(side).active_tab().id)
}

/// Looks at the folders of the tabs that came on show: those seen missing
/// meanwhile, and archives (nothing watches them).
pub(super) fn checks_for_shown(state: &mut AppState, before: [TabId; 2]) -> Vec<Effect> {
    let mut effects = Vec::new();
    for side in [Side::Left, Side::Right] {
        let tab = state.panel_mut(side).active_tab_mut();
        if tab.id == before[side.index()]
            || tab.lock.is_locked()
            || matches!(tab.load, LoadState::Idle | LoadState::Loading { .. })
            || tab.listed.as_ref() != Some(&tab.location)
            || !(tab.vanished || matches!(tab.location, Location::Archive { .. }))
        {
            continue;
        }
        effects.push(Effect::CheckFolder {
            side,
            tab_id: tab.id,
            location: tab.location.clone(),
            seen_gone: std::mem::take(&mut tab.vanished),
        });
    }
    effects
}

#[cfg(test)]
#[path = "slow_tests.rs"]
mod tests;

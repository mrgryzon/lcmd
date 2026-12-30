use super::listing::sort_listing;
use super::{Effect, StateChange};
use std::sync::Arc;

use crate::{
    EntryKey, Listing, Location, SortKey,
    state::{AppState, LoadState, Side, TabId, TabLock, TabState},
};

/// The outermost container file of an archive location.
pub(super) fn archive_file(location: &Location) -> Option<&Location> {
    let Location::Archive { container, .. } = location else {
        return None;
    };
    archive_file(container).or(Some(container.as_ref()))
}

/// What `tab` should remember for leaving the archive `destination`: an archive
/// entered from a virtual view returns to it; moving inside the archive keeps it.
pub(super) fn archive_return_for(
    tab: &TabState,
    destination: &Location,
) -> Option<crate::state::ArchiveReturn> {
    let archive = archive_file(destination)?;
    match &tab.archive_return {
        Some(back) if back.archive == *archive => Some(back.clone()),
        _ if matches!(tab.location, Location::Virtual { .. }) => {
            Some(crate::state::ArchiveReturn {
                archive: archive.clone(),
                from: tab.location.clone(),
            })
        }
        _ => None,
    }
}

pub(super) fn navigate(
    state: &mut AppState,
    side: Side,
    location: Location,
    add_history: bool,
    cursor: Option<EntryKey>,
) -> (Vec<Effect>, Option<StateChange>) {
    let index = state.panel(side).active_tab;
    navigate_tab(state, side, index, location, add_history, cursor, false)
}

pub(super) fn navigate_tab(
    state: &mut AppState,
    side: Side,
    index: usize,
    location: Location,
    add_history: bool,
    cursor: Option<EntryKey>,
    use_cache_for_same: bool,
) -> (Vec<Effect>, Option<StateChange>) {
    let columns = Arc::clone(&state.custom_columns);
    let owners = Arc::clone(&state.account_names);
    let AppState {
        panels,
        listing_cache,
        ..
    } = state;
    let tab = &mut panels[side.index()].tabs[index];
    // What the tab shows now is worth keeping for a later return.
    if matches!(tab.load, LoadState::Loaded { .. }) && tab.listing.complete {
        listing_cache.insert(
            Arc::clone(&tab.listing),
            tab.sort.clone(),
            tab.cursor.clone(),
        );
    }
    let moved = tab.location != location;
    // What to restore in the destination is decided before leaving the folder
    // on show, which becomes the remembered one.
    let remembered = if moved {
        tab.view_memory.enter(&location)
    } else {
        None
    };
    let left_view = if moved && matches!(tab.load, LoadState::Loaded { .. }) {
        let (left, cursor) = (tab.location.clone(), tab.cursor.clone());
        tab.view_memory.leave(&left, cursor, &location)
    } else {
        crate::state::ViewPos::default()
    };
    // A refresh of the same location shows nothing from the cache (it is
    // already on show); a copy of a tab does.
    let use_cache = tab.location != location || use_cache_for_same;
    // A refresh of the same location remembers where the cursor was.
    tab.cursor_hint = if tab.location == location {
        tab.cursor
            .as_ref()
            .and_then(|key| tab.visible_entries().position(|entry| entry.key() == *key))
            .or(tab.cursor_hint)
    } else {
        None
    };
    tab.refresh_keys = if tab.location == location
        && tab.listing.entries.len() <= crate::state::REFRESH_KEYS_LIMIT
    {
        tab.visible_entries().map(|entry| entry.key()).collect()
    } else {
        Vec::new()
    };
    let previous_generation = match tab.load {
        LoadState::Loading { r#gen } => Some(r#gen),
        _ => None,
    };
    // A navigation that is not committed yet: remember what to come back to if
    // the destination turns out to be an archive that needs a password.
    tab.password_pending = None;
    // A refresh remembers what is on show too, so that it can be cancelled.
    let refresh = tab.location == location && matches!(tab.load, LoadState::Loaded { .. });
    if tab.location != location || refresh {
        match tab.load {
            LoadState::Loaded { .. } | LoadState::Failed { .. } => {
                tab.origin = Some(Box::new(crate::state::NavOrigin {
                    location: tab.location.clone(),
                    history: tab.history.clone(),
                    listing: Arc::clone(&tab.listing),
                    load: tab.load.clone(),
                    marks: tab.marks.clone(),
                    cursor: tab.cursor.clone(),
                    fs_info: tab.fs_info.clone(),
                    git: tab.git.clone(),
                    comments: tab.comments.clone(),
                    archive_return: tab.archive_return.clone(),
                }));
            }
            // Still loading the previous destination: keep what was there before.
            LoadState::Loading { .. } => {}
            LoadState::Idle => tab.origin = None,
        }
    }
    if add_history && tab.location != location {
        tab.history.push(tab.location.clone(), left_view);
    }
    tab.archive_return = archive_return_for(tab, &location);

    if tab.location != location {
        // The letters typed to jump to a name belong to the folder left.
        tab.filter.quick_search.clear();
        tab.marks.clear();
        tab.fs_info = None;
        tab.git = None;
        tab.comments = None;
    }
    tab.location = location.clone();
    tab.next_generation = tab.next_generation.wrapping_add(1);
    let r#gen = tab.next_generation;
    tab.load = LoadState::Loading { r#gen };
    tab.cursor = cursor;
    tab.waiting = false;
    tab.vanished = false;
    if tab.cursor.is_none() {
        // The folder the tab left last (or a history entry): the cursor where
        // it was.
        tab.cursor = remembered;
    }
    tab.fresh = None;
    let cached = if use_cache {
        listing_cache.get(&location)
    } else {
        None
    };
    tab.listing = Arc::new(Listing {
        location: location.clone(),
        entries: Vec::new(),
        generation: r#gen,
        complete: false,
    });
    if let Some(cached) = cached {
        // Show the folder as it was while it is read again: the read waits in
        // `fresh` and replaces the entries when it is done.
        let listing = Arc::make_mut(&mut tab.listing);
        listing.entries.clone_from(&cached.listing.entries);
        if tab.cursor.is_none()
            && !moved
            && let Some(key) = cached.cursor
            && listing.entries.iter().any(|entry| entry.has_key(&key))
        {
            tab.cursor = Some(key);
        }
        if cached.sort != tab.sort
            || matches!(
                tab.sort.key,
                SortKey::Git | SortKey::Comment | SortKey::Owner | SortKey::Custom(_)
            )
        {
            sort_listing(
                &tab.sort,
                &location,
                &mut listing.entries,
                &columns,
                tab.git.as_ref(),
                tab.comments.as_deref(),
                &owners,
            );
        }
        tab.fresh = Some(crate::state::FreshRead {
            entries: Vec::new(),
            sort: tab.sort.clone(),
        });
    }
    let mut effects = Vec::with_capacity(2);
    if let Some(old_gen) = previous_generation {
        effects.push(Effect::CancelListing {
            side,
            tab_id: tab.id,
            r#gen: old_gen,
        });
    }
    effects.push(Effect::LoadListing {
        side,
        tab_id: tab.id,
        location,
        r#gen,
    });
    (
        effects,
        Some(StateChange::Navigated {
            side,
            tab_id: tab.id,
        }),
    )
}

/// What the shown tab of `side` needs after another tab became it: a tab that
/// was never read (as after a start) is read, and one locked with "folder
/// changes allowed" returns to its folder. Every way of showing another tab
/// that does not navigate it itself goes through here.
pub(super) fn show_tab(state: &mut AppState, side: Side) -> (Vec<Effect>, Option<StateChange>) {
    let tab = state.panel(side).active_tab();
    let location = match (&tab.lock, &tab.lock_home) {
        (TabLock::Roaming, Some(home)) => home.clone(),
        _ => tab.location.clone(),
    };
    if tab.load == LoadState::Idle || tab.location != location {
        return navigate(state, side, location, false, None);
    }
    let tab_id = tab.id;
    (Vec::new(), Some(StateChange::Navigated { side, tab_id }))
}

pub(super) fn open_tab(
    state: &mut AppState,
    side: Side,
    tab: crate::state::TabState,
    location: Option<Location>,
) -> (Vec<Effect>, Option<StateChange>) {
    open_tab_at(state, side, tab, location, None)
}

/// Opens `tab` as a new tab at `index` (the end without one) and shows it.
pub(super) fn open_tab_at(
    state: &mut AppState,
    side: Side,
    mut tab: crate::state::TabState,
    location: Option<Location>,
    index: Option<usize>,
) -> (Vec<Effect>, Option<StateChange>) {
    tab.id = next_tab_id(state);
    tab.view_memory = crate::state::ViewMemory::default();
    tab.origin = None;
    tab.password_pending = None;
    let panel = state.panel_mut(side);
    tab.filter.quick_filter = panel.active_tab().filter.quick_filter.clone();
    let index = index.map_or(panel.tabs.len(), |index| index.min(panel.tabs.len()));
    panel.tabs.insert(index, tab);
    panel.active_tab = index;
    let (current_location, cursor) = {
        let tab = panel.active_tab();
        (tab.location.clone(), tab.cursor.clone())
    };
    let index = state.panel(side).active_tab;
    navigate_tab(
        state,
        side,
        index,
        location.unwrap_or(current_location),
        false,
        cursor,
        true,
    )
}

/// A copy of `tab` for a new tab: the same folder, history, sort and view, but
/// not locked (a lock belongs to the tab it was set on).
pub(super) fn unlocked_copy(tab: &TabState) -> TabState {
    let mut copy = tab.clone();
    copy.lock = TabLock::Unlocked;
    copy.lock_home = None;
    copy
}

/// The navigation rule of locked tabs, called before a user navigation that
/// would change the folder of the active tab of `side`. A [`TabLock::Fixed`]
/// tab keeps its folder: a copy of it (unlocked, with its history) opens next
/// to it and becomes the active tab, so the navigation that follows applies to
/// the copy. Returns the effects of opening it. Other tabs are left as they are.
pub(super) fn divert_from_locked(state: &mut AppState, side: Side) -> Vec<Effect> {
    let panel = state.panel(side);
    if panel.active_tab().lock != TabLock::Fixed {
        return Vec::new();
    }
    let source = unlocked_copy(panel.active_tab());
    let index = panel.active_tab + 1;
    open_tab_at(state, side, source, None, Some(index)).0
}

/// Takes the tab `tab_id` out of `side` (the tab of a window it leaves for
/// another one). The last tab of a panel is replaced by a new one in the same
/// folder.
pub(super) fn detach_tab(
    state: &mut AppState,
    side: Side,
    tab_id: TabId,
) -> (Vec<Effect>, Option<StateChange>) {
    let Some(index) = state
        .panel(side)
        .tabs
        .iter()
        .position(|tab| tab.id == tab_id)
    else {
        return (Vec::new(), None);
    };
    let mut effects = Vec::new();
    if state.panel(side).tabs.len() == 1 {
        let (location, filter, show_hidden) = {
            let tab = &state.panel(side).tabs[0];
            (
                tab.location.clone(),
                tab.filter.quick_filter.clone(),
                tab.filter.show_hidden,
            )
        };
        let mut replacement = TabState::new(location.clone(), next_tab_id(state));
        replacement.filter.quick_filter = filter;
        replacement.filter.show_hidden = show_hidden;
        state.panel_mut(side).tabs.push(replacement);
        effects.extend(navigate_tab(state, side, 1, location, false, None, false).0);
    }
    let panel = state.panel_mut(side);
    let shown = index == panel.active_tab;
    let tab = panel.tabs.remove(index);
    effects.push(Effect::CancelListing {
        side,
        tab_id,
        r#gen: tab.listing.generation,
    });
    if index < panel.active_tab {
        panel.active_tab -= 1;
    } else if shown {
        panel.active_tab = panel.active_tab.min(panel.tabs.len() - 1);
    }
    let active = panel.active_tab().id;
    if shown {
        effects.extend(show_tab(state, side).0);
    }
    (
        effects,
        Some(StateChange::Navigated {
            side,
            tab_id: active,
        }),
    )
}

/// Puts a tab that came from another window into `side` at `position` and
/// shows it, loading its folder again. Its history, sort, view mode, marks and
/// lock stay. With `replace`, the panel's tabs are replaced by it (a window
/// that was just opened for it).
pub(super) fn adopt_tab(
    state: &mut AppState,
    side: Side,
    mut tab: TabState,
    position: usize,
    replace: bool,
) -> (Vec<Effect>, Option<StateChange>) {
    // Before the old tabs go, so that no old tab's late messages match its id.
    let id = next_tab_id(state);
    let mut effects = Vec::new();
    if replace {
        let old = std::mem::take(&mut state.panel_mut(side).tabs);
        for old in old {
            effects.push(Effect::CancelListing {
                side,
                tab_id: old.id,
                r#gen: old.listing.generation,
            });
        }
        state.panel_mut(side).closed_tabs.clear();
    }
    tab.id = id;
    tab.view_memory = crate::state::ViewMemory::default();
    tab.origin = None;
    tab.password_pending = None;
    tab.fresh = None;
    tab.load = LoadState::Idle;
    let panel = state.panel_mut(side);
    if let Some(current) = panel.tabs.get(panel.active_tab) {
        tab.filter.quick_filter = current.filter.quick_filter.clone();
    }
    let index = position.min(panel.tabs.len());
    let (location, cursor) = (tab.location.clone(), tab.cursor.clone());
    panel.tabs.insert(index, tab);
    panel.active_tab = index;
    state.active = side;
    let (more, change) = navigate_tab(state, side, index, location, false, cursor, true);
    effects.extend(more);
    (effects, change)
}

/// Closed tabs a panel can open again.
pub(super) const MAX_CLOSED_TABS: usize = 50;

pub(super) fn close_tab(
    state: &mut AppState,
    side: Side,
    tab_id: TabId,
) -> (Vec<Effect>, Option<StateChange>) {
    let panel = state.panel_mut(side);
    if panel.tabs.len() <= 1 {
        return (Vec::new(), None);
    }
    let Some(index) = panel.tabs.iter().position(|tab| tab.id == tab_id) else {
        return (Vec::new(), None);
    };
    // A locked tab is closed only after it is unlocked.
    if panel.tabs[index].lock.is_locked() {
        return (Vec::new(), None);
    }
    let mut tab = panel.tabs.remove(index);
    if matches!(tab.load, LoadState::Loaded { .. }) && tab.listing.complete {
        state.listing_cache.insert(
            Arc::clone(&tab.listing),
            tab.sort.clone(),
            tab.cursor.clone(),
        );
    }
    let panel = state.panel_mut(side);
    let mut effects = vec![Effect::CancelListing {
        side,
        tab_id,
        r#gen: tab.listing.generation,
    }];
    // Opened again, the tab reads its folder anew (the cache above shows it
    // meanwhile), so a closed tab does not keep the entries.
    tab.listing = Arc::new(Listing {
        location: tab.location.clone(),
        entries: Vec::new(),
        generation: tab.listing.generation,
        complete: false,
    });
    tab.fresh = None;
    panel.closed_tabs.push(tab);
    if panel.closed_tabs.len() > MAX_CLOSED_TABS {
        panel.closed_tabs.remove(0);
    }
    let shown = index == panel.active_tab;
    if index < panel.active_tab {
        panel.active_tab -= 1;
    } else if shown {
        panel.active_tab = panel.active_tab.min(panel.tabs.len() - 1);
    }
    let active = panel.active_tab().id;
    if shown {
        effects.extend(show_tab(state, side).0);
    }
    (
        effects,
        Some(StateChange::Navigated {
            side,
            tab_id: active,
        }),
    )
}

/// [`Msg::LeaveArchive`].
pub(super) fn leave_archive(
    state: &mut AppState,
    side: Side,
    tab_id: TabId,
    container: &Location,
) -> (Vec<Effect>, Option<StateChange>) {
    let panel = state.panel(side);
    let Some(index) = panel.tabs.iter().position(|tab| tab.id == tab_id) else {
        return (Vec::new(), None);
    };
    // An archive entered from a virtual view leads back to it.
    let back = panel.tabs[index]
        .archive_return
        .as_ref()
        .filter(|back| back.archive == *container)
        .map(|back| back.from.clone());
    let Some(target) = back.or_else(|| parent_location(container)) else {
        return (Vec::new(), None);
    };
    let cursor = Some(entry_key_in_parent(&Location::Archive {
        container: Box::new(container.clone()),
        inner: crate::location::ArchivePath(std::path::PathBuf::new()),
    }));
    navigate_tab(state, side, index, target, true, cursor, false)
}

/// [`Msg::LeavePlace`].
pub(super) fn leave_place(
    state: &mut AppState,
    side: Side,
    tab_id: TabId,
    plugins: &std::collections::BTreeSet<String>,
    home: Location,
) -> (Vec<Effect>, Option<StateChange>) {
    let inside = |location: &Location| {
        crate::vfs::plugin::plugin_of(location).is_some_and(|plugin| plugins.contains(&plugin))
    };
    let panel = state.panel(side);
    let Some(index) = panel.tabs.iter().position(|tab| tab.id == tab_id) else {
        return (Vec::new(), None);
    };
    let tab = &panel.tabs[index];
    if !inside(&tab.location) {
        return (Vec::new(), None);
    }
    let target = tab
        .history
        .back_entries()
        .rev()
        .find(|location| !inside(location))
        .cloned()
        .unwrap_or(home);
    navigate_tab(state, side, index, target, true, None, false)
}

pub(super) fn move_tab(
    state: &mut AppState,
    from: Side,
    to: Side,
    tab_id: TabId,
    position: usize,
) -> (Vec<Effect>, Option<StateChange>) {
    if from == to {
        let panel = state.panel_mut(from);
        let Some(old_index) = panel.tabs.iter().position(|tab| tab.id == tab_id) else {
            return (Vec::new(), None);
        };
        let new_index = position.min(panel.tabs.len().saturating_sub(1));
        if old_index == new_index {
            return (Vec::new(), None);
        }
        let active_id = panel.active_tab().id;
        let tab = panel.tabs.remove(old_index);
        panel.tabs.insert(new_index, tab);
        panel.active_tab = panel
            .tabs
            .iter()
            .position(|tab| tab.id == active_id)
            .unwrap_or_default();
        return (
            Vec::new(),
            Some(StateChange::Navigated { side: to, tab_id }),
        );
    }

    let Some(source_index) = state
        .panel(from)
        .tabs
        .iter()
        .position(|tab| tab.id == tab_id)
    else {
        return (Vec::new(), None);
    };
    let source_filter = state.panel(from).active_tab().filter.quick_filter.clone();
    let target_filter = state.panel(to).active_tab().filter.quick_filter.clone();
    let replacement_id = (state.panel(from).tabs.len() == 1).then(|| next_tab_id(state));
    let shown = source_index == state.panel(from).active_tab;
    let mut tab = state.panel_mut(from).tabs.remove(source_index);
    let mut effects = vec![Effect::CancelListing {
        side: from,
        tab_id,
        r#gen: tab.listing.generation,
    }];
    let replacement_location = if let Some(replacement_id) = replacement_id {
        let mut replacement = crate::state::TabState::new(tab.location.clone(), replacement_id);
        replacement.filter.quick_filter = source_filter;
        replacement.filter.show_hidden = tab.filter.show_hidden;
        Some(replacement)
    } else {
        None
    };
    {
        let source = state.panel_mut(from);
        if let Some(replacement) = replacement_location {
            source.tabs.push(replacement);
            source.active_tab = 0;
        } else if source_index < source.active_tab {
            source.active_tab -= 1;
        } else if source_index == source.active_tab {
            source.active_tab = source.active_tab.min(source.tabs.len() - 1);
        }
    }
    tab.next_generation = tab.next_generation.wrapping_add(1);
    tab.filter.quick_filter = target_filter;
    let generation = tab.next_generation;
    tab.load = LoadState::Loading { r#gen: generation };
    tab.fresh = None;
    tab.listing = Arc::new(Listing {
        location: tab.location.clone(),
        entries: Vec::new(),
        generation,
        complete: false,
    });
    {
        let target = state.panel_mut(to);
        let index = position.min(target.tabs.len());
        target.tabs.insert(index, tab.clone());
        target.active_tab = index;
    }
    state.active = to;
    effects.push(Effect::LoadListing {
        side: to,
        tab_id,
        location: tab.location,
        r#gen: generation,
    });
    // The replacement of an only tab, or the neighbor of the one that left.
    if shown {
        effects.extend(show_tab(state, from).0);
    }
    (effects, Some(StateChange::Navigated { side: to, tab_id }))
}

pub(super) fn next_tab_id(state: &AppState) -> TabId {
    state
        .panels
        .iter()
        .flat_map(|panel| panel.tabs.iter().chain(&panel.closed_tabs))
        .map(|tab| tab.id)
        .max()
        .unwrap_or_default()
        .wrapping_add(1)
}

pub(super) fn history_navigate(
    state: &mut AppState,
    backwards: bool,
) -> (Vec<Effect>, Option<StateChange>) {
    let side = state.active;
    let history = &state.panel(side).active_tab().history;
    let possible = if backwards {
        history.can_go_back()
    } else {
        history.can_go_forward()
    };
    let mut effects = if possible {
        divert_from_locked(state, side)
    } else {
        Vec::new()
    };
    let (more, change) = history_navigate_on(state, side, backwards);
    effects.extend(more);
    (effects, change)
}

pub(super) fn history_navigate_on(
    state: &mut AppState,
    side: Side,
    backwards: bool,
) -> (Vec<Effect>, Option<StateChange>) {
    let tab = state.panel_mut(side).active_tab_mut();
    let current = tab.location.clone();
    let view = tab.view_memory.view_of(&current, tab.cursor.clone());
    let mut history = tab.history.clone();
    let destination = if backwards {
        history.back(&current, view)
    } else {
        history.forward(&current, view)
    };
    let Some((destination, view)) = destination else {
        return (Vec::new(), None);
    };
    let before = std::mem::replace(&mut tab.history, history);
    let result = arrive_by_history(state, side, destination, view);
    super::slow::keep_history(state, side, before);
    result
}

/// Shows `destination`, a place of the tab's history, as the tab left it
/// (`view`); without a recorded cursor the cursor goes on the entry leading
/// back towards the folder left, when the destination is an ancestor of it.
pub(super) fn arrive_by_history(
    state: &mut AppState,
    side: Side,
    destination: Location,
    view: crate::state::ViewPos,
) -> (Vec<Effect>, Option<StateChange>) {
    let tab = state.panel_mut(side).active_tab_mut();
    let cursor = if view.cursor.is_some() {
        None
    } else {
        cursor_toward(&tab.location, &destination)
    };
    tab.view_memory.set_arrival(destination.clone(), view);
    let result = navigate(state, side, destination, false, cursor);
    state
        .panel_mut(side)
        .active_tab_mut()
        .view_memory
        .clear_arrival();
    result
}

/// The key of the entry representing `location` in its parent's listing.
/// An archive root is shown in its parent directory as the archive file.
pub(super) fn entry_key_in_parent(location: &Location) -> EntryKey {
    let selected = match location {
        Location::Archive { container, inner } if inner.0.as_os_str().is_empty() => {
            container.as_ref()
        }
        _ => location,
    };
    EntryKey {
        location: selected.clone(),
        name: location_name(selected).unwrap_or_default(),
    }
}

/// When navigating from `current` up to its ancestor `destination`, the
/// cursor should land on the entry leading back towards `current`.
pub(super) fn cursor_toward(current: &Location, destination: &Location) -> Option<EntryKey> {
    let mut child = current.clone();
    loop {
        let parent = parent_location(&child)?;
        if parent == *destination {
            return Some(entry_key_in_parent(&child));
        }
        child = parent;
    }
}

pub(super) fn find_tab_mut(
    state: &mut AppState,
    side: Side,
    tab_id: TabId,
) -> Option<&mut crate::state::TabState> {
    state
        .panel_mut(side)
        .tabs
        .iter_mut()
        .find(|tab| tab.id == tab_id)
}

/// The location `GoParent` navigates to, if any. Archive roots lead to the
/// directory containing the archive file; virtual locations have no parent, except
/// the directories of a disk usage view (see
/// [`crate::disk_usage::parent_usage_location`]).
#[must_use]
pub fn parent_location(location: &Location) -> Option<Location> {
    match location {
        // (A parent of a `\\?\` path is spelled plainly again where it can be.)
        Location::Local(path) => path
            .parent()
            .map(|parent| Location::Local(crate::platform::winpath::plain(parent))),
        Location::Remote { .. } if crate::trash::is_trash(location) => {
            let path = crate::trash::parse(location)?;
            let id = path.id?;
            let up = path.rest.len().saturating_sub(1);
            Some(if path.rest.is_empty() {
                crate::trash::root()
            } else {
                crate::trash::item_location(&id, &path.rest[..up])
            })
        }
        // A bucket or container is the top of a cloud location, unless its
        // account was opened at the account level; the account level is the top.
        Location::Remote { uri } if crate::network::is_cloud_root(uri) => {
            crate::network::cloud_root_parent(uri).map(|uri| Location::Remote { uri })
        }
        // Written as the places of plugins are, also the root.
        Location::Remote { uri } if crate::vfs::plugin::is_plugin_uri(uri) => {
            let mut place = crate::vfs::plugin::PluginPlace::parse(uri)?;
            place.path.pop()?;
            Some(Location::Remote {
                uri: place.to_uri(),
            })
        }
        Location::Remote { uri } => {
            let trimmed = uri.trim_end_matches('/');
            let (prefix, _) = trimmed.rsplit_once('/')?;
            if prefix.ends_with(':') || prefix.ends_with(":/") {
                None
            } else if prefix.ends_with("://") {
                // No host (`admin:///etc`, `file:///etc`): the root is `scheme:///`.
                Some(Location::Remote {
                    uri: format!("{prefix}/"),
                })
            } else {
                Some(Location::Remote {
                    uri: prefix.to_owned(),
                })
            }
        }
        Location::Archive { container, inner } => {
            if inner.0.as_os_str().is_empty() {
                return parent_location(container);
            }
            inner.0.parent().map(|parent| Location::Archive {
                container: container.clone(),
                inner: crate::location::ArchivePath(parent.to_path_buf()),
            })
        }
        Location::Virtual { .. } => crate::disk_usage::parent_usage_location(location),
    }
}

pub use lcmd_vfs::location::location_name;

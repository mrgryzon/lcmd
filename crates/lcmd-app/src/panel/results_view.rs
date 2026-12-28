//! Leaving a results view: one behaviour for every panel listing that shows the
//! output of a feature instead of a real folder.
//!
//! Such listings are disk usage views (`usage:`), search results fed to a panel and the
//! branch view. Esc (when nothing else uses it), the "Leave results view" command and
//! the close button of the listing's header return the panel to the real folder the
//! view was opened from, as a normal navigation: the view stays in the history, so Back
//! returns to it.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gtk::prelude::*;
use lcmd_core::{CancelToken, DroppedRows, Entry, Location, Msg, Side};

use crate::window::LcmdWindow;

/// The real folder a results view stands for (where leaving goes), or `None` when
/// `location` is an ordinary folder.
pub(crate) fn origin(location: &Location) -> Option<Location> {
    if let Some(info) = crate::search::search_form::results_info(location) {
        return Some(info.origin);
    }
    if let Some(origin) = crate::tools::duplicates_view::origin(location) {
        return Some(origin);
    }
    if let Some(root) = crate::tools::branch_view::root(location) {
        return Some(root);
    }
    crate::tools::usage_view::real_root(location)
        .filter(|_| crate::tools::usage_view::is_usage(location))
}

thread_local! {
    /// The rows each results list dropped, for undo to bring back.
    static DROPPED: RefCell<HashMap<Location, DroppedRows>> = RefCell::new(HashMap::new());
}

/// Remembers rows that left the results at `location`.
pub(crate) fn keep_dropped(location: &Location, rows: Vec<Entry>) {
    if !rows.is_empty() {
        DROPPED.with_borrow_mut(|dropped| dropped.entry(location.clone()).or_default().keep(rows));
    }
}

/// The items of the rows that [`bring_back`] would list again.
pub(crate) fn dropped_rows(window: &LcmdWindow, returned: &[Location]) -> Vec<Location> {
    let lists: Vec<Location> = DROPPED.with_borrow(|dropped| dropped.keys().cloned().collect());
    let wanted = RefCell::new(Vec::new());
    for list in lists {
        let Some(mut rows) = read(window, &list) else {
            continue;
        };
        DROPPED.with_borrow_mut(|dropped| {
            if let Some(dropped) = dropped.get_mut(&list) {
                dropped.bring_back(&mut rows, returned, |row| {
                    wanted.borrow_mut().push(row.location.clone());
                    None
                });
            }
        });
    }
    wanted.into_inner()
}

/// Undo brought items back to `returned`: the results lists that dropped them
/// list them again. Returns the lists that changed.
pub(crate) fn bring_back(
    window: &LcmdWindow,
    returned: &[Location],
    looked_up: &HashMap<Location, Entry>,
) -> Vec<Location> {
    let registry = window.registry();
    let lists: Vec<Location> = DROPPED.with_borrow(|dropped| {
        dropped
            .iter()
            .filter(|(_, rows)| !rows.is_empty())
            .map(|(location, _)| location.clone())
            .collect()
    });
    let mut changed = Vec::new();
    for list in lists {
        let Some(mut rows) = read(window, &list) else {
            continue;
        };
        let back = DROPPED.with_borrow_mut(|dropped| {
            dropped.get_mut(&list).is_some_and(|dropped| {
                dropped.bring_back(&mut rows, returned, |row| {
                    // No server is asked.
                    if matches!(row.location, Location::Local(_)) {
                        looked_up.get(&row.location).cloned()
                    } else {
                        Some(row.clone())
                    }
                })
            })
        });
        if back {
            registry.register(list.clone(), Arc::new(lcmd_core::MemoryVfs::new(rows)));
            changed.push(list);
        }
    }
    changed
}

/// The rows the listing at `location` has now.
pub(crate) fn read(window: &LcmdWindow, location: &Location) -> Option<Vec<Entry>> {
    let mut rows = Vec::new();
    window
        .registry()
        .resolve(location)
        .read_dir(location, &CancelToken::default(), &mut |batch| {
            rows.extend(batch);
        })
        .ok()
        .map(|()| rows)
}

/// Forgets the search results, duplicates and branch views that no tab of any
/// window shows or can go back to. Each holds all its entries, so without this
/// a long session would keep every list it ever showed. Called before a new
/// one is made.
pub(crate) fn forget_unreachable(window: &LcmdWindow) {
    let windows: Vec<LcmdWindow> = window
        .application()
        .map(|application| application.windows())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|window| window.downcast().ok())
        .chain([window.clone()])
        .collect();
    let mut used = HashSet::new();
    for window in &windows {
        window.with_state(|state| {
            for side in [Side::Left, Side::Right] {
                let panel = state.panel(side);
                for tab in panel.tabs.iter().chain(&panel.closed_tabs) {
                    used.extend(
                        tab.places()
                            .filter(|place| matches!(place, Location::Virtual { .. }))
                            .cloned(),
                    );
                }
            }
        });
    }
    // Leaving one view can lead to another (a search in the duplicates found).
    let mut next: Vec<Location> = used.iter().cloned().collect();
    while let Some(place) = next.pop() {
        if let Some(origin) = origin(&place)
            && used.insert(origin.clone())
        {
            next.push(origin);
        }
    }
    let used = |location: &Location| used.contains(location);
    DROPPED.with_borrow_mut(|dropped| dropped.retain(|location, _| used(location)));
    let registry = window.registry();
    for location in crate::search::search_form::forget_results(&used)
        .into_iter()
        .chain(crate::tools::duplicates_view::forget(&used))
        .chain(crate::tools::branch_view::forget(&used))
    {
        registry.unregister(&location);
    }
}

/// Whether the active panel shows a results view.
pub(crate) fn active_is_results(window: &LcmdWindow) -> bool {
    origin(&window.location(window.active())).is_some()
}

/// Whether Esc should leave the results view now: the active panel shows one and the
/// keyboard focus is in its list (not in a popover, a text field, a dialog, the
/// terminal or the viewer, which keep their own Esc) and the quick filter is closed
/// (it is closed first).
pub(crate) fn escape_applies(window: &LcmdWindow) -> bool {
    let side = window.active();
    if origin(&window.location(side)).is_none() {
        return false;
    }
    if window
        .state_snapshot()
        .active_tab()
        .filter
        .quick_filter
        .enabled()
    {
        return false;
    }
    let panel = window.panel(side);
    // No focus at all (a dialog or progress window just closed) counts as the
    // panel: nothing else could want the key.
    gtk::prelude::GtkWindowExt::focus(window).is_none_or(|focus| {
        (focus == *panel.upcast_ref::<gtk::Widget>() || focus.is_ancestor(panel))
            && focus.ancestor(gtk::Popover::static_type()).is_none()
    })
}

/// Esc in a results view: first cancels a disk usage scan started from the panel's
/// tab, else leaves the view. False when nothing was done.
pub(crate) fn escape(window: &LcmdWindow) -> bool {
    let side = window.active();
    if origin(&window.location(side)).is_none() {
        return false;
    }
    if crate::tools::usage_view::escape(window.panel(side)) {
        return true;
    }
    leave(window, side);
    true
}

/// Returns `side` to the folder its results view was opened from.
pub(crate) fn leave(window: &LcmdWindow, side: Side) {
    let Some(origin) = origin(&window.location(side)) else {
        return;
    };
    // A rescan running from the view is of no use once it is left.
    crate::tools::usage_view::escape(window.panel(side));
    window.dispatch(Msg::SwitchActiveTo(side));
    window.dispatch(Msg::Navigate(origin));
    window.focus_active_panel();
}

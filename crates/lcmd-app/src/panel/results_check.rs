//! Keeps results lists (search results, duplicates, disk usage) free of rows
//! that no longer exist, in every tab that shows one. Which rows are asked
//! for, and when, is decided by [`lcmd_core::results_check`]; the asking is
//! done off the main thread.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gtk::prelude::*;
use lcmd_core::results_check::{Look, drop_rows, gone};
use lcmd_core::{BasicPlatform, Location, Msg, PlatformServices, Side, duplicates};

use crate::window::LcmdWindow;
use crate::window::session_windows::open_windows;

/// Why a list is looked at ([`Look`], with what an operation touched).
#[derive(Clone)]
pub(crate) enum Why {
    Operation(Arc<HashSet<Location>>),
    Shown,
    Activated,
}

impl Why {
    /// The one check that does what both asked for.
    fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::Operation(one), Self::Operation(two)) => {
                Self::Operation(Arc::new(one.union(&two).cloned().collect()))
            }
            (operation @ Self::Operation(_), _) | (_, operation @ Self::Operation(_)) => operation,
            (Self::Shown, _) | (_, Self::Shown) => Self::Shown,
            (Self::Activated, Self::Activated) => Self::Activated,
        }
    }
}

thread_local! {
    /// The lists being looked at, and what was asked for meanwhile.
    static RUNNING: RefCell<HashMap<Location, Option<Why>>> = RefCell::new(HashMap::new());
    /// Counts undone operations: what a running check found may be back.
    static RETURNED: Cell<u64> = const { Cell::new(0) };
}

/// Undo brought items back.
pub(crate) fn items_returned() {
    RETURNED.set(RETURNED.get() + 1);
}

/// Whether `location` is a list this module looks at.
pub(crate) fn is_checked(location: &Location) -> bool {
    crate::search::search_form::results_info(location).is_some()
        || crate::tools::duplicates_view::is_results(location)
        || crate::tools::usage_view::is_usage(location)
}

/// The lists that any tab of any window shows.
fn open_lists() -> HashSet<Location> {
    let mut lists = HashSet::new();
    for window in open_windows() {
        window.with_state(|state| {
            for side in [Side::Left, Side::Right] {
                lists.extend(
                    state
                        .panel(side)
                        .tabs
                        .iter()
                        .map(|tab| &tab.location)
                        .filter(|location| is_checked(location))
                        .cloned(),
                );
            }
        });
    }
    lists
}

/// Reads the list `list` again in every tab that shows it, hidden ones too.
pub(crate) fn refresh_tabs(list: &Location) {
    for window in open_windows() {
        let tabs: Vec<_> = window.with_state(|state| {
            [Side::Left, Side::Right]
                .into_iter()
                .flat_map(|side| {
                    state
                        .panel(side)
                        .tabs
                        .iter()
                        .filter(|tab| tab.location == *list)
                        .map(move |tab| (side, tab.id))
                })
                .collect()
        });
        for (side, tab_id) in tabs {
            window.dispatch(Msg::RefreshTab { side, tab_id });
        }
    }
}

/// An operation of lcmd changed or removed `touched`: every list is looked at,
/// those of hidden tabs too.
pub(crate) fn after_operation(window: &LcmdWindow, touched: HashSet<Location>) {
    let why = Why::Operation(Arc::new(touched));
    for list in open_lists() {
        check(window, list, why.clone());
    }
}

/// The window became active.
pub(crate) fn activated(window: &LcmdWindow) {
    for side in [Side::Left, Side::Right] {
        let shown = window.location(side);
        if is_checked(&shown) {
            check(window, shown, Why::Activated);
        }
    }
}

/// Looks at the rows of `list` and takes out those that are gone.
pub(crate) fn check(window: &LcmdWindow, list: Location, why: Why) {
    // A scan under way makes the list anew.
    if crate::tools::usage_view::is_usage(&list) && crate::tools::usage_view::scan_running() {
        return;
    }
    let busy = RUNNING.with_borrow_mut(|running| {
        if let Some(next) = running.get_mut(&list) {
            *next = Some(match next.take() {
                Some(earlier) => earlier.and(why.clone()),
                None => why.clone(),
            });
            true
        } else {
            running.insert(list.clone(), None);
            false
        }
    });
    if busy {
        return;
    }
    let Some(mut rows) = crate::panel::results_view::read(window, &list) else {
        RUNNING.with_borrow_mut(|running| running.remove(&list));
        return;
    };
    // The entry that stands for the smaller items of a disk usage view.
    rows.retain(|row| !crate::tools::usage_view::is_others_entry(row));
    let registry = window.registry();
    let returned = RETURNED.get();
    let weak = window.downgrade();
    glib::spawn_future_local(async move {
        let found = gio::spawn_blocking(move || {
            let mounts = network_mounts();
            let look = match &why {
                Why::Operation(touched) => Look::Operation(touched),
                Why::Shown => Look::Shown,
                Why::Activated => Look::Activated,
            };
            let found = gone(
                &rows,
                look,
                |location| is_slow(location, &mounts),
                |location| {
                    registry
                        .resolve(location)
                        .stat(location)
                        .is_err_and(|error| error.is_not_found())
                },
            );
            (found, why)
        })
        .await;
        let next = RUNNING.with_borrow_mut(|running| running.remove(&list).flatten());
        let Some(window) = weak.upgrade() else {
            return;
        };
        let Ok((found, why)) = found else {
            return;
        };
        if RETURNED.get() != returned {
            check(
                &window,
                list,
                next.map_or(why.clone(), |next| why.and(next)),
            );
            return;
        }
        if !found.is_empty() {
            take_out(&window, &list, &found);
        }
        if let Some(next) = next {
            check(&window, list, next);
        }
    });
}

/// Takes the rows at `found` out of `list` and shows it anew.
fn take_out(window: &LcmdWindow, list: &Location, found: &HashSet<Location>) {
    if crate::tools::usage_view::is_usage(list) {
        crate::tools::usage_view::forget_gone(found);
        for other in open_lists() {
            if crate::tools::usage_view::is_usage(&other) {
                refresh_tabs(&other);
            }
        }
        return;
    }
    // Read again: the list may have changed meanwhile.
    let Some(mut rows) = crate::panel::results_view::read(window, list) else {
        return;
    };
    let dropped = drop_rows(&mut rows, found);
    if dropped.is_empty() {
        return;
    }
    crate::panel::results_view::keep_dropped(list, dropped);
    if crate::tools::duplicates_view::is_results(list) {
        let groups = duplicates::groups_of(&rows.iter().cloned().map(Arc::new).collect::<Vec<_>>());
        crate::tools::duplicates_view::set_summary(
            list,
            duplicates::Summary {
                groups: groups.len(),
                files: rows.len(),
                wasted: groups.iter().map(duplicates::DuplicateGroup::wasted).sum(),
            },
        );
    }
    window
        .registry()
        .register(list.clone(), Arc::new(lcmd_core::MemoryVfs::new(rows)));
    refresh_tabs(list);
}

/// Where network file systems are mounted: asking there means a server.
fn network_mounts() -> Vec<PathBuf> {
    // Listing drives can take seconds on Windows; a UNC path says it itself.
    if cfg!(windows) {
        return Vec::new();
    }
    BasicPlatform
        .volumes()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|volume| {
            let network = matches!(
                volume.filesystem.as_deref(),
                Some("9p" | "cifs" | "smb3" | "nfs" | "nfs4" | "fuse.sshfs" | "fuse.gvfsd-fuse")
            );
            match volume.location {
                Location::Local(mount) if network => Some(mount),
                _ => None,
            }
        })
        .collect()
}

fn is_slow(location: &Location, mounts: &[PathBuf]) -> bool {
    let path: &Path = match location {
        Location::Local(path) => path,
        Location::Archive { .. } => {
            let Some(container) = lcmd_core::ops::archive::archive_root(location) else {
                return false;
            };
            container
        }
        _ => return true,
    };
    let spelled = path.to_string_lossy();
    let unc = cfg!(windows)
        && (spelled.starts_with(r"\\?\UNC\")
            || spelled.starts_with(r"\\") && !spelled.starts_with(r"\\?\"));
    unc || mounts.iter().any(|mount| path.starts_with(mount))
}

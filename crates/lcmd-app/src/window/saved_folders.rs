//! A start whose saved tabs name folders that are gone: each such tab shows
//! the nearest folder above instead, and one notice says so.
//! [`lcmd_core::model::saved_folder`] decides what is gone and what is only
//! out of reach.
//!
//! Each place is looked at on a thread of its own: a disk or share that does
//! not answer holds back neither the start nor the other tabs.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::model::saved_folder::{Mounts, nearest_existing};
use lcmd_core::{Location, Msg, Side, TabId};

use crate::window::LcmdWindow;

/// How long the notice waits for places that have not answered yet.
const NOTICE_WAIT: Duration = Duration::from_secs(2);

/// A restored tab: its window, panel and number.
type Tab = (glib::WeakRef<LcmdWindow>, Side, TabId);

/// Looks at the folders of the restored tabs. `windows` are the restored
/// windows with the panels to leave alone (given on the command line); the
/// first one shows the notice.
pub(crate) fn check(windows: &[(LcmdWindow, [bool; 2])]) {
    let Some((first, _)) = windows.first() else {
        return;
    };
    let mut places: HashMap<Location, Vec<Tab>> = HashMap::new();
    for (window, skip) in windows {
        window.with_state(|state| {
            for side in [Side::Left, Side::Right] {
                if skip[side.index()] {
                    continue;
                }
                for tab in &state.panel(side).tabs {
                    // A locked tab keeps its folder, as while lcmd runs.
                    if !tab.lock.is_locked() {
                        places.entry(tab.location.clone()).or_default().push((
                            window.downgrade(),
                            side,
                            tab.id,
                        ));
                    }
                }
            }
        });
    }
    look(places, first, |location| {
        nearest_existing(location, &Mounts::read())
    });
}

/// [`check`] with the look itself given.
pub(crate) fn look(
    places: HashMap<Location, Vec<Tab>>,
    notice_in: &LcmdWindow,
    find: impl Fn(&Location) -> Option<Location> + Send + Sync + 'static,
) {
    if places.is_empty() {
        return;
    }
    let find = std::sync::Arc::new(find);
    let (sender, receiver) = async_channel::unbounded();
    let outstanding = places.len();
    for location in places.keys().cloned() {
        let (sender, find) = (sender.clone(), find.clone());
        std::thread::spawn(move || {
            let parent = find(&location);
            let _ = sender.send_blocking((location, parent));
        });
    }
    let notice = Rc::new(Notice {
        window: notice_in.downgrade(),
        gone: RefCell::new(Vec::new()),
        waiting: Cell::new(false),
    });
    glib::spawn_future_local(async move {
        let mut left = outstanding;
        while left > 0 {
            let Ok((location, parent)) = receiver.recv().await else {
                break;
            };
            left -= 1;
            let Some(parent) = parent else {
                continue;
            };
            let mut moved = false;
            for (window, side, tab_id) in places.get(&location).into_iter().flatten() {
                let Some(window) = window.upgrade() else {
                    continue;
                };
                // Not a tab that was closed or has gone elsewhere meanwhile.
                let still_there = window.with_state(|state| {
                    state.panel(*side).tabs.iter().any(|tab| {
                        tab.id == *tab_id
                            && tab.location == location
                            && !matches!(tab.load, lcmd_core::LoadState::Loaded { .. })
                    })
                });
                if still_there {
                    window.dispatch(Msg::SavedFolderGone {
                        side: *side,
                        tab_id: *tab_id,
                        location: location.clone(),
                        parent: parent.clone(),
                    });
                    moved = true;
                }
            }
            if moved {
                notice.add(&location);
            }
        }
        notice.show();
    });
}

/// The one notice about all the folders found gone.
struct Notice {
    window: glib::WeakRef<LcmdWindow>,
    gone: RefCell<Vec<Location>>,
    waiting: Cell<bool>,
}

impl Notice {
    fn add(self: &Rc<Self>, location: &Location) {
        // An archive whose file is gone is named after the file.
        let mut named = location;
        while let Location::Archive { container, .. } = named {
            named = container;
        }
        let mut gone = self.gone.borrow_mut();
        if !gone.contains(named) {
            gone.push(named.clone());
        }
        if !self.waiting.replace(true) {
            let notice = Rc::clone(self);
            glib::timeout_add_local_once(NOTICE_WAIT, move || notice.show());
        }
    }

    fn show(&self) {
        self.waiting.set(false);
        let gone = self.gone.take();
        if let Some(window) = self.window.upgrade()
            && !gone.is_empty()
        {
            window.notify_folders_gone(&gone);
        }
    }
}

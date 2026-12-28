//! The names behind the Owner column.
//!
//! The rule that says which name a row shows is `lcmd_core::owner`; this
//! module looks the accounts of this computer up for it. A lookup may block (a
//! network account source), so it runs on a worker thread, once per user id and
//! process, and only for the ids of panels that show the column or are sorted
//! by it. The answers go to the window's state as `Msg::SetAccountNames` (for
//! sorting) and to the rows that show them.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use glib::prelude::*;
use lcmd_core::owner::{AccountNames, COLUMN_ID, OwnerSource};
use lcmd_core::{Entry, Location, Msg, Side, SortKey};

use crate::window::LcmdWindow;

/// Every id asked for so far; `None` while its lookup runs.
type Lookups = HashMap<u32, Option<Option<String>>>;

static LOOKUPS: LazyLock<Mutex<Lookups>> = LazyLock::new(Mutex::default);

thread_local! {
    /// The windows that wait for a lookup that is running.
    static WAITING: RefCell<Vec<glib::WeakRef<LcmdWindow>>> = RefCell::default();
}

fn lookups() -> MutexGuard<'static, Lookups> {
    LOOKUPS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The text of the Owner cell of `entry`, with the names known by now.
pub(crate) fn text(entry: &Entry) -> String {
    let source = OwnerSource::of(entry);
    let mut names = AccountNames::new();
    if let Some(uid) = source.account()
        && let Some(Some(name)) = lookups().get(&uid)
    {
        names.insert(uid, name.clone());
    }
    source.text(&names)
}

/// The user ids asked for in this process.
#[cfg(test)]
pub(crate) fn asked() -> Vec<u32> {
    lookups().keys().copied().collect()
}

/// Looks `uids` up on a worker thread and then serves the waiting windows.
fn look_up(uids: Vec<u32>) {
    let worker = uids.clone();
    let spawned = std::thread::Builder::new()
        .name("account-names".to_owned())
        .spawn(move || {
            for uid in worker {
                let name = lcmd_core::perms::accounts::user_name(uid);
                lookups().insert(uid, Some(name));
                // Each answer is shown as it comes: a slow one holds no other back.
                glib::idle_add_once(deliver);
            }
        });
    if let Err(error) = spawned {
        eprintln!("lcmd: could not start a thread for the owner names: {error}");
        for uid in uids {
            lookups().remove(&uid);
        }
    }
}

/// On the main thread: gives the answers to the windows that waited for them.
fn deliver() {
    let waiting = WAITING.with(|waiting| std::mem::take(&mut *waiting.borrow_mut()));
    for window in waiting.iter().filter_map(glib::WeakRef::upgrade) {
        window.refresh_owner_names();
    }
}

impl LcmdWindow {
    /// Brings the names the panels need: those already looked up at once,
    /// the others after a lookup in the background. Does nothing for panels
    /// that neither show the Owner column nor are sorted by it.
    pub(crate) fn refresh_owner_names(&self) {
        let needed: BTreeSet<u32> = self.with_state(|state| {
            let mut needed = BTreeSet::new();
            for side in [Side::Left, Side::Right] {
                let panel = state.panel(side);
                let active = panel.active_tab().id;
                for tab in &panel.tabs {
                    let wanted = tab.sort.key == SortKey::Owner
                        || (tab.id == active
                            && self.view_mode_shows(side, &tab.view_mode, COLUMN_ID));
                    if !wanted {
                        continue;
                    }
                    if matches!(tab.location, Location::Archive { .. }) {
                        continue; // its ids belong to another system
                    }
                    // This runs after most messages, over every entry. Neighbours
                    // mostly have the same owner, so one id is handled once in a row.
                    let mut last = None;
                    for entry in &tab.listing.entries {
                        if last.is_some() && entry.attrs.uid == last {
                            continue;
                        }
                        if let Some(uid) = OwnerSource::of(entry).account() {
                            last = Some(uid);
                            if !state.account_names.contains_key(&uid) {
                                needed.insert(uid);
                            }
                        }
                    }
                }
            }
            needed
        });
        if needed.is_empty() {
            return;
        }
        let mut found = AccountNames::new();
        let mut unknown = Vec::new();
        let mut pending = false;
        {
            let mut lookups = lookups();
            for uid in needed {
                match lookups.get(&uid) {
                    Some(Some(name)) => {
                        found.insert(uid, name.clone());
                    }
                    Some(None) => pending = true,
                    None => {
                        lookups.insert(uid, None);
                        unknown.push(uid);
                        pending = true;
                    }
                }
            }
        }
        if pending {
            WAITING.with(|waiting| {
                let mut waiting = waiting.borrow_mut();
                if !waiting
                    .iter()
                    .any(|window| window.upgrade().as_ref() == Some(self))
                {
                    waiting.push(self.downgrade());
                }
            });
        }
        if !unknown.is_empty() {
            look_up(unknown);
        }
        if !found.is_empty() {
            self.dispatch(Msg::SetAccountNames(found));
        }
    }
}

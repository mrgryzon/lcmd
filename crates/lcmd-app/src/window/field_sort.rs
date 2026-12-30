//! Sorting by a column with fields read from files (of plugins and of e-mail
//! messages): the fields of every file of the folder are asked for, and the
//! folder is sorted again once they are read.
//! Leaving the folder or choosing another order gives the requests up.

use std::sync::Arc;

use glib::subclass::types::ObjectSubclassIsExt as _;
use gtk::prelude::*;
use lcmd_core::{LoadState, Location, Msg, Side, SortKey};

use super::LcmdWindow;
use crate::plugins::fields::{self, Waiting};

/// Larger folders are not sorted by fields of plugins: their values would not
/// all be kept.
const MOST_FILES: usize = 20_000;
/// The same for the fields of messages, which are few and short.
const MOST_MESSAGES: usize = lcmd_core::plugin_fields::MAX_FILES;

/// What the fields were asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Sorted {
    tab_id: u64,
    location: Location,
    column: String,
    generation: u64,
    files: usize,
}

/// Per panel: what was asked for, and what is still waited for.
pub(crate) type FieldSorts = [Option<(Sorted, Waiting)>; 2];

fn most_files(keys: &[String]) -> usize {
    if keys
        .iter()
        .all(|key| lcmd_core::plugin_fields::messages::is_message_key(key))
    {
        MOST_MESSAGES
    } else {
        MOST_FILES
    }
}

impl LcmdWindow {
    /// Asks again with the next change: the values or the plugins changed.
    pub(super) fn forget_field_sorts(&self) {
        let old = self.imp().field_sorts.take();
        drop(old);
    }

    /// Asks for what the order of a panel needs, after a change of the state.
    /// `changed_files`: files of a folder on show changed.
    pub(super) fn sync_field_sorts(&self, changed_files: bool) {
        for side in [Side::Left, Side::Right] {
            let wanted = self.with_state(|state| {
                let tab = state.panel(side).active_tab();
                let SortKey::Custom(column) = &tab.sort.key else {
                    return None;
                };
                let keys = state.custom_columns.get(column)?.plugin_keys();
                if keys.is_empty()
                    || !matches!(tab.load, LoadState::Loaded { .. })
                    || tab.listing.entries.len() > most_files(keys)
                {
                    return None;
                }
                Some((
                    Sorted {
                        tab_id: tab.id,
                        location: tab.location.clone(),
                        column: column.clone(),
                        generation: tab.listing.generation,
                        files: tab.listing.entries.len(),
                    },
                    keys.to_vec(),
                    Arc::clone(&tab.listing),
                ))
            });
            let cell = &self.imp().field_sorts;
            let Some((sorted, keys, listing)) = wanted else {
                let old = cell.borrow_mut()[side.index()].take();
                drop(old);
                self.panel(side).set_reading_fields(false);
                continue;
            };
            if !changed_files
                && cell.borrow()[side.index()]
                    .as_ref()
                    .is_some_and(|(asked, _)| *asked == sorted)
            {
                continue;
            }
            let requests: Vec<_> = listing
                .entries
                .iter()
                .filter_map(|entry| fields::request(entry, &keys, false))
                .collect();
            // Also with nothing to wait for: the files may have been sorted
            // as they arrived, before their values were read for the cells.
            self.panel(side).set_reading_fields(!requests.is_empty());
            let window = self.downgrade();
            let waiting = fields::when_done(requests, move |error| {
                if let Some(window) = window.upgrade() {
                    let columns = window.with_state(|state| Arc::clone(&state.custom_columns));
                    window.panel(side).set_reading_fields(false);
                    window.dispatch(Msg::SetCustomColumns(columns));
                    window.panel(side).tell_field_error(error);
                }
            });
            // The old one goes after the new one holds what they share.
            let old = cell.borrow_mut()[side.index()].replace((sorted, waiting));
            drop(old);
        }
    }
}

//! Folder sizes computed on demand (Space on a folder) and shown in the Size
//! column of the panel tab that asked for them.
//!
//! The sizes live in the tab's `PanelView`, so they vanish with it (tab closed,
//! window closed) and are reset when the tab changes directory or reloads; the
//! background pool is cancelled at the same moments. A change reported by the
//! file watcher keeps the sizes, except for a folder whose own modification
//! time moved to a later moment than the start of its walk (see
//! `lcmd_core::size_survives_listing`; NTFS lists a folder's time late, which
//! must not look like a change).

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use glib::subclass::prelude::*;
use gtk::prelude::*;
use lcmd_core::{
    Entry, EntryKey, FolderSize, FolderSizePool, Location, SizeUpdate, TabState, VfsRegistry,
    size_survives_listing,
};

use super::PanelView;
use super::entry_object::EntryObject;

/// Folders measured at once; more wait in the queue.
pub const MAX_WORKERS: usize = 3;
const POLL: Duration = Duration::from_millis(100);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Known {
    /// Still walking; the total so far.
    Computing(FolderSize),
    Done(FolderSize),
    Failed(String),
}

struct Record {
    known: Known,
    /// The folder's modification time when the walk started.
    modified: Option<SystemTime>,
    /// When the walk started (this machine's clock).
    started: SystemTime,
    /// Whether the folder is on a local file system (its times are comparable
    /// with `started`).
    local: bool,
}

pub struct FolderSizes {
    pool: FolderSizePool,
    tickets: HashMap<u64, EntryKey>,
    records: HashMap<EntryKey, Record>,
    polling: bool,
}

impl Default for FolderSizes {
    fn default() -> Self {
        Self {
            pool: FolderSizePool::new(MAX_WORKERS),
            tickets: HashMap::new(),
            records: HashMap::new(),
            polling: false,
        }
    }
}

/// The Size column text: the total, `≥ total` when some subfolder could not be
/// read, and the running total followed by an ellipsis while it is computed.
pub fn display_text(known: &Known) -> String {
    match known {
        Known::Computing(size) => {
            format!("{}…", crate::appearance::size_format::format(size.bytes))
        }
        Known::Done(size) if size.incomplete => {
            format!("≥{}", crate::appearance::size_format::format(size.bytes))
        }
        Known::Done(size) => crate::appearance::size_format::format(size.bytes),
        Known::Failed(_) => "?".to_owned(),
    }
}

impl FolderSizes {
    fn clear(&mut self) {
        self.pool.cancel_all();
        self.tickets.clear();
        self.records.clear();
    }

    fn is_empty(&self) -> bool {
        self.records.is_empty() && self.pool.unfinished() == 0
    }

    /// Applies the pool's updates; returns the changed keys and whether any
    /// folder finished.
    fn poll(&mut self) -> (Vec<EntryKey>, bool) {
        let mut changed = Vec::new();
        let mut finished = false;
        for (ticket, update) in self.pool.drain() {
            let Some(key) = self.tickets.get(&ticket).cloned() else {
                continue;
            };
            let Some(record) = self.records.get_mut(&key) else {
                continue;
            };
            match update {
                SizeUpdate::Progress(size) => record.known = Known::Computing(size),
                SizeUpdate::Done(result) => {
                    finished = true;
                    self.tickets.remove(&ticket);
                    record.known = match result {
                        Ok(size) => Known::Done(size),
                        Err(error) => Known::Failed(error),
                    };
                }
            }
            changed.push(key);
        }
        (changed, finished)
    }
}

impl PanelView {
    /// Starts measuring `entry` (a folder of the listing) unless a size is
    /// already known or being computed. `on_done` runs on the main thread
    /// whenever a measurement finishes. Returns whether a job was started.
    pub fn start_folder_size(
        &self,
        entry: &Arc<Entry>,
        registry: &VfsRegistry,
        on_done: Rc<dyn Fn()>,
    ) -> bool {
        let content = self.active_content();
        let imp = content.imp();
        if !entry.is_dir() {
            return false;
        }
        let key = entry.key();
        {
            let mut sizes = imp.folder_sizes.borrow_mut();
            if sizes.records.contains_key(&key) {
                return false;
            }
            let ticket = sizes
                .pool
                .submit(registry.resolve(&entry.location), entry.location.clone());
            sizes.tickets.insert(ticket, key.clone());
            sizes.records.insert(
                key.clone(),
                Record {
                    known: Known::Computing(FolderSize::default()),
                    modified: entry.modified,
                    started: SystemTime::now(),
                    local: matches!(entry.location, Location::Local(_)),
                },
            );
        }
        *imp.folder_size_notify.borrow_mut() = Some(on_done);
        content.show_folder_size(&key);
        content.ensure_folder_size_polling();
        true
    }

    fn ensure_folder_size_polling(&self) {
        let imp = self.imp();
        if std::mem::replace(&mut imp.folder_sizes.borrow_mut().polling, true) {
            return;
        }
        let weak = self.downgrade();
        glib::timeout_add_local(POLL, move || {
            let Some(panel) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let (changed, finished) = panel.imp().folder_sizes.borrow_mut().poll();
            for key in &changed {
                panel.show_folder_size(key);
            }
            if finished {
                let notify = panel.imp().folder_size_notify.borrow().clone();
                if let Some(notify) = notify {
                    notify();
                }
            }
            let mut sizes = panel.imp().folder_sizes.borrow_mut();
            // Not only "no job left": the last one may have finished since the
            // drain above, and its size would never be shown.
            if sizes.pool.is_drained() {
                sizes.polling = false;
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }

    /// Pushes the known size of `key` into its row.
    fn show_folder_size(&self, key: &EntryKey) {
        let text = self
            .imp()
            .folder_sizes
            .borrow()
            .records
            .get(key)
            .map(|record| display_text(&record.known));
        let cache = self.imp().cache.borrow();
        if let (Some(text), Some(object)) = (text, cache.get(key))
            && object.size() != text
        {
            object.set_size(text);
        }
    }

    /// Called while rendering a row: shows a folder's known size.
    pub(super) fn apply_folder_size(&self, entry: &Entry, object: &EntryObject) {
        if !entry.is_dir() || self.imp().folder_sizes.borrow().records.is_empty() {
            return;
        }
        if let Some(record) = self.imp().folder_sizes.borrow().records.get(&entry.key()) {
            let text = display_text(&record.known);
            if object.size() != text {
                object.set_size(text);
            }
        }
    }

    /// Called while rendering: a new location or listing generation drops every
    /// size and cancels the running work; otherwise sizes of entries that are
    /// gone, or whose own modification time changed, are dropped.
    pub(super) fn sync_folder_sizes(&self, tab: &TabState, reset: bool) {
        let imp = self.imp();
        let mut sizes = imp.folder_sizes.borrow_mut();
        if sizes.is_empty() {
            return;
        }
        if reset {
            sizes.clear();
            return;
        }
        let current: HashMap<_, _> = tab
            .listing
            .entries
            .iter()
            .map(|entry| (entry.key(), entry.modified))
            .collect();
        let stale: Vec<_> = sizes
            .records
            .iter()
            .filter(|(key, record)| {
                current.get(*key).is_none_or(|modified| {
                    !size_survives_listing(record.modified, *modified, record.started, record.local)
                })
            })
            .map(|(key, _)| key.clone())
            .collect();
        for key in stale {
            sizes.records.remove(&key);
            sizes.tickets.retain(|_, ticket_key| *ticket_key != key);
        }
    }

    /// The size the status bar should count for the marked entries: `total`
    /// (of the marked files) with the computed total of each marked folder.
    pub(super) fn marked_total_with_folder_sizes(&self, tab: &TabState, total: u64) -> u64 {
        let sizes = self.imp().folder_sizes.borrow();
        if sizes.records.is_empty() || tab.marks.is_empty() {
            return total;
        }
        tab.listing
            .entries
            .iter()
            .filter(|entry| tab.marks.contains(&entry.key()))
            .fold(total, |total, entry| {
                match sizes.records.get(&entry.key()).map(|record| &record.known) {
                    // A link to a folder has a size of its own in `total`.
                    Some(Known::Done(size)) if entry.is_dir() => total.saturating_add(size.bytes),
                    Some(Known::Done(size)) => total
                        .saturating_sub(entry.size.unwrap_or(0))
                        .saturating_add(size.bytes),
                    _ => total,
                }
            })
    }

    /// Known state of a folder, for tests and tooltips.
    pub fn folder_size_of(&self, key: &EntryKey) -> Option<Known> {
        self.active_content()
            .imp()
            .folder_sizes
            .borrow()
            .records
            .get(key)
            .map(|record| record.known.clone())
    }

    /// The totals of the folders measured completely (a folder with an
    /// unreadable subfolder has only a lower bound and is left out).
    pub fn known_folder_sizes(&self) -> HashMap<EntryKey, u64> {
        self.active_content()
            .imp()
            .folder_sizes
            .borrow()
            .records
            .iter()
            .filter_map(|(key, record)| match &record.known {
                Known::Done(size) if !size.incomplete => Some((key.clone(), size.bytes)),
                _ => None,
            })
            .collect()
    }

    /// `(unfinished jobs, live worker threads)` of this tab's pool.
    pub fn folder_size_activity(&self) -> (usize, usize) {
        let sizes = self.active_content();
        let sizes = sizes.imp().folder_sizes.borrow();
        (sizes.pool.unfinished(), sizes.pool.workers())
    }

    /// Number of folders with a size (computed or in progress).
    pub fn folder_size_count(&self) -> usize {
        self.active_content()
            .imp()
            .folder_sizes
            .borrow()
            .records
            .len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_text_marks_progress_and_partial_totals() {
        let size = |bytes, incomplete| FolderSize {
            bytes,
            incomplete,
            ..FolderSize::default()
        };
        assert_eq!(display_text(&Known::Done(size(2048, false))), "2.00 KiB");
        assert_eq!(display_text(&Known::Done(size(2048, true))), "≥2.00 KiB");
        assert_eq!(display_text(&Known::Computing(size(0, false))), "0 B…");
        assert_eq!(display_text(&Known::Failed("x".into())), "?");
    }
}

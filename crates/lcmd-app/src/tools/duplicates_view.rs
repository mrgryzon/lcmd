//! The result of "Find duplicates" in a panel.
//!
//! The search itself is a job (`lcmd_core::duplicates`); its result is shown like
//! the result of a file search fed to a panel: a virtual folder
//! (`duplicates-<n>`) listing the real files, so every command works on the
//! rows, and Esc (or the chip's close button) returns to the folder the search
//! was started from. This module keeps what the panel needs to know about such a
//! folder (where it came from, what it found), the mark helpers and the view
//! mode that adds the Group column.

use glib::prelude::ObjectExt;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use lcmd_app::filter_indicator::Indicator;
use lcmd_core::duplicates::{self, Criteria, Keep, Summary};
use lcmd_core::vfs::CancelToken;
use lcmd_core::{ColumnConfig, Location, Msg, Side, ViewModeConfig};

use crate::appearance::size_format;
use crate::i18n::{Fill, gettext, ngettext};
use crate::window::LcmdWindow;

static NEXT_RESULTS: AtomicU64 = AtomicU64::new(1);

/// What a result folder stands for.
#[derive(Clone, Debug)]
pub(crate) struct ResultsInfo {
    /// Where the search was started; leaving the results goes there.
    pub origin: Location,
    pub summary: Summary,
    /// Folders and files that could not be read and were skipped.
    pub unreadable: Vec<String>,
    /// How many files were compared.
    pub files_seen: u64,
    /// What the search compared by; a refresh checks changed files the same way.
    pub criteria: Criteria,
}

thread_local! {
    static RESULTS: RefCell<HashMap<String, ResultsInfo>> = RefCell::new(HashMap::new());
    /// Result folders being refreshed (one check at a time each).
    static REFRESHING: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    /// Result folders asked to refresh while a check was running: one more
    /// check follows the running one, so a change made meanwhile is not lost.
    static PENDING: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    /// Counts the times rows were put back into a result folder: a check that
    /// was running meanwhile did not see them.
    static PUT_BACK: RefCell<HashMap<String, u64>> = RefCell::new(HashMap::new());
}

/// Undo put rows back into the result folder `location`.
pub(crate) fn rows_put_back(location: &Location) {
    if let Location::Virtual { id } = location
        && is_results(location)
    {
        PUT_BACK.with_borrow_mut(|counts| *counts.entry(id.clone()).or_default() += 1);
    }
}

fn put_back(id: &str) -> u64 {
    PUT_BACK.with_borrow(|counts| counts.get(id).copied().unwrap_or_default())
}

/// Registers `entries` as a new result folder in `registry` and returns its location.
pub(crate) fn register(
    registry: &lcmd_core::VfsRegistry,
    entries: Vec<lcmd_core::Entry>,
    info: ResultsInfo,
) -> Location {
    let id = format!(
        "{}{}",
        duplicates::NAMESPACE,
        NEXT_RESULTS.fetch_add(1, Ordering::Relaxed)
    );
    RESULTS.with(|results| results.borrow_mut().insert(id.clone(), info));
    let location = Location::Virtual { id };
    registry.register(
        location.clone(),
        Arc::new(lcmd_core::MemoryVfs::new(entries)),
    );
    location
}

/// Forgets the results `used` says no to and returns their locations.
pub(crate) fn forget(used: &dyn Fn(&Location) -> bool) -> Vec<Location> {
    let mut unused = Vec::new();
    RESULTS.with_borrow_mut(|results| {
        results.retain(|id, _| {
            let location = Location::Virtual { id: id.clone() };
            let keep = used(&location);
            if !keep {
                unused.push(location);
            }
            keep
        });
    });
    unused
}

/// Checks the files of the result in the panel on `side` again, without a new
/// search (the core does the work, off the main thread): files that are gone
/// leave, changed files are compared again, groups with fewer than two files
/// disappear. Does nothing when the panel shows no result or a check is already
/// running.
pub(crate) fn refresh(window: &LcmdWindow, side: Side) {
    let location = window.location(side);
    let (Location::Virtual { id }, Some(info)) = (&location, info(&location)) else {
        return;
    };
    if !REFRESHING.with(|running| running.borrow_mut().insert(id.clone())) {
        PENDING.with(|pending| pending.borrow_mut().insert(id.clone()));
        return;
    }
    let registry = window.registry();
    let mut rows = Vec::new();
    let read =
        registry
            .resolve(&location)
            .read_dir(&location, &CancelToken::default(), &mut |batch| {
                rows.extend(batch.into_iter().map(Arc::new));
            });
    if read.is_err() {
        REFRESHING.with(|running| running.borrow_mut().remove(id));
        PENDING.with(|pending| pending.borrow_mut().remove(id));
        return;
    }
    let groups = duplicates::groups_of(&rows);
    let before = put_back(id);
    let criteria = info.criteria;
    let weak = window.downgrade();
    let id = id.clone();
    glib::spawn_future_local(async move {
        let checked = {
            let registry = registry.clone();
            gio::spawn_blocking(move || {
                duplicates::refresh(groups, criteria, &registry, &CancelToken::default())
            })
            .await
        };
        REFRESHING.with(|running| running.borrow_mut().remove(&id));
        let again = PENDING.with(|pending| pending.borrow_mut().remove(&id));
        let (Some(window), Ok(Ok(report))) = (weak.upgrade(), checked) else {
            return;
        };
        let location = Location::Virtual { id: id.clone() };
        if put_back(&id) != before {
            if window.location(side) == location {
                refresh(&window, side);
            }
            return;
        }
        let entries = report.entries();
        let kept: HashSet<&Location> = entries.iter().map(|entry| &entry.location).collect();
        crate::panel::results_view::keep_dropped(
            &location,
            rows.iter()
                .filter(|row| !kept.contains(&row.location))
                .map(|row| (**row).clone())
                .collect(),
        );
        drop(kept);
        let summary = report.summary();
        RESULTS.with(|results| {
            if let Some(info) = results.borrow_mut().get_mut(&id) {
                info.summary = summary;
                for error in &report.unreadable {
                    let note = format!("{}: {}", error.location, error.message.plain());
                    if !info.unreadable.contains(&note) {
                        info.unreadable.push(note);
                    }
                }
            }
        });
        registry.register(
            location.clone(),
            Arc::new(lcmd_core::MemoryVfs::new(entries)),
        );
        crate::panel::results_check::refresh_tabs(&location);
        if again && window.location(side) == location {
            refresh(&window, side);
        }
    });
}

/// The list `location` lost rows: what it says it holds.
pub(crate) fn set_summary(location: &Location, summary: Summary) {
    if let Location::Virtual { id } = location {
        RESULTS.with(|results| {
            if let Some(info) = results.borrow_mut().get_mut(id) {
                info.summary = summary;
            }
        });
    }
}

pub(crate) fn info(location: &Location) -> Option<ResultsInfo> {
    match location {
        Location::Virtual { id } => RESULTS.with(|results| results.borrow().get(id).cloned()),
        _ => None,
    }
}

/// Whether `location` is a result folder of a duplicate search.
pub(crate) fn is_results(location: &Location) -> bool {
    duplicates::is_results_location(location)
}

/// Where leaving the results goes.
pub(crate) fn origin(location: &Location) -> Option<Location> {
    info(location).map(|info| info.origin)
}

/// "3 groups, 7 files, 1.2 MiB can be freed".
pub(crate) fn summary_text(summary: Summary) -> String {
    // Translators: summary of a duplicate search. {n} is the number of groups of
    // identical files, {files} how many files they have in all and {size} the
    // space that deleting all but one file of each group frees, e.g.
    // "3 groups, 7 files, 1.2 MiB can be freed".
    ngettext(
        "{n} group, {files} files, {size} can be freed",
        "{n} groups, {files} files, {size} can be freed",
        summary.groups as u64,
    )
    .fill(&[
        ("files", &summary.files),
        ("size", &size_format::format(summary.wasted)),
    ])
}

/// The note the panel's status line adds for a result folder.
pub(crate) fn status_note(location: &Location) -> Option<String> {
    let info = info(location)?;
    let mut parts = vec![summary_text(info.summary)];
    if !info.unreadable.is_empty() {
        parts.push(skipped_text(info.unreadable.len()));
    }
    Some(parts.join(" · "))
}

/// "2 unreadable items skipped".
pub(crate) fn skipped_text(count: usize) -> String {
    ngettext(
        "1 unreadable item skipped",
        "{n} unreadable items skipped",
        count as u64,
    )
}

/// The chip above a result listing: what it is, how to leave it.
pub(crate) fn chip(location: &Location) -> Option<Indicator> {
    let info = info(location)?;
    let mut tips = vec![
        summary_text(info.summary),
        // Translators: tooltip line of the duplicate results; {folder} is where the search started.
        gettext("Searched in {folder}").fill(&[("folder", &info.origin)]),
    ];
    tips.push(ngettext(
        "{n} file compared",
        "{n} files compared",
        info.files_seen,
    ));
    if !info.unreadable.is_empty() {
        tips.push(skipped_text(info.unreadable.len()));
        tips.extend(info.unreadable.iter().take(5).cloned());
    }
    tips.push(gettext("Click to search again, × to leave the results"));
    Some(Indicator {
        label: gettext("Duplicate files"),
        tooltip: tips.join("\n"),
    })
}

/// The view mode a panel shows while it lists results: the tab's own columns
/// mode with the Group column after Name. `None` for any other location and for
/// views without columns (brief, thumbnails, Miller columns).
pub(crate) fn results_mode(
    location: &Location,
    view_mode: &str,
    modes: &[ViewModeConfig],
) -> Option<ViewModeConfig> {
    if !is_results(location) {
        return None;
    }
    let base = match modes.iter().find(|mode| mode.id == view_mode) {
        Some(mode) => mode.clone(),
        None if view_mode == "full" => ViewModeConfig::default(),
        None => return None,
    };
    if base.kind != "columns" {
        return None;
    }
    let mut derived = base.clone();
    derived.id = format!("{}+duplicates", base.id);
    derived
        .columns
        .retain(|column| column.id != duplicates::GROUP_COLUMN);
    let after_name = derived
        .columns
        .iter()
        .position(|column| column.id == "name")
        .map_or(0, |index| index + 1);
    derived.columns.insert(
        after_name,
        ColumnConfig {
            id: duplicates::GROUP_COLUMN.to_owned(),
            ..ColumnConfig::default()
        },
    );
    Some(derived)
}

/// Marks all rows but one of each group (see [`Keep`]); the marked rows are the
/// ones to delete or move.
pub(crate) fn mark(window: &LcmdWindow, keep: Keep) {
    let side = window.active();
    let entries: Vec<Arc<lcmd_core::Entry>> =
        window.with_active_tab(side, |tab| tab.visible_entries().cloned().collect());
    let keys = duplicates::marks(&entries, keep);
    window.dispatch(Msg::SetMarks { side, keys });
}

/// The groups of the result in the panel on `side` that deleting `entries`
/// takes a file of while every copy is marked. Rows a filter hides count.
pub(crate) fn fully_marked(
    window: &LcmdWindow,
    side: Side,
    entries: &[Arc<lcmd_core::Entry>],
) -> duplicates::FullyMarked {
    let deleted: HashSet<_> = entries.iter().map(|entry| entry.key()).collect();
    window.with_active_tab(side, |tab| {
        let shown: HashSet<_> = tab.visible_entries().map(|entry| entry.key()).collect();
        duplicates::fully_marked(
            &tab.listing.entries,
            |key| deleted.contains(key),
            |key| !shown.contains(key) && tab.marks.contains(key),
        )
    })
}

/// "Keep one of each": unmarks `keepers` in the panel on `side`.
pub(crate) fn keep(window: &LcmdWindow, side: Side, keepers: &[lcmd_core::EntryKey]) {
    let unmark: HashSet<_> = keepers.iter().collect();
    let keys = window.with_active_tab(side, |tab| {
        tab.listing
            .entries
            .iter()
            .map(|entry| entry.key())
            .filter(|key| tab.marks.contains(key) && !unmark.contains(key))
            .collect()
    });
    window.dispatch(Msg::SetMarks { side, keys });
    let message = ngettext(
        "1 copy unmarked. Nothing was deleted",
        "{n} copies unmarked. Nothing was deleted",
        keepers.len() as u64,
    );
    window.notify(crate::window::notice::Notice::new(message));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_group_column_follows_name_in_a_columns_mode() {
        let location = Location::Virtual {
            id: "duplicates-9".into(),
        };
        let mode = results_mode(&location, "full", &[]).unwrap();
        let ids: Vec<&str> = mode
            .columns
            .iter()
            .map(|column| column.id.as_str())
            .collect();
        assert_eq!(
            ids,
            [
                "name",
                duplicates::GROUP_COLUMN,
                "ext",
                "size",
                "modified",
                "attrs",
                "git",
                "comment",
                "owner",
                "custom:mail:sender",
                "custom:mail:subject",
                "custom:mail:date"
            ]
        );
        assert_ne!(
            mode.id, "full",
            "a mode of its own, so the panel reconfigures"
        );
        assert!(results_mode(&Location::local("/tmp"), "full", &[]).is_none());
        assert!(
            results_mode(&location, "brief", &[]).is_none(),
            "no columns, no Group column"
        );
    }

    #[test]
    fn summary_reads_as_one_sentence() {
        let text = summary_text(Summary {
            groups: 1,
            files: 2,
            wasted: 2048,
        });
        assert!(text.starts_with("1 group, 2 files, "), "{text}");
        assert!(text.ends_with(" can be freed"), "{text}");
    }
}

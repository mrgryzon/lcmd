//! The `delta` and `delete-all` phases of the scroll-perf scenario: what an
//! update by the folder watcher costs a panel that shows a very large folder.
//! See docs/PERFORMANCE.md.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use lcmd_core::{Entry, Location, Msg, Side};

use super::perf_scenario::Action;
use crate::window::LcmdWindow;

const SIDE: Side = Side::Left;

/// Adds, changes and removes 1, 100 and 10,000 files spread over the listing
/// (each as one `ListingDelta`, as the watcher sends them), then removes all.
/// The cursor is in the middle, where it stays.
pub(super) fn actions(window: &LcmdWindow) -> Result<VecDeque<Action>, String> {
    let (tab_id, r#gen, entries) = window.with_state(|state| {
        let tab = state.panel(SIDE).active_tab();
        (tab.id, tab.listing.generation, tab.listing.entries.clone())
    });
    let files: Vec<Arc<Entry>> = entries
        .iter()
        .filter(|entry| !entry.is_dir())
        .cloned()
        .collect();
    let middle = files
        .get(files.len() / 2)
        .ok_or("the folder has no files")?
        .key();
    let delta = move |removed, upserted| Msg::ListingDelta {
        side: SIDE,
        tab_id,
        r#gen,
        removed,
        upserted,
    };
    let mut queue: VecDeque<Action> = VecDeque::new();
    let mut push = |label: String, message: Msg| {
        let message = RefCell::new(Some(message));
        queue.push_back((
            label,
            Box::new(move |window: &LcmdWindow| {
                if let Some(message) = message.borrow_mut().take() {
                    window.dispatch(message);
                }
            }),
        ));
    };
    push(
        "cursor to the middle".into(),
        Msg::SetCursor(Some(middle.clone())),
    );
    for count in [1, 100, 10_000] {
        if count * 2 > files.len() {
            break;
        }
        // Spread over the listing, and never the cursor's own file.
        let step = files.len() / count;
        let chosen: Vec<&Arc<Entry>> = (0..count)
            .map(|index| &files[index * step + step / 3])
            .filter(|entry| !entry.has_key(&middle))
            .collect();
        let added: Vec<Entry> = chosen
            .iter()
            .map(|entry| {
                let mut new = Entry::clone(entry);
                new.name.push(".new");
                if let Location::Local(path) = &new.location {
                    let mut path = path.clone().into_os_string();
                    path.push(".new");
                    new.location = Location::local(PathBuf::from(path));
                }
                new
            })
            .collect();
        let keys: Vec<_> = added.iter().map(Entry::key).collect();
        let changed: Vec<Entry> = chosen
            .iter()
            .map(|entry| {
                let mut new = Entry::clone(entry);
                new.size = Some(new.size.unwrap_or(0) + 1);
                new
            })
            .collect();
        push(format!("add {count}"), delta(Vec::new(), added));
        push(format!("change {count}"), delta(Vec::new(), changed));
        push(format!("remove {count}"), delta(keys, Vec::new()));
    }
    let all = entries.iter().map(|entry| entry.key()).collect();
    push("remove all".into(), delta(all, Vec::new()));
    Ok(queue)
}

/// The `delete-all` phase: another thread deletes every file of the folder
/// (which must be a throwaway copy) while the panel watches it, and the
/// longest and the summed stalls of the main loop are reported.
pub(super) struct DeleteRun {
    started: Instant,
    /// The longest gap between two runs of a 5 ms timer, and how many were
    /// longer than 50 ms and 100 ms.
    gaps: Rc<Cell<(Duration, u32, u32)>>,
    finished: Rc<Cell<bool>>,
    deleted: std::thread::JoinHandle<()>,
    shown_empty: Option<Instant>,
}

impl DeleteRun {
    pub(super) fn start(window: &LcmdWindow) -> Result<Self, String> {
        let Location::Local(folder) = window.location(SIDE) else {
            return Err("the left panel does not show a local folder".into());
        };
        let names: Vec<PathBuf> = std::fs::read_dir(&folder)
            .map_err(|error| error.to_string())?
            .filter_map(|entry| Some(entry.ok()?.path()))
            .collect();
        let gaps = Rc::new(Cell::new((Duration::ZERO, 0, 0)));
        let finished = Rc::new(Cell::new(false));
        {
            let gaps = gaps.clone();
            let finished = finished.clone();
            let last = Cell::new(Instant::now());
            glib::timeout_add_local(Duration::from_millis(5), move || {
                if finished.get() {
                    return glib::ControlFlow::Break;
                }
                let now = Instant::now();
                let gap = now - last.replace(now);
                let (longest, over_50, over_100) = gaps.get();
                gaps.set((
                    longest.max(gap),
                    over_50 + u32::from(gap > Duration::from_millis(50)),
                    over_100 + u32::from(gap > Duration::from_millis(100)),
                ));
                glib::ControlFlow::Continue
            });
        }
        let deleted = std::thread::spawn(move || {
            for path in names {
                if std::fs::remove_file(&path).is_err() {
                    let _ = std::fs::remove_dir(&path);
                }
            }
        });
        Ok(Self {
            started: Instant::now(),
            gaps,
            finished,
            deleted,
            shown_empty: None,
        })
    }

    pub(super) fn step(&mut self, window: &LcmdWindow) -> Result<bool, String> {
        if self.shown_empty.is_none() {
            // Nothing but the parent row is left.
            if self.deleted.is_finished() && window.panel(SIDE).selection().n_items() <= 1 {
                self.shown_empty = Some(Instant::now());
            } else if self.started.elapsed() > Duration::from_secs(300) {
                return Err("the panel did not become empty".into());
            }
            return Ok(false);
        }
        if self
            .shown_empty
            .is_some_and(|at| at.elapsed() < Duration::from_millis(500))
        {
            return Ok(false);
        }
        self.finished.set(true);
        let (longest, over_50, over_100) = self.gaps.get();
        println!(
            "perf: delete-all: shown-empty={:.0}ms max-main-loop-gap={:.0}ms gaps-over-50ms={over_50} gaps-over-100ms={over_100}",
            (self
                .shown_empty
                .map_or(Duration::ZERO, |at| at - self.started))
            .as_secs_f64()
                * 1000.0,
            longest.as_secs_f64() * 1000.0
        );
        Ok(true)
    }
}

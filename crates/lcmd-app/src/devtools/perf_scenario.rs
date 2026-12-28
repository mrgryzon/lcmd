//! Developer measurement of big folders: `--self-test --scenario scroll-perf
//! --left DIR` (DIR from `cargo xtask fixtures-flat`). It times the listing
//! load, sort changes, quick-filter typing and mark-all (each until the next
//! frame is painted), then scrolls the left panel continuously (wheel-like
//! adjustment changes, arrow-key and `PageDown` repeat) and prints GDK frame
//! clock statistics and, with the `alloc-profile` feature, Rust heap
//! allocations per frame. See docs/PERFORMANCE.md.
//!
//! The frame clock only runs while a measurement phase has a tick callback, so
//! the scenario adds no permanent tick callbacks to the application.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use lcmd_core::{Mask, Msg, Side, SortKey, SortSpec};

use crate::window::LcmdWindow;

const SIDE: Side = Side::Left;
const DEFAULT_PHASES: &str = "sort,filter,mark,scroll-wheel,scroll-keys,scroll-page";

pub(super) type Action = (String, Box<dyn Fn(&LcmdWindow)>);
/// The action being timed: its label, when it started, the flag set once a
/// frame was painted after it (with the time since the start) and how long its
/// handler ran.
type Timing = (String, Instant, Rc<Cell<Option<Duration>>>, Duration);

/// Heap allocations (blocks, bytes) made so far, when counting is built in.
#[cfg(feature = "alloc-profile")]
static COUNTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(feature = "alloc-profile")]
fn heap_totals() -> Option<(u64, u64)> {
    // dhat only answers while its profiler runs (started with the scrolling).
    if !COUNTING.load(std::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    let stats = dhat::HeapStats::get();
    Some((stats.total_blocks, stats.total_bytes))
}

#[cfg(not(feature = "alloc-profile"))]
fn heap_totals() -> Option<(u64, u64)> {
    None
}

/// Frame clock samples of one phase.
#[derive(Default)]
struct Frames {
    last_time: Option<i64>,
    last_heap: Option<(u64, u64)>,
    tick_started: Option<Instant>,
    /// Milliseconds between two frame clock ticks.
    intervals: Vec<f64>,
    /// Milliseconds from a tick to the end of its paint.
    work: Vec<f64>,
    alloc_blocks: Vec<u64>,
    alloc_bytes: Vec<u64>,
    refresh_ms: f64,
}

impl Frames {
    fn tick(&mut self, clock: &gtk::gdk::FrameClock) {
        let time = clock.frame_time();
        if let Some(last) = self.last_time.replace(time) {
            #[allow(clippy::cast_precision_loss)]
            self.intervals.push((time - last) as f64 / 1000.0);
        }
        if let Some((blocks, bytes)) = heap_totals()
            && let Some((last_blocks, last_bytes)) = self.last_heap.replace((blocks, bytes))
        {
            self.alloc_blocks.push(blocks - last_blocks);
            self.alloc_bytes.push(bytes - last_bytes);
        }
        self.tick_started = Some(Instant::now());
        if self.refresh_ms == 0.0 {
            self.refresh_ms = clock
                .current_timings()
                .map(|timings| timings.refresh_interval())
                .filter(|interval| *interval > 0)
                .map_or(1000.0 / 60.0, |interval| {
                    #[allow(clippy::cast_precision_loss)]
                    let ms = interval as f64 / 1000.0;
                    ms
                });
        }
    }

    fn painted(&mut self) {
        if let Some(started) = self.tick_started.take() {
            self.work.push(started.elapsed().as_secs_f64() * 1000.0);
        }
    }

    fn report(&self, name: &str) {
        let refresh = if self.refresh_ms > 0.0 {
            self.refresh_ms
        } else {
            1000.0 / 60.0
        };
        let total: f64 = self.intervals.iter().sum();
        let frames = self.intervals.len();
        // A frame later than 1.5 refresh intervals missed at least one slot.
        let late = self
            .intervals
            .iter()
            .filter(|i| **i > 1.5 * refresh)
            .count();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let dropped: u64 = self
            .intervals
            .iter()
            .map(|i| ((i / refresh).round() as u64).saturating_sub(1))
            .sum();
        #[allow(clippy::cast_precision_loss)]
        let fps = if total > 0.0 {
            frames as f64 * 1000.0 / total
        } else {
            0.0
        };
        let (i50, i95, i99, imax) = percentiles(&self.intervals);
        let (w50, w95, w99, wmax) = percentiles(&self.work);
        println!(
            "perf: {name}: frames={frames} refresh={refresh:.1}ms fps={fps:.1} \
             interval[ms] p50={i50:.1} p95={i95:.1} p99={i99:.1} max={imax:.1} \
             work[ms] p50={w50:.1} p95={w95:.1} p99={w99:.1} max={wmax:.1} \
             late={late} dropped={dropped}"
        );
        if !self.alloc_blocks.is_empty() {
            #[allow(clippy::cast_precision_loss)]
            let mean = |values: &[u64]| values.iter().sum::<u64>() as f64 / values.len() as f64;
            let mut blocks = self.alloc_blocks.clone();
            blocks.sort_unstable();
            println!(
                "perf: {name}: allocations/frame mean={:.1} p50={} p95={} max={} bytes/frame mean={:.0}",
                mean(&blocks),
                blocks[blocks.len() / 2],
                blocks[blocks.len() * 95 / 100],
                blocks[blocks.len() - 1],
                mean(&self.alloc_bytes),
            );
        }
    }
}

/// p50, p95, p99 and the maximum of `values` (zeros when empty).
fn percentiles(values: &[f64]) -> (f64, f64, f64, f64) {
    if values.is_empty() {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let at = |percent: usize| sorted[(sorted.len() * percent / 100).min(sorted.len() - 1)];
    (at(50), at(95), at(99), sorted[sorted.len() - 1])
}

/// Installs a tick callback that records frames until `finished` is set.
fn record_frames(
    widget: &impl IsA<gtk::Widget>,
    frames: &Rc<RefCell<Frames>>,
    finished: &Rc<Cell<bool>>,
    per_frame: impl Fn(usize) + 'static,
) {
    let counter = Cell::new(0_usize);
    let frames = frames.clone();
    let finished = finished.clone();
    let paint_hooked = Cell::new(false);
    widget.add_tick_callback(move |_, clock| {
        if finished.get() {
            return glib::ControlFlow::Break;
        }
        if !paint_hooked.replace(true) {
            let frames = frames.clone();
            clock.connect_after_paint(move |_| frames.borrow_mut().painted());
        }
        frames.borrow_mut().tick(clock);
        let index = counter.get();
        counter.set(index + 1);
        per_frame(index);
        glib::ControlFlow::Continue
    });
}

#[derive(Default)]
struct Load {
    first_items: Cell<Option<Duration>>,
    done: Cell<Option<Duration>>,
    items: Cell<u32>,
}

enum Running {
    Idle,
    /// Discrete actions, each timed until the frame after it is painted.
    Actions {
        name: String,
        queue: VecDeque<Action>,
        current: Option<Timing>,
    },
    /// A search of the left folder for every name (`search` phase).
    Search(SearchRun),
    /// A comparison of the two panels' folders (`sync` phase).
    Sync(SyncRun),
    /// Entering the folders of `LCMD_PERF_ENTER` (`enter` phase) or one
    /// folder many times (`visits`), or the big jobs of `copy-undo-delete`; set when done.
    Enter(Rc<Cell<bool>>),
    /// Files deleted under the panel (`delete-all` phase).
    Delete(super::delta_perf::DeleteRun),
    /// Per-frame work for a fixed time.
    Frames {
        name: String,
        frames: Rc<RefCell<Frames>>,
        finished: Rc<Cell<bool>>,
        until: Instant,
    },
}

/// The `enter` phase: opens each folder of `LCMD_PERF_ENTER` (separated by
/// `|`; each one only once, so the listing cache never answers; `archive.zip!`
/// is the root of an archive) in the left panel and prints the time until its first items and until the listing is
/// complete, polled every millisecond. Folders are entered from the folder
/// the panel shows, so the first one should differ from it.
fn start_enter(window: &LcmdWindow) -> Result<Rc<Cell<bool>>, String> {
    let list = std::env::var("LCMD_PERF_ENTER")
        .map_err(|_| "the enter phase needs LCMD_PERF_ENTER=dir|dir".to_owned())?;
    let folders: Vec<String> = list
        .split('|')
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect();
    let finished = Rc::new(Cell::new(false));
    let done = finished.clone();
    let weak = window.downgrade();
    glib::spawn_future_local(async move {
        for folder in folders {
            let Some(window) = weak.upgrade() else { break };
            let target = match folder.strip_suffix('!') {
                // `archive.zip!` is the root of an archive.
                Some(archive) => lcmd_core::Location::Archive {
                    container: Box::new(lcmd_core::Location::local(archive)),
                    inner: lcmd_core::location::ArchivePath(std::path::PathBuf::new()),
                },
                None => lcmd_core::Location::local(&folder),
            };
            let started = Instant::now();
            window.dispatch(Msg::Navigate(target.clone()));
            let mut first = None;
            loop {
                glib::timeout_future(Duration::from_millis(1)).await;
                if window.location(SIDE) != target {
                    continue;
                }
                let items = window.panel(SIDE).selection().n_items();
                if items > 0 && first.is_none() {
                    first = Some(started.elapsed());
                }
                if !window.is_loading() {
                    println!(
                        "perf: enter: {folder}: items={} first-items={:.0}ms listing-done={:.0}ms",
                        items,
                        first.unwrap_or_default().as_secs_f64() * 1000.0,
                        started.elapsed().as_secs_f64() * 1000.0
                    );
                    break;
                }
                if started.elapsed() > Duration::from_secs(120) {
                    println!("perf: enter: {folder}: timeout");
                    break;
                }
            }
            // Let the shell icons and the rest of the work after a listing run.
            glib::timeout_future(Duration::from_millis(1500)).await;
        }
        done.set(true);
    });
    Ok(finished)
}

pub struct PerfScenario {
    phases: VecDeque<String>,
    load: Rc<Load>,
    load_frames: Rc<RefCell<Frames>>,
    load_finished: Rc<Cell<bool>>,
    loaded: bool,
    running: Running,
    seconds: u64,
    #[cfg(feature = "alloc-profile")]
    profiler: Option<dhat::Profiler>,
}

impl PerfScenario {
    /// Starts timing the listing load; call right after the window is shown.
    /// `LCMD_PERF_PHASES`, `LCMD_PERF_SECONDS` and `LCMD_PERF_VIEW` choose what
    /// is measured (see docs/PERFORMANCE.md).
    pub fn new(window: &LcmdWindow) -> Self {
        let phases = std::env::var("LCMD_PERF_PHASES").unwrap_or_else(|_| DEFAULT_PHASES.into());
        let seconds = std::env::var("LCMD_PERF_SECONDS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(5);
        let brief = std::env::var("LCMD_PERF_VIEW").as_deref() == Ok("brief");
        Self::with_options(window, &phases, seconds, brief)
    }

    /// Like [`PerfScenario::new`] with the choices given: the comma-separated
    /// phases, the length of each scrolling phase and the Brief view.
    pub fn with_options(window: &LcmdWindow, phases: &str, seconds: u64, brief: bool) -> Self {
        if brief {
            window.dispatch(Msg::SwitchActiveTo(SIDE));
            window.dispatch(Msg::SetPanelViewMode {
                side: SIDE,
                mode: "brief".into(),
            });
        }
        let load = Rc::new(Load::default());
        let load_frames = Rc::new(RefCell::new(Frames::default()));
        let load_finished = Rc::new(Cell::new(false));
        let started = Instant::now();
        let weak = window.downgrade();
        let state = load.clone();
        let finished = load_finished.clone();
        record_frames(window, &load_frames, &load_finished, move |_| {
            let Some(window) = weak.upgrade() else { return };
            let items = window.panel(SIDE).selection().n_items();
            state.items.set(items);
            if items > 0 && state.first_items.get().is_none() {
                state.first_items.set(Some(started.elapsed()));
            }
            if items > 0 && state.done.get().is_none() && !window.is_loading() {
                state.done.set(Some(started.elapsed()));
                finished.set(true);
            }
        });
        Self {
            phases: phases
                .split(',')
                .map(str::trim)
                .filter(|name| !name.is_empty() && *name != "none")
                .map(str::to_owned)
                .collect(),
            load,
            load_frames,
            load_finished,
            loaded: false,
            running: Running::Idle,
            seconds,
            #[cfg(feature = "alloc-profile")]
            profiler: None,
        }
    }

    /// Advances the scenario; `Ok(true)` when it is finished.
    #[allow(clippy::too_many_lines)]
    pub fn step(&mut self, window: &LcmdWindow) -> Result<bool, String> {
        if !self.loaded {
            if !self.load_finished.get() {
                return Ok(false);
            }
            self.loaded = true;
            let first = self.load.first_items.get().unwrap_or_default();
            let done = self.load.done.get().unwrap_or_default();
            println!(
                "perf: load: items={} first-items={:.0}ms listing-done={:.0}ms (since the window was shown)",
                self.load.items.get(),
                first.as_secs_f64() * 1000.0,
                done.as_secs_f64() * 1000.0
            );
            self.load_frames.borrow().report("load");
            window.dispatch(Msg::SwitchActiveTo(SIDE));
        }
        match &mut self.running {
            Running::Idle => {}
            Running::Actions {
                name,
                queue,
                current,
            } => {
                if let Some((label, started, painted, dispatched)) = current {
                    let Some(total) = painted.get() else {
                        return if started.elapsed() > Duration::from_secs(60) {
                            Err(format!("{name}: no frame was painted after {label}"))
                        } else {
                            Ok(false)
                        };
                    };
                    println!(
                        "perf: {name}: {label}: handler={:.1}ms until-painted={:.1}ms",
                        dispatched.as_secs_f64() * 1000.0,
                        total.as_secs_f64() * 1000.0
                    );
                    *current = None;
                }
                if let Some((label, action)) = queue.pop_front() {
                    let painted = Rc::new(Cell::new(None));
                    let started = Instant::now();
                    action(window);
                    let dispatched = started.elapsed();
                    let flag = painted.clone();
                    window.add_tick_callback(move |_, clock| {
                        let flag = flag.clone();
                        let id = Rc::new(RefCell::new(None::<glib::SignalHandlerId>));
                        let slot = id.clone();
                        let handler = clock.connect_after_paint(move |clock| {
                            flag.set(Some(started.elapsed()));
                            if let Some(id) = slot.borrow_mut().take() {
                                clock.disconnect(id);
                            }
                        });
                        *id.borrow_mut() = Some(handler);
                        glib::ControlFlow::Break
                    });
                    *current = Some((label, started, painted, dispatched));
                    return Ok(false);
                }
                self.running = Running::Idle;
            }
            Running::Enter(finished) => {
                if !finished.get() {
                    return Ok(false);
                }
                self.running = Running::Idle;
            }
            Running::Search(run) => {
                if !run.step(self.seconds)? {
                    return Ok(false);
                }
                self.running = Running::Idle;
            }
            Running::Sync(run) => {
                if !run.step(self.seconds)? {
                    return Ok(false);
                }
                self.running = Running::Idle;
            }
            Running::Delete(run) => {
                if !run.step(window)? {
                    return Ok(false);
                }
                self.running = Running::Idle;
            }
            Running::Frames {
                name,
                frames,
                finished,
                until,
            } => {
                if Instant::now() < *until {
                    return Ok(false);
                }
                finished.set(true);
                frames.borrow().report(name);
                self.running = Running::Idle;
            }
        }
        let Some(phase) = self.phases.pop_front() else {
            #[cfg(feature = "alloc-profile")]
            {
                COUNTING.store(false, std::sync::atomic::Ordering::Relaxed);
                drop(self.profiler.take());
            }
            println!("perf: finished");
            return Ok(true);
        };
        self.start(window, &phase)?;
        Ok(false)
    }

    #[cfg(feature = "alloc-profile")]
    fn start_profiler(&mut self) {
        if self.profiler.is_none() {
            let file =
                std::env::var("LCMD_PERF_DHAT_FILE").unwrap_or_else(|_| "dhat-heap.json".into());
            self.profiler = Some(dhat::Profiler::builder().file_name(file).build());
            COUNTING.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    fn start(&mut self, window: &LcmdWindow, phase: &str) -> Result<(), String> {
        match phase {
            "sort" => {
                let sorts = [
                    (SortKey::Size, true),
                    (SortKey::Date, false),
                    (SortKey::Ext, true),
                    (SortKey::Name, false),
                    (SortKey::Name, true),
                ];
                let queue = sorts
                    .into_iter()
                    .map(|(key, ascending)| {
                        let label = format!(
                            "{key:?} {}",
                            if ascending { "ascending" } else { "descending" }
                        );
                        let action: Box<dyn Fn(&LcmdWindow)> = Box::new(move |window| {
                            window.dispatch(Msg::SetSort(SortSpec {
                                key: key.clone(),
                                ascending,
                                ..SortSpec::default()
                            }));
                        });
                        (label, action)
                    })
                    .collect();
                self.running = Running::Actions {
                    name: "sort".into(),
                    queue,
                    current: None,
                };
            }
            "filter" => {
                let mut queue: VecDeque<Action> = VecDeque::new();
                let typed = "entry-0";
                for length in 1..=typed.len() {
                    let query = typed[..length].to_owned();
                    queue.push_back((
                        format!("type {query:?}"),
                        Box::new(move |window| {
                            window.dispatch(Msg::SetQuickFilter {
                                side: SIDE,
                                query: query.clone(),
                                mode: lcmd_core::state::tab::QuickFilterMode::Contains,
                            });
                        }),
                    ));
                }
                queue.push_back((
                    "close filter".into(),
                    Box::new(|window| window.dispatch(Msg::DisableQuickFilter(SIDE))),
                ));
                self.running = Running::Actions {
                    name: "filter".into(),
                    queue,
                    current: None,
                };
            }
            "enter" => {
                self.running = Running::Enter(start_enter(window)?);
            }
            "visits" | "copy-undo-delete" | "rounds" => {
                #[cfg(feature = "alloc-profile")]
                self.start_profiler();
                self.running = Running::Enter(match phase {
                    "visits" => super::memory_perf::visits(window)?,
                    "rounds" => super::memory_perf::rounds(window)?,
                    _ => super::memory_perf::copy_undo_delete(window)?,
                });
            }
            "mark" => {
                self.running = Running::Actions {
                    name: "mark".into(),
                    queue: mark_actions()?,
                    current: None,
                };
            }
            "delta" => {
                self.running = Running::Actions {
                    name: "delta".into(),
                    queue: super::delta_perf::actions(window)?,
                    current: None,
                };
            }
            "delete-all" => {
                self.running = Running::Delete(super::delta_perf::DeleteRun::start(window)?);
            }
            "scroll-wheel" | "scroll-keys" | "scroll-page" => {
                self.start_scroll(window, phase)?;
            }
            "sync" | "sync-cancel" => {
                self.running = Running::Sync(SyncRun::start(window, phase == "sync-cancel"));
                return Ok(());
            }
            "search" | "search-cancel" => {
                self.running = Running::Search(SearchRun::start(window, phase == "search-cancel")?);
            }
            other => return Err(format!("unknown phase {other:?}")),
        }
        Ok(())
    }

    fn start_scroll(&mut self, window: &LcmdWindow, phase: &str) -> Result<(), String> {
        let panel = window.panel(SIDE);
        let list: gtk::Widget = if panel.is_brief() {
            panel.grid().upcast()
        } else {
            panel.view().upcast()
        };
        let adjustment = list
            .ancestor(gtk::ScrolledWindow::static_type())
            .and_downcast::<gtk::ScrolledWindow>()
            .ok_or("the list has no scrolled window")?
            .vadjustment();
        if adjustment.upper() <= adjustment.page_size() {
            return Err("the folder is shorter than one page, nothing to scroll".into());
        }
        adjustment.set_value(0.0);
        panel.selection().set_selected(0);
        // Counting starts here: the listing and the earlier phases are not part
        // of the scrolling numbers (and run at full speed).
        #[cfg(feature = "alloc-profile")]
        self.start_profiler();
        let frames = Rc::new(RefCell::new(Frames::default()));
        let finished = Rc::new(Cell::new(false));
        let until = Instant::now() + Duration::from_secs(self.seconds);
        let selection = panel.selection();
        let brief = panel.is_brief();
        let weak_panel = panel.downgrade();
        let phase_name = phase.to_owned();
        let velocity = Cell::new(0.0_f64);
        let direction = Cell::new(1.0_f64);
        record_frames(&list, &frames, &finished, move |_| {
            let Some(panel) = weak_panel.upgrade() else {
                return;
            };
            let items = selection.n_items();
            let page = adjustment.page_size();
            let max = adjustment.upper() - page;
            if phase_name == "scroll-wheel" {
                // A flick: fast at first, decaying like kinetic scrolling.
                if velocity.get().abs() < 20.0 {
                    let ahead = adjustment.value() + direction.get() * 4000.0;
                    if ahead > max || ahead < 0.0 {
                        direction.set(-direction.get());
                    }
                    velocity.set(direction.get() * 120.0);
                }
                adjustment.set_value((adjustment.value() + velocity.get()).clamp(0.0, max));
                velocity.set(velocity.get() * 0.97);
            } else {
                // The cursor moves one row (arrow repeat) or one page
                // (PageDown repeat) per frame, and the view follows.
                let step = if phase_name == "scroll-page" {
                    // Rows per page, from the row height of the model.
                    let rows = if items > 0 {
                        (adjustment.upper() / f64::from(items)).max(1.0)
                    } else {
                        28.0
                    };
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let per_page = (page / rows).floor().max(1.0) as u32;
                    per_page
                } else {
                    1
                };
                let current = selection.selected();
                let next = if current == gtk::INVALID_LIST_POSITION || current + step >= items {
                    0
                } else {
                    current + step
                };
                selection.set_selected(next);
                if brief {
                    panel
                        .grid()
                        .scroll_to(next, gtk::ListScrollFlags::NONE, None);
                } else {
                    panel
                        .view()
                        .scroll_to(next, None, gtk::ListScrollFlags::NONE, None);
                }
            }
        });
        self.running = Running::Frames {
            name: phase.to_owned(),
            frames,
            finished,
            until,
        };
        Ok(())
    }
}

/// Mark all, invert, mark all again and clear, each timed.
fn mark_actions() -> Result<VecDeque<Action>, String> {
    let mask = Mask::parse("*").map_err(|error| error.to_string())?;
    let mut queue: VecDeque<Action> = VecDeque::new();
    queue.push_back((
        "mark all".into(),
        Box::new(move |window| {
            window.dispatch(Msg::MarkMask {
                mask: mask.clone(),
                marked: true,
            });
        }),
    ));
    queue.push_back((
        "invert marks".into(),
        Box::new(|window| window.dispatch(Msg::InvertMarks)),
    ));
    queue.push_back((
        "mark all again".into(),
        Box::new(|window| {
            if let Ok(mask) = Mask::parse("*") {
                window.dispatch(Msg::MarkMask { mask, marked: true });
            }
        }),
    ));
    queue.push_back((
        "clear marks".into(),
        Box::new(|window| window.dispatch(Msg::ClearMarks)),
    ));
    Ok(queue)
}

/// The frames of a recording and the flag that ends it.
type Recording = (Rc<RefCell<Frames>>, Rc<Cell<bool>>);

/// The `search` phase: searches the left folder for `*` (every entry is a
/// result), scrolls the result list like a kinetic wheel while results arrive
/// and for the phase length after the search finished, and reports the time
/// to the first result and to the end with frame statistics of both parts.
/// `search-cancel` instead stops the search after one second and reports how
/// long the stop took.
pub struct SearchRun {
    builder: gtk::Builder,
    started: Instant,
    cancel: bool,
    first_result: Option<Duration>,
    finished_at: Option<Instant>,
    stop_clicked: Option<Instant>,
    running_frames: Rc<RefCell<Frames>>,
    running_finished: Rc<Cell<bool>>,
    done_frames: Option<Recording>,
    /// Longest gap between two runs of a 10 ms main-loop timer.
    stall: Rc<Cell<Duration>>,
    stall_finished: Rc<Cell<bool>>,
    rss_before: u64,
}

impl SearchRun {
    fn start(window: &LcmdWindow, cancel: bool) -> Result<Self, String> {
        let lcmd_core::Location::Local(root) = window.location(SIDE) else {
            return Err("the left panel does not show a local folder".into());
        };
        let form = crate::search::search_form::Form {
            root: root.to_string_lossy().into_owned(),
            name: "*".into(),
            ..crate::search::search_form::Form::default()
        };
        let builder = crate::search::search_window::create(window, Some(form));
        let results: gtk::ColumnView = crate::search::search_window::widget(&builder, "results");
        let adjustment = results
            .ancestor(gtk::ScrolledWindow::static_type())
            .and_downcast::<gtk::ScrolledWindow>()
            .ok_or("the results have no scrolled window")?
            .vadjustment();
        let stall = Rc::new(Cell::new(Duration::ZERO));
        let stall_finished = Rc::new(Cell::new(false));
        {
            let stall = stall.clone();
            let finished = stall_finished.clone();
            let last = Cell::new(Instant::now());
            glib::timeout_add_local(Duration::from_millis(10), move || {
                if finished.get() {
                    return glib::ControlFlow::Break;
                }
                let now = Instant::now();
                stall.set(stall.get().max(now - last.replace(now)));
                glib::ControlFlow::Continue
            });
        }
        let running_frames = Rc::new(RefCell::new(Frames::default()));
        let running_finished = Rc::new(Cell::new(false));
        record_frames(
            &results,
            &running_frames,
            &running_finished,
            wheel(adjustment),
        );
        crate::search::search_window::widget::<gtk::Button>(&builder, "start").emit_clicked();
        Ok(Self {
            builder,
            started: Instant::now(),
            cancel,
            first_result: None,
            finished_at: None,
            stop_clicked: None,
            running_frames,
            running_finished,
            done_frames: None,
            stall,
            stall_finished,
            rss_before: resident_megabytes(),
        })
    }

    fn results(&self) -> u32 {
        crate::search::search_window::widget::<gtk::ColumnView>(&self.builder, "results")
            .model()
            .map_or(0, |model| model.n_items())
    }

    fn running(&self) -> bool {
        crate::search::search_window::widget::<gtk::Button>(&self.builder, "stop").is_sensitive()
    }

    /// Advances the phase; true when it is finished.
    fn step(&mut self, seconds: u64) -> Result<bool, String> {
        let elapsed = self.started.elapsed();
        if self.first_result.is_none() && self.results() > 0 {
            self.first_result = Some(elapsed);
        }
        if self.cancel && self.stop_clicked.is_none() && elapsed > Duration::from_secs(1) {
            self.stop_clicked = Some(Instant::now());
            crate::search::search_window::widget::<gtk::Button>(&self.builder, "stop")
                .emit_clicked();
        }
        if self.finished_at.is_none() {
            if self.running() {
                return if elapsed > Duration::from_secs(600) {
                    Err("the search did not finish in 10 minutes".into())
                } else {
                    Ok(false)
                };
            }
            self.finished_at = Some(Instant::now());
            self.running_finished.set(true);
            let stall = self.stall.replace(Duration::ZERO);
            let first = self.first_result.unwrap_or_default();
            if let Some(clicked) = self.stop_clicked {
                println!(
                    "perf: search-cancel: results={} stop-took={:.0}ms max-main-loop-gap={:.0}ms",
                    self.results(),
                    clicked.elapsed().as_secs_f64() * 1000.0,
                    stall.as_secs_f64() * 1000.0
                );
            } else {
                println!(
                    "perf: search: results={} first-result={:.0}ms finished={:.0}ms max-main-loop-gap={:.0}ms rss={}MB (+{}MB for the results)",
                    self.results(),
                    first.as_secs_f64() * 1000.0,
                    elapsed.as_secs_f64() * 1000.0,
                    stall.as_secs_f64() * 1000.0,
                    resident_megabytes(),
                    resident_megabytes().saturating_sub(self.rss_before)
                );
            }
            self.running_frames.borrow().report("search-running");
            let results: gtk::ColumnView =
                crate::search::search_window::widget(&self.builder, "results");
            let adjustment = results
                .ancestor(gtk::ScrolledWindow::static_type())
                .and_downcast::<gtk::ScrolledWindow>()
                .ok_or("the results have no scrolled window")?
                .vadjustment();
            let frames = Rc::new(RefCell::new(Frames::default()));
            let finished = Rc::new(Cell::new(false));
            record_frames(&results, &frames, &finished, wheel(adjustment));
            self.done_frames = Some((frames, finished));
            return Ok(false);
        }
        let done = self
            .finished_at
            .is_some_and(|at| at.elapsed() >= Duration::from_secs(seconds));
        if !done {
            return Ok(false);
        }
        if let Some((frames, finished)) = self.done_frames.take() {
            finished.set(true);
            self.stall_finished.set(true);
            println!(
                "perf: search-done: max-main-loop-gap={:.0}ms",
                self.stall.get().as_secs_f64() * 1000.0
            );
            frames.borrow().report("search-done");
        }
        crate::search::search_window::widget::<gtk::Button>(&self.builder, "stop").emit_clicked();
        if let Some(window) =
            crate::search::search_window::widget::<gtk::Widget>(&self.builder, "results")
                .root()
                .and_downcast::<gtk::Window>()
                .filter(|window| !window.is::<LcmdWindow>())
        {
            window.close();
        }
        Ok(true)
    }
}

/// The resident memory of this process in megabytes (0 where unknown).
fn resident_megabytes() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find_map(|line| line.strip_prefix("VmRSS:"))
                .and_then(|rest| rest.split_whitespace().next()?.parse::<u64>().ok())
        })
        .map_or(0, |kilobytes| kilobytes / 1024)
}

/// Counts the widgets of a list view or list box; only used for reporting.
fn rows_of(builder: &gtk::Builder) -> u32 {
    crate::sync_window::result_count(builder)
}

/// The `sync` phase: compares the folders of the two panels (recursively, by
/// date) in the Synchronize window, scrolls the result list like a kinetic
/// wheel while it compares and for the phase length after it finished, and
/// reports the time to the first row and to the end with frame statistics of
/// both parts. `sync-cancel` instead stops the comparison after one second and
/// reports how long the stop took.
pub struct SyncRun {
    builder: gtk::Builder,
    created: Instant,
    started: Option<Instant>,
    cancel: bool,
    first_result: Option<Duration>,
    finished_at: Option<Instant>,
    stop_clicked: Option<Instant>,
    running_frames: Rc<RefCell<Frames>>,
    running_finished: Rc<Cell<bool>>,
    done_frames: Option<Recording>,
    /// Longest gap between two runs of a 10 ms main-loop timer.
    stall: Rc<Cell<Duration>>,
    stall_finished: Rc<Cell<bool>>,
}

impl SyncRun {
    fn adjustment(builder: &gtk::Builder) -> Result<gtk::Adjustment, String> {
        crate::sync_window::results_widget(builder)
            .ancestor(gtk::ScrolledWindow::static_type())
            .and_downcast::<gtk::ScrolledWindow>()
            .map(|scrolled| scrolled.vadjustment())
            .ok_or_else(|| "the results have no scrolled window".to_owned())
    }

    fn start(window: &LcmdWindow, cancel: bool) -> Self {
        let builder = crate::sync_window::create(window, false);
        Self {
            builder,
            created: Instant::now(),
            started: None,
            cancel,
            first_result: None,
            finished_at: None,
            stop_clicked: None,
            running_frames: Rc::default(),
            running_finished: Rc::default(),
            done_frames: None,
            stall: Rc::default(),
            stall_finished: Rc::default(),
        }
    }

    /// Starts the comparison and the measurements; the window has been on
    /// screen for a moment by now, as when a user clicks Compare.
    fn begin(&mut self) -> Result<(), String> {
        let adjustment = Self::adjustment(&self.builder)?;
        {
            let stall = self.stall.clone();
            let finished = self.stall_finished.clone();
            let last = Cell::new(Instant::now());
            glib::timeout_add_local(Duration::from_millis(10), move || {
                if finished.get() {
                    return glib::ControlFlow::Break;
                }
                let now = Instant::now();
                stall.set(stall.get().max(now - last.replace(now)));
                glib::ControlFlow::Continue
            });
        }
        record_frames(
            &crate::sync_window::widget::<gtk::Widget>(&self.builder, "stack"),
            &self.running_frames,
            &self.running_finished,
            wheel(adjustment),
        );
        crate::sync_window::widget::<gtk::Button>(&self.builder, "compare").emit_clicked();
        self.started = Some(Instant::now());
        Ok(())
    }

    fn running(&self) -> bool {
        crate::sync_window::widget::<gtk::Button>(&self.builder, "stop").is_sensitive()
    }

    /// Advances the phase; true when it is finished.
    fn step(&mut self, seconds: u64) -> Result<bool, String> {
        let Some(started) = self.started else {
            // The result list is mapped only once there are results.
            if self.created.elapsed() > Duration::from_millis(800)
                && crate::sync_window::widget::<gtk::Button>(&self.builder, "compare").is_mapped()
            {
                self.begin()?;
            }
            return Ok(false);
        };
        let elapsed = started.elapsed();
        if self.first_result.is_none() && rows_of(&self.builder) > 0 {
            self.first_result = Some(elapsed);
        }
        if self.cancel && self.stop_clicked.is_none() && elapsed > Duration::from_millis(300) {
            self.stop_clicked = Some(Instant::now());
            crate::sync_window::widget::<gtk::Button>(&self.builder, "stop").emit_clicked();
        }
        if self.finished_at.is_none() {
            if self.running() {
                return if elapsed > Duration::from_mins(15) {
                    Err("the comparison did not finish in 15 minutes".into())
                } else {
                    Ok(false)
                };
            }
            self.finished_at = Some(Instant::now());
            self.running_finished.set(true);
            let stall = self.stall.replace(Duration::ZERO);
            let first = self.first_result.unwrap_or_default();
            let status = crate::sync_window::widget::<gtk::Label>(&self.builder, "status");
            if let Some(clicked) = self.stop_clicked {
                println!(
                    "perf: sync-cancel: rows={} stop-took={:.0}ms max-main-loop-gap={:.0}ms",
                    rows_of(&self.builder),
                    clicked.elapsed().as_secs_f64() * 1000.0,
                    stall.as_secs_f64() * 1000.0
                );
            } else {
                println!(
                    "perf: sync: rows={} first-row={:.0}ms finished={:.0}ms max-main-loop-gap={:.0}ms status={:?}",
                    rows_of(&self.builder),
                    first.as_secs_f64() * 1000.0,
                    elapsed.as_secs_f64() * 1000.0,
                    stall.as_secs_f64() * 1000.0,
                    status.label()
                );
            }
            self.running_frames.borrow().report("sync-running");
            let frames = Rc::new(RefCell::new(Frames::default()));
            let finished = Rc::new(Cell::new(false));
            record_frames(
                &crate::sync_window::results_widget(&self.builder),
                &frames,
                &finished,
                wheel(Self::adjustment(&self.builder)?),
            );
            self.done_frames = Some((frames, finished));
            return Ok(false);
        }
        let done = self
            .finished_at
            .is_some_and(|at| at.elapsed() >= Duration::from_secs(seconds));
        if !done {
            return Ok(false);
        }
        if let Some((frames, finished)) = self.done_frames.take() {
            finished.set(true);
            self.stall_finished.set(true);
            println!(
                "perf: sync-done: max-main-loop-gap={:.0}ms",
                self.stall.get().as_secs_f64() * 1000.0
            );
            frames.borrow().report("sync-done");
        }
        if let Some(window) = crate::sync_window::results_widget(&self.builder)
            .root()
            .and_downcast::<gtk::Window>()
            .filter(|window| !window.is::<LcmdWindow>())
        {
            window.close();
        }
        Ok(true)
    }
}

/// Per-frame kinetic wheel scrolling of `adjustment`, turning at both ends.
fn wheel(adjustment: gtk::Adjustment) -> impl Fn(usize) + 'static {
    let velocity = Cell::new(0.0_f64);
    let direction = Cell::new(1.0_f64);
    move |_| {
        let max = adjustment.upper() - adjustment.page_size();
        if max <= 0.0 {
            return;
        }
        if velocity.get().abs() < 20.0 {
            let ahead = adjustment.value() + direction.get() * 4000.0;
            if ahead > max || ahead < 0.0 {
                direction.set(-direction.get());
            }
            velocity.set(direction.get() * 120.0);
        }
        adjustment.set_value((adjustment.value() + velocity.get()).clamp(0.0, max));
        velocity.set(velocity.get() * 0.97);
    }
}

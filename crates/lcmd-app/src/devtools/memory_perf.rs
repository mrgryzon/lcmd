//! The memory phases of the scroll-perf scenario: `visits` (what is left after
//! entering and leaving a folder again and again), `copy-undo-delete` (after big
//! jobs) and `rounds` (after the same mixed work again and again). See docs/PERFORMANCE.md.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use lcmd_core::{Location, Msg, Side};
use libadwaita as adw;

use crate::window::LcmdWindow;

const SIDE: Side = Side::Left;
/// After how many visits the memory is reported (`LCMD_PERF_VISITS`).
const DEFAULT_CHECKPOINTS: &str = "0,10,50,200";

/// Enters the parent of the left folder and the folder again, over and over,
/// and prints the memory at the checkpoints. The flag is set when it is done.
/// With `LCMD_PERF_VISIT=trash` it goes between the left folder and the trash.
pub(super) fn visits(window: &LcmdWindow) -> Result<Rc<Cell<bool>>, String> {
    let left = window.location(SIDE);
    let (parent, folder) = if std::env::var("LCMD_PERF_VISIT").as_deref() == Ok("trash") {
        (left, lcmd_core::trash::root())
    } else {
        let parent = lcmd_core::parent_location(&left).ok_or("the left folder has no parent")?;
        (parent, left)
    };
    let checkpoints = checkpoints();
    let last = checkpoints.iter().copied().max().unwrap_or_default();
    let finished = Rc::new(Cell::new(false));
    let done = finished.clone();
    let weak = window.downgrade();
    glib::spawn_future_local(async move {
        let mut times = Vec::new();
        for visit in 0..=last {
            if visit > 0 {
                if go(&weak, &parent).await.is_none() {
                    break;
                }
                let Some(time) = go(&weak, &folder).await else {
                    break;
                };
                times.push(time);
            }
            if checkpoints.contains(&visit) {
                // What runs after a listing (icons, watcher) comes to rest.
                glib::timeout_future(Duration::from_millis(1500)).await;
                report(&format!("visits: after={visit}"), &mut times);
            }
        }
        done.set(true);
    });
    Ok(finished)
}

/// Shows `target` in the left panel and returns how long it took until its
/// listing was complete; `None` when the window is gone or it never was.
async fn go(window: &glib::WeakRef<LcmdWindow>, target: &Location) -> Option<Duration> {
    let started = Instant::now();
    window.upgrade()?.dispatch(Msg::Navigate(target.clone()));
    let time = loop {
        glib::timeout_future(Duration::from_millis(1)).await;
        let window = window.upgrade()?;
        if window.location(SIDE) == *target
            && !window.is_loading()
            && window.panel(SIDE).selection().n_items() > 0
        {
            break started.elapsed();
        }
        if started.elapsed() > Duration::from_secs(60) {
            println!("perf: visits: timeout");
            return None;
        }
    };
    // Some frames with the new rows, as when a person looks at them.
    glib::timeout_future(Duration::from_millis(60)).await;
    Some(time)
}

/// Copies everything in the left folder (a throwaway copy: it is emptied) to
/// the right one, undoes that and deletes the left files for good, and prints
/// the memory after each step.
pub(super) fn copy_undo_delete(window: &LcmdWindow) -> Result<Rc<Cell<bool>>, String> {
    let finished = Rc::new(Cell::new(false));
    let done = finished.clone();
    let weak = window.downgrade();
    let sources: Vec<_> = window.with_state(|state| {
        let entries = &state.panel(SIDE).active_tab().listing.entries;
        entries.iter().map(|entry| entry.location.clone()).collect()
    });
    let count = u32::try_from(sources.len()).map_err(|error| error.to_string())?;
    let target = window.location(SIDE.other());
    glib::spawn_future_local(async move {
        rest("start", Instant::now()).await;
        let mut started = Instant::now();
        if let Some(window) = weak.upgrade() {
            window
                .operations()
                .transfer_to(sources, target, false, Some(SIDE.other()), true);
        }
        settled(&weak, SIDE.other(), |items| items >= count).await;
        rest("copied", started).await;
        started = Instant::now();
        if let Some(window) = weak.upgrade() {
            window.operations().undo();
        }
        settled(&weak, SIDE.other(), |items| items <= 1).await;
        rest("undone", started).await;
        started = Instant::now();
        if let Some(window) = weak.upgrade() {
            let entries =
                window.with_state(|state| state.panel(SIDE).active_tab().listing.entries.clone());
            window.operations().delete_entries(SIDE, entries, true);
        }
        glib::timeout_future(Duration::from_secs(1)).await;
        if let Some(alert) = weak
            .upgrade()
            .and_then(|window| window.operations().test_alert())
        {
            alert.emit_by_name::<()>("response", &[&"delete"]);
            adw::prelude::AdwDialogExt::close(&alert);
        }
        settled(&weak, SIDE, |items| items <= 1).await;
        rest("deleted", started).await;
        done.set(true);
    });
    Ok(finished)
}

/// Waits until no job is left and the panel shows as many rows as it should.
async fn settled(window: &glib::WeakRef<LcmdWindow>, side: Side, rows: impl Fn(u32) -> bool) {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(600) {
        glib::timeout_future(Duration::from_millis(50)).await;
        let Some(window) = window.upgrade() else {
            return;
        };
        if window.operations().jobs_idle() && rows(window.panel(side).selection().n_items()) {
            return;
        }
    }
    println!("perf: copy-undo-delete: timeout");
}

/// Reports `step`, which began at `started`, once what follows it (the notice, the
/// reading of the folder) is over.
async fn rest(step: &str, started: Instant) {
    let mut times = vec![started.elapsed()];
    glib::timeout_future(Duration::from_secs(8)).await;
    report(&format!("copy-undo-delete: {step}"), &mut times);
}

/// Prints the memory at the point `label` and the median of `times`, which are
/// used up.
fn report(label: &str, times: &mut Vec<Duration>) {
    times.sort_unstable();
    let median = times.get(times.len() / 2).copied().unwrap_or_default();
    times.clear();
    #[cfg(feature = "alloc-profile")]
    let heap = {
        let stats = dhat::HeapStats::get();
        format!(
            " rust-heap={}KiB in {} blocks",
            stats.curr_bytes / 1024,
            stats.curr_blocks
        )
    };
    #[cfg(not(feature = "alloc-profile"))]
    let heap = "";
    println!(
        "perf: {label} resident={}KiB{heap} median={:.0}ms at={}",
        resident_kib(),
        median.as_secs_f64() * 1000.0,
        glib::real_time() / 1000
    );
}

/// The resident memory of this process; 0 where `/proc` does not tell.
fn resident_kib() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find_map(|line| line.strip_prefix("VmRSS:"))
                .and_then(|value| value.split_whitespace().next()?.parse().ok())
        })
        .unwrap_or_default()
}

/// What a round does when `LCMD_PERF_ACTIVITIES` does not say.
const DEFAULT_ACTIVITIES: &str =
    "copy,pack,unpack,browse,search,view-text,view-binary,quick-view,visit,tab";

/// Repeats the activities `LCMD_PERF_ACTIVITIES` names, in that order, and
/// prints the memory after as many rounds as `LCMD_PERF_VISITS` says. The left
/// folder has `tree/`, `large/`, `text.txt`, `binary.bin` and `sample.zip`; the
/// right one is empty and is emptied again. `connect` and `connect-cancel`
/// need the address of a server that asks nothing, in `LCMD_PERF_SERVER`.
pub(super) fn rounds(window: &LcmdWindow) -> Result<Rc<Cell<bool>>, String> {
    let (Location::Local(work), Location::Local(target)) =
        (window.location(SIDE), window.location(SIDE.other()))
    else {
        return Err("both panels must show local folders".into());
    };
    let activities: Vec<String> = std::env::var("LCMD_PERF_ACTIVITIES")
        .ok()
        .filter(|list| !list.is_empty())
        .unwrap_or_else(|| DEFAULT_ACTIVITIES.into())
        .split(',')
        .map(str::to_owned)
        .collect();
    let checkpoints = checkpoints();
    let last = checkpoints.iter().copied().max().unwrap_or_default();
    let finished = Rc::new(Cell::new(false));
    let done = finished.clone();
    let round = Round {
        window: window.downgrade(),
        work,
        target,
    };
    glib::spawn_future_local(async move {
        let mut times = Vec::new();
        'rounds: for count in 0..=last {
            if count > 0 {
                let started = Instant::now();
                for activity in &activities {
                    if let Err(error) = round.run(activity).await {
                        println!("perf: rounds: {activity} in round {count}: {error}");
                        break 'rounds;
                    }
                }
                times.push(started.elapsed());
            }
            if checkpoints.contains(&count) {
                glib::timeout_future(Duration::from_millis(2500)).await;
                report(&format!("rounds: after={count}"), &mut times);
            }
        }
        done.set(true);
    });
    Ok(finished)
}

/// One round of [`rounds`]: the window, the left folder and the right one.
struct Round {
    window: glib::WeakRef<LcmdWindow>,
    work: PathBuf,
    target: PathBuf,
}

impl Round {
    #[allow(clippy::too_many_lines)]
    async fn run(&self, activity: &str) -> Result<(), String> {
        let work = Location::local(&self.work);
        match activity {
            "copy" => {
                self.put_cursor_on("tree").await?;
                self.window()?.operations().transfer(false);
                self.confirm("Copy").await?;
                self.jobs_done().await?;
                self.empty_target().await
            }
            "pack" => {
                self.put_cursor_on("tree").await?;
                self.window()?.operations().pack();
                self.confirm("Pack").await?;
                self.jobs_done().await?;
                self.empty_target().await
            }
            "unpack" => {
                self.put_cursor_on("sample.zip").await?;
                self.window()?.operations().unpack();
                self.confirm("Extract").await?;
                self.jobs_done().await?;
                self.empty_target().await
            }
            "browse" => {
                let archive = Location::Archive {
                    container: Box::new(Location::local(self.work.join("sample.zip"))),
                    inner: lcmd_core::location::ArchivePath("tree".into()),
                };
                self.show(&archive).await?;
                self.show(&work).await
            }
            "connect" | "connect-cancel" => {
                let uri = std::env::var("LCMD_PERF_SERVER")
                    .map_err(|_| "LCMD_PERF_SERVER is not set".to_owned())?;
                // The built-in client opens the dialog only when not connected.
                if let Some(backend) = crate::network::sftp::backend() {
                    let backend = backend.clone();
                    let _ = gio::spawn_blocking(move || backend.disconnect_all()).await;
                }
                crate::network::present(&self.window()?, SIDE, Some(&uri));
                if activity == "connect-cancel" {
                    return self.confirm("Cancel").await;
                }
                self.confirm("Connect").await?;
                self.shown(&Location::Remote { uri }).await?;
                self.show(&work).await
            }
            "remote-copy" => {
                let uri = std::env::var("LCMD_PERF_SERVER")
                    .map_err(|_| "LCMD_PERF_SERVER is not set".to_owned())?;
                self.show(&Location::Remote { uri }).await?;
                let window = self.window()?;
                window.dispatch(Msg::SwitchActiveTo(SIDE));
                window.move_selection(1, true);
                self.pause().await;
                window.operations().transfer(false);
                self.confirm("Copy").await?;
                self.jobs_done().await?;
                self.empty_target().await?;
                self.show(&work).await
            }
            "search" => {
                let form = crate::search::search_form::Form {
                    root: self.work.to_string_lossy().into_owned(),
                    name: "*".into(),
                    ..crate::search::search_form::Form::default()
                };
                let builder = crate::search::search_window::create(&self.window()?, Some(form));
                let button = |id| crate::search::search_window::widget::<gtk::Button>(&builder, id);
                button("start").emit_clicked();
                self.pause().await;
                self.wait("the search to end", |_| !button("stop").is_sensitive())
                    .await?;
                self.pause().await;
                let results =
                    crate::search::search_window::widget::<gtk::Widget>(&builder, "results");
                match results.root().and_downcast::<gtk::Window>() {
                    Some(own) if !own.is::<LcmdWindow>() => own.close(),
                    _ => crate::search::search_window::close_inline(&self.window()?),
                }
                self.pause().await;
                Ok(())
            }
            "view-text" | "view-binary" => {
                let name = if activity == "view-text" {
                    "text.txt"
                } else {
                    "binary.bin"
                };
                let file = Location::local(self.work.join(name));
                let window = self.window()?;
                crate::viewer::viewer_integration::open_location(&window, &file);
                glib::timeout_future(Duration::from_millis(500)).await;
                crate::viewer::viewer_integration::close_inline(&window);
                for own in gtk::Window::list_toplevels() {
                    if let Ok(own) = own.downcast::<gtk::Window>()
                        && !own.is::<LcmdWindow>()
                        && own.is_visible()
                    {
                        own.close();
                    }
                }
                self.pause().await;
                Ok(())
            }
            "quick-view" => {
                self.put_cursor_on("text.txt").await?;
                crate::viewer::viewer_integration::toggle_quick_view(&self.window()?);
                self.pause().await;
                self.put_cursor_on("binary.bin").await?;
                self.pause().await;
                crate::viewer::viewer_integration::toggle_quick_view(&self.window()?);
                self.pause().await;
                Ok(())
            }
            "visit" => {
                self.show(&Location::local(self.work.join("large"))).await?;
                self.show(&work).await
            }
            "tab" => {
                let large = Location::local(self.work.join("large"));
                let window = self.window()?;
                window.dispatch(Msg::OpenTabAt(large.clone()));
                self.shown(&large).await?;
                let tab_id = window.with_active_tab(SIDE, |tab| tab.id);
                window.dispatch(Msg::CloseTab { side: SIDE, tab_id });
                self.shown(&work).await
            }
            other => Err(format!("unknown activity {other}")),
        }
    }

    fn window(&self) -> Result<LcmdWindow, String> {
        self.window
            .upgrade()
            .ok_or_else(|| "the window is gone".into())
    }

    /// Some frames, as when a person looks at what there is now.
    async fn pause(&self) {
        glib::timeout_future(Duration::from_millis(150)).await;
    }

    async fn wait(&self, what: &str, holds: impl Fn(&LcmdWindow) -> bool) -> Result<(), String> {
        let started = Instant::now();
        while !holds(&self.window()?) {
            if started.elapsed() > Duration::from_secs(60) {
                return Err(format!("timeout waiting for {what}"));
            }
            glib::timeout_future(Duration::from_millis(5)).await;
        }
        Ok(())
    }

    /// Waits until the left panel shows all of `location`.
    async fn shown(&self, location: &Location) -> Result<(), String> {
        self.wait(&location.to_string(), |window| {
            window.location(SIDE) == *location && !window.is_loading()
        })
        .await?;
        self.pause().await;
        Ok(())
    }

    async fn show(&self, location: &Location) -> Result<(), String> {
        self.window()?.dispatch(Msg::Navigate(location.clone()));
        self.shown(location).await
    }

    async fn put_cursor_on(&self, name: &str) -> Result<(), String> {
        let window = self.window()?;
        window.dispatch(Msg::SwitchActiveTo(SIDE));
        window.select_location_when_loaded(SIDE, Location::local(self.work.join(name)));
        self.wait(name, |window| {
            window
                .panel(SIDE)
                .selected_entry()
                .is_some_and(|entry| entry.name.to_string_lossy() == name)
        })
        .await
    }

    /// Presses the button `label` of the dialog that opens over the window and
    /// waits until the dialog has closed.
    async fn confirm(&self, label: &str) -> Result<(), String> {
        let dialog =
            |window: &LcmdWindow| adw::prelude::AdwApplicationWindowExt::visible_dialog(window);
        self.wait("a dialog", |window| dialog(window).is_some())
            .await?;
        self.pause().await;
        let button = dialog(&self.window()?)
            .and_then(|dialog| button_labelled(dialog.upcast_ref(), label))
            .ok_or_else(|| format!("no button {label}"))?;
        button.emit_clicked();
        self.wait("the dialog to close", |window| dialog(window).is_none())
            .await
    }

    async fn jobs_done(&self) -> Result<(), String> {
        self.wait("the job", |window| window.operations().jobs_idle())
            .await?;
        self.pause().await;
        Ok(())
    }

    /// Removes what the round made in the right folder.
    async fn empty_target(&self) -> Result<(), String> {
        for entry in std::fs::read_dir(&self.target)
            .map_err(|error| error.to_string())?
            .flatten()
        {
            let path = entry.path();
            if path.is_dir() {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            }
            .map_err(|error| error.to_string())?;
        }
        // The watcher tells the panel.
        glib::timeout_future(Duration::from_millis(500)).await;
        Ok(())
    }
}

fn button_labelled(widget: &gtk::Widget, label: &str) -> Option<gtk::Button> {
    if let Some(button) = widget.downcast_ref::<gtk::Button>()
        && button.label().as_deref() == Some(label)
    {
        return Some(button.clone());
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        if let Some(found) = button_labelled(&current, label) {
            return Some(found);
        }
        child = current.next_sibling();
    }
    None
}

/// After how many repetitions the memory is reported.
fn checkpoints() -> Vec<usize> {
    std::env::var("LCMD_PERF_VISITS")
        .unwrap_or_else(|_| DEFAULT_CHECKPOINTS.into())
        .split(',')
        .filter_map(|count| count.trim().parse().ok())
        .collect()
}

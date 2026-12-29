//! GUI tests of big folders: listing chunks that arrive faster than they can
//! be shown, marking every row, searching a big folder shown in a panel,
//! comparing one in the Synchronize window, and
//! the `scroll-perf` developer scenario.
//! Ignored: each must run in its own process on an isolated X11 display.
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Mask, Msg, Side};

use crate::panel::EntryObject;
use crate::window::{LcmdWindow, WindowOptions};

/// Enough files for several listing chunks of the local file system.
const FILES: usize = 2600;

struct Harness {
    window: LcmdWindow,
    left: PathBuf,
    _app: libadwaita::Application,
}

impl Harness {
    fn new(id: &str, files: usize) -> Self {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = libadwaita::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let left = directory.join("left");
        let right = directory.join("right");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        for index in 0..files {
            // Names that sort differently as text and as numbers.
            std::fs::write(
                left.join(format!("file{}.txt", (index * 7919) % files)),
                "x",
            )
            .unwrap();
        }
        std::fs::create_dir_all(directory.join("config")).unwrap();
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        let state = AppState::new(Location::local(&left), Location::local(&right));
        let window = LcmdWindow::new(
            &app,
            state,
            WindowOptions {
                show_parent: false,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1100, 800);
        window.present();
        let harness = Self {
            window,
            left,
            _app: app,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.wait("the listing", &|| {
            !harness.window.is_loading()
                && harness.window.panel(Side::Left).entries().len() >= files
        });
        harness
    }

    fn pump(duration: Duration) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + duration;
        while Instant::now() < deadline {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn wait(&self, what: &str, condition: &dyn Fn() -> bool) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + PATIENCE;
        while !condition() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn objects(&self) -> Vec<EntryObject> {
        let model = self.window.panel(Side::Left).selection();
        (0..model.n_items())
            .filter_map(|index| model.item(index).and_downcast::<EntryObject>())
            .collect()
    }

    /// Every row widget that is shown.
    fn rows(&self) -> Vec<gtk::Widget> {
        let mut rows = Vec::new();
        let mut stack = vec![self.window.panel(Side::Left).view().upcast::<gtk::Widget>()];
        while let Some(widget) = stack.pop() {
            if widget.has_css_class("entry-row") && widget.is_mapped() {
                rows.push(widget.clone());
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                child = current.next_sibling();
                stack.push(current);
            }
        }
        rows
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        if let Some(root) = self.left.parent() {
            let _ = std::fs::remove_dir_all(root);
        }
    }
}

/// A listing that arrives in several chunks, some of them not shown on their
/// own, ends complete and sorted, in the order sorting everything gives.
#[test]
#[ignore = "requires a display; run in its own process"]
fn chunked_listing_ends_complete_and_sorted() {
    let harness = Harness::new("biglist-chunks", FILES);
    let names: Vec<String> = harness
        .objects()
        .iter()
        .filter_map(EntryObject::entry)
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect();
    assert_eq!(names.len(), FILES);
    let spec = lcmd_core::SortSpec::default();
    let mut entries = harness.window.panel(Side::Left).entries();
    spec.sort(&mut entries);
    let expected: Vec<String> = entries
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, expected);
    // The natural order: file2 comes before file10.
    let position = |name: &str| names.iter().position(|n| n == name).unwrap();
    assert!(position("file2.txt") < position("file10.txt"));
}

/// Marking every row changes most objects in place and the visible rows follow;
/// unmarking takes the class away again.
#[test]
#[ignore = "requires a display; run in its own process"]
fn marking_all_rows_changes_objects_in_place_and_updates_the_rows() {
    let harness = Harness::new("biglist-marks", 1000);
    Harness::pump(Duration::from_millis(300));
    let before = harness.objects();
    assert!(!harness.rows().is_empty(), "no bound rows");
    assert!(
        harness
            .rows()
            .iter()
            .all(|row| !row.has_css_class("marked"))
    );
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.window.dispatch(Msg::MarkMask {
        mask: Mask::parse("*").unwrap(),
        marked: true,
    });
    Harness::pump(Duration::from_millis(300));
    let after = harness.objects();
    assert_eq!(before.len(), after.len());
    // Only the objects of the rows on screen are replaced (GTK binds a row
    // again for another object only); most of the others are changed.
    let kept = before
        .iter()
        .zip(&after)
        .filter(|(old, new)| old == new)
        .count();
    assert!(
        kept >= 600,
        "only {kept} of {} objects were kept",
        before.len()
    );
    assert!(after.iter().all(EntryObject::marked));
    assert!(
        harness.rows().iter().all(|row| row.has_css_class("marked")),
        "a visible row does not show its mark"
    );
    harness.window.dispatch(Msg::ClearMarks);
    Harness::pump(Duration::from_millis(300));
    assert!(harness.objects().iter().all(|object| !object.marked()));
    assert!(
        harness
            .rows()
            .iter()
            .all(|row| !row.has_css_class("marked"))
    );
}

/// The developer scenario measures a folder from start to end.
#[test]
#[ignore = "requires a display; run in its own process"]
fn scroll_perf_scenario_runs_to_the_end() {
    let harness = Harness::new("biglist-scenario", FILES);
    let scenario = RefCell::new(crate::devtools::perf_scenario::PerfScenario::with_options(
        &harness.window,
        "sort,filter,mark,scroll-wheel,scroll-keys,scroll-page,search,search-cancel,sync,sync-cancel",
        1,
        false,
    ));
    harness.wait("the scenario", &|| {
        scenario
            .borrow_mut()
            .step(&harness.window)
            .expect("scenario step")
    });
}

/// Searching the folder a panel shows, with many results and subfolders the
/// search opens: every result arrives, in few list updates, while the main
/// loop keeps running and the result list scrolls. The search used to hand
/// results over 200 per 40 ms (so at most 5,000 a second), each one its own
/// list change, and the panel re-listed its folder whenever the search opened
/// a subfolder (the watcher counted opening for reading as a change).
#[test]
#[ignore = "requires a display; run in its own process"]
fn searching_a_big_shown_folder_keeps_the_window_responsive() {
    const FOLDERS: usize = 300;
    let harness = Harness::new("biglist-search", 30_000);
    for index in 0..FOLDERS {
        let folder = harness.left.join(format!("folder{index}"));
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("inner.txt"), "x").unwrap();
    }
    harness.wait("the new folders", &|| {
        harness.window.panel(Side::Left).entries().len() >= 30_000 + FOLDERS
    });
    // The files, the folders, their files and the searched folder itself.
    let expected = 30_000 + 2 * FOLDERS + 1;
    let form = crate::search::search_form::Form {
        root: harness.left.to_string_lossy().into_owned(),
        name: "*".into(),
        ..crate::search::search_form::Form::default()
    };
    let builder = crate::search::search_window::create(&harness.window, Some(form));
    let results: gtk::ColumnView = crate::search::search_window::widget(&builder, "results");
    let model = results.model().unwrap();
    let changes = Rc::new(std::cell::Cell::new(0_usize));
    {
        let changes = changes.clone();
        model.connect_items_changed(move |_, _, _, added| {
            if added > 0 {
                changes.set(changes.get() + 1);
            }
        });
    }
    let adjustment = results
        .ancestor(gtk::ScrolledWindow::static_type())
        .and_downcast::<gtk::ScrolledWindow>()
        .unwrap()
        .vadjustment();
    let stop: gtk::Button = crate::search::search_window::widget(&builder, "stop");
    let started = Instant::now();
    crate::search::search_window::widget::<gtk::Button>(&builder, "start").emit_clicked();
    let context = glib::MainContext::default();
    let mut longest = Duration::ZERO;
    let mut last = Instant::now();
    while stop.is_sensitive() || model.n_items() == 0 {
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "the search did not finish"
        );
        while context.pending() {
            context.iteration(false);
            // Scroll the results down while they arrive.
            let max = adjustment.upper() - adjustment.page_size();
            if max > 0.0 {
                adjustment.set_value((adjustment.value() + 200.0).min(max));
            }
            let now = Instant::now();
            longest = longest.max(now - last);
            last = now;
        }
        std::thread::sleep(Duration::from_millis(5));
        last = Instant::now();
    }
    let took = started.elapsed();
    eprintln!(
        "search: {} results in {took:?}, {} list changes, longest iteration {longest:?}",
        model.n_items(),
        changes.get()
    );
    assert_eq!(model.n_items() as usize, expected);
    // At most one list change per turn of the result timer (`POLL`, 30 ms).
    let turns = usize::try_from(took.as_millis() / 30).unwrap_or(usize::MAX) + 2;
    assert!(
        changes.get() <= turns && changes.get() < expected / 100,
        "{} list changes in {took:?}",
        changes.get()
    );
    // A single main-loop iteration (a debug build on a loaded machine) stays
    // short; the old hand-over could not even list 30,000 results this fast.
    assert!(
        longest < Duration::from_secs(1),
        "longest iteration {longest:?}"
    );
    assert!(took < Duration::from_secs(6), "the search took {took:?}");
    // Scrolling the finished list to both ends works.
    adjustment.set_value(adjustment.upper());
    Harness::pump(Duration::from_millis(100));
    adjustment.set_value(0.0);
    Harness::pump(Duration::from_millis(100));
    assert_eq!(model.n_items() as usize, expected);
}

/// Comparing a big folder with an empty one in the Synchronize window: every
/// item arrives in few list changes, only the rows on screen have widgets, and
/// the main loop keeps running while the result list scrolls. The window used
/// to create about twenty widgets for every result (a `GtkListBox`) and took
/// 100 results per 40 ms turn, so it could not list 30,000 results at all.
#[test]
#[ignore = "requires a display; run in its own process"]
fn comparing_a_big_folder_keeps_the_sync_window_responsive() {
    const FILES_ON_LEFT: usize = 30_000;
    let harness = Harness::new("biglist-sync", FILES_ON_LEFT);
    let builder = crate::sync_window::create(&harness.window, false);
    let results: gtk::ColumnView = crate::sync_window::widget(&builder, "rows");
    // Every difference is listed, whatever the filter.
    crate::sync_window::widget::<gtk::DropDown>(&builder, "filter").set_selected(1);
    let model = results.model().unwrap();
    let changes = Rc::new(std::cell::Cell::new(0_usize));
    {
        let changes = changes.clone();
        model.connect_items_changed(move |_, _, _, added| {
            if added > 0 {
                changes.set(changes.get() + 1);
            }
        });
    }
    let adjustment = results
        .ancestor(gtk::ScrolledWindow::static_type())
        .and_downcast::<gtk::ScrolledWindow>()
        .unwrap()
        .vadjustment();
    let compare: gtk::Button = crate::sync_window::widget(&builder, "compare");
    let stop: gtk::Button = crate::sync_window::widget(&builder, "stop");
    Harness::pump(Duration::from_millis(300));
    let started = Instant::now();
    compare.emit_clicked();
    let context = glib::MainContext::default();
    let mut longest = Duration::ZERO;
    let mut last = Instant::now();
    while stop.is_sensitive() || model.n_items() == 0 {
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "the comparison did not finish"
        );
        while context.pending() {
            context.iteration(false);
            // Scroll the results down while they arrive.
            let max = adjustment.upper() - adjustment.page_size();
            if max > 0.0 {
                adjustment.set_value((adjustment.value() + 200.0).min(max));
            }
            let now = Instant::now();
            longest = longest.max(now - last);
            last = now;
        }
        std::thread::sleep(Duration::from_millis(5));
        last = Instant::now();
    }
    let took = started.elapsed();
    eprintln!(
        "sync: {} results in {took:?}, {} list changes, longest iteration {longest:?}",
        model.n_items(),
        changes.get()
    );
    assert_eq!(model.n_items() as usize, FILES_ON_LEFT);
    let status: gtk::Label = crate::sync_window::widget(&builder, "status");
    assert_eq!(status.label(), "30000 items compared");
    // At most one list change per turn of the result timer (40 ms).
    let turns = usize::try_from(took.as_millis() / 40).unwrap_or(usize::MAX) + 2;
    assert!(
        changes.get() <= turns && changes.get() < FILES_ON_LEFT / 100,
        "{} list changes in {took:?}",
        changes.get()
    );
    assert!(
        longest < Duration::from_secs(1),
        "longest iteration {longest:?}"
    );
    assert!(
        took < Duration::from_secs(10),
        "the comparison took {took:?}"
    );
    // Only the rows on screen (and a margin) have widgets.
    Harness::pump(Duration::from_millis(300));
    let mut rows = 0;
    let mut stack = vec![results.clone().upcast::<gtk::Widget>()];
    while let Some(widget) = stack.pop() {
        if widget.widget_name() == "sync-row" {
            rows += 1;
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            child = current.next_sibling();
            stack.push(current);
        }
    }
    assert!(
        (1..1000).contains(&rows),
        "{rows} row widgets for {FILES_ON_LEFT} results"
    );
    // Scrolling the finished list to both ends works.
    adjustment.set_value(adjustment.upper());
    Harness::pump(Duration::from_millis(100));
    adjustment.set_value(0.0);
    Harness::pump(Duration::from_millis(100));
    assert_eq!(model.n_items() as usize, FILES_ON_LEFT);
}

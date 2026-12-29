//! GUI tests of the listing cache: returning to a folder shows its entries at
//! once, the fresh read replaces them when it is done, and what changed on disk
//! meanwhile shows up.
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
use lcmd_core::{AppState, ConfigStore, EntryKey, Location, Msg, Side};

use crate::panel::EntryObject;
use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    left: PathBuf,
    _app: libadwaita::Application,
}

impl Harness {
    fn new(id: &str, files: usize) -> Self {
        Self::with_second_folder(id, files, 0)
    }

    /// `second` files go into a folder `big` next to `left` and `right`.
    fn with_second_folder(id: &str, files: usize, second: usize) -> Self {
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
        let big = directory.join("big");
        std::fs::create_dir_all(&big).unwrap();
        for index in 0..second {
            std::fs::write(big.join(format!("big{index}.txt")), "x").unwrap();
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

    fn root(&self) -> PathBuf {
        self.left.parent().unwrap().to_path_buf()
    }

    fn names(&self) -> Vec<String> {
        self.objects()
            .iter()
            .filter_map(EntryObject::entry)
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect()
    }

    fn go(&self, path: &std::path::Path) {
        self.window.dispatch(Msg::SwitchActiveTo(Side::Left));
        self.window.dispatch(Msg::Navigate(Location::local(path)));
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        if let Some(root) = self.left.parent() {
            let _ = std::fs::remove_dir_all(root);
        }
    }
}

/// The cursor entry of the left panel: from the state and from the selected row.
fn cursor_name(harness: &Harness) -> (Option<String>, Option<String>) {
    let state = harness.window.state_snapshot();
    let from_state = state
        .panel(Side::Left)
        .active_tab()
        .cursor
        .as_ref()
        .map(|key| key.name.to_string_lossy().into_owned());
    let selection = harness.window.panel(Side::Left).selection();
    let from_row = selection
        .item(selection.selected())
        .and_downcast::<EntryObject>()
        .and_then(|object| object.entry())
        .map(|entry| entry.name.to_string_lossy().into_owned());
    (from_state, from_row)
}

/// Going back to a folder shows its rows before the fresh read is done, with
/// the cursor where it was; what changed on disk meanwhile shows afterwards, and
/// the row objects of unchanged entries are the ones shown before.
#[test]
#[ignore = "requires a display; run in its own process"]
fn returning_to_a_folder_shows_it_at_once_and_refreshes_it() {
    let harness = Harness::new("listcache-back", 1000);
    let (left, right) = (harness.left.clone(), harness.root().join("right"));
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    let key = EntryKey {
        location: Location::local(left.join("file9.txt")),
        name: "file9.txt".into(),
    };
    harness.window.dispatch(Msg::SetCursor(Some(key)));
    assert_eq!(harness.objects().len(), 1000);

    harness.go(&right);
    harness.wait("the other folder", &|| {
        !harness.window.is_loading() && harness.objects().is_empty()
    });
    // Changes made while away.
    std::fs::write(left.join("zz_new.txt"), "x").unwrap();
    std::fs::remove_file(left.join("file5.txt")).unwrap();

    harness.go(&left);
    // Nothing was pumped: the rows are the cached ones, the read is running.
    assert!(harness.window.is_loading(), "the read already finished");
    let names = harness.names();
    assert_eq!(names.len(), 1000, "the cached rows are not shown at once");
    let shown = harness.objects();
    assert!(names.iter().any(|name| name == "file5.txt"));
    assert!(!names.iter().any(|name| name == "zz_new.txt"));
    assert_eq!(
        cursor_name(&harness),
        (Some("file9.txt".into()), Some("file9.txt".into()))
    );

    harness.wait("the fresh read", &|| !harness.window.is_loading());
    Harness::pump(Duration::from_millis(200));
    let after = harness.names();
    assert_eq!(after.len(), 1000);
    assert!(after.iter().any(|name| name == "zz_new.txt"));
    assert!(!after.iter().any(|name| name == "file5.txt"));
    assert_eq!(
        cursor_name(&harness),
        (Some("file9.txt".into()), Some("file9.txt".into()))
    );
    // Unchanged entries keep the row objects shown from the cache.
    let kept = harness
        .objects()
        .iter()
        .filter(|object| shown.contains(object))
        .count();
    assert!(kept >= 998, "only {kept} row objects were kept");
}

/// Time to the first rows of a big folder: the first visit against the return.
#[test]
#[ignore = "requires a display; run in its own process"]
fn returning_to_a_big_folder_shows_its_rows_at_once() {
    const BIG: usize = 21_500;
    let harness = Harness::with_second_folder("listcache-big", 10, BIG);
    let (big, right) = (harness.root().join("big"), harness.root().join("right"));

    let started = Instant::now();
    harness.go(&big);
    harness.wait("the first rows", &|| !harness.objects().is_empty());
    let first_visit = started.elapsed();
    harness.wait("the listing", &|| {
        !harness.window.is_loading() && harness.objects().len() == BIG
    });
    let first_done = started.elapsed();

    harness.go(&right);
    harness.wait("the other folder", &|| {
        !harness.window.is_loading() && harness.objects().is_empty()
    });
    let started = Instant::now();
    harness.go(&big);
    let rows_after_dispatch = harness.objects().len();
    let back = started.elapsed();
    assert_eq!(rows_after_dispatch, BIG, "the rows are not shown at once");
    harness.wait("the fresh read", &|| !harness.window.is_loading());
    let back_done = started.elapsed();
    Harness::pump(Duration::from_millis(200));
    assert_eq!(harness.objects().len(), BIG);
    // Written to the real stderr: the test harness does not capture it, so the
    // numbers show with `LCMD_TEST_VERBOSE=1`.
    let _ = std::io::Write::write_fmt(
        &mut std::io::stderr(),
        format_args!(
            "listing cache, {BIG} files: first visit: first rows after {first_visit:?}, done after \
         {first_done:?}; return: all rows after {back:?}, fresh read swapped in after {back_done:?}\n"
        ),
    );
}

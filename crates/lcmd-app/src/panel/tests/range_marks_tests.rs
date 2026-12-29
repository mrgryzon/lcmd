//! GUI tests of marking from the cursor to the start, the end or a page away
//! (Shift+Home, End, Page Up and Page Down).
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
use lcmd_core::{AppState, ConfigStore, Location, Msg, Side};

use crate::panel::EntryObject;
use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    left: PathBuf,
    _app: libadwaita::Application,
}

impl Harness {
    fn new(id: &str, files: usize) -> Self {
        Self::with_both(id, files, 0)
    }

    /// With `files` in the left panel and `others` in the right one.
    fn with_both(id: &str, files: usize, others: usize) -> Self {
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
        for (folder, files) in [(&left, files), (&right, others)] {
            for index in 0..files {
                // Names that sort differently as text and as numbers.
                let name = format!("file{}.txt", (index * 7919) % files);
                std::fs::write(folder.join(name), "x").unwrap();
            }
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
        harness.wait("the listings", &|| {
            !harness.window.is_loading()
                && harness.window.panel(Side::Left).entries().len() >= files
                && harness.window.panel(Side::Right).entries().len() >= others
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

    fn cursor(&self) -> u32 {
        self.window.panel(Side::Left).selection().selected()
    }

    /// The row indices of the marked items.
    fn marked(&self) -> Vec<usize> {
        self.objects()
            .iter()
            .enumerate()
            .filter_map(|(index, object)| object.marked().then_some(index))
            .collect()
    }

    fn move_to(&self, index: u32) {
        self.window.move_selection(i64::from(index), true);
        self.wait("the cursor", &|| self.cursor() == index);
    }

    /// Real XTEST keys, so that the shortcuts themselves are tested.
    fn press(&self, key: &str) {
        let status = crate::tests::test_input::command("send_keys")
            .args([key])
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(300));
    }

    fn clear(&self) {
        self.window.dispatch(Msg::ClearMarks);
        self.wait("no marks", &|| self.marked().is_empty());
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        if let Some(root) = self.left.parent() {
            let _ = std::fs::remove_dir_all(root);
        }
    }
}

#[test]
#[ignore = "requires a display; run in its own process"]
fn shift_home_end_and_pages_mark_from_the_cursor() {
    let harness = Harness::new("rangemarks", 100);
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    Harness::pump(Duration::from_millis(300));
    for view in ["full", "brief", "thumbnails", "miller"] {
        harness.window.dispatch(Msg::SetViewMode(view.into()));
        Harness::pump(Duration::from_millis(500));
        harness.window.focus_active_panel();
        harness.clear();

        harness.move_to(40);
        harness.press("Shift_L+Page_Down");
        assert_eq!(harness.marked(), (40..55).collect::<Vec<_>>(), "{view}");
        assert_eq!(harness.cursor(), 55, "{view}");
        // The next page goes on from there.
        harness.press("Shift_L+Page_Down");
        assert_eq!(harness.marked(), (40..70).collect::<Vec<_>>(), "{view}");
        // Upwards: the cursor item is unmarked, so the range is marked.
        harness.press("Shift_L+Page_Up");
        assert_eq!(harness.cursor(), 55, "{view}");
        assert_eq!(harness.marked(), (40..71).collect::<Vec<_>>(), "{view}");
        // The first item's mark decides: here it is marked, so all unmark.
        harness.press("Shift_L+Home");
        assert_eq!(harness.cursor(), 0, "{view}");
        assert_eq!(harness.marked(), (56..71).collect::<Vec<_>>(), "{view}");

        harness.clear();
        harness.move_to(90);
        harness.press("Shift_L+End");
        assert_eq!(harness.cursor(), 99, "{view}");
        assert_eq!(harness.marked(), (90..100).collect::<Vec<_>>(), "{view}");
        // At the edge the item toggles, as with Shift+Down.
        harness.press("Shift_L+End");
        assert_eq!(harness.marked(), (90..99).collect::<Vec<_>>(), "{view}");
        harness.move_to(5);
        harness.press("Shift_L+Page_Up");
        assert_eq!(harness.cursor(), 0, "{view}");
        assert!((0..6).all(|row| harness.marked().contains(&row)), "{view}");
    }
}

#[test]
#[ignore = "requires a display; run in its own process"]
fn marking_to_the_end_of_100_000_rows_is_quick() {
    const MANY: usize = 100_000;
    const FEW: usize = MANY / 8;
    let harness = Harness::with_both("rangebig", MANY, FEW);
    // The quickest of some runs: what other programs take away differs.
    let marking = |side: Side, rows: usize, runs: usize| {
        harness.window.dispatch(Msg::SwitchActiveTo(side));
        let marks = || {
            let state = harness.window.state_snapshot();
            state.panel(side).active_tab().marks.len()
        };
        (0..runs)
            .map(|_| {
                harness.window.dispatch(Msg::ClearMarks);
                harness.window.move_selection(0, true);
                harness.wait("the first row without marks", &|| {
                    harness.window.panel(side).selection().selected() == 0 && marks() == 0
                });
                let started = Instant::now();
                harness.window.mark_and_jump(i64::MAX, true);
                let taken = started.elapsed();
                assert_eq!(marks(), rows);
                taken
            })
            .min()
            .unwrap()
    };
    let few = marking(Side::Right, FEW, 5);
    let many = marking(Side::Left, MANY, 3);
    println!("{FEW} rows: {few:?}, {MANY} rows: {many:?}");
    // Work that grows with the rows takes 8 times as long for 8 times the
    // rows, work that grows with their square 64 times. Compared with each
    // other, as any limit in seconds is a matter of how busy the host is.
    assert!(many < few * 24, "{many:?} against {few:?}");
}

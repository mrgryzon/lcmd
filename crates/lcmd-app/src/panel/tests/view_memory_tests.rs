//! GUI test: a panel tab remembers the view (cursor and scroll) of the one
//! folder it left last; Back and Forward restore the view of every history
//! entry. Real keys.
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
use lcmd_core::{AppState, ConfigStore, Location, Side};

use crate::window::{LcmdWindow, WindowOptions};

const FILES: usize = 80;

struct Harness {
    window: LcmdWindow,
    root: PathBuf,
    _app: libadwaita::Application,
}

impl Harness {
    fn new(id: &str) -> Self {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = libadwaita::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let root = directory.join("root");
        let other = directory.join("other");
        for folder in ["a", "b"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
            for index in 0..FILES {
                std::fs::write(root.join(folder).join(format!("f{index:03}.txt")), "x").unwrap();
            }
        }
        std::fs::create_dir_all(&other).unwrap();
        std::fs::create_dir_all(directory.join("config")).unwrap();
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        let state = AppState::new(Location::local(&root), Location::local(&other));
        let window = LcmdWindow::new(
            &app,
            state,
            WindowOptions {
                show_parent: true,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1100, 700);
        // Shown for good when the tests run as administrator, and it takes a row
        // of the list.
        window.elevation_banner().set_revealed(false);
        window.present();
        let harness = Self {
            window,
            root,
            _app: app,
        };
        harness.wait("listing", &|| {
            harness.window.panel(Side::Left).entries().len() >= 2
        });
        harness.pump(Duration::from_millis(500));
        harness.window.panel(Side::Left).view().grab_focus();
        harness.wait("the list has focus", &|| {
            harness.window.panel(Side::Left).list_has_focus()
        });
        harness
    }

    fn pump(&self, duration: Duration) {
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

    fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        self.pump(Duration::from_millis(150));
    }

    fn adjustment(&self) -> gtk::Adjustment {
        self.window
            .panel(Side::Left)
            .view()
            .vadjustment()
            .expect("scrolls")
    }

    fn row_height(&self) -> f64 {
        let model = self.window.panel(Side::Left).view().model().unwrap();
        self.adjustment().upper() / f64::from(model.n_items())
    }

    fn cursor_name(&self) -> Option<String> {
        self.window
            .panel(Side::Left)
            .selected_entry()
            .map(|entry| entry.name.to_string_lossy().into_owned())
    }

    /// Waits until `folder` of the root is shown completely.
    fn wait_in(&self, folder: Option<&str>) {
        let location = match folder {
            Some(name) => Location::local(self.root.join(name)),
            None => Location::local(&self.root),
        };
        let count = if folder.is_some() { FILES } else { 2 };
        self.wait("the folder", &|| {
            self.window.location(Side::Left) == location
                && self.window.panel(Side::Left).entries().len() >= count
        });
        self.pump(Duration::from_millis(700));
    }

    /// Puts the cursor on entry `index` and the list's first row at row `top`
    /// (whole rows), then moves the cursor `down` rows with the key.
    fn arrange(&self, index: u32, top: f64, down: usize) {
        let panel = self.window.panel(Side::Left);
        let adjustment = self.adjustment();
        let wanted = || top * self.row_height();
        self.wait("the list is laid out and scrolled", &|| {
            adjustment.set_value(wanted());
            (adjustment.value() - wanted()).abs() < 0.5
        });
        // Row 0 is the parent row.
        panel.selection().set_selected(index + 1);
        self.pump(Duration::from_millis(300));
        adjustment.set_value(wanted());
        panel.view().grab_focus();
        self.pump(Duration::from_millis(300));
        for _ in 0..down {
            self.press(&["Down"]);
        }
        self.pump(Duration::from_millis(300));
    }

    fn assert_view(&self, what: &str, cursor: &str, top: f64) {
        assert_eq!(
            self.cursor_name().as_deref(),
            Some(cursor),
            "{what}: cursor"
        );
        let row = self.row_height();
        let value = self.adjustment().value();
        assert!(
            (value - top * row).abs() < 1.0,
            "{what}: scrolled to {value}, expected row {top} ({}) at the top",
            top * row
        );
    }

    fn assert_fresh(&self, what: &str) {
        assert_eq!(
            self.window.panel(Side::Left).selection().selected(),
            0,
            "{what}: cursor on the first row"
        );
        assert!(
            self.adjustment().value() < 1.0,
            "{what}: scrolled to {}",
            self.adjustment().value()
        );
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn only_the_folder_left_last_is_restored_and_history_keeps_every_view() {
    let harness = Harness::new("viewmemory");
    // Enter "a" (the cursor goes to it with one key), move the cursor down 4.
    harness.press(&["Down", "Return"]);
    harness.wait_in(Some("a"));
    harness.arrange(29, 25.0, 4);
    harness.assert_view("a before leaving", "f033.txt", 25.0);
    // Up, then Enter on it again: the same view.
    harness.press(&["BackSpace"]);
    harness.wait_in(None);
    assert_eq!(harness.cursor_name().as_deref(), Some("a"));
    harness.press(&["Return"]);
    harness.wait_in(Some("a"));
    harness.assert_view("a again", "f033.txt", 25.0);

    // Another folder in between: "a" is no longer the one left last.
    harness.press(&["BackSpace"]);
    harness.wait_in(None);
    harness.press(&["Down", "Return"]);
    harness.wait_in(Some("b"));
    harness.assert_fresh("b, first visit");
    harness.arrange(14, 12.0, 2);
    harness.assert_view("b before leaving", "f016.txt", 12.0);
    harness.press(&["BackSpace"]);
    harness.wait_in(None);
    harness.press(&["Up", "Return"]);
    harness.wait_in(Some("a"));
    harness.assert_fresh("a, left before b");

    // Back over every step: each entry shows what it showed when it was left.
    harness.press(&["Alt_L+Left"]);
    harness.wait_in(None);
    harness.press(&["Alt_L+Left"]);
    harness.wait_in(Some("b"));
    harness.assert_view("back to b", "f016.txt", 12.0);
    harness.press(&["Alt_L+Left"]);
    harness.wait_in(None);
    harness.press(&["Alt_L+Left"]);
    harness.wait_in(Some("a"));
    harness.assert_view("back to a", "f033.txt", 25.0);
    // Forward again.
    harness.press(&["Alt_L+Right"]);
    harness.wait_in(None);
    harness.press(&["Alt_L+Right"]);
    harness.wait_in(Some("b"));
    harness.assert_view("forward to b", "f016.txt", 12.0);
}

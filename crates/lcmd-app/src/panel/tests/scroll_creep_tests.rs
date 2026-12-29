//! GUI tests: moving the cursor with the arrow keys to a row that is fully in
//! view never moves the list; moving past the edge scrolls by the
//! least that shows the row whole. Details (column view) and Brief (grid).
//! Ignored: each must run in its own process on an isolated X11 display.

#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    fmt::Write as _,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Msg, Side};

use crate::window::{LcmdWindow, WindowOptions};

/// Enough for the Brief grid (three columns) to scroll by more than twelve
/// rows plus a page whatever the row height and window size: on Windows a row
/// is 38 px and a 900 px window shows 19 of them, so 60 entries (21 rows) left
/// no room to scroll to the test's start position.
const ENTRIES: usize = 240;

struct Harness {
    window: LcmdWindow,
    _app: libadwaita::Application,
}

impl Harness {
    fn new(id: &str, mode: &str) -> Self {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = libadwaita::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let root: PathBuf = directory.join("root");
        let other = directory.join("other");
        std::fs::create_dir_all(&root).unwrap();
        for index in 0..ENTRIES {
            std::fs::write(root.join(format!("f{index:03}.txt")), "x").unwrap();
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
        window.set_default_size(1100, 900);
        window.present();
        let harness = Self { window, _app: app };
        harness.wait("listing", &|| {
            harness.window.panel(Side::Left).entries().len() >= ENTRIES
        });
        if mode != "full" {
            harness.window.dispatch(Msg::SetViewMode(mode.into()));
            harness.wait("the view mode", &|| {
                harness.window.panel(Side::Left).is_brief()
            });
            harness.pump(Duration::from_millis(1500));
        }
        harness.pump(Duration::from_millis(500));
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

    fn press(&self, key: &str) {
        let status = crate::tests::test_input::command("send_keys")
            .args([key])
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        self.pump(Duration::from_millis(120));
    }

    fn adjustment(&self) -> gtk::Adjustment {
        let panel = self.window.panel(Side::Left);
        if panel.is_brief() {
            panel.grid().vadjustment()
        } else {
            panel.view().vadjustment()
        }
        .expect("scrolls")
    }

    fn columns(&self) -> u32 {
        let panel = self.window.panel(Side::Left);
        if panel.is_brief() {
            u32::try_from(panel.grid_columns()).unwrap().max(1)
        } else {
            1
        }
    }

    fn row_height(&self) -> f64 {
        let n = self.window.panel(Side::Left).selection().n_items();
        self.adjustment().upper() / f64::from(n.div_ceil(self.columns()))
    }

    fn cursor(&self) -> u32 {
        self.window.panel(Side::Left).selection().selected()
    }

    /// The cursor's row lies whole inside the page.
    fn fully_visible(&self, position: u32) -> bool {
        let (row, value) = (self.row_height(), self.adjustment().value());
        let top = f64::from(position / self.columns()) * row;
        top >= value - 0.5 && top + row <= value + self.adjustment().page_size() + 0.5
    }

    /// Scrolls mid-way (not on a row boundary, as a wheel leaves it), puts the
    /// cursor on a fully visible row and gives the list the focus.
    fn start(&self) {
        let panel = self.window.panel(Side::Left);
        let adjustment = self.adjustment();
        let wanted = || 10.0 * self.row_height() + 7.0;
        self.wait("the list is laid out and scrolled", &|| {
            adjustment.set_value(wanted());
            (adjustment.value() - wanted()).abs() < 0.5
        });
        let columns = self.columns();
        panel.selection().set_selected(16 * columns);
        let list: gtk::Widget = if panel.is_brief() {
            panel.grid().upcast()
        } else {
            panel.view().upcast()
        };
        list.grab_focus();
        panel.focus_cursor_row();
        self.pump(Duration::from_millis(500));
        let focus = gtk::prelude::GtkWindowExt::focus(&self.window);
        assert!(
            focus
                .as_ref()
                .is_some_and(|focus| focus.is_ancestor(&list) || *focus == list),
            "focus is {:?}, mapped {} {}",
            focus.map(|f| f.type_().name()),
            list.is_mapped(),
            list.is_visible()
        );
        self.pump(Duration::from_millis(300));
        adjustment.set_value(wanted());
        self.pump(Duration::from_millis(300));
        assert!(self.fully_visible(self.cursor()), "start row is in view");
    }

    /// Walks the cursor with `key` through the fully visible rows, then past
    /// the edge: inside the page the value never changes, past it the row is
    /// brought in whole by at most one row.
    fn walk(&self, key: &str) {
        let adjustment = self.adjustment();
        let row = self.row_height();
        let step = self.columns();
        let mut inside = 0;
        let mut trace = String::new();
        for _ in 0..40 {
            let before = (self.cursor(), adjustment.value());

            self.press(key);
            let (cursor, value) = (self.cursor(), adjustment.value());
            let _ = write!(
                trace,
                " | {key}: {} -> {cursor}, value {:.3} -> {value:.3}, page {}, row {row}",
                before.0,
                before.1,
                adjustment.page_size()
            );
            assert_ne!(cursor, before.0, "{key}: the cursor moved");
            assert!(
                self.fully_visible(cursor),
                "{key}: row {cursor} not whole at {value} (row height {row})"
            );
            if self.fully_visible_at(cursor, before.1) {
                inside += 1;
                assert!(
                    (value - before.1).abs() < 0.01,
                    "{key}: the list crept from {} to {value} moving to row {cursor}",
                    before.1
                );
            } else {
                assert!(
                    (value - before.1).abs() <= row + 1.0,
                    "{key}: scrolled {} to {value} for one row of {row}",
                    before.1
                );
                if inside >= 3 {
                    break;
                }
            }
            if (key == "Down"
                && cursor + step >= self.window.panel(Side::Left).selection().n_items())
                || (key == "Up" && cursor < step)
            {
                break;
            }
        }
        assert!(
            inside >= 3,
            "{key}: only {inside} steps inside the page{trace}"
        );
    }

    fn fully_visible_at(&self, position: u32, value: f64) -> bool {
        let row = self.row_height();
        let top = f64::from(position / self.columns()) * row;
        top >= value - 0.5 && top + row <= value + self.adjustment().page_size() + 0.5
    }
}

fn creep(id: &str, mode: &str) {
    let harness = Harness::new(id, mode);
    harness.start();
    for key in ["Up", "Down", "Up", "Down"] {
        harness.walk(key);
        // Back inside the page for the other direction.
        harness.start();
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn cursor_moves_inside_the_page_do_not_scroll_the_details_list() {
    creep("scrollcreepfull", "full");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn cursor_moves_inside_the_page_do_not_scroll_the_brief_grid() {
    creep("scrollcreepbrief", "brief");
}

//! GUI tests: going back to (or up into) a folder shows it scrolled as it was
//! when it was left, with the cursor on the same entry and a whole first row.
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
use lcmd_core::{AppState, ConfigStore, ListingCache, Location, Msg, Side};

use crate::window::{LcmdWindow, WindowOptions};

fn labels_text(widget: &gtk::Widget, out: &mut String) {
    if let Some(label) = widget.downcast_ref::<gtk::Label>()
        && label.is_mapped()
    {
        out.push_str(&label.text());
        out.push(' ');
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        labels_text(&current, out);
        child = current.next_sibling();
    }
}

const FOLDERS: usize = 200;
const FILES: usize = 100;
/// The folder entered and the row (model position) at the top when leaving.
const ENTERED: usize = 105;
const TOP_ROW: usize = 100;
const TOP_ROW_F: f64 = 100.0;

struct Harness {
    window: LcmdWindow,
    root: PathBuf,
    _app: libadwaita::Application,
}

impl Harness {
    fn new(id: &str, cache: bool) -> Self {
        Self::sized(id, cache, FOLDERS, FILES)
    }

    fn sized(id: &str, cache: bool, folders: usize, files: usize) -> Self {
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
        for index in 0..folders {
            let folder = root.join(format!("d{index:03}"));
            std::fs::create_dir_all(folder.join("sub")).unwrap();
            for file in 0..6 {
                std::fs::write(folder.join(format!("g{file}.txt")), "x").unwrap();
            }
        }
        for index in 0..files {
            std::fs::write(root.join(format!("f{index:03}.txt")), "x").unwrap();
        }
        std::fs::create_dir_all(&other).unwrap();
        std::fs::create_dir_all(directory.join("config")).unwrap();
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        let mut state = AppState::new(Location::local(&root), Location::local(&other));
        if !cache {
            state.listing_cache = ListingCache::with_limits(0, 0);
        }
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
        window.present();
        let harness = Self {
            window,
            root,
            _app: app,
        };
        harness.wait("listing", &|| {
            harness.window.panel(Side::Left).entries().len() >= folders + files
        });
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
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}: {:?}",
                self.cursor_name()
            );
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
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

    /// Scrolls so row `TOP_ROW` is at the top (a few pixels off, as a wheel
    /// would leave it) and puts the cursor on the entered folder.
    fn scroll_and_place_cursor(&self) {
        // The list is high enough to scroll once it has been laid out; until
        // then a value is clamped to the height of the view.
        let adjustment = self.adjustment();
        let wanted = || TOP_ROW_F * self.row_height() + 7.0;
        self.wait("the list is laid out and scrolled", &|| {
            adjustment.set_value(wanted());
            (adjustment.value() - wanted()).abs() < 0.5
        });
        // Row 0 is the parent row.
        self.window
            .panel(Side::Left)
            .selection()
            .set_selected(u32::try_from(ENTERED).unwrap() + 1);
        self.wait("the cursor", &|| {
            self.cursor_name().as_deref() == Some(format!("d{ENTERED:03}").as_str())
        });
    }

    fn assert_restored(&self, what: &str) {
        self.wait("the folder again", &|| {
            self.window.location(Side::Left) == Location::local(&self.root)
                && self.window.panel(Side::Left).entries().len() >= FOLDERS + FILES
        });
        self.wait("the scroll position", &|| {
            (self.adjustment().value() - TOP_ROW_F * self.row_height()).abs() < 1.0
        });
        // ... and it stays there.
        self.pump(Duration::from_millis(300));
        let row = self.row_height();
        let value = self.adjustment().value();
        assert!(
            (value - TOP_ROW_F * row).abs() < 1.0,
            "{what}: scrolled to {value}, expected row {TOP_ROW} ({}) at the top",
            TOP_ROW_F * row
        );
        // The first visible row is whole.
        assert!(
            (value / row - (value / row).round()).abs() < 0.02,
            "{what}: first row is cut at {value} (row height {row})"
        );
        assert_eq!(
            self.cursor_name().as_deref(),
            Some(format!("d{ENTERED:03}").as_str()),
            "{what}: cursor"
        );
    }

    /// The text of the row that has the keyboard focus.
    fn focused_row(&self) -> String {
        let Some(focus) = gtk::prelude::GtkWindowExt::focus(&self.window) else {
            return String::from("<no focus>");
        };
        let mut text = String::new();
        labels_text(&focus, &mut text);
        if text.is_empty() {
            return format!("<{}>", focus.type_().name());
        }
        text
    }

    /// Gives the list the keyboard focus, on the cursor row.
    fn focus_list(&self) {
        self.window.panel(Side::Left).view().grab_focus();
        self.wait("the list has focus", &|| {
            self.window.panel(Side::Left).list_has_focus()
        });
        self.window
            .panel(Side::Left)
            .selection()
            .set_selected(u32::try_from(ENTERED).unwrap() + 1);
        self.pump(Duration::from_millis(300));
    }

    fn assert_focus_on_cursor(&self, what: &str) {
        let cursor = format!("d{ENTERED:03}");
        self.wait("the cursor row", &|| {
            self.cursor_name().as_deref() == Some(cursor.as_str())
        });
        self.pump(Duration::from_millis(300));
        let row = self.focused_row();
        assert!(
            row.split_whitespace().next() == Some(cursor.as_str()),
            "{what}: focus frame on {row:?}, cursor on {cursor:?}"
        );
    }

    fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        self.pump(Duration::from_millis(50));
    }

    /// Enter and go back at once, before the listing of the folder is read.
    fn enter_and_back(&self, back: Msg) {
        self.window.dispatch(Msg::Navigate(Location::local(
            self.root.join(format!("d{ENTERED:03}")),
        )));
        self.window.dispatch(back);
    }

    fn enter(&self) {
        self.window.dispatch(Msg::Navigate(Location::local(
            self.root.join(format!("d{ENTERED:03}")),
        )));
        self.wait("inside", &|| {
            self.window.location(Side::Left) != Location::local(&self.root)
        });
        self.pump(Duration::from_millis(400));
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn back_restores_scroll_and_cursor_with_the_listing_cache() {
    let harness = Harness::new("backscrollcache", true);
    harness.scroll_and_place_cursor();
    harness.enter();
    harness.window.dispatch(Msg::HistoryBack);
    harness.assert_restored("back, cached");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn back_restores_scroll_and_cursor_without_the_listing_cache() {
    let harness = Harness::new("backscrollplain", false);
    harness.scroll_and_place_cursor();
    harness.enter();
    harness.window.dispatch(Msg::HistoryBack);
    harness.assert_restored("back, uncached");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn up_restores_scroll_and_cursor() {
    let harness = Harness::new("backscrollup", true);
    harness.scroll_and_place_cursor();
    harness.enter();
    harness.window.dispatch(Msg::GoParent);
    harness.assert_restored("up");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn back_keeps_focus_on_cursor_cached() {
    let harness = Harness::new("backfocuscached", true);
    harness.scroll_and_place_cursor();
    harness.focus_list();
    harness.enter_and_back(Msg::HistoryBack);
    harness.wait("the folder again", &|| {
        harness.window.location(Side::Left) == Location::local(&harness.root)
            && harness.window.panel(Side::Left).entries().len() >= FOLDERS + FILES
    });
    harness.assert_focus_on_cursor("back");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn back_keeps_focus_on_cursor_plain() {
    let harness = Harness::new("backfocusplain", false);
    harness.scroll_and_place_cursor();
    harness.focus_list();
    harness.enter_and_back(Msg::HistoryBack);
    harness.wait("the folder again", &|| {
        harness.window.location(Side::Left) == Location::local(&harness.root)
            && harness.window.panel(Side::Left).entries().len() >= FOLDERS + FILES
    });
    harness.assert_focus_on_cursor("back");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn back_keeps_focus_on_cursor_cached_slow() {
    let harness = Harness::new("backfocuscached_slow", true);
    harness.scroll_and_place_cursor();
    harness.focus_list();
    harness.enter();
    harness.window.dispatch(Msg::HistoryBack);
    harness.assert_restored("back");
    harness.assert_focus_on_cursor("back");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn back_keeps_focus_on_cursor_plain_slow() {
    let harness = Harness::new("backfocusplain_slow", false);
    harness.scroll_and_place_cursor();
    harness.focus_list();
    harness.enter();
    harness.window.dispatch(Msg::HistoryBack);
    harness.assert_restored("back");
    harness.assert_focus_on_cursor("back");
}

/// The user's sequence: Enter and Back as quick key presses, the cursor on
/// row `row` (a model position), the list scrolled or not.
fn quick_keys(id: &str, cache: bool, scrolled: bool, row: u32, wait_between: bool) {
    let harness = Harness::new(id, cache);
    if scrolled {
        harness.scroll_and_place_cursor();
    }
    harness.focus_list();
    if row == 0 {
        // As the user does it: arrow keys from the top.
        harness.press(&[
            "Down", "Down", "Down", "Down", "Down", "Down", "Down", "Down",
        ]);
        harness.pump(Duration::from_millis(300));
    } else {
        harness
            .window
            .panel(Side::Left)
            .selection()
            .set_selected(row);
        harness.pump(Duration::from_millis(300));
    }
    let name = harness.cursor_name().expect("cursor");
    if wait_between {
        harness.press(&["Return"]);
        harness.wait("inside", &|| {
            harness.window.location(Side::Left) != Location::local(&harness.root)
        });
        harness.pump(Duration::from_millis(300));
        harness.press(&["BackSpace"]);
    } else {
        harness.press(&["Return", "BackSpace"]);
    }
    harness.wait("the folder again", &|| {
        harness.window.location(Side::Left) == Location::local(&harness.root)
            && harness.window.panel(Side::Left).entries().len() >= FOLDERS + FILES
    });
    harness.pump(Duration::from_millis(500));
    assert_eq!(harness.cursor_name().as_deref(), Some(name.as_str()));
    let focused = harness.focused_row();
    assert_eq!(
        focused.split_whitespace().next(),
        Some(name.as_str()),
        "focus frame on {focused:?}, cursor on {name:?}"
    );
    // The next Down key moves from the cursor row.
    harness.press(&["Down"]);
    harness.pump(Duration::from_millis(300));
    let after = harness.cursor_name().expect("cursor");
    let focused = harness.focused_row();
    assert_eq!(focused.split_whitespace().next(), Some(after.as_str()));
    assert!(after > name, "Down moved from {name:?} to {after:?}");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn quick_keys_keep_focus_top_cached() {
    quick_keys("qkeystop_cached", true, false, 3, false);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn quick_keys_keep_focus_top_plain() {
    quick_keys("qkeystop_plain", false, false, 3, false);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn quick_keys_keep_focus_far_cached() {
    quick_keys("qkeysfar_cached", true, true, 106, false);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn quick_keys_keep_focus_far_plain() {
    quick_keys("qkeysfar_plain", false, true, 106, false);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn quick_keys_keep_focus_top_cached_slow() {
    quick_keys("qkeystop_cached_slow", true, false, 3, true);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn quick_keys_keep_focus_far_plain_slow() {
    quick_keys("qkeysfar_plain_slow", false, true, 106, true);
}

/// A folder that fits in the window never scrolls: the focus frame still
/// follows the cursor when it is shown again.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn back_keeps_focus_on_cursor_in_a_small_folder() {
    let harness = Harness::sized("backfocussmall", false, 10, 5);
    harness.focus_list();
    harness.window.panel(Side::Left).selection().set_selected(5);
    harness.pump(Duration::from_millis(300));
    let name = harness.cursor_name().expect("cursor");
    harness
        .window
        .dispatch(Msg::Navigate(Location::local(harness.root.join(&name))));
    harness.wait("inside", &|| {
        harness.window.location(Side::Left) != Location::local(&harness.root)
    });
    harness.pump(Duration::from_millis(400));
    harness.window.dispatch(Msg::HistoryBack);
    harness.wait("the folder again", &|| {
        harness.window.location(Side::Left) == Location::local(&harness.root)
            && harness.window.panel(Side::Left).entries().len() >= 15
    });
    harness.pump(Duration::from_millis(500));
    assert_eq!(harness.cursor_name().as_deref(), Some(name.as_str()));
    let focused = harness.focused_row();
    assert_eq!(
        focused.split_whitespace().next(),
        Some(name.as_str()),
        "focus frame on {focused:?}, cursor on {name:?}"
    );
    // The next Down key follows the cursor row.
    harness.press(&["Down"]);
    harness.pump(Duration::from_millis(300));
    let after = harness.focused_row();
    assert_eq!(
        Some(after.split_whitespace().next()),
        Some(harness.cursor_name().as_deref())
    );
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn quick_keys_keep_focus_after_arrow_keys_cached() {
    quick_keys("qkeysarrowc", true, false, 0, false);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn quick_keys_keep_focus_after_arrow_keys_plain() {
    quick_keys("qkeysarrowp", false, false, 0, false);
}

/// The folder left is a symbolic link to a folder with entries (the user's
/// report).
#[cfg(unix)]
fn link_roundtrip(id: &str, cache: bool, keys: bool) {
    let harness = Harness::sized(id, cache, 30, 30);
    let target = harness.root.parent().unwrap().join("target");
    std::fs::create_dir_all(&target).unwrap();
    for index in 0..40 {
        std::fs::write(target.join(format!("t{index}")), "x").unwrap();
    }
    std::os::unix::fs::symlink(&target, harness.root.join("d010-link")).unwrap();
    harness.wait("the link is listed", &|| {
        harness
            .window
            .panel(Side::Left)
            .entries()
            .iter()
            .any(|entry| entry.name.to_string_lossy() == "d010-link")
    });
    harness.focus_list();
    let position = harness
        .window
        .panel(Side::Left)
        .entries()
        .iter()
        .position(|entry| entry.name.to_string_lossy() == "d010-link")
        .unwrap();
    harness
        .window
        .panel(Side::Left)
        .selection()
        .set_selected(u32::try_from(position + 1).unwrap());
    harness.pump(Duration::from_millis(300));
    if keys {
        harness.press(&["Return", "BackSpace"]);
    } else {
        harness.window.dispatch(Msg::Navigate(Location::local(
            harness.root.join("d010-link"),
        )));
        harness.window.dispatch(Msg::HistoryBack);
    }
    harness.wait("the folder again", &|| {
        harness.window.location(Side::Left) == Location::local(&harness.root)
            && harness.window.panel(Side::Left).entries().len() >= 61
    });
    harness.pump(Duration::from_millis(700));
    assert_eq!(harness.cursor_name().as_deref(), Some("d010-link"));
    let focused = harness.focused_row();
    assert_eq!(
        focused.split_whitespace().next(),
        Some("d010-link"),
        "focus frame on {focused:?}"
    );
}

#[test]
#[cfg(unix)]
#[ignore = "requires a graphical display; run in its own process"]
fn back_from_a_link_keeps_focus_keys_plain() {
    link_roundtrip("linkkp", false, true);
}

#[test]
#[cfg(unix)]
#[ignore = "requires a graphical display; run in its own process"]
fn back_from_a_link_keeps_focus_msgs_plain() {
    link_roundtrip("linkmp", false, false);
}

#[test]
#[cfg(unix)]
#[ignore = "requires a graphical display; run in its own process"]
fn back_from_a_link_keeps_focus_keys_cached() {
    link_roundtrip("linkkc", true, true);
}

/// The arrow-key round trip: Right enters the folder under the cursor, Left (on
/// the parent row) goes back. The focus frame must be on the cursor row as
/// soon as the parent is shown, not later.
fn arrow_roundtrip(id: &str, cache: bool, folders: usize, files: usize, row: u32, git: bool) {
    let harness = Harness::sized(id, cache, folders, files);
    if git {
        // Every folder is a repository: their status arrives some time after
        // the listing (the user's folders are repositories).
        for index in 0..folders {
            let folder = harness.root.join(format!("d{index:03}"));
            let run = |args: &[&str]| {
                let status = std::process::Command::new("git")
                    .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                    .args(args)
                    .current_dir(&folder)
                    .stdout(std::process::Stdio::null())
                    .status()
                    .expect("git");
                assert!(status.success());
            };
            run(&["init", "-q"]);
            run(&["add", "."]);
            run(&["commit", "-qm", "i"]);
            std::fs::write(folder.join("new.txt"), "n").unwrap();
        }
        harness.window.dispatch(Msg::Refresh);
        harness.pump(Duration::from_millis(500));
    }
    harness.focus_list();
    harness
        .window
        .panel(Side::Left)
        .selection()
        .set_selected(row);
    harness.pump(Duration::from_millis(300));
    let name = harness.cursor_name().expect("cursor");
    let total = folders + files;
    for round in 0..2 {
        harness.press(&["Right"]);
        harness.wait("inside", &|| {
            harness.window.location(Side::Left) != Location::local(&harness.root)
        });
        harness.wait("the subfolder listing", &|| {
            harness.window.panel(Side::Left).selection().selected() == 0
        });
        harness.pump(Duration::from_millis(300));
        harness.press(&["Left"]);
        harness.wait("the folder again", &|| {
            harness.window.location(Side::Left) == Location::local(&harness.root)
                && harness.window.panel(Side::Left).entries().len() >= total
        });
        harness.pump(Duration::from_millis(100));
        assert_eq!(harness.cursor_name().as_deref(), Some(name.as_str()));
        let focused = harness.focused_row();
        assert_eq!(
            focused.split_whitespace().next(),
            Some(name.as_str()),
            "round {round}: focus frame on {focused:?}, cursor on {name:?}"
        );
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn arrow_keys_keep_focus_small_plain() {
    arrow_roundtrip("arrowfsp", false, 10, 5, 5, false);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn arrow_keys_keep_focus_small_cached() {
    arrow_roundtrip("arrowfsc", true, 10, 5, 5, false);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn arrow_keys_keep_focus_big_plain() {
    arrow_roundtrip("arrowfbp", false, 200, 100, 106, false);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn arrow_keys_keep_focus_in_git_repositories() {
    arrow_roundtrip("arrowfgit", false, 17, 0, 14, true);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn arrow_keys_keep_focus_when_the_folder_fits_plain() {
    arrow_roundtrip("arrowffp", false, 5, 3, 3, false);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn arrow_keys_keep_focus_when_the_folder_fits_cached() {
    arrow_roundtrip("arrowffc", true, 5, 3, 3, false);
}

impl Harness {
    /// The first row (as a fraction of a row) at the top of the list, and
    /// whether the cursor row is wholly inside the viewport.
    fn view_state(&self) -> (f64, bool) {
        let adjustment = self.adjustment();
        let row = self.row_height();
        let cursor = f64::from(self.window.panel(Side::Left).selection().selected()) * row;
        let value = adjustment.value();
        (
            value / row,
            cursor >= value - 0.5 && cursor + row <= value + adjustment.page_size() + 0.5,
        )
    }
}

/// As reported: only arrow keys. Down to a folder in the
/// middle of a long list (and a few Up), Right to enter it, Left to go back:
/// the list shows the same rows with the cursor on the same row.
fn arrows_enter_and_back(id: &str, cache: bool, downs: usize, ups: usize, wait_between: bool) {
    let harness = Harness::new(id, cache);
    // The folder entered is big: its listing takes a while to read.
    let big = harness.root.join(format!("d{:03}", downs - ups - 1));
    for index in 0..3000 {
        std::fs::write(big.join(format!("big{index}.txt")), "x").unwrap();
    }
    harness.focus_list();
    harness.window.panel(Side::Left).selection().set_selected(0);
    harness.pump(Duration::from_millis(300));
    let mut keys = vec!["Down"; downs];
    keys.extend(vec!["Up"; ups]);
    harness.press(&keys);
    harness.pump(Duration::from_millis(500));
    let name = harness.cursor_name().expect("cursor");
    let (top, visible) = harness.view_state();
    assert!(visible, "before: cursor row not in view");
    harness.press(&["Right"]);
    harness.wait("inside", &|| {
        harness.window.location(Side::Left) != Location::local(&harness.root)
    });
    if wait_between {
        harness.pump(Duration::from_millis(500));
    }
    harness.press(&["Left"]);
    harness.wait("the folder again", &|| {
        harness.window.location(Side::Left) == Location::local(&harness.root)
            && harness.window.panel(Side::Left).entries().len() >= FOLDERS + FILES
    });
    harness.pump(Duration::from_millis(800));
    assert_eq!(harness.cursor_name().as_deref(), Some(name.as_str()));
    let (after, visible) = harness.view_state();
    assert!(
        visible,
        "after: cursor row not in view (top {after}, was {top})"
    );
    // The first row is put back whole: within a row of where it was.
    assert!(
        (after - top).abs() < 1.0,
        "after: first row {after}, was {top}"
    );
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn arrows_back_keep_the_view_cached() {
    arrows_enter_and_back("arrowbackcached", true, 70, 4, true);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn arrows_back_keep_the_view_plain() {
    arrows_enter_and_back("arrowbackplain", false, 70, 4, true);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn arrows_back_keep_the_view_cached_quick() {
    arrows_enter_and_back("arrowbackquick", true, 70, 4, false);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn arrows_back_keep_the_view_at_the_bottom_edge() {
    arrows_enter_and_back("arrowbackedge", true, 70, 0, true);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn arrows_back_keep_the_view_far_down() {
    arrows_enter_and_back("arrowbackfar", true, 150, 3, true);
}

/// Entries of the folders of the multi-level tests; the one entered is the 71st.
const LEVEL_ENTRIES: usize = 150;
const LEVEL_DOWNS: usize = 71;

/// Where the panel stood when the test left a level.
struct Seen {
    location: Location,
    cursor: String,
    top: f64,
}

impl Harness {
    fn seen(&self) -> Seen {
        let (top, visible) = self.view_state();
        assert!(visible, "the cursor row is not in view before leaving");
        Seen {
            location: self.window.location(Side::Left),
            cursor: self.cursor_name().expect("cursor"),
            top,
        }
    }

    /// Puts row `first` (a model position) at the top, a few pixels off as a
    /// wheel leaves it, and the cursor on row `cursor`; the list has the focus.
    fn place(&self, first: usize, cursor: u32) {
        let adjustment = self.adjustment();
        #[allow(clippy::cast_precision_loss)]
        let wanted = || first as f64 * self.row_height() + 7.0;
        self.wait("the list is laid out and scrolled", &|| {
            adjustment.set_value(wanted());
            (adjustment.value() - wanted()).abs() < 0.5
        });
        self.window.panel(Side::Left).view().grab_focus();
        self.wait("the list has focus", &|| {
            self.window.panel(Side::Left).list_has_focus()
        });
        self.window
            .panel(Side::Left)
            .selection()
            .set_selected(cursor);
        self.pump(Duration::from_millis(400));
    }

    /// Right into the entry under the cursor `steps.len()` times (Down keys
    /// first in every folder but the last), then `back` that many times; each
    /// folder must show the rows and the cursor it had when it was left.
    fn arrows_deep_and_back(&self, steps: &[usize], back: &[&str]) {
        let mut seen = vec![self.seen()];
        for (index, minimum) in steps.iter().enumerate() {
            let before = seen[index].location.clone();
            self.press(&["Right"]);
            self.wait("inside", &|| self.window.location(Side::Left) != before);
            self.wait("the listing", &|| {
                self.window.panel(Side::Left).selection().selected() == 0
                    && self.window.panel(Side::Left).entries().len() >= *minimum
            });
            self.pump(Duration::from_millis(400));
            if index + 1 < steps.len() {
                self.press(&vec!["Down"; LEVEL_DOWNS]);
                self.pump(Duration::from_millis(500));
                seen.push(self.seen());
            }
        }
        for (level, target) in seen.iter().enumerate().rev() {
            self.press(back);
            self.wait("the folder above", &|| {
                self.window.location(Side::Left) == target.location
            });
            self.pump(Duration::from_millis(1000));
            let (top, visible) = self.view_state();
            assert_eq!(
                self.cursor_name().as_deref(),
                Some(target.cursor.as_str()),
                "level {level}: cursor"
            );
            assert!(visible, "level {level}: cursor row not in view (top {top})");
            assert!(
                (top - target.top).abs() < 1.0,
                "level {level}: first row {top}, was {}",
                target.top
            );
        }
    }
}

/// `depth` folders below the one scrolled, each with `LEVEL_ENTRIES` folders.
fn deep_roundtrip(id: &str, cache: bool, depth: usize, back: &[&str]) {
    let harness = Harness::new(id, cache);
    let mut path = harness.root.join(format!("d{ENTERED:03}"));
    for level in 0..depth {
        for index in 0..LEVEL_ENTRIES {
            std::fs::create_dir_all(path.join(format!("n{index:03}"))).unwrap();
        }
        if level + 1 < depth {
            path = path.join(format!("n{:03}", LEVEL_DOWNS - 1));
        }
    }
    harness.scroll_and_place_cursor();
    harness.window.panel(Side::Left).view().grab_focus();
    harness.wait("the list has focus", &|| {
        harness.window.panel(Side::Left).list_has_focus()
    });
    harness.pump(Duration::from_millis(300));
    harness.arrows_deep_and_back(&vec![LEVEL_ENTRIES; depth], back);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn two_levels_back_restore_each_view_with_left() {
    deep_roundtrip("deep2left", true, 2, &["Left"]);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn two_levels_back_restore_each_view_plain() {
    deep_roundtrip("deep2plain", false, 2, &["Left"]);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn three_levels_back_restore_each_view_with_left() {
    deep_roundtrip("deep3left", true, 3, &["Left"]);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn two_levels_back_restore_each_view_with_backspace() {
    deep_roundtrip("deep2bs", true, 2, &["BackSpace"]);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn two_levels_back_restore_each_view_with_alt_left() {
    deep_roundtrip("deep2alt", true, 2, &["Alt_L+Left"]);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn two_levels_back_restore_each_view_with_ctrl_page_up() {
    deep_roundtrip("deep2pgup", true, 2, &["Control_L+Page_Up"]);
}

/// The user's report: a folder, a ZIP in it, a folder in the ZIP; back to
/// the ZIP's root and out of the ZIP.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn leaving_a_zip_restores_the_folder_view() {
    let harness = Harness::sized("deepzip", true, 20, 300);
    let mut members: Vec<(String, &str)> = (0..LEVEL_ENTRIES)
        .map(|index| (format!("n{index:03}/x.txt"), "x"))
        .collect();
    members.extend((0..LEVEL_ENTRIES).map(|index| (format!("n070/p{index:03}.txt"), "x")));
    let members: Vec<(&str, &str)> = members.iter().map(|(n, c)| (n.as_str(), *c)).collect();
    crate::tests::test_input::write_zip(&harness.root.join("f150.zip"), &members);
    harness.window.dispatch(Msg::Refresh);
    harness.wait("the zip is listed", &|| {
        harness.window.panel(Side::Left).entries().len() >= 321
    });
    let row = harness
        .window
        .panel(Side::Left)
        .entries()
        .iter()
        .position(|entry| entry.name.to_string_lossy() == "f150.zip")
        .unwrap()
        + 1;
    harness.place(row - 8, u32::try_from(row).unwrap());
    harness.arrows_deep_and_back(&[LEVEL_ENTRIES, LEVEL_ENTRIES], &["Left"]);
}

/// Leaves a ZIP and looks at every frame that is painted: the cursor and the
/// focus frame are on the ZIP or, until it is listed, on no row at all.
fn no_frame_shows_another_row(id: &str, cache: bool, entries: (usize, usize), brief: bool) {
    let harness = Harness::sized(id, cache, entries.0, entries.1);
    crate::tests::test_input::write_zip(&harness.root.join("e.zip"), &[("inside.txt", "x")]);
    harness.window.dispatch(Msg::Refresh);
    let position = || {
        let entries = harness.window.panel(Side::Left).entries();
        entries.iter().position(|entry| entry.name == "e.zip")
    };
    harness.wait("the zip is listed", &|| position().is_some());
    if brief {
        harness.window.dispatch(Msg::SetViewMode("brief".into()));
    }
    harness.pump(Duration::from_millis(800));
    harness.window.focus_active_panel();
    let row = i64::try_from(position().unwrap()).unwrap() + 1;
    harness.window.move_selection(row, true);
    harness.pump(Duration::from_millis(400));
    assert!(harness.focused_row().starts_with("e.zip"), "before");
    harness.window.enter_archive();
    harness.wait("inside", &|| {
        harness.window.location(Side::Left) != Location::local(&harness.root)
            && harness.window.panel(Side::Left).entries().len() == 1
    });
    harness.pump(Duration::from_millis(300));

    let frames = Rc::new(RefCell::new(Vec::new()));
    let (weak, seen) = (harness.window.downgrade(), frames.clone());
    let clock = harness.window.frame_clock().unwrap();
    let handler = clock.connect_after_paint(move |_| {
        let Some(window) = weak.upgrade() else { return };
        let panel = window.panel(Side::Left);
        let mut focus = String::new();
        if let Some(widget) = gtk::prelude::GtkWindowExt::focus(&window) {
            labels_text(&widget, &mut focus);
        }
        seen.borrow_mut().push((
            panel.selection().selected() == gtk::INVALID_LIST_POSITION,
            panel.active_content().has_css_class("awaiting-cursor"),
            panel
                .selected_entry()
                .map(|entry| entry.name.to_string_lossy().into_owned()),
            focus,
        ));
    });
    harness.window.dispatch(Msg::GoParent);
    harness.pump(Duration::from_millis(700));
    clock.disconnect(handler);
    let frames = frames.borrow();
    assert!(!frames.is_empty(), "nothing was painted");
    for (index, (no_cursor, awaiting, cursor, focus)) in frames.iter().enumerate() {
        let on_zip = cursor.as_deref() == Some("e.zip") && focus.starts_with("e.zip");
        assert!(
            on_zip || (*no_cursor && *awaiting),
            "frame {index}: cursor {cursor:?}, focus {focus:?} of {frames:?}"
        );
    }
    let last = frames.last().unwrap();
    assert!(!last.1 && last.3.starts_with("e.zip"), "{last:?}");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn leaving_a_zip_never_shows_another_row_when_the_folder_fits() {
    no_frame_shows_another_row("zipframefits", true, (2, 2), false);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn leaving_a_zip_never_shows_another_row_when_the_folder_fits_plain() {
    no_frame_shows_another_row("zipframefitsplain", false, (2, 2), false);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn leaving_a_zip_never_shows_another_row_in_a_big_folder() {
    no_frame_shows_another_row("zipframebig", true, (200, 100), false);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn leaving_a_zip_never_shows_another_row_in_a_big_folder_plain() {
    no_frame_shows_another_row("zipframebigplain", false, (200, 100), false);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn leaving_a_zip_never_shows_another_row_in_brief_view_plain() {
    no_frame_shows_another_row("zipframebrief", false, (200, 100), true);
}

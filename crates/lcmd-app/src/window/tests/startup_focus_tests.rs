//! GUI tests of keyboard focus vs. the active panel right after startup.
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

struct Harness {
    window: LcmdWindow,
    left: PathBuf,
    right: PathBuf,
    _app: libadwaita::Application,
}

impl Harness {
    /// A freshly started window whose session said `active` was active.
    fn new(id: &str, active: Side) -> Self {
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
        for (root, tag) in [(&left, "l"), (&right, "r")] {
            std::fs::create_dir_all(root.join("aaa")).unwrap();
            std::fs::write(root.join("aaa").join(format!("inner-{tag}.txt")), "x").unwrap();
            std::fs::write(root.join("zzz.txt"), "x").unwrap();
            if id == "typeahead" {
                for name in ["my_a.txt", "my_b-1.txt", "my_b-2.txt"] {
                    std::fs::write(root.join(name), "x").unwrap();
                }
            }
            if id.starts_with("gridarrows") {
                for name in ["bbb.txt", "ccc.txt", "ddd.txt", "eee.txt", "fff.txt"] {
                    std::fs::write(root.join(name), "x").unwrap();
                }
            }
        }
        std::fs::create_dir_all(directory.join("config")).unwrap();
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        let mut state = AppState::new(Location::local(&left), Location::local(&right));
        state.active = active;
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
        window.set_default_size(1100, 800);
        window.present();
        let harness = Self {
            window,
            left,
            right,
            _app: app,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.wait("both listings", &|| {
            [Side::Left, Side::Right]
                .iter()
                .all(|side| harness.window.panel(*side).entries().len() >= 2)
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

    /// Real XTEST keys; nothing is focused or activated by the test itself.
    fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(300));
    }

    /// The side whose file list holds keyboard focus.
    fn focused_side(&self) -> Option<Side> {
        let focus = gtk::prelude::GtkWindowExt::focus(&self.window)?;
        [Side::Left, Side::Right].into_iter().find(|side| {
            let panel = self.window.panel(*side);
            let view: gtk::Widget = panel.view().upcast();
            let grid: gtk::Widget = panel.grid().upcast();
            focus == view || focus == grid || focus.is_ancestor(&view) || focus.is_ancestor(&grid)
        })
    }

    fn state(&self) -> String {
        format!(
            "active={:?} focus={:?} left={} right={}",
            self.window.active(),
            self.focused_side(),
            self.window.location(Side::Left),
            self.window.location(Side::Right),
        )
    }

    /// Down onto the first directory, then Right enters it.
    fn enter_directory_with_keys(&self, side: Side) {
        eprintln!("start: {}", self.state());
        self.press(&["Down"]);
        eprintln!("after Down: {}", self.state());
        let selected = self.window.panel(side).selected_entry();
        assert_eq!(
            selected
                .as_deref()
                .map(|e| e.name.to_string_lossy().into_owned()),
            Some("aaa".to_owned()),
            "Down moved the cursor in the wrong panel: {}",
            self.state()
        );
        self.press(&["Right"]);
        eprintln!("after Right: {}", self.state());
        let root = if side == Side::Left {
            &self.left
        } else {
            &self.right
        };
        assert_eq!(
            self.window.location(side),
            Location::local(root.join("aaa")),
            "{}",
            self.state()
        );
        assert_eq!(self.window.active(), side, "{}", self.state());
        assert_eq!(self.focused_side(), Some(side), "{}", self.state());
        let other = side.other();
        let other_root = if side == Side::Left {
            &self.right
        } else {
            &self.left
        };
        assert_eq!(self.window.location(other), Location::local(other_root));
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn right_arrow_enters_directory_when_right_panel_was_active() {
    let harness = Harness::new("startupfocusright", Side::Right);
    harness.enter_directory_with_keys(Side::Right);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn right_arrow_enters_directory_on_default_start() {
    let harness = Harness::new("startupfocusleft", Side::Left);
    harness.enter_directory_with_keys(Side::Left);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn tab_and_focus_follow_active_panel_right_after_start() {
    let harness = Harness::new("startupfocustab", Side::Right);
    assert_eq!(harness.window.active(), Side::Right);
    assert_eq!(
        harness.focused_side(),
        Some(Side::Right),
        "{}",
        harness.state()
    );
    harness.press(&["Tab"]);
    assert_eq!(harness.window.active(), Side::Left, "{}", harness.state());
    assert_eq!(
        harness.focused_side(),
        Some(Side::Left),
        "{}",
        harness.state()
    );
    harness.press(&["Tab"]);
    assert_eq!(harness.window.active(), Side::Right, "{}", harness.state());
    assert_eq!(
        harness.focused_side(),
        Some(Side::Right),
        "{}",
        harness.state()
    );
}

/// `--left`/`--right` make the left panel active although the session had the
/// right one: the keyboard focus goes with it.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn folders_given_at_startup_take_the_focus_to_their_panel() {
    use crate::launch::open::{Initial, Target, apply_cold};

    let harness = Harness::new("startupfocusargs", Side::Right);
    let initial = Initial::assign(
        Some(Target::dir(&harness.left)),
        Some(Target::dir(&harness.right)),
        Vec::new(),
    );
    apply_cold(&harness.window, &initial);
    Harness::pump(Duration::from_millis(300));
    harness.enter_directory_with_keys(Side::Left);
}

/// Opens the main menu with F9, enters the first sub-menu (Files) and presses
/// `closing` keys; afterwards the active panel must have focus and react to Down.
fn menu_close_returns_focus(id: &str, closing: &[&str]) {
    let harness = Harness::new(id, Side::Right);
    harness.press(&["F9"]);
    assert!(harness.window.main_menu_has_focus(), "menu did not open");
    harness.press(&["Return"]);
    assert!(
        harness.window.main_menu_has_focus(),
        "sub-menu did not open"
    );
    for key in closing {
        harness.press(&[key]);
    }
    assert!(
        !harness
            .window
            .main_menu_button()
            .popover()
            .unwrap()
            .is_visible(),
        "menu still open: {}",
        harness.state()
    );
    assert_eq!(
        harness.focused_side(),
        Some(Side::Right),
        "{}",
        harness.state()
    );
    harness.press(&["Down"]);
    assert_eq!(
        harness
            .window
            .panel(Side::Right)
            .selected_entry()
            .map(|e| e.name.to_string_lossy().into_owned()),
        Some("aaa".to_owned()),
        "Down did not move the cursor: {}",
        harness.state()
    );
}

/// Text of the focused menu item (a `GtkModelButton` has a `text` property).
fn focused_menu_item(harness: &Harness) -> String {
    let Some(focus) = gtk::prelude::GtkWindowExt::focus(&harness.window) else {
        return "<none>".to_owned();
    };
    if focus.has_property("text") {
        focus.property::<String>("text")
    } else {
        format!("<{}>", focus.type_().name())
    }
}

fn assert_first_menu_item(harness: &Harness, when: &str) {
    assert!(harness.window.main_menu_has_focus(), "{when}: menu closed");
    assert_eq!(focused_menu_item(harness), "Files", "{when}");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn f9_focuses_first_menu_item() {
    let harness = Harness::new("f9first", Side::Right);
    harness.press(&["F9"]);
    assert_first_menu_item(&harness, "first open");
    harness.press(&["Escape"]);
    harness.press(&["F9"]);
    assert_first_menu_item(&harness, "reopen after Escape");
    harness.press(&["Down", "Down", "Escape"]);
    harness.press(&["F9"]);
    assert_first_menu_item(&harness, "reopen after Down Down Escape");
    harness.press(&["Return", "Down", "Escape", "Escape"]);
    harness.press(&["F9"]);
    assert_first_menu_item(&harness, "reopen after sub-menu");
    harness.press(&["Down"]);
    assert_ne!(focused_menu_item(&harness), "Files", "Down must move");
    harness.press(&["Escape"]);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn escape_from_submenu_returns_focus_to_panel() {
    menu_close_returns_focus("menuescsub", &["Escape", "Escape"]);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn single_escape_in_top_level_menu_returns_focus_to_panel() {
    let harness = Harness::new("menuesctop", Side::Right);
    harness.press(&["F9"]);
    harness.press(&["Escape"]);
    assert_eq!(
        harness.focused_side(),
        Some(Side::Right),
        "{}",
        harness.state()
    );
    harness.press(&["Down"]);
    assert_eq!(
        harness
            .window
            .panel(Side::Right)
            .selected_entry()
            .map(|e| e.name.to_string_lossy().into_owned()),
        Some("aaa".to_owned()),
        "{}",
        harness.state()
    );
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn many_escapes_from_submenu_return_focus_to_panel() {
    menu_close_returns_focus("menuescmany", &["Escape", "Escape", "Escape"]);
}

/// Brief and Thumbnails: the arrows move to the visual neighbour of the
/// row-major grid and stop at its edges (no wrapping into the next row or column),
/// never change the directory, and Shift marks the items left behind.
fn grid_arrows_move_the_cursor(id: &str, mode: &str) {
    let harness = Harness::new(id, Side::Left);
    harness
        .window
        .dispatch(lcmd_core::Msg::SetViewMode(mode.into()));
    Harness::pump(Duration::from_millis(500));
    let panel = harness.window.panel(Side::Left);
    assert!(panel.is_brief(), "{mode} uses the grid");
    panel.grid().grab_focus();
    Harness::pump(Duration::from_millis(1500));
    let left = Location::local(&harness.left);
    // A cursor placed by the app (as after leaving a folder) must be the
    // starting point of the grid's own key navigation.
    assert!(panel.select_location(&Location::local(harness.left.join("aaa"))));
    panel.focus_cursor_row();
    Harness::pump(Duration::from_millis(300));
    // ".." aaa bbb ccc ddd eee fff zzz.
    let count = panel.selection().n_items() as usize;
    assert_eq!(count, 8);
    let columns = panel.grid_columns();
    assert!(columns >= 2, "{mode}: {columns} columns");
    let selected = || panel.selection().selected() as usize;
    // Right walks along the row and stops at its end.
    harness.press(&["Home"]);
    assert_eq!(selected(), 0);
    let mut trace = Vec::new();
    for _ in 0..=columns {
        harness.press(&["Right"]);
        trace.push(selected());
    }
    let row_end = (columns - 1).min(count - 1);
    let expected: Vec<usize> = (1..=columns + 1).map(|index| index.min(row_end)).collect();
    assert_eq!(trace, expected, "{mode}, {columns} columns");
    for _ in 0..=columns {
        harness.press(&["Left"]);
    }
    assert_eq!(selected(), 0, "Left stops at the row start");
    // Down stays in the column, Up goes back, both stop at the ends.
    harness.press(&["Down"]);
    assert_eq!(selected(), columns, "{mode}: Down is one row");
    harness.press(&["Up"]);
    assert_eq!(selected(), 0);
    harness.press(&["Up"]);
    assert_eq!(selected(), 0, "Up stops at the top");
    for _ in 0..count {
        harness.press(&["Down"]);
    }
    assert!(selected() + columns >= count, "Down reached the last row");
    harness.press(&["End"]);
    assert_eq!(selected(), count - 1);
    harness.press(&["Down"]);
    assert_eq!(selected(), count - 1, "Down stops at the last item");
    // Shift+Down on the last item toggles its mark; again unmarks it.
    let key = |index: u32| {
        panel
            .selection()
            .item(index)
            .and_downcast::<crate::panel::entry_object::EntryObject>()
            .and_then(|object| object.entry())
            .map(|entry| entry.key())
            .unwrap()
    };
    let last = key(7);
    let marked = || {
        harness
            .window
            .state_snapshot()
            .active_tab()
            .marks
            .contains(&last)
    };
    harness.press(&["Shift_L+Down"]);
    assert!(marked(), "{mode}: Shift+Down marks the last item");
    assert_eq!(selected(), count - 1);
    harness.press(&["Shift_L+Down"]);
    assert!(!marked());
    // Shift+Left marks the item the cursor leaves.
    harness.press(&["Shift_L+Left"]);
    assert!(marked(), "{mode}: Shift+Left marks the item it leaves");
    assert_eq!(selected(), count - 2);
    assert_eq!(harness.window.location(Side::Left), left);
    assert_eq!(
        harness.focused_side(),
        Some(Side::Left),
        "{}",
        harness.state()
    );
    // Backspace still goes to the parent.
    harness.press(&["BackSpace"]);
    harness.wait("parent", &|| harness.window.location(Side::Left) != left);
}

/// Full view: Shift+Down on the last row and Shift+Up on the first item toggle
/// that item's mark and the cursor stays.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn shift_arrows_toggle_the_edge_items_in_full_view() {
    let harness = Harness::new("shiftedge", Side::Left);
    harness
        .window
        .dispatch(lcmd_core::Msg::SetViewMode("full".into()));
    Harness::pump(Duration::from_millis(500));
    let panel = harness.window.panel(Side::Left);
    panel.view().grab_focus();
    Harness::pump(Duration::from_millis(500));
    let last = panel.selection().n_items() - 1;
    let entry_key = |index: u32| {
        panel
            .selection()
            .item(index)
            .and_downcast::<crate::panel::entry_object::EntryObject>()
            .and_then(|object| object.entry())
            .map(|entry| entry.key())
            .unwrap()
    };
    let last_key = entry_key(last);
    let first_key = entry_key(2);
    let marked = |key: &lcmd_core::EntryKey| {
        harness
            .window
            .state_snapshot()
            .active_tab()
            .marks
            .contains(key)
    };
    harness.press(&["End"]);
    harness.press(&["Shift_L+Down"]);
    assert!(marked(&last_key));
    assert_eq!(panel.selection().selected(), last);
    harness.press(&["Shift_L+Down"]);
    assert!(!marked(&last_key));
    // Shift+Up from the second row toggles the item it leaves and moves up.
    panel.selection().set_selected(2);
    harness.press(&["Shift_L+Up"]);
    assert!(marked(&first_key));
    assert_eq!(panel.selection().selected(), 1);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn left_right_move_in_brief_grid() {
    grid_arrows_move_the_cursor("gridarrowsbrief", "brief");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn left_right_move_in_thumbnail_grid() {
    grid_arrows_move_the_cursor("gridarrowsthumbs", "thumbnails");
}

/// A click on a part of a panel that takes no focus (the status line, the
/// space under the list) activates the panel: the keyboard focus, and with it
/// the focus ring, must follow.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_click_beside_the_list_moves_the_focus_to_the_clicked_panel() {
    let harness = Harness::new("clickfocus", Side::Right);
    assert_eq!(harness.focused_side(), Some(Side::Right));
    let panel = harness.window.panel(Side::Left);
    let controllers = panel.observe_controllers();
    let click = (0..controllers.n_items())
        .filter_map(|index| controllers.item(index).and_downcast::<gtk::GestureClick>())
        .find(|gesture| gesture.button() == 1)
        .expect("the panel takes clicks");
    click.emit_by_name::<()>("pressed", &[&1i32, &4f64, &4f64]);
    Harness::pump(Duration::from_millis(300));
    assert_eq!(harness.window.active(), Side::Left, "{}", harness.state());
    assert_eq!(
        harness.focused_side(),
        Some(Side::Left),
        "{}",
        harness.state()
    );
}

/// Names often hold an underscore or a hyphen: typing them must go on
/// searching, not leave them out of the name typed so far.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn typing_a_name_with_underscore_and_hyphen_finds_it() {
    let harness = Harness::new("typeahead", Side::Left);
    harness.press(&["m", "y", "Shift_L+minus", "b", "minus", "2"]);
    let selected = harness.window.panel(Side::Left).selected_entry();
    assert_eq!(
        selected.map(|entry| entry.name.to_string_lossy().into_owned()),
        Some("my_b-2.txt".to_owned())
    );
}

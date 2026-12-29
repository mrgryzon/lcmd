//! GUI tests that the cursor's background (the selection) and its focus frame
//! (the keyboard focus row of the list or grid) stay on the same row after
//! marking with the keyboard and after deleting items.
//! Ignored: each must run in its own process on an isolated X11 display.
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Msg, Side};
use libadwaita as adw;

use crate::window::{LcmdWindow, WindowOptions};

const NAMES: [&str; 5] = ["alpha", "beta", "gamma", "delta", "omega"];

struct Harness {
    window: LcmdWindow,
    root: PathBuf,
    _app: adw::Application,
}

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

impl Harness {
    fn new(id: &str, view: Option<&str>) -> Self {
        adw::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = adw::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let root = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let left = root.join("left");
        let right = root.join("right");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        for name in NAMES {
            std::fs::write(left.join(name), "x").unwrap();
        }
        std::fs::create_dir_all(root.join("config")).unwrap();
        let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&left), Location::local(&right)),
            WindowOptions {
                show_parent: true,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1100, 800);
        window.present();
        let h = Self {
            window,
            root,
            _app: app,
        };
        h.wait("window mapped", &|| h.window.is_mapped());
        h.wait("listing", &|| {
            h.window.panel(Side::Left).entries().len() >= NAMES.len()
        });
        if let Some(view) = view {
            gio::prelude::ActionGroupExt::activate_action(&h.window, view, None);
            h.wait(view, &|| match view {
                "brief" | "thumbnails" => h.window.panel(Side::Left).is_brief(),
                "miller" => h.window.panel(Side::Left).is_miller(),
                _ => true,
            });
        }
        Self::pump(Duration::from_millis(400));
        h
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

    fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(300));
    }

    fn cursor(&self) -> String {
        self.window
            .panel(Side::Left)
            .selected_entry()
            .map_or_else(String::new, |entry| {
                entry.name.to_string_lossy().into_owned()
            })
    }

    fn marked(&self) -> Vec<String> {
        let state = self.window.state_snapshot();
        let tab = state.panel(Side::Left).active_tab();
        let mut names: Vec<_> = tab
            .listing
            .entries
            .iter()
            .filter(|entry| tab.marks.contains(&entry.key()))
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// The text of the row that has the keyboard focus (all its labels).
    fn focused_row(&self) -> String {
        let Some(focus) = gtk::prelude::GtkWindowExt::focus(&self.window) else {
            return String::from("<no focus>");
        };
        if focus.is::<gtk::ColumnView>() || focus.is::<gtk::GridView>() {
            return String::from("<list itself>");
        }
        let mut text = String::new();
        labels_text(&focus, &mut text);
        if text.is_empty() {
            let chain = focus.type_().name();
            return format!("<{chain}>");
        }
        text
    }

    /// Asserts that the selection is on `name` and the focus frame is on its row.
    fn assert_cursor(&self, name: &str) {
        assert_eq!(
            self.cursor(),
            name,
            "selection (background); core cursor {:?}, marks {:?}",
            self.window
                .state_snapshot()
                .panel(Side::Left)
                .active_tab()
                .cursor,
            self.marked()
        );
        let row = self.focused_row();
        assert!(
            row.split_whitespace().next() == Some(name) || row.contains(&format!("{name} ")),
            "focus frame is on {row:?}, selection on {name:?}"
        );
        assert!(
            name == ".." || !row.starts_with(".. "),
            "focus frame jumped to the parent row: {row:?}"
        );
    }

    /// The focus frame is on the selected row, whatever that is.
    fn assert_in_sync(&self) {
        let cursor = self.cursor();
        if cursor.is_empty() {
            let row = self.focused_row();
            assert!(
                row.starts_with(".."),
                "focus frame on {row:?}, selection on the parent row"
            );
        } else {
            self.assert_cursor(&cursor);
        }
    }

    fn go_to(&self, name: &str) {
        let index = std::iter::once(String::from(".."))
            .chain(
                self.window
                    .panel(Side::Left)
                    .entries()
                    .iter()
                    .map(|entry| entry.name.to_string_lossy().into_owned()),
            )
            .position(|candidate| candidate == name)
            .expect("listed");
        self.window
            .move_selection(i64::try_from(index).unwrap(), true);
        Self::pump(Duration::from_millis(200));
        self.assert_cursor(name);
    }

    fn delete(&self, remaining: usize) {
        self.delete_with("delete-permanent", remaining);
    }

    fn delete_with(&self, action: &str, remaining: usize) {
        gio::prelude::ActionGroupExt::activate_action(&self.window, action, None);
        self.wait("confirmation", &|| {
            self.window.operations().test_alert().is_some()
        });
        let alert = self.window.operations().test_alert().unwrap();
        let response = if action == "delete" {
            "trash"
        } else {
            "delete"
        };
        alert.emit_by_name::<()>("response", &[&response]);
        alert.close();
        self.wait("job done", &|| self.window.operations().test_jobs_idle());
        self.wait("listing refreshed", &|| {
            self.window
                .state_snapshot()
                .panel(Side::Left)
                .active_tab()
                .listing
                .entries
                .len()
                == remaining
        });
        Self::pump(Duration::from_millis(500));
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.window.close();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn shift_at_the_ends(id: &str, view: Option<&str>) {
    let h = Harness::new(id, view);
    // Sorted by name: alpha, beta, delta, gamma, omega.
    h.go_to("omega");
    // A mark changes its row's object in place: the model does not change.
    let changes = Rc::new(std::cell::Cell::new(0));
    let counter = Rc::clone(&changes);
    h.window
        .panel(Side::Left)
        .selection()
        .connect_items_changed(move |_, p, r, a| {
            counter.set(counter.get() + 1);
            let _ = (p, r, a);
        });
    h.press(&["Shift_L+Down"]);
    assert_eq!(changes.get(), 0, "items-changed on a mark");
    assert_eq!(h.marked(), ["omega"], "the last row is marked");
    h.assert_cursor("omega");
    h.press(&["Shift_L+Down"]);
    assert_eq!(h.marked(), Vec::<String>::new(), "unmarked again");
    h.assert_cursor("omega");
    h.window.dispatch(Msg::ClearMarks);
    // Shift+Up on the first named row marks it; the cursor moves onto the
    // parent row (or stays in a grid), and the focus frame follows it.
    h.go_to("alpha");
    h.press(&["Shift_L+Up"]);
    assert_eq!(h.marked(), ["alpha"]);
    h.assert_in_sync();
    // On the first row itself Shift+Up changes nothing.
    h.window.move_selection(0, true);
    Harness::pump(Duration::from_millis(200));
    h.press(&["Shift_L+Up"]);
    assert_eq!(h.marked(), ["alpha"]);
    h.assert_in_sync();
}

/// Typing a letter jumps to a name far below the view: the list scrolls there
/// and the focus frame goes with the selection (F3 and F8 act on it).
fn type_to_search_out_of_view(id: &str, view: Option<&str>) {
    let h = Harness::new(id, view);
    let left = h.root.join("left");
    for index in 0..200 {
        std::fs::write(left.join(format!("fill{index:03}")), "x").unwrap();
    }
    h.wait("the new files", &|| {
        h.window.panel(Side::Left).entries().len() == NAMES.len() + 200
    });
    Harness::pump(Duration::from_millis(500));
    h.go_to("alpha");
    h.press(&["o"]);
    h.assert_cursor("omega");
    h.press(&["a"]);
    Harness::pump(Duration::from_secs(2));
    h.press(&["a"]);
    h.assert_cursor("alpha");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn cursor_focus_type_to_search_out_of_view_in_the_list() {
    type_to_search_out_of_view("cursorfocussearchlist", None);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn cursor_focus_type_to_search_out_of_view_in_brief() {
    type_to_search_out_of_view("cursorfocussearchbrief", Some("brief"));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn cursor_focus_type_to_search_out_of_view_in_miller() {
    type_to_search_out_of_view("cursorfocussearchmiller", Some("miller"));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn cursor_focus_shift_down_on_the_last_row_in_the_list() {
    shift_at_the_ends("cursorfocuslist", None);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn cursor_focus_shift_down_on_the_last_row_in_brief() {
    shift_at_the_ends("cursorfocusbrief", Some("brief"));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn cursor_focus_shift_down_on_the_last_row_in_thumbnails() {
    shift_at_the_ends("cursorfocusthumbs", Some("thumbnails"));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn cursor_focus_shift_down_on_the_last_row_in_miller() {
    shift_at_the_ends("cursorfocusmiller", Some("miller"));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn cursor_focus_space_without_moving_keeps_both_on_the_item() {
    let h = Harness::new("cursorfocusspace", None);
    h.window
        .save_config_setting("general.space_moves_cursor", &false)
        .unwrap();
    h.go_to("delta");
    h.press(&["space"]);
    assert_eq!(h.marked(), ["delta"]);
    h.assert_cursor("delta");
    h.press(&["space"]);
    assert_eq!(h.marked(), Vec::<String>::new());
    h.assert_cursor("delta");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn cursor_focus_after_deleting_the_cursor_item() {
    let h = Harness::new("cursorfocusdelete", None);
    h.go_to("beta");
    h.delete(4);
    h.assert_cursor("delta");
    // The last item: the one before it.
    h.go_to("omega");
    h.delete(3);
    h.assert_cursor("gamma");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn cursor_focus_after_deleting_marked_items() {
    let h = Harness::new("cursorfocusdeletemarked", None);
    h.go_to("beta");
    h.press(&["space", "space"]);
    assert_eq!(h.marked(), ["beta", "delta"]);
    h.press(&["Up"]);
    h.assert_cursor("delta");
    h.delete(3);
    h.assert_cursor("gamma");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn cursor_focus_after_moving_items_to_the_trash() {
    let h = Harness::new("cursorfocustrash", None);
    h.go_to("delta");
    h.delete_with("delete", 4);
    h.assert_cursor("gamma");
}

/// GTK hides the focus ring this long after the last key press (measured: it
/// is a few seconds; the constant is not exposed, so wait well past it).
const GTK_FOCUS_VISIBLE_TIMEOUT_MARGIN: Duration = Duration::from_secs(12);

impl Harness {
    fn assert_ring_visible(&self, when: &str) {
        assert!(
            self.window.gets_focus_visible(),
            "window focus-visible is off {when}"
        );
        let focus = gtk::prelude::GtkWindowExt::focus(&self.window).expect("a focus widget");
        assert!(
            focus.has_visible_focus(),
            "the focused row has no focus-ring state {when}: {}",
            focus.type_().name()
        );
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn cursor_focus_ring_stays_visible_after_the_gtk_timeout() {
    let h = Harness::new("cursorfocusring", None);
    h.press(&["Down"]);
    h.assert_ring_visible("right after a key press");
    Harness::pump(GTK_FOCUS_VISIBLE_TIMEOUT_MARGIN);
    h.assert_ring_visible("12 s after the last key press");
    h.press(&["Down"]);
    h.assert_in_sync();
    h.assert_ring_visible("after another key press");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn cursor_focus_ring_follows_the_pointer_and_returns_with_a_key() {
    let h = Harness::new("cursorfocusringclick", None);
    h.press(&["Down"]);
    h.assert_ring_visible("after a key press");
    // A click on the left panel's first rows: GTK's own behaviour hides the ring.
    let status = crate::tests::test_input::command("send_click")
        .args(["200", "200"])
        .status()
        .expect("python3");
    assert!(status.success(), "click injection failed");
    Harness::pump(GTK_FOCUS_VISIBLE_TIMEOUT_MARGIN);
    assert!(
        !h.window.gets_focus_visible(),
        "the ring stays hidden after a pointer click"
    );
    h.press(&["Down"]);
    h.assert_ring_visible("at the next key press");
    Harness::pump(GTK_FOCUS_VISIBLE_TIMEOUT_MARGIN);
    h.assert_ring_visible("12 s after the key press that followed the click");
}

/// Closing the quick filter (Escape, or "Clear filter") leaves the focus frame
/// on the cursor's row, not on the parent row the list had it on before.
fn filter_closed_keeps_both(id: &str, view: Option<&str>) {
    let h = Harness::new(id, view);
    h.window.move_selection(0, true);
    Harness::pump(Duration::from_millis(200));
    h.press(&["Control_L+s"]);
    h.press(&["g"]);
    assert_eq!(h.cursor(), "gamma");
    h.press(&["Escape"]);
    h.assert_cursor("gamma");
    h.window.move_selection(0, true);
    Harness::pump(Duration::from_millis(200));
    h.press(&["Control_L+s"]);
    h.press(&["o"]);
    gio::prelude::ActionGroupExt::activate_action(&h.window, "clear-filter", None);
    Harness::pump(Duration::from_millis(300));
    h.assert_cursor("omega");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn cursor_focus_closing_the_quick_filter_in_the_list() {
    filter_closed_keeps_both("cursorfocusfilter", None);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn cursor_focus_closing_the_quick_filter_in_brief() {
    filter_closed_keeps_both("cursorfocusfilterbrief", Some("brief"));
}

/// The filter dialog gives the focus back when it closes: the frame must end up
/// on the row the filter moved the cursor to.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn cursor_focus_after_filtering_by_pattern() {
    let h = Harness::new("cursorfocuspattern", None);
    h.window.move_selection(0, true);
    Harness::pump(Duration::from_millis(200));
    h.press(&["Control_L+f"]);
    Harness::pump(Duration::from_millis(400));
    h.press(&["g", "a", "m", "m", "a"]);
    h.press(&["Return"]);
    Harness::pump(Duration::from_millis(600));
    assert_eq!(h.cursor(), "gamma");
    h.assert_cursor("gamma");
}

/// Ctrl+click and Shift+click move the cursor: the focus frame goes with it,
/// instead of staying on the row that had it.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn cursor_focus_follows_a_click_that_marks() {
    let h = Harness::new("cursorfocusclick", None);
    h.go_to("alpha");
    for (name, modifiers) in [
        ("delta", gtk::gdk::ModifierType::CONTROL_MASK),
        ("omega", gtk::gdk::ModifierType::SHIFT_MASK),
    ] {
        let panel = h.window.panel(Side::Left);
        let key = panel
            .entries()
            .iter()
            .find(|entry| entry.name.to_string_lossy() == name)
            .expect("listed")
            .key();
        panel.mark_click(key, modifiers);
        Harness::pump(Duration::from_millis(300));
        h.assert_cursor(name);
    }
}

/// GTK's lists move the focus frame alone with Ctrl and a movement key. The
/// frame stays on the cursor row, and a shortcut bound to such a key still works.
fn ctrl_keys_keep_both(id: &str, view: Option<&str>) {
    let h = Harness::new(id, view);
    h.press(&["Home", "Down", "Down"]);
    let name = h.cursor();
    h.assert_cursor(&name);
    // Ctrl+PageUp/Down and Ctrl+Left/Right are commands.
    for key in ["Down", "Up", "Home", "End"] {
        for chord in [
            format!("Control_L+{key}"),
            format!("Control_L+Shift_L+{key}"),
        ] {
            h.press(&[&chord]);
            h.assert_cursor(&name);
        }
    }
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn cursor_focus_ctrl_arrows_leave_the_frame_in_the_list() {
    ctrl_keys_keep_both("ctrllist", None);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn cursor_focus_ctrl_arrows_leave_the_frame_in_brief() {
    ctrl_keys_keep_both("ctrlbrief", Some("brief"));
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn cursor_focus_ctrl_arrows_leave_the_frame_in_miller() {
    ctrl_keys_keep_both("ctrlmiller", Some("miller"));
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn cursor_focus_a_shortcut_on_ctrl_down_still_works() {
    let h = Harness::new("ctrlbound", None);
    let mut bindings = h.window.config_snapshot().keymap.bindings;
    bindings.insert("panel.toggle-hidden".into(), vec!["<Control>Down".into()]);
    crate::commands::shortcuts::install(&h.window, &bindings);
    let hidden = || {
        h.window
            .with_active_tab(Side::Left, |tab| tab.filter.show_hidden)
    };
    let before = hidden();
    h.press(&["Home", "Down"]);
    h.press(&["Control_L+Down"]);
    assert_ne!(hidden(), before, "the user's shortcut ran");
}

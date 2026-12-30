//! GUI tests: what a change of the folder leaves alone in the list. Cursor,
//! marks, keyboard focus and scroll position stay, rows of unchanged entries
//! are not made anew, and the list shows what the listing holds.
//! Ignored: each must run in its own process on an isolated X11 display.

#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Entry, EntryKey, Location, Msg, Side};

use crate::window::{LcmdWindow, WindowOptions};

const ENTRIES: usize = 1200;

struct Harness {
    window: LcmdWindow,
    directory: PathBuf,
    _app: libadwaita::Application,
}

impl Harness {
    /// Both panels show the same folder of `f0000.txt` and on.
    fn new(id: &str, mode: &str) -> Self {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = libadwaita::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let root = directory.join("root");
        std::fs::create_dir_all(&root).unwrap();
        for index in 0..ENTRIES {
            std::fs::write(root.join(format!("f{index:04}.txt")), "x").unwrap();
        }
        std::fs::create_dir_all(directory.join("config")).unwrap();
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        let state = AppState::new(Location::local(&root), Location::local(&root));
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
        let harness = Self {
            window,
            directory,
            _app: app,
        };
        harness.wait("both listings", &|| {
            [Side::Left, Side::Right]
                .iter()
                .all(|side| harness.window.panel(*side).entries().len() >= ENTRIES)
        });
        if mode != "full" {
            harness.window.dispatch(Msg::SetViewMode(mode.into()));
            harness.wait("the view mode", &|| {
                harness.window.panel(Side::Left).is_brief()
            });
        }
        harness.pump(Duration::from_millis(700));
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

    /// The entry of the listing named `name`.
    fn entry(&self, name: &str) -> Entry {
        self.window.with_state(|state| {
            let tab = state.panel(Side::Left).active_tab();
            tab.listing
                .entries
                .iter()
                .find(|entry| entry.name == name)
                .map_or_else(|| panic!("{name} is listed"), |entry| Entry::clone(entry))
        })
    }

    /// A new file as the watcher would report it.
    fn file(&self, name: &str) -> Entry {
        let mut entry = self.entry("f0500.txt");
        entry.name = name.into();
        entry.location = Location::local(self.directory.join("root").join(name));
        entry
    }

    /// Sends a change of the folder to both panels, as their watchers do.
    fn delta(&self, removed: &[&str], upserted: &[Entry]) {
        let removed: Vec<EntryKey> = removed.iter().map(|name| self.entry(name).key()).collect();
        for side in [Side::Left, Side::Right] {
            let (tab_id, r#gen) = self.window.with_state(|state| {
                let tab = state.panel(side).active_tab();
                (tab.id, tab.listing.generation)
            });
            self.window.dispatch(Msg::ListingDelta {
                side,
                tab_id,
                r#gen,
                removed: removed.clone(),
                upserted: upserted.to_vec(),
            });
        }
        self.pump(Duration::from_millis(500));
        self.shows_the_listing();
    }

    /// Both lists show the parent row and then the listing, marked as the tab is.
    fn shows_the_listing(&self) {
        for side in [Side::Left, Side::Right] {
            let (listed, marked) = self.window.with_state(|state| {
                let tab = state.panel(side).active_tab();
                let listed: Vec<_> = tab
                    .visible_entries()
                    .map(|entry| (entry.name.clone(), entry.size))
                    .collect();
                let marked: Vec<_> = tab
                    .visible_entries()
                    .map(|entry| tab.marks.contains(&entry.key()))
                    .collect();
                (listed, marked)
            });
            let model = self.window.panel(side).selection().model().unwrap();
            assert_eq!(model.n_items() as usize, listed.len() + 1, "{side:?}");
            for (index, (name, size)) in listed.iter().enumerate() {
                let object = model
                    .item(u32::try_from(index + 1).unwrap())
                    .and_downcast::<crate::panel::entry_object::EntryObject>()
                    .unwrap();
                let entry = object.entry().unwrap();
                assert_eq!((&entry.name, &entry.size), (name, size), "{side:?} {index}");
                assert_eq!(object.marked(), marked[index], "{side:?} {name:?}");
            }
        }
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

    fn cursor_name(&self) -> String {
        self.window
            .panel(Side::Left)
            .selected_entry()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// Where the cursor's row stands on the page, from the row height.
    fn cursor_offset(&self) -> f64 {
        let panel = self.window.panel(Side::Left);
        let selection = panel.selection();
        let columns = if panel.is_brief() {
            u32::try_from(panel.grid_columns()).unwrap().max(1)
        } else {
            1
        };
        let rows = selection.n_items().div_ceil(columns);
        let height = self.adjustment().upper() / f64::from(rows);
        f64::from(selection.selected() / columns) * height - self.adjustment().value()
    }

    /// Puts the cursor on `name`, in view, with the focus in the list.
    fn cursor_on(&self, name: &str) {
        let panel = self.window.panel(Side::Left);
        self.window
            .dispatch(Msg::SetCursor(Some(self.entry(name).key())));
        let position = panel
            .entries()
            .iter()
            .position(|entry| entry.name == name)
            .unwrap();
        let position = u32::try_from(position + 1).unwrap();
        panel.selection().set_selected(position);
        if panel.is_brief() {
            panel
                .grid()
                .scroll_to(position, gtk::ListScrollFlags::FOCUS, None);
        } else {
            panel
                .view()
                .scroll_to(position, None, gtk::ListScrollFlags::FOCUS, None);
        }
        self.pump(Duration::from_millis(500));
        assert_eq!(self.cursor_name(), name);
        assert!(self.focus_in_list(), "the list has the focus");
    }

    fn focus_in_list(&self) -> bool {
        let panel = self.window.panel(Side::Left);
        let list: gtk::Widget = if panel.is_brief() {
            panel.grid().upcast()
        } else {
            panel.view().upcast()
        };
        gtk::prelude::GtkWindowExt::focus(&self.window)
            .is_some_and(|focus| focus == list || focus.is_ancestor(&list))
    }
}

fn cursor_marks_and_scroll_stay(id: &str, mode: &str) {
    let harness = Harness::new(id, mode);
    for name in ["f0010.txt", "f0601.txt", "f0900.txt"] {
        harness
            .window
            .dispatch(Msg::ToggleMarkEntry(harness.entry(name).key()));
    }
    harness.cursor_on("f0600.txt");
    let value = harness.adjustment().value();
    assert!(value > 0.0, "scrolled");
    let same_page = |what: &str| {
        assert_eq!(harness.cursor_name(), "f0600.txt", "{what}");
        assert!(harness.focus_in_list(), "{what}: focus");
        let now = harness.adjustment().value();
        assert!((now - value).abs() < 1.0, "{what}: {value} -> {now}");
    };

    // Below the page.
    harness.delta(&["f1100.txt"], &[harness.file("f1150a.txt")]);
    same_page("below");
    // Next to the cursor, one gone and one new.
    harness.delta(&["f0599.txt"], &[harness.file("f0599a.txt")]);
    same_page("beside the cursor");
    // A file of the page changes.
    let mut grown = harness.entry("f0602.txt");
    grown.size = Some(77);
    harness.delta(&[], &[grown]);
    same_page("changed");
    // Above, around and below at once: the rows on the page stay where they
    // are.
    let offset = harness.cursor_offset();
    harness.delta(
        &["f0100.txt", "f0900.txt", "f1000.txt"],
        &[
            harness.file("f0099a.txt"),
            harness.file("f0101a.txt"),
            harness.file("f1001a.txt"),
        ],
    );
    assert_eq!(harness.cursor_name(), "f0600.txt", "spread");
    assert!(harness.focus_in_list(), "spread: focus");
    let now = harness.cursor_offset();
    assert!((now - offset).abs() < 1.5, "spread: {offset} -> {now}");
    let marked = harness
        .window
        .with_state(|state| state.panel(Side::Left).active_tab().marks.len());
    assert_eq!(marked, 2, "the mark of the removed file went");

    // Above the page only: the rows on the page stay where they are.
    let offset = harness.cursor_offset();
    harness.delta(
        &[],
        &[harness.file("f0001a.txt"), harness.file("f0001b.txt")],
    );
    assert_eq!(harness.cursor_name(), "f0600.txt");
    let now = harness.cursor_offset();
    assert!(
        (now - offset).abs() < 1.5,
        "the row moved: {offset} -> {now}"
    );

    // The file under the cursor goes: the cursor takes its place.
    harness.delta(&["f0600.txt"], &[]);
    assert_eq!(harness.cursor_name(), "f0601.txt");
    assert!(
        harness.focus_in_list(),
        "focus after the cursor's file went"
    );
    // A rename that changes only the case: case is ignored in the order, so
    // the new name takes the same place.
    let renamed = harness.file("F0601.txt");
    harness.delta(&["f0601.txt"], &[renamed]);
    assert_eq!(harness.cursor_name(), "F0601.txt");
    // A rename that moves the file.
    let renamed = harness.file("a0601.txt");
    harness.delta(&["F0601.txt"], &[renamed]);
    // The new name sorts at the start, so the cursor's old place holds the
    // entry before.
    assert_eq!(harness.cursor_name(), "f0599a.txt");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_delta_keeps_cursor_marks_and_scroll_position() {
    cursor_marks_and_scroll_stay("deltafull", "full");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_delta_keeps_cursor_marks_and_scroll_position_in_brief_view() {
    cursor_marks_and_scroll_stay("deltabrief", "brief");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_delta_replaces_only_the_rows_of_what_changed() {
    let harness = Harness::new("deltarows", "full");
    harness.cursor_on("f0600.txt");
    let model = harness
        .window
        .panel(Side::Left)
        .selection()
        .model()
        .unwrap();
    let rows = || {
        (0..model.n_items())
            .filter_map(|i| model.item(i))
            .collect::<Vec<_>>()
    };
    let before = rows();
    let replaced = Rc::new(Cell::new((0, 0)));
    let counter = replaced.clone();
    let handler = model.connect_items_changed(move |_, _, removed, added| {
        let (all_removed, all_added) = counter.get();
        counter.set((all_removed + removed, all_added + added));
    });

    let mut grown = harness.entry("f0900.txt");
    grown.size = Some(77);
    harness.delta(
        &["f0100.txt"],
        &[
            grown,
            harness.file("f0300a.txt"),
            harness.entry("f0400.txt"),
        ],
    );
    model.disconnect(handler);
    // One row taken out, one changed and one new; the entry reported as it was
    // is left alone, and so is every other row.
    assert_eq!(replaced.get(), (2, 2));
    let after = rows();
    assert_eq!(after.iter().filter(|row| !before.contains(row)).count(), 2);

    // Far more separate ranges than are replaced one by one.
    let names: Vec<String> = (1..1200)
        .step_by(2)
        .map(|index| format!("f{index:04}.txt"))
        .filter(|name| name != "f0601.txt")
        .collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    harness.cursor_on("f0600.txt");
    harness.delta(&names, &[]);
    assert_eq!(harness.cursor_name(), "f0600.txt");
    assert!(harness.focus_in_list(), "focus stays");

    // With a quick filter only what it lets through is shown.
    harness.window.dispatch(Msg::SetQuickFilter {
        side: Side::Left,
        query: "f06".into(),
        mode: lcmd_core::state::tab::QuickFilterMode::StartsWith,
    });
    harness.pump(Duration::from_millis(300));
    harness.delta(
        &["f0600.txt"],
        &[harness.file("f0602a.txt"), harness.file("g.txt")],
    );
    assert_eq!(harness.cursor_name(), "f0601.txt");

    // Everything goes.
    let all: Vec<String> = harness.window.with_state(|state| {
        state
            .panel(Side::Left)
            .active_tab()
            .listing
            .entries
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect()
    });
    let all: Vec<&str> = all.iter().map(String::as_str).collect();
    harness.delta(&all, &[]);
}

/// The name cells that are in `widget`: how many there are, and how many of
/// them have an editor.
fn name_cells(widget: &gtk::Widget, found: &mut (usize, usize)) {
    if let Some(stack) = widget.downcast_ref::<gtk::Stack>()
        && stack.child_by_name("display").is_some()
    {
        found.0 += 1;
        found.1 += usize::from(stack.child_by_name("editor").is_some());
    }
    let mut child = widget.first_child();
    while let Some(widget) = child {
        name_cells(&widget, found);
        child = widget.next_sibling();
    }
}

/// Where the name cells of `panel` stand and how big they are, in order.
fn cell_places(panel: &crate::panel::PanelView) -> Vec<[i32; 4]> {
    fn walk(widget: &gtk::Widget, panel: &gtk::Widget, found: &mut Vec<[i32; 4]>) {
        if let Some(stack) = widget.downcast_ref::<gtk::Stack>()
            && stack.child_by_name("display").is_some()
        {
            if stack.is_mapped()
                && let Some(bounds) = stack.compute_bounds(panel)
            {
                #[allow(clippy::cast_possible_truncation)]
                found.push(
                    [bounds.x(), bounds.y(), bounds.width(), bounds.height()]
                        .map(|value| value.round() as i32),
                );
            }
            return;
        }
        let mut child = widget.first_child();
        while let Some(widget) = child {
            walk(&widget, panel, found);
            child = widget.next_sibling();
        }
    }
    let mut found = Vec::new();
    walk(panel.upcast_ref(), panel.upcast_ref(), &mut found);
    found.sort_unstable();
    found
}

/// Opens the editor of the cursor row and returns its name cell.
fn open_editor(harness: &Harness, name: &str) -> gtk::Widget {
    let panel = harness.window.panel(Side::Left);
    assert!(panel.begin_inline_rename());
    harness.wait("the editor", &|| panel.editing_name_cell().is_some());
    harness.pump(Duration::from_millis(300));
    let editor = panel.editing_name_cell().unwrap();
    assert_eq!(editor.text(), name);
    editor.parent().expect("its stack")
}

fn close_editor(harness: &Harness) {
    let panel = harness.window.panel(Side::Left);
    panel.editing_name_cell().unwrap().emit_activate();
    harness.wait("the editor to close", &|| {
        panel.editing_name_cell().is_none()
    });
    harness.pump(Duration::from_millis(300));
}

/// A list makes hundreds of rows: only a row that is renamed gets a text field,
/// once, and it is as big with one as without.
fn only_the_renamed_row_gets_an_editor(id: &str, mode: &str, compact: bool) {
    let harness = Harness::new(id, mode);
    if compact {
        harness.window.add_css_class("compact");
    }
    harness.cursor_on("f0001.txt");
    harness.pump(Duration::from_millis(300));
    let panel = harness.window.panel(Side::Left);
    let editors = || {
        let mut found = (0, 0);
        name_cells(panel.upcast_ref(), &mut found);
        assert!(found.0 > 10, "{found:?}");
        found.1
    };
    assert_eq!(editors(), 0);
    let places = cell_places(panel);

    // The first time a cell is made an editor, the second time it has one.
    for _ in 0..2 {
        let cell = open_editor(&harness, "f0001.txt");
        assert_eq!(editors(), 1);
        assert_eq!(cell_places(panel), places, "no row moves or grows");
        assert!(cell.is_mapped());
        close_editor(&harness);
        assert_eq!(cell_places(panel), places);
    }

    // Down in the editor goes on to the next row.
    open_editor(&harness, "f0001.txt");
    assert!(panel.handle_editor_key(gtk::gdk::Key::Down, gtk::gdk::ModifierType::empty()));
    harness.wait("the next editor", &|| {
        panel
            .editing_name_cell()
            .is_some_and(|editor| editor.text() == "f0002.txt")
    });
    assert_eq!(editors(), 2);
    close_editor(&harness);

    // Another view has cells of its own.
    let other = if mode == "full" { "brief" } else { "full" };
    harness.window.dispatch(Msg::SetViewMode(other.into()));
    harness.wait("the other view", &|| panel.is_brief() == (other == "brief"));
    harness.pump(Duration::from_millis(700));
    harness.cursor_on("f0003.txt");
    open_editor(&harness, "f0003.txt");
    close_editor(&harness);

    // So has a new tab.
    let first = panel.active_content();
    gio::prelude::ActionGroupExt::activate_action(&harness.window, "new-tab", None);
    harness.wait("the new tab", &|| {
        panel.active_content() != first && panel.entries().len() >= ENTRIES
    });
    harness.pump(Duration::from_millis(700));
    harness.cursor_on("f0002.txt");
    open_editor(&harness, "f0002.txt");
    close_editor(&harness);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn only_the_renamed_row_gets_an_editor_in_full_view() {
    only_the_renamed_row_gets_an_editor("NameEditorFull", "full", false);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn only_the_renamed_row_gets_an_editor_in_brief_view() {
    only_the_renamed_row_gets_an_editor("NameEditorBrief", "brief", false);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_compact_row_is_as_big_with_an_editor_as_without() {
    only_the_renamed_row_gets_an_editor("NameEditorCompact", "full", true);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_compact_brief_cell_is_as_big_with_an_editor_as_without() {
    only_the_renamed_row_gets_an_editor("NameEditorCompactBrief", "brief", true);
}

/// A file that changes while its name is being typed (a download, a log): the
/// editor stays open with the typed text, and nothing is renamed before Enter.
fn a_change_of_the_edited_file_keeps_the_editor(id: &str, mode: &str) {
    let harness = Harness::new(id, mode);
    harness.cursor_on("f0600.txt");
    let panel = harness.window.panel(Side::Left);
    assert!(panel.begin_inline_rename());
    harness.wait("the editor", &|| panel.editing_name_cell().is_some());
    harness.pump(Duration::from_millis(300));
    panel.editing_name_cell().unwrap().set_text("half-typed");
    for size in [77, 78] {
        let mut grown = harness.entry("f0600.txt");
        grown.size = Some(size);
        harness.delta(&[], &[grown]);
        let root = harness.directory.join("root");
        assert!(root.join("f0600.txt").exists(), "nothing is renamed");
        assert!(!root.join("half-typed").exists(), "nothing is renamed");
        let editor = panel.editing_name_cell().expect("the editor stays open");
        assert_eq!(editor.text(), "half-typed");
    }
    // The file goes: the editor goes with it and nothing is renamed.
    harness.delta(&["f0600.txt"], &[]);
    assert!(panel.editing_name_cell().is_none());
    assert!(!harness.directory.join("root/half-typed").exists());
    assert!(harness.focus_in_list(), "focus returns to the list");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_change_of_the_file_being_renamed_keeps_the_editor() {
    a_change_of_the_edited_file_keeps_the_editor("deltaedit", "full");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_change_of_the_file_being_renamed_keeps_the_editor_in_brief_view() {
    a_change_of_the_edited_file_keeps_the_editor("deltaeditbrief", "brief");
}

impl Harness {
    /// Turns the real wheel over the list of the left panel.
    fn wheel(&self, count: u32) {
        let status = crate::tests::test_input::command("send_wheel")
            .args(["down", &count.to_string(), "0.25", "0.5"])
            .status()
            .expect("python3");
        assert!(status.success(), "wheel failed");
    }
}

/// The user looks at another part of the folder while files change in it: no
/// painted frame shows the part with the cursor.
fn changes_leave_a_scrolled_list_alone(id: &str, mode: &str) {
    let harness = Harness::new(id, mode);
    harness.cursor_on("f0600.txt");
    let start = harness.adjustment().value();
    harness.wheel(20);
    harness.pump(Duration::from_millis(600));
    let page = harness.adjustment().page_size();
    let value = harness.adjustment().value();
    assert!(value > start + page, "scrolled away: {start} -> {value}");

    let lowest = Rc::new(Cell::new(value));
    let (adjustment, seen) = (harness.adjustment(), lowest.clone());
    let clock = harness.window.frame_clock().unwrap();
    let handler = clock.connect_after_paint(move |_| {
        seen.set(seen.get().min(adjustment.value()));
    });
    // On both sides of the cursor.
    harness.delta(
        &[],
        &[harness.file("f0001a.txt"), harness.file("f1190a.txt")],
    );
    // The file under the cursor itself (a log, a download).
    let mut grown = harness.entry("f0600.txt");
    grown.size = Some(77);
    harness.delta(&[], &[grown]);
    clock.disconnect(handler);
    assert!(
        lowest.get() > value - 120.0,
        "jumped back: {value} -> {}",
        lowest.get()
    );
    let now = harness.adjustment().value();
    assert!((now - value).abs() < 120.0, "moved: {value} -> {now}");
    assert_eq!(harness.cursor_name(), "f0600.txt");
    assert!(harness.focus_in_list());

    // The next step takes the list back to the cursor.
    harness.window.move_selection(1, false);
    harness.pump(Duration::from_millis(500));
    assert_eq!(harness.cursor_name(), "f0601.txt");
    let offset = harness.cursor_offset();
    assert!((-1.0..page).contains(&offset), "cursor at {offset}");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn changes_leave_a_scrolled_list_alone_in_full_view() {
    changes_leave_a_scrolled_list_alone("scrolledfull", "full");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn changes_leave_a_scrolled_list_alone_in_brief_view() {
    changes_leave_a_scrolled_list_alone("scrolledbrief", "brief");
}

/// The wheel is turned before the frames after a cursor step are drawn.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_wheel_right_after_a_step_scrolls() {
    let harness = Harness::new("wheelstep", "full");
    harness.cursor_on("f0600.txt");
    let before = harness.adjustment().value();
    harness.window.move_selection(-1, false);
    // The main loop does not run meanwhile, as on a busy computer.
    harness.wheel(1);
    harness.pump(Duration::from_millis(600));
    let one = harness.adjustment().value() - before;
    harness.wheel(1);
    harness.pump(Duration::from_millis(600));
    let other = harness.adjustment().value() - before - one;
    assert!(other > 1.0, "the wheel scrolls");
    assert!((one - other).abs() < 2.0, "{one} instead of {other}");
}

/// A result listed late does not take the cursor from the user.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_late_result_leaves_a_moved_cursor_alone() {
    let harness = Harness::new("lateresult", "full");
    harness.cursor_on("f0010.txt");
    let first = harness.file("f0900a.txt");
    let panel = harness.window.panel(Side::Left);
    harness
        .window
        .select_job_result(Side::Left, first.location.clone());
    harness.delta(&[], &[first]);
    harness.wait("the cursor on the result", &|| {
        harness.cursor_name() == "f0900a.txt"
    });

    let late = harness.file("f0950a.txt");
    harness
        .window
        .select_job_result(Side::Left, late.location.clone());
    harness.pump(Duration::from_millis(300));
    harness.window.move_selection(-1, false);
    assert!(panel.follow_target_for_test().is_none());
    harness.delta(&[], &[late]);
    assert_eq!(harness.cursor_name(), "f0900.txt");
}

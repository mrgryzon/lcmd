//! GUI tests of the F3 viewer in both placements. Ignored: each must run in
//! its own process on an isolated X11 display (see `places_tests`).
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, ViewerOpenIn};
use libadwaita::prelude::AdwApplicationWindowExt;

use crate::{
    places::gui_tests::places_tests::screenshot,
    window::{LcmdWindow, WindowOptions},
};

/// The picture formats besides PNG.
#[path = "picture_tests.rs"]
mod picture_tests;

#[path = "view_memory_tests.rs"]
mod view_memory_tests;

/// Files that change while they are shown.
#[path = "reload_tests.rs"]
mod reload_tests;

/// Searching and reading logs.
#[path = "log_view_tests.rs"]
mod log_view_tests;

/// The views of viewer plugins.
#[path = "plugin_view_tests.rs"]
mod plugin_view_tests;

/// What the viewer says to a screen reader.
#[path = "viewer_a11y_tests.rs"]
mod viewer_a11y_tests;

/// Selecting and copying the whole text.
#[path = "copy_tests.rs"]
mod copy_tests;

/// Selecting part of it with the mouse and the keys.
#[path = "select_tests.rs"]
mod select_tests;

/// The preview of documents (and the Preview mode in general).
#[path = "preview_tests.rs"]
mod preview_tests;

struct Harness {
    window: LcmdWindow,
    _app: libadwaita::Application,
    work: std::path::PathBuf,
    separate: bool,
}

impl Harness {
    fn new(id: &str, open_in: ViewerOpenIn) -> Self {
        Self::with_setup(id, open_in, &|_, _| {})
    }

    /// `setup` may add files to the work directory and settings to the config.
    fn with_setup(
        id: &str,
        open_in: ViewerOpenIn,
        setup: &dyn Fn(&std::path::Path, &mut ConfigStore),
    ) -> Self {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let provider = gtk::CssProvider::new();
        provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(),
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let app = libadwaita::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        std::fs::create_dir_all(directory.join("config")).unwrap();
        let work = directory.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let lines = "line needle\n".repeat(200);
        std::fs::write(work.join("a.txt"), &lines).unwrap();
        std::fs::write(work.join("b.txt"), &lines).unwrap();
        std::fs::write(work.join("c.txt"), "third\n").unwrap();
        // Large files for the scrolling tests: only a window of each is shown.
        let numbered: String = (1..=20_000).fold(String::new(), |mut text, n| {
            use std::fmt::Write as _;
            let _ = writeln!(text, "row {n}");
            text
        });
        std::fs::write(work.join("zbig.txt"), numbered).unwrap();
        // Three very long lines (the third ends in the search needle).
        let wide = |tail: &str| format!("{}{tail}\n", "word ".repeat(600));
        std::fs::write(
            work.join("zwide.txt"),
            format!("short\n{}{}{}", wide(""), wide("needle"), wide("")),
        )
        .unwrap();
        let mut state = 0x2545_F491_u32;
        let binary: Vec<u8> = (0..1_048_576)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 24) as u8
            })
            .collect();
        std::fs::write(work.join("zbig.bin"), binary).unwrap();
        let mut store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        store.set("viewer.open_in", open_in.as_str()).unwrap();
        setup(&work, &mut store);
        let config = store.config().clone();
        assert_eq!(config.viewer.open_in, open_in);
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&work), Location::local(&work)),
            WindowOptions {
                show_parent: false,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1100, 760);
        window.present();
        let harness = Self {
            window,
            _app: app,
            work,
            separate: open_in == ViewerOpenIn::SeparateWindow,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        Self::pump(Duration::from_millis(600));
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

    /// Real key events through XTEST. `to_viewer` addresses the separate
    /// viewer window instead of the (largest) main window.
    fn press_to(&self, to_viewer: bool, keys: &[&str]) {
        let mut command = crate::tests::test_input::command("send_keys");
        command.args(keys);
        if to_viewer {
            command.env("LCMD_KEYS_TITLE_PREFIX", "Viewer — ");
        }
        assert!(command.status().expect("python3").success(), "keys failed");
        Self::pump(Duration::from_millis(300));
    }

    /// Keys for whichever window shows the viewer (or the panels if closed).
    fn press(&self, keys: &[&str]) {
        self.press_to(self.separate && self.separate_viewer().is_some(), keys);
    }

    /// Real wheel events (XTEST buttons 4/5) over the viewer window's centre.
    fn wheel(&self, direction: &str, count: u32) {
        let mut command = crate::tests::test_input::command("send_wheel");
        command.arg(direction).arg(count.to_string());
        if self.separate && self.separate_viewer().is_some() {
            command.env("LCMD_KEYS_TITLE_PREFIX", "Viewer — ");
        }
        assert!(command.status().expect("python3").success(), "wheel failed");
        Self::pump(Duration::from_millis(300));
    }

    fn viewer_widget(&self, name: &str) -> gtk::Widget {
        let viewer: gtk::Widget = self
            .viewer_window()
            .expect("viewer open")
            .child()
            .expect("child");
        descendants(&viewer)
            .into_iter()
            .find(|widget| widget.widget_name() == name)
            .unwrap_or_else(|| panic!("missing {name}"))
    }

    /// The hex scrollbar's adjustment: the position is in 16-byte rows.
    fn hex_adjustment(&self) -> gtk::Adjustment {
        self.viewer_widget("viewer-hex-scrollbar")
            .downcast::<gtk::Scrollbar>()
            .unwrap()
            .adjustment()
    }

    fn text_scroll(&self) -> gtk::ScrolledWindow {
        self.viewer_widget("viewer-text-scroll")
            .downcast::<gtk::ScrolledWindow>()
            .unwrap()
    }

    /// Line numbers of the first and last loaded text rows (1-based).
    fn text_list(&self) -> gtk::ListView {
        descendants(self.text_scroll().upcast_ref())
            .into_iter()
            .find_map(|widget| widget.downcast::<gtk::ListView>().ok())
            .expect("text list")
    }

    fn wrap_button(&self) -> gtk::ToggleButton {
        self.viewer_widget("viewer-wrap")
            .downcast::<gtk::ToggleButton>()
            .unwrap()
    }

    fn text_window(&self) -> (u64, u64) {
        let list = descendants(self.text_scroll().upcast_ref())
            .into_iter()
            .find_map(|widget| widget.downcast::<gtk::ListView>().ok())
            .expect("text list");
        let model = list.model().unwrap();
        let number = |index: u32| -> u64 {
            model
                .item(index)
                .and_downcast::<gtk::StringObject>()
                .and_then(|item| {
                    item.string()
                        .trim_start_matches('\u{1}')
                        .split_whitespace()
                        .next()?
                        .parse()
                        .ok()
                })
                .unwrap_or(0)
        };
        (number(0), number(model.n_items().saturating_sub(1)))
    }

    fn separate_viewer(&self) -> Option<gtk::Window> {
        gtk::Window::list_toplevels()
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Window>().ok())
            .find(|window| {
                window
                    .title()
                    .is_some_and(|title| title.starts_with("Viewer — "))
                    && window.is_visible()
                    && *window != *self.window.upcast_ref::<gtk::Window>()
            })
    }

    /// The window showing the viewer: the main window when inline.
    fn viewer_window(&self) -> Option<gtk::Window> {
        if self.separate {
            self.separate_viewer()
        } else if crate::viewer::viewer_integration::inline_viewer_active(&self.window) {
            Some(self.window.clone().upcast())
        } else {
            None
        }
    }

    fn viewer_title(&self) -> String {
        self.viewer_window()
            .and_then(|window| window.title())
            .map(|title| title.to_string())
            .unwrap_or_default()
    }

    fn select(&self, name: &str) {
        let panel = self.window.panel(self.window.active());
        let selection = panel.selection();
        let index = (0..selection.n_items())
            .find(|&index| {
                selection
                    .item(index)
                    .and_downcast::<crate::panel::EntryObject>()
                    .and_then(|object| object.entry())
                    .is_some_and(|entry| entry.name == name)
            })
            .unwrap_or_else(|| panic!("missing {name}"));
        selection.set_selected(index);
        self.window.focus_active_panel();
        Self::pump(Duration::from_millis(300));
    }

    fn selected_name(&self) -> String {
        self.window
            .panel(self.window.active())
            .selected_entry()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    fn focus(&self) -> Option<gtk::Widget> {
        gtk::prelude::GtkWindowExt::focus(&self.window)
    }

    /// The focused widget of the window that shows the viewer.
    fn viewer_focus(&self) -> Option<gtk::Widget> {
        self.viewer_window()
            .and_then(|window| gtk::prelude::GtkWindowExt::focus(&window))
    }

    /// Whether the focus frame is on the row named `name`.
    fn focus_row_shows(&self, name: &str) -> bool {
        self.focus().is_some_and(|focus| {
            std::iter::once(focus.clone())
                .chain(descendants(&focus))
                .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
                .any(|label| label.text() == name)
        })
    }

    fn focus_in_panel(&self) -> bool {
        self.focus().is_some_and(|focus| {
            [lcmd_core::Side::Left, lcmd_core::Side::Right]
                .into_iter()
                .any(|side| focus.is_ancestor(self.window.panel(side)))
        })
    }

    fn open(&self, name: &str) {
        self.select(name);
        self.press(&["F3"]);
        let expect = name.to_owned();
        self.wait("viewer open", &|| {
            self.viewer_title().ends_with(&expect) && self.viewer_title().starts_with("Viewer — ")
        });
        Self::pump(Duration::from_millis(500));
    }

    fn assert_closed(&self, what: &str) {
        self.wait(what, &|| self.viewer_window().is_none());
        Self::pump(Duration::from_millis(300));
    }

    fn search_entry(&self) -> gtk::Entry {
        let viewer: gtk::Widget = self
            .viewer_window()
            .expect("viewer open")
            .child()
            .expect("child");
        descendants(&viewer)
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Entry>().ok())
            .find(|entry| entry.placeholder_text().as_deref() == Some("Find text or hex bytes"))
            .expect("search entry")
    }

    /// Descriptors of this process that point at the viewed files.
    fn open_handles(&self) -> usize {
        std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .filter_map(Result::ok)
            .filter_map(|fd| std::fs::read_link(fd.path()).ok())
            .filter(|target| target.starts_with(&self.work))
            .count()
    }
}

fn descendants(root: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut all = vec![root.clone()];
    let mut index = 0;
    while index < all.len() {
        let mut child = all[index].first_child();
        while let Some(current) = child {
            child = current.next_sibling();
            all.push(current);
        }
        index += 1;
    }
    all
}

#[allow(clippy::too_many_lines)]
fn scenario(id: &str, mode: ViewerOpenIn) {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::new(id, mode);
    let inline = mode == ViewerOpenIn::WindowOverlay;
    let toplevels = || gtk::Window::list_toplevels().len();
    let before = toplevels();

    // F3 opens the viewer: inline replaces the panels area, separate adds a window.
    h.select("b.txt");
    let row_focus = h.focus();
    assert!(h.focus_in_panel(), "panel focused before F3");
    h.press(&["F3"]);
    h.wait("viewer", &|| h.viewer_title().ends_with("b.txt"));
    Harness::pump(Duration::from_millis(600));
    if inline {
        assert_eq!(toplevels(), before, "no extra toplevel inline");
        assert_eq!(
            h.window.content_stack().visible_child_name().as_deref(),
            Some("viewer")
        );
        assert!(!h.window.panel(h.window.active()).is_mapped());
        assert!(!h.window.panel(h.window.active().other()).is_mapped());
    } else {
        assert_eq!(toplevels(), before + 1, "a new window");
        assert!(h.window.panel(h.window.active()).is_mapped());
    }

    // Panel shortcuts are inert while the inline viewer covers the panels.
    if inline {
        let active = h.window.active();
        let dialogs = h.window.visible_dialog().is_some();
        h.press(&["F5", "Tab", "F7", "F8", "Down"]);
        assert!(
            h.window.visible_dialog().is_none() && !dialogs,
            "F5/F7/F8 fired"
        );
        assert_eq!(h.window.active(), active, "Tab switched panels");
        assert_eq!(h.selected_name(), "b.txt", "Down moved the cursor");
        assert!(h.viewer_window().is_some(), "viewer still open");
        assert_eq!(toplevels(), before);
        // Tab moved the viewer's own focus; put it back on the content.
        let slot: gtk::Widget =
            crate::window::inline_host::content(&h.window, "viewer").expect("viewer page");
        descendants(&slot)
            .into_iter()
            .find(|widget| widget.is::<gtk::ListView>() && widget.is_mapped())
            .expect("text list")
            .grab_focus();
        Harness::pump(Duration::from_millis(200));
    }

    // Hex mode, then search.
    h.press(&["2"]);
    Harness::pump(Duration::from_millis(500));
    if inline {
        screenshot(&format!("{id}-hex"));
    }
    h.press(&["1"]);
    let search = h.search_entry();
    search.set_text("needle");
    search.emit_activate();
    Harness::pump(Duration::from_millis(600));
    if inline {
        screenshot(&format!("{id}-search"));
    }

    // Escape order: entry text, then the entry, then the viewer.
    // The search row is folded away until Ctrl+F shows it and focuses the entry.
    h.press(&["Control_L+f"]);
    assert!(
        h.viewer_focus()
            .is_some_and(|focus| focus.is_ancestor(&search)),
        "Ctrl+F focuses the search entry"
    );
    h.press(&["Escape"]);
    assert!(
        h.viewer_window().is_some(),
        "Esc in the entry closed the viewer"
    );
    assert_eq!(search.text(), "", "first Esc clears the search");
    // The search row is folded away until Ctrl+F shows it and focuses the entry.
    h.press(&["Control_L+f"]);
    assert!(
        h.viewer_focus()
            .is_some_and(|focus| focus.is_ancestor(&search)),
        "Ctrl+F focuses the search entry"
    );
    h.press(&["Escape"]);
    assert!(h.viewer_window().is_some(), "Esc left the entry only");
    assert!(
        !h.viewer_focus().is_some_and(|f| f.is::<gtk::Editable>()),
        "focus left the entry"
    );

    // Escape closes; focus and cursor return to the same row.
    h.press(&["Escape"]);
    h.assert_closed("Esc closes the viewer");
    assert_eq!(toplevels(), before);
    assert!(h.window.title().is_some_and(|t| t.starts_with("lcmd")));
    assert_eq!(h.selected_name(), "b.txt");
    assert!(h.focus_in_panel(), "focus back in the panel");
    assert_eq!(h.focus(), row_focus, "same focus widget");
    assert_eq!(h.open_handles(), 0, "viewed file released");

    // A second file opens (reusing the inline viewer); n steps to the next one.
    h.open("a.txt");
    h.press(&["n"]);
    Harness::pump(Duration::from_millis(400));
    assert!(h.viewer_title().ends_with("b.txt"), "{}", h.viewer_title());
    h.press(&["F10"]);
    h.assert_closed("F10 closes the viewer");
    assert!(h.focus_in_panel());
    h.open("c.txt");
    h.press(&["q"]);
    h.assert_closed("Q closes the viewer");
    // F3 closes it when no search text is entered.
    h.open("a.txt");
    h.press(&["F3"]);
    h.assert_closed("F3 closes the viewer");
    assert_eq!(h.selected_name(), "a.txt");
    assert!(h.focus_in_panel());

    // Opening another location while the inline viewer is up reuses it.
    if inline {
        h.open("a.txt");
        crate::viewer::viewer_integration::open_location(
            &h.window,
            &Location::local(h.work.join("c.txt")),
        );
        h.wait("replaced", &|| h.viewer_title().ends_with("c.txt"));
        let slot = crate::window::inline_host::content(&h.window, "viewer")
            .and_downcast::<gtk::Box>()
            .expect("viewer page");
        assert_eq!(slot.observe_children().n_items(), 1);
        h.press(&["Escape"]);
        h.assert_closed("closed after reuse");
        assert_eq!(h.selected_name(), "a.txt");
    }

    // Quick opens and closes leave nothing behind.
    for round in 0..6 {
        let name = ["a.txt", "b.txt", "c.txt"][round % 3];
        h.select(name);
        h.press(&["F3"]);
        Harness::pump(Duration::from_millis(80 * (round as u64 % 3)));
        h.press(&["Escape"]);
    }
    h.assert_closed("quick opens and closes");
    Harness::pump(Duration::from_millis(800));
    assert!(h.focus_in_panel(), "focus after quick cycles");
    assert_eq!(toplevels(), before);
    assert_eq!(h.open_handles(), 0, "all viewed files released");
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn inline_viewer_opens_closes_and_blocks_panel_shortcuts() {
    scenario("inlineviewertest", ViewerOpenIn::WindowOverlay);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn separate_viewer_window_opens_and_closes_with_escape() {
    scenario("separateviewertest", ViewerOpenIn::SeparateWindow);
}

/// Arrow keys, PgUp/PgDn, Home/End and the wheel scroll hex and text modes with
/// real X11 input, right after opening and after switching modes.
#[allow(clippy::too_many_lines, clippy::float_cmp)]
fn scroll_scenario(id: &str, mode: ViewerOpenIn) {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::new(id, mode);
    let inline = mode == ViewerOpenIn::WindowOverlay;
    let selected = || h.selected_name();

    // A large binary file opens in hex mode with the keyboard focus on the content.
    h.open("zbig.bin");
    // Only the first bytes tell that it is one, and they are read on a worker.
    h.wait("hex content has the focus on open", &|| {
        h.viewer_window()
            .and_then(|window| gtk::prelude::GtkWindowExt::focus(&window))
            .is_some_and(|focus| focus.is::<gtk::TextView>())
    });
    let adjustment = h.hex_adjustment();
    h.wait("the hex rows are laid out", &|| {
        adjustment.page_size() >= 5.0
    });
    assert_eq!(adjustment.value(), 0.0);
    assert!(
        adjustment.upper() > 60_000.0,
        "the scrollbar spans the whole 1 MiB file: {}",
        adjustment.upper()
    );
    let rows = adjustment.page_size();
    assert!(rows >= 5.0, "rows visible: {rows}");
    screenshot(&format!("{id}-hex"));
    h.press(&["Down"]);
    assert_eq!(adjustment.value(), 1.0, "Down scrolls one row");
    h.press(&["Down", "Down"]);
    assert_eq!(adjustment.value(), 3.0);
    h.press(&["Up"]);
    assert_eq!(adjustment.value(), 2.0, "Up scrolls one row back");
    h.press(&["Page_Down"]);
    assert_eq!(adjustment.value(), 2.0 + rows - 1.0, "PgDn scrolls a page");
    h.press(&["Page_Up"]);
    assert_eq!(adjustment.value(), 2.0, "PgUp scrolls a page back");
    h.press(&["End"]);
    let end = adjustment.upper() - adjustment.page_size();
    assert_eq!(adjustment.value(), end, "End shows the end of the file");
    h.press(&["Home"]);
    assert_eq!(adjustment.value(), 0.0, "Home returns to the start");
    h.press(&["Control_L+End"]);
    assert_eq!(adjustment.value(), end, "Ctrl+End");
    h.press(&["Control_L+Home"]);
    assert_eq!(adjustment.value(), 0.0, "Ctrl+Home");
    h.wheel("down", 2);
    assert_eq!(adjustment.value(), 6.0, "two wheel notches scroll six rows");
    h.wheel("up", 1);
    assert_eq!(adjustment.value(), 3.0, "wheel up scrolls back");
    // The rendered rows follow the position (first row = value * 16).
    let hex_view = descendants(&h.viewer_widget("viewer-hex-scrollbar").parent().unwrap())
        .into_iter()
        .find_map(|widget| widget.downcast::<gtk::TextView>().ok())
        .expect("hex view");
    let buffer = hex_view.buffer();
    let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
    assert!(text.starts_with("0000000000000030"), "{}", &text[..40]);
    if inline {
        assert_eq!(selected(), "zbig.bin", "keys did not move the panel cursor");
        assert!(h.window.visible_dialog().is_none(), "no panel command ran");
    }

    // Switch to text without clicking: keys still scroll.
    let text_open = |h: &Harness| {
        h.press(&["1"]);
        h.wait("text rows", &|| h.text_window().1 > 0);
        Harness::pump(Duration::from_millis(400));
    };
    h.press(&["Escape"]);
    h.assert_closed("close the hex viewer");
    h.open("zbig.txt");
    Harness::pump(Duration::from_millis(500));
    let scroll = h.text_scroll();
    let vertical = scroll.vadjustment();
    h.wait("text rows", &|| h.text_window().1 >= 100);
    assert_eq!(vertical.value(), 0.0);
    let focus = h
        .viewer_window()
        .and_then(|window| gtk::prelude::GtkWindowExt::focus(&window));
    assert!(
        focus.is_some_and(
            |focus| focus.is_ancestor(&scroll) || focus == *scroll.upcast_ref::<gtk::Widget>()
        ),
        "text content has the focus on open"
    );
    h.press(&["Down"]);
    let one = vertical.value();
    assert!(one > 5.0 && one < 80.0, "Down scrolls a line: {one}");
    h.press(&["Down", "Down"]);
    assert!(
        (vertical.value() - 3.0 * one).abs() < 3.0,
        "{}",
        vertical.value()
    );
    h.press(&["Page_Down"]);
    let after_page = vertical.value();
    assert!(
        after_page > 3.0 * one + 100.0,
        "PgDn scrolls a page: {after_page}"
    );
    h.press(&["Page_Up"]);
    assert!(vertical.value() < after_page, "PgUp scrolls back");
    let before_wheel = vertical.value();
    h.wheel("down", 2);
    let wheeled = vertical.value();
    assert!(
        wheeled > before_wheel + 10.0,
        "wheel scrolls the text: {before_wheel} -> {wheeled}"
    );
    h.wheel("up", 1);
    assert!(vertical.value() < wheeled, "wheel up scrolls back");
    // Lazy loading: End jumps to the last page of the 20000-line file.
    h.press(&["End"]);
    h.wait("last rows loaded", &|| h.text_window().1 == 20_000);
    Harness::pump(Duration::from_millis(500));
    assert!(
        vertical.value() + vertical.page_size() >= vertical.upper() - 5.0,
        "End shows the bottom: {} + {} of {}",
        vertical.value(),
        vertical.page_size(),
        vertical.upper()
    );
    // Scrolling up past the loaded window loads the previous lines.
    let (first_before, _) = h.text_window();
    assert!(
        first_before > 19_000,
        "window starts near the end: {first_before}"
    );
    let mut keys = vec!["Page_Up"; 30];
    keys.push("Up");
    h.press(&keys);
    h.wait("earlier rows loaded", &|| h.text_window().0 < first_before);
    h.press(&["Home"]);
    h.wait("start loaded", &|| h.text_window().0 == 1);
    Harness::pump(Duration::from_millis(400));
    assert_eq!(vertical.value(), 0.0, "Home returns to the first line");
    // Hex <-> text round trip keeps working.
    h.press(&["2"]);
    Harness::pump(Duration::from_millis(500));
    let adjustment = h.hex_adjustment();
    h.press(&["Down"]);
    assert_eq!(adjustment.value(), 1.0, "Down in hex after switching modes");
    text_open(&h);
    h.press(&["Down"]);
    assert!(vertical.value() > 5.0, "Down in text after switching back");
    if inline {
        assert_eq!(selected(), "zbig.txt", "keys did not move the panel cursor");
        assert!(h.window.visible_dialog().is_none(), "no panel command ran");
    }

    // The search row folds away until asked for; Esc ordering is unchanged.
    let search = h.search_entry();
    assert!(!search.is_mapped(), "search is hidden by default");
    h.press(&["Control_L+f"]);
    h.wait("search shown", &|| search.is_mapped());
    Harness::pump(Duration::from_millis(300));
    assert!(
        search.has_focus()
            || h.viewer_focus()
                .is_some_and(|focus| focus.is_ancestor(&search)),
        "Ctrl+F focuses the search entry"
    );
    search.set_text("row 777");
    screenshot(&format!("{id}-search"));
    h.press(&["Left", "Home"]);
    assert!(
        h.viewer_window().is_some(),
        "arrows edit the entry, not the view"
    );
    h.press(&["Escape"]);
    assert_eq!(search.text(), "", "first Esc clears the search text");
    h.press(&["Escape"]);
    assert!(h.viewer_window().is_some(), "second Esc leaves the entry");
    assert!(!search.is_mapped(), "search folds away");
    h.press(&["Control_L+g"]);
    Harness::pump(Duration::from_millis(400));
    screenshot(&format!("{id}-goto"));
    h.press(&["Escape"]);
    assert!(h.viewer_window().is_some(), "Esc closes only the popover");
    h.press(&["Escape"]);
    h.assert_closed("Esc closes the viewer");
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn inline_viewer_scrolls_with_keys_and_wheel() {
    scroll_scenario("inlinescrolltest", ViewerOpenIn::WindowOverlay);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn separate_viewer_scrolls_with_keys_and_wheel() {
    scroll_scenario("separatescrolltest", ViewerOpenIn::SeparateWindow);
}

/// Pages the sideways scroll range of the (unwrapped) text: `(value, upper, page)`.
fn sideways(scroll: &gtk::ScrolledWindow) -> (f64, f64, f64) {
    let adjustment = scroll.hadjustment();
    (
        adjustment.value(),
        adjustment.upper(),
        adjustment.page_size(),
    )
}

fn wide_scenario(id: &str, mode: ViewerOpenIn) {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::new(id, mode);
    h.open("zwide.txt");
    let scroll = h.text_scroll();
    h.wait("wide lines laid out", &|| {
        let (_, upper, page) = sideways(&scroll);
        upper > page + 100.0
    });
    assert_eq!(scroll.hscrollbar_policy(), gtk::PolicyType::Automatic);
    assert_eq!(sideways(&scroll).0, 0.0);
    h.press(&["Right"]);
    let after_right = sideways(&scroll).0;
    assert!(after_right > 0.0, "Right scrolls sideways: {after_right}");
    h.press(&["Right", "Right"]);
    assert!(sideways(&scroll).0 > after_right, "Right keeps scrolling");
    h.press(&["Left"]);
    assert!(sideways(&scroll).0 < after_right * 3.0, "Left scrolls back");
    // Shift extends a selection from the top line, and the view follows its
    // end to the end of the wide line below and back.
    h.press(&["Shift_L+Down", "Shift_L+End"]);
    let (value, upper, page) = sideways(&scroll);
    // The range is an estimate from the length of the widest line, so it can
    // go on a little past the end of the text.
    assert!(
        value > upper - page - 200.0,
        "Shift+End shows the line end: {value} {upper} {page}"
    );
    screenshot(&format!("{id}-unwrapped-end"));
    h.press(&["Shift_L+Home"]);
    assert_eq!(sideways(&scroll).0, 0.0, "Shift+Home shows the line start");
    // Vertical Home/End keep their meaning.
    h.press(&["End"]);
    assert_eq!(h.text_window().1, 4, "End still goes to the last line");
    h.press(&["Home"]);
    screenshot(&format!("{id}-unwrapped"));

    // W wraps: no horizontal range, Left/Right do nothing, search still works.
    assert!(!h.wrap_button().is_active());
    h.press(&["w"]);
    Harness::pump(Duration::from_millis(500));
    assert!(h.wrap_button().is_active(), "W toggles the button");
    assert_eq!(scroll.hscrollbar_policy(), gtk::PolicyType::Never);
    let (value, upper, page) = sideways(&scroll);
    assert!(
        value == 0.0 && upper <= page + 1.0,
        "no sideways range when wrapped: {value} {upper} {page}"
    );
    h.press(&["Right", "Right"]);
    assert_eq!(sideways(&scroll).0, 0.0, "Right does nothing when wrapped");
    assert!(h.window.config_snapshot().viewer.wrap_lines, "remembered");
    screenshot(&format!("{id}-wrapped"));
    let search = h.search_entry();
    search.set_text("needle");
    search.emit_activate();
    h.wait("search finds the wrapped match", &|| h.text_window().0 == 3);
    // The button turns wrapping off again.
    h.wrap_button().set_active(false);
    Harness::pump(Duration::from_millis(500));
    assert_eq!(scroll.hscrollbar_policy(), gtk::PolicyType::Automatic);
    assert!(!h.window.config_snapshot().viewer.wrap_lines);
    assert_eq!(
        crate::viewer::viewer_widget::top_visible_line(&h.text_list(), &scroll),
        Some(2),
        "the top line stays when unwrapping"
    );
    let config = std::fs::read_dir(h.work.parent().unwrap().join("config"))
        .unwrap()
        .filter_map(Result::ok)
        .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
        .collect::<String>();
    assert!(config.contains("wrap_lines = false"), "{config}");
    h.press(&["Escape"]);
    h.assert_closed("Esc closes the viewer");
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn inline_viewer_scrolls_sideways_and_wraps() {
    wide_scenario("inlinewidetest", ViewerOpenIn::WindowOverlay);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn separate_viewer_scrolls_sideways_and_wraps() {
    wide_scenario("separatewidetest", ViewerOpenIn::SeparateWindow);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn wrapped_long_line_is_split_into_rows_and_navigable_inside() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup(
        "wraplongtest",
        ViewerOpenIn::WindowOverlay,
        &|work, store| {
            store.set("viewer.wrap_lines", true).unwrap();
            // Line 2 is 48 000 bytes long with the needle deep inside it.
            let middle = format!("{}needle {}", "word ".repeat(6000), "tail ".repeat(3600));
            std::fs::write(
                work.join("zlong.txt"),
                format!("short\n{middle}\n{}\nlast\n", "x ".repeat(40)),
            )
            .unwrap();
        },
    );
    h.open("zlong.txt");
    let rows = || h.text_list().model().unwrap().n_items();
    // A page holds at most about 32 KiB of text: the long line comes later.
    h.wait("first page", &|| h.text_window().1 >= 1);
    assert_eq!(
        h.text_window(),
        (1, 1),
        "the long line is not in the first page"
    );
    let list = h.text_list();
    let scroll = h.text_scroll();
    let top = || crate::viewer::viewer_widget::top_visible_line(&list, &scroll);
    assert_eq!(top(), Some(0));
    // A match deep inside the long line is scrolled into view and marked.
    let search = h.search_entry();
    search.set_text("needle");
    search.emit_activate();
    h.wait("the match inside the long line is shown", &|| {
        descendants(list.upcast_ref()).into_iter().any(|widget| {
            widget
                .downcast::<gtk::Label>()
                .is_ok_and(|label| label.text().contains("needle") && label.attributes().is_some())
        })
    });
    h.wait("the top row belongs to the long line", &|| top() == Some(1));
    assert!(scroll.vadjustment().value() > 0.0, "scrolled into the line");
    assert!(rows() >= 10, "the long line is split into rows: {}", rows());
    assert_eq!(h.text_window().0, 2);
    // End shows the last line, Home the first, Page Down moves inside the file.
    h.press(&["End"]);
    h.wait("end of the file", &|| h.text_window() == (3, 4));
    h.press(&["Home"]);
    h.wait("start of the file", &|| top() == Some(0));
    // The long line again, now by scrolling: Page Down moves through its rows.
    h.press(&["Page_Down"]);
    h.wait("the long line is loaded", &|| h.text_window().1 >= 2);
    Harness::pump(Duration::from_millis(500));
    h.press(&["Page_Down"]);
    h.wait("Page Down enters and moves inside the long line", &|| {
        top() == Some(1)
    });
    let inside = scroll.vadjustment().value();
    h.press(&["Page_Down"]);
    h.wait("Page Down scrolls on", &|| {
        scroll.vadjustment().value() > inside
    });
    assert_eq!(top(), Some(1), "still inside the long line");
    h.press(&["Escape"]);
    h.assert_closed("closed");
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn viewer_starts_wrapped_when_configured() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup(
        "wrapconfigtest",
        ViewerOpenIn::WindowOverlay,
        &|_, store| store.set("viewer.wrap_lines", true).unwrap(),
    );
    h.open("zwide.txt");
    assert!(h.wrap_button().is_active());
    assert_eq!(h.text_scroll().hscrollbar_policy(), gtk::PolicyType::Never);
    h.press(&["w"]);
    assert_eq!(
        h.text_scroll().hscrollbar_policy(),
        gtk::PolicyType::Automatic
    );
    h.press(&["Escape"]);
    h.assert_closed("closed");
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn quick_view_scrolls_sideways_and_wraps() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::new("quickwidetest", ViewerOpenIn::WindowOverlay);
    h.select("zwide.txt");
    crate::viewer::viewer_integration::toggle_quick_view(&h.window);
    let scroll = || -> Option<gtk::ScrolledWindow> {
        let slot = h.window.quick_view_state().borrow();
        let container: gtk::Widget = slot.as_ref()?.container_widget();
        descendants(&container)
            .into_iter()
            .find(|widget| widget.widget_name() == "viewer-text-scroll")
            .and_downcast::<gtk::ScrolledWindow>()
    };
    h.wait("quick view text", &|| {
        scroll().is_some_and(|scroll| {
            let (_, upper, page) = sideways(&scroll);
            upper > page + 100.0
        })
    });
    let scroll = scroll().unwrap();
    scroll.grab_focus();
    Harness::pump(Duration::from_millis(200));
    h.press_to(false, &["Right", "Right"]);
    assert!(sideways(&scroll).0 > 0.0, "Right scrolls the quick view");
    screenshot("quickwidetest-unwrapped");
    h.press_to(false, &["w"]);
    Harness::pump(Duration::from_millis(500));
    assert_eq!(scroll.hscrollbar_policy(), gtk::PolicyType::Never);
    let (_, upper, page) = sideways(&scroll);
    assert!(upper <= page + 1.0, "no sideways range when wrapped");
    screenshot("quickwidetest-wrapped");
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn huge_file_with_long_lines_stays_responsive_sideways_and_wrapped() {
    use std::fmt::Write as _;
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("hugewidetest", ViewerOpenIn::WindowOverlay, &|work, _| {
        use std::io::Write as _;
        let line = format!("{}\n", "0123456789abcdef ".repeat(1200));
        let mut file =
            std::io::BufWriter::new(std::fs::File::create(work.join("zhuge.txt")).unwrap());
        let mut written = 0;
        while written < 50 * 1024 * 1024 {
            file.write_all(line.as_bytes()).unwrap();
            written += line.len();
        }
    });
    let started = Instant::now();
    h.open("zhuge.txt");
    let scroll = h.text_scroll();
    h.wait("first lines of the huge file", &|| {
        let (_, upper, page) = sideways(&scroll);
        upper > page + 100.0
    });
    assert!(started.elapsed() < Duration::from_secs(8), "slow open");
    let step = Instant::now();
    let mut timings = String::new();
    for keys in [
        &["Right", "Right"][..],
        &["Page_Down", "Page_Down"],
        &["Left"],
        &["w"],
        &["Page_Down"],
        &["End"],
        &["Home"],
        &["w"],
        &["Right"],
    ] {
        let one = Instant::now();
        h.press(keys);
        let _ = write!(timings, "{keys:?}={:?}; ", one.elapsed());
    }
    // A reload of the wrapped window (W, End, Home) lays out a page capped by
    // text volume, with long lines split into rows: well under a second even
    // with huge lines: laying out the full 20 rows of 20 000 characters in one
    // paragraph each was slow (several seconds a key on Pango 1.52).
    let budget = Duration::from_secs(20);
    assert!(
        step.elapsed() < budget,
        "keys on the huge file took {:?} (budget {budget:?}): {timings}",
        step.elapsed()
    );
    assert!(h.text_window().0 >= 1);
    h.press(&["Escape"]);
    h.assert_closed("closed");
    h.window.close();
}

fn wrap_shots(id: &str, theme: &str) {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::new(id, ViewerOpenIn::WindowOverlay);
    h.window
        .save_config_setting("appearance.theme", &theme)
        .unwrap();
    Harness::pump(Duration::from_millis(800));
    h.open("zwide.txt");
    Harness::pump(Duration::from_millis(500));
    screenshot(&format!("{id}-unwrapped"));
    h.press(&["w"]);
    Harness::pump(Duration::from_millis(500));
    screenshot(&format!("{id}-wrapped"));
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn viewer_wrap_screenshots_light() {
    wrap_shots("wrapshotlight", "light");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn viewer_wrap_screenshots_dark() {
    wrap_shots("wrapshotdark", "dark");
}

fn find_named(root: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
    descendants(root)
        .into_iter()
        .find(|widget| widget.widget_name() == name)
}

fn row_subtitle(root: &gtk::Widget, name: &str) -> Option<String> {
    use libadwaita::prelude::ActionRowExt;
    find_named(root, name)
        .and_downcast::<libadwaita::ActionRow>()
        .and_then(|row| row.subtitle())
        .map(|text| text.to_string())
}

fn mode_active(root: &gtk::Widget, name: &str) -> bool {
    find_named(root, name)
        .and_downcast::<gtk::ToggleButton>()
        .is_some_and(|button| button.is_active() && button.is_mapped())
}

fn quick_view_root(h: &Harness) -> gtk::Widget {
    let slot = h.window.quick_view_state().borrow();
    slot.as_ref().expect("quick view").container_widget()
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn viewer_metadata_mode_shows_image_dimensions_and_keys_switch_modes() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("viewmetadata", ViewerOpenIn::WindowOverlay, &|work, _| {
        // A decodable image (the fixture of the properties tests is not).
        gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, true, 8, 8, 5)
            .unwrap()
            .savev(work.join("zimg.png"), "png", &[])
            .unwrap();
    });
    h.open("zimg.png");
    let window: gtk::Widget = h.window.clone().upcast();
    assert!(
        mode_active(&window, "viewer-mode-preview"),
        "PNG opens as image"
    );
    h.press(&["4"]);
    h.wait("metadata mode", &|| {
        mode_active(&window, "viewer-mode-metadata")
    });
    h.wait("metadata rows", &|| {
        row_subtitle(&window, "metadata-field-image.dimensions").is_some()
    });
    assert_eq!(
        row_subtitle(&window, "metadata-field-image.dimensions").as_deref(),
        Some("8 × 5")
    );
    let size = row_subtitle(&window, "metadata-file-size").expect("size row");
    assert!(
        size.ends_with("bytes)") || size.ends_with("bytes"),
        "{size}"
    );
    assert_eq!(
        row_subtitle(&window, "metadata-file-name").as_deref(),
        Some("zimg.png")
    );
    // Search and offset controls are hidden, the content has the focus.
    let hidden = h.search_entry();
    assert!(!hidden.is_mapped(), "search is hidden in metadata mode");
    let focus = h.viewer_focus().expect("focus");
    assert_eq!(focus.widget_name(), "metadata-view");
    let status = find_named(&window, "viewer-status")
        .and_downcast::<gtk::Label>()
        .expect("status label")
        .text();
    assert!(
        status.starts_with("Metadata"),
        "status describes the mode: {status}"
    );
    screenshot("viewer-metadata-image-light");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::ForceDark);
    screenshot("viewer-metadata-image-dark");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::ForceLight);
    // Keys switch the modes.
    for (key, mode) in [
        ("2", "viewer-mode-hex"),
        ("1", "viewer-mode-text"),
        ("3", "viewer-mode-preview"),
        ("4", "viewer-mode-metadata"),
    ] {
        h.press(&[key]);
        h.wait(mode, &|| mode_active(&window, mode));
    }
    h.press(&["Escape"]);
    h.assert_closed("escape closes the metadata mode");
    assert!(h.focus_in_panel(), "focus returns to the panel");
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn quick_view_has_a_header_with_the_file_name_and_a_close_button() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("quickheader", ViewerOpenIn::WindowOverlay, &|_, _| {});
    h.select("a.txt");
    crate::viewer::viewer_integration::toggle_quick_view(&h.window);
    let root = || quick_view_root(&h);
    let labels = || {
        descendants(&root())
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
            .map(|label| label.text().to_string())
            .collect::<Vec<_>>()
    };
    h.wait("the header names the file", &|| {
        labels().starts_with(&["Quick view".to_owned(), "a.txt".to_owned()])
    });
    h.select("b.txt");
    h.wait("the name follows the cursor", &|| {
        labels().get(1).is_some_and(|name| name == "b.txt")
    });
    let close = descendants(&root())
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
        .find(|button| button.icon_name().as_deref() == Some("window-close-symbolic"))
        .expect("a close button");
    assert_eq!(
        close.tooltip_text().as_deref(),
        Some("Close Quick view (Ctrl+Q)")
    );
    // Reached by keyboard too.
    assert!(close.is_focusable() && close.grab_focus());
    close.emit_clicked();
    h.wait("quick view closed", &|| {
        h.window.quick_view_state().borrow().is_none()
    });
    h.wait("focus back in the panel", &|| h.focus_in_panel());
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn quick_view_shows_metadata_of_folders_binaries_and_text() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("quickmetadata", ViewerOpenIn::WindowOverlay, &|work, _| {
        let dir = work.join("zdir");
        std::fs::create_dir_all(dir.join("inner")).unwrap();
        std::fs::write(dir.join("big.bin"), vec![7_u8; 2_000_000]).unwrap();
        std::fs::write(dir.join("inner/small.txt"), "x").unwrap();
        std::fs::copy("/bin/true", work.join("zelf")).unwrap();
    });
    h.select("zdir");
    crate::viewer::viewer_integration::toggle_quick_view(&h.window);
    let root = || quick_view_root(&h);
    h.wait("folder contents", &|| {
        row_subtitle(&root(), "metadata-contents-size").is_some_and(|text| text.contains("bytes"))
    });
    assert_eq!(
        row_subtitle(&root(), "metadata-contents-size").as_deref(),
        Some("1.91 MiB (2000001 bytes)")
    );
    assert_eq!(
        row_subtitle(&root(), "metadata-contents-files").as_deref(),
        Some("2")
    );
    assert_eq!(
        row_subtitle(&root(), "metadata-contents-folders").as_deref(),
        Some("1")
    );
    assert_eq!(
        row_subtitle(&root(), "metadata-contents-items").as_deref(),
        Some("3")
    );
    assert_eq!(
        row_subtitle(&root(), "metadata-file-name").as_deref(),
        Some("zdir")
    );
    screenshot("quick-view-folder-metadata-light");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::ForceDark);
    screenshot("quick-view-folder-metadata-dark");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::ForceLight);
    // The size format applies live.
    h.window
        .save_config_setting("general.size_units", &"fixed_kib")
        .unwrap();
    h.wait("size follows the setting", &|| {
        row_subtitle(&root(), "metadata-contents-size").is_some_and(|text| {
            text.starts_with(&lcmd_core::SizeFormat::FixedKib.format(2_000_001))
        })
    });
    // A binary file opens in the metadata view, a text file as text.
    h.select("zbig.bin");
    h.wait("binary metadata", &|| {
        mode_active(&root(), "viewer-mode-metadata")
            && row_subtitle(&root(), "metadata-file-size").is_some()
    });
    assert_eq!(
        row_subtitle(&root(), "metadata-file-size").as_deref(),
        Some(
            format!(
                "{} (1048576 bytes)",
                lcmd_core::SizeFormat::FixedKib.format(1_048_576)
            )
            .as_str()
        )
    );
    h.select("zelf");
    h.wait("executable metadata", &|| {
        mode_active(&root(), "viewer-mode-metadata")
            && row_subtitle(&root(), "metadata-field-executable.architecture").is_some()
    });
    h.select("a.txt");
    h.wait("text view", &|| mode_active(&root(), "viewer-mode-text"));
    h.window.close();
}

/// The names of the metadata rows under `root`, in page order.
fn metadata_rows_in_order(root: &gtk::Widget) -> Vec<String> {
    let mut names = Vec::new();
    let mut stack = vec![root.clone()];
    while let Some(widget) = stack.pop() {
        let name = widget.widget_name();
        if widget.is::<libadwaita::ActionRow>() && name.starts_with("metadata-") {
            names.push(name.to_string());
            continue;
        }
        let mut children = Vec::new();
        let mut child = widget.first_child();
        while let Some(current) = child {
            child = current.next_sibling();
            children.push(current);
        }
        stack.extend(children.into_iter().rev());
    }
    names
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn certificates_show_status_and_common_name_first() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("certmetadata", ViewerOpenIn::WindowOverlay, &|work, _| {
        let chain = include_bytes!(
            "../../../../lcmd-core/src/tools/metadata/certificate/fixtures/chain.pem"
        );
        let expired = include_bytes!(
            "../../../../lcmd-core/src/tools/metadata/certificate/fixtures/expired.crt"
        );
        std::fs::write(work.join("zchain.pem"), chain).unwrap();
        std::fs::write(work.join("zexpired.crt"), expired).unwrap();
    });
    // The quick view describes a PEM file instead of showing its text.
    h.select("zchain.pem");
    crate::viewer::viewer_integration::toggle_quick_view(&h.window);
    let root = || quick_view_root(&h);
    h.wait("certificate metadata", &|| {
        mode_active(&root(), "viewer-mode-metadata")
            && row_subtitle(&root(), "metadata-field-certificate.status").is_some()
    });
    let view = find_named(&root(), "metadata-view").expect("metadata view");
    let rows = metadata_rows_in_order(&view);
    assert_eq!(
        &rows[..2],
        &[
            "metadata-field-certificate.status",
            "metadata-field-certificate.common_name"
        ],
        "{rows:?}"
    );
    assert_eq!(
        row_subtitle(&root(), "metadata-field-certificate.status").as_deref(),
        Some("Valid")
    );
    assert_eq!(
        row_subtitle(&root(), "metadata-field-certificate.common_name").as_deref(),
        Some("www.example.test")
    );
    let status = find_named(&root(), "metadata-field-certificate.status").unwrap();
    assert!(status.has_css_class("value-good"));
    let fingerprint = find_named(&root(), "metadata-field-certificate.sha256").unwrap();
    assert!(fingerprint.has_css_class("monospace-value"));
    // The certificates come before the file group.
    let file_row = rows
        .iter()
        .position(|name| name == "metadata-file-name")
        .expect("file group");
    let file_format = rows
        .iter()
        .position(|name| name == "metadata-field-certificate_file.format")
        .expect("certificate file group");
    assert!(file_format < file_row, "{rows:?}");
    // Dates are UTC.
    let until = row_subtitle(&root(), "metadata-field-certificate.not_after").unwrap();
    assert!(
        until.starts_with("2125-01-01") && until.ends_with("UTC"),
        "{until}"
    );
    screenshot("quick-view-certificate-light");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::ForceDark);
    screenshot("quick-view-certificate-dark");
    // An expired certificate says so, in the error style.
    h.select("zexpired.crt");
    h.wait("expired certificate", &|| {
        row_subtitle(&root(), "metadata-field-certificate.status")
            .is_some_and(|text| text.starts_with("Expired on 2001-01-01"))
    });
    let status = find_named(&root(), "metadata-field-certificate.status").unwrap();
    assert!(status.has_css_class("value-error"));
    screenshot("quick-view-certificate-expired-dark");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::ForceLight);
    screenshot("quick-view-certificate-expired-light");
    crate::viewer::viewer_integration::toggle_quick_view(&h.window);

    // The full viewer shows the text; its metadata page (4) puts the
    // certificate first too.
    h.open("zchain.pem");
    let window: gtk::Widget = h.window.clone().upcast();
    h.wait("text mode", &|| mode_active(&window, "viewer-mode-text"));
    h.press(&["4"]);
    h.wait("metadata page", &|| {
        mode_active(&window, "viewer-mode-metadata")
            && row_subtitle(&window, "metadata-field-certificate.status").is_some()
    });
    let view = descendants(&window)
        .into_iter()
        .find(|widget| widget.widget_name() == "metadata-view" && widget.is_mapped())
        .expect("viewer metadata page");
    let rows = metadata_rows_in_order(&view);
    assert_eq!(
        &rows[..2],
        &[
            "metadata-field-certificate.status",
            "metadata-field-certificate.common_name"
        ],
        "{rows:?}"
    );
    assert!(rows.contains(&"metadata-field-certificate.alt_names".to_owned()));
    screenshot("viewer-certificate-light");
    h.press(&["Escape"]);
    h.assert_closed("escape closes the viewer");
    h.window.close();
}

/// Switches the quick view of a member (of an archive or disk
/// image) to its Metadata mode, as the button does.
fn stream_show_metadata(root: &gtk::Widget) {
    find_named(root, "viewer-mode-metadata")
        .and_downcast::<gtk::ToggleButton>()
        .expect("metadata mode button")
        .emit_clicked();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn quick_view_shows_metadata_of_archive_members_and_folders() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("quickmember", ViewerOpenIn::WindowOverlay, &|work, _| {
        let png = gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, true, 8, 8, 5)
            .unwrap()
            .save_to_bufferv("png", &[])
            .unwrap();
        crate::tests::test_input::write_zip(
            &work.join("zarc.zip"),
            &[
                ("pics/img.png", png),
                ("pics/note.txt", b"just a note".to_vec()),
            ],
        );
    });
    let names = || -> Vec<String> {
        h.window
            .panel(h.window.active())
            .entries()
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect()
    };
    h.select("zarc.zip");
    h.window.activate_selected();
    h.wait("archive listing", &|| names().contains(&"pics".to_owned()));
    crate::viewer::viewer_integration::toggle_quick_view(&h.window);
    let root = || quick_view_root(&h);
    // A folder inside the archive: counted through the archive's VFS.
    h.select("pics");
    h.wait("folder contents", &|| {
        row_subtitle(&root(), "metadata-contents-files").is_some_and(|text| text == "2")
    });
    assert_eq!(
        row_subtitle(&root(), "metadata-file-name").as_deref(),
        Some("pics")
    );
    assert_eq!(
        row_subtitle(&root(), "metadata-contents-folders").as_deref(),
        Some("0")
    );
    assert!(
        row_subtitle(&root(), "metadata-contents-size").is_some_and(|text| text.contains("bytes")),
        "size of the folder in the archive"
    );
    h.window.activate_selected();
    h.wait("folder listing", &|| {
        names().contains(&"img.png".to_owned())
    });
    // An image member: preview first, then its metadata through the VFS.
    h.select("img.png");
    h.wait("member viewer", &|| {
        find_named(&root(), "viewer-mode-metadata").is_some()
    });
    assert!(
        find_named(&root(), "metadata-file-name").is_none()
            || !mode_active(&root(), "viewer-mode-metadata"),
        "the preview comes first"
    );
    h.wait("the picture", &|| {
        mode_active(&root(), "viewer-mode-preview")
    });
    stream_show_metadata(&root());
    h.wait("member metadata", &|| {
        row_subtitle(&root(), "metadata-field-image.dimensions").is_some()
    });
    assert_eq!(
        row_subtitle(&root(), "metadata-field-image.dimensions").as_deref(),
        Some("8 × 5")
    );
    assert_eq!(
        row_subtitle(&root(), "metadata-file-name").as_deref(),
        Some("img.png")
    );
    assert!(row_subtitle(&root(), "metadata-file-modified").is_some());
    assert!(
        row_subtitle(&root(), "metadata-file-size").is_some_and(|text| text.contains("bytes")),
        "size of the member"
    );
    assert!(
        find_named(&root(), "metadata-attr-archive.method").is_some(),
        "backend attributes of the member"
    );
    screenshot("quick-view-archive-member-metadata-light");
    // Moving on right away drops the pending result of the old file: the new
    // file shows its own preview and, on request, its own metadata.
    h.select("note.txt");
    h.wait("next member viewer", &|| {
        find_named(&root(), "viewer-mode-metadata").is_some()
            && find_named(&root(), "metadata-field-image.dimensions").is_none()
    });
    h.wait("the text", &|| mode_active(&root(), "viewer-mode-text"));
    stream_show_metadata(&root());
    h.wait("next member metadata", &|| {
        row_subtitle(&root(), "metadata-file-name").is_some()
    });
    assert_eq!(
        row_subtitle(&root(), "metadata-file-name").as_deref(),
        Some("note.txt")
    );
    assert!(row_subtitle(&root(), "metadata-field-image.dimensions").is_none());
    h.window.close();
}

/// A text member of an archive loads into the quick view asynchronously (as a
/// file over SFTP does): the text must not take the keyboard focus from the
/// panel, so Up still moves the panel cursor.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn quick_view_text_loading_late_keeps_focus_in_panel() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("quickfocus", ViewerOpenIn::WindowOverlay, &|work, _| {
        crate::tests::test_input::write_zip(
            &work.join("zarc.zip"),
            &[
                ("a.txt", b"first note".to_vec()),
                ("b.txt", b"second note".to_vec()),
            ],
        );
    });
    h.select("zarc.zip");
    h.window.activate_selected();
    h.wait("archive listing", &|| {
        h.window
            .panel(h.window.active())
            .entries()
            .iter()
            .any(|entry| entry.name == "b.txt")
    });
    crate::viewer::viewer_integration::toggle_quick_view(&h.window);
    let root = || quick_view_root(&h);
    h.select("b.txt");
    h.wait("text of the member", &|| {
        descendants(&root())
            .iter()
            .filter_map(|widget| widget.downcast_ref::<gtk::ListView>())
            .any(|list| list.is_mapped() && list.model().is_some_and(|model| model.n_items() > 0))
    });
    Harness::pump(Duration::from_millis(500));
    assert!(
        h.focus_in_panel(),
        "the loaded text keeps the focus in the panel"
    );
    h.press(&["Up"]);
    assert_eq!(h.selected_name(), "a.txt", "Up moves the panel cursor");
    h.window.close();
}

/// In a viewer window of its own, a late-loading text member takes the focus
/// (so the arrow keys scroll it).
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn separate_viewer_text_member_takes_focus_when_loaded() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup(
        "sepstreamfocus",
        ViewerOpenIn::SeparateWindow,
        &|work, _| {
            crate::tests::test_input::write_zip(
                &work.join("zarc.zip"),
                &[("a.txt", b"first note".to_vec())],
            );
        },
    );
    h.select("zarc.zip");
    h.window.activate_selected();
    h.wait("archive listing", &|| {
        h.window
            .panel(h.window.active())
            .entries()
            .iter()
            .any(|entry| entry.name == "a.txt")
    });
    h.select("a.txt");
    h.press(&["F3"]);
    h.wait("viewer window", &|| h.viewer_window().is_some());
    h.wait("text focused", &|| {
        h.viewer_focus()
            .is_some_and(|focus| focus.is::<gtk::ScrolledWindow>() || focus.is::<gtk::ListView>())
    });
    h.press(&["Escape"]);
    h.window.close();
}

/// Scrolls the metadata view to its end, so the groups of an image (below the
/// "File" group) show in a screenshot of the small test window.
fn scroll_metadata_down(root: &gtk::Widget) {
    let scroll = find_named(root, "metadata-view")
        .and_downcast::<gtk::ScrolledWindow>()
        .expect("metadata view");
    // Let the new rows be laid out so the range is complete.
    Harness::pump(Duration::from_millis(300));
    let adjustment = scroll.vadjustment();
    adjustment.set_value(adjustment.upper());
    Harness::pump(Duration::from_millis(200));
}

/// A fixture of lcmd-core (made by real tools; see the READMEs of
/// `tests/fixtures/`), decompressed.
fn image_fixture(compressed: &[u8]) -> Vec<u8> {
    use std::io::Read as _;
    let mut bytes = Vec::new();
    lcmd_core::vfs::archive::Codec::Zstd
        .decoder(Box::new(std::io::Cursor::new(compressed.to_vec())))
        .unwrap()
        .read_to_end(&mut bytes)
        .unwrap();
    bytes
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn quick_view_describes_disc_and_disk_images() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("quickimages", ViewerOpenIn::WindowOverlay, &|work, _| {
        let write = |name: &str, bytes: Vec<u8>| std::fs::write(work.join(name), bytes).unwrap();
        write(
            "zdisk.qcow2",
            image_fixture(include_bytes!(
                "../../../../lcmd-formats/tests/fixtures/vdisk/qcow2-gpt.qcow2.zst"
            )),
        );
        write(
            "zchild.qcow2",
            image_fixture(include_bytes!(
                "../../../../lcmd-formats/tests/fixtures/vdisk/qcow2-backing.qcow2.zst"
            )),
        );
        write(
            "zdisc.iso",
            image_fixture(include_bytes!(
                "../../../../lcmd-formats/tests/fixtures/cue/mode1-2048.bin.zst"
            )),
        );
        write(
            "zmixed.bin",
            image_fixture(include_bytes!(
                "../../../../lcmd-formats/tests/fixtures/cue/mixed.bin.zst"
            )),
        );
        write(
            "zmixed.cue",
            image_fixture(include_bytes!(
                "../../../../lcmd-formats/tests/fixtures/cue/mixed.cue.zst"
            )),
        );
    });
    h.select("zdisk.qcow2");
    crate::viewer::viewer_integration::toggle_quick_view(&h.window);
    let root = || quick_view_root(&h);
    let row = |name: &str| row_subtitle(&root(), name);
    h.wait("disk image groups", &|| {
        mode_active(&root(), "viewer-mode-metadata") && row("metadata-field-disk.format").is_some()
    });
    assert_eq!(
        row("metadata-field-disk.format").as_deref(),
        Some("QCOW2 disk image")
    );
    assert_eq!(row("metadata-field-disk.table").as_deref(), Some("GPT"));
    assert_eq!(row("metadata-field-disk.version").as_deref(), Some("3"));
    assert!(
        row("metadata-field-partition.1").is_some_and(|text| text.contains("FAT12 – “LCMD”")),
        "the partition row says its file system and label"
    );
    scroll_metadata_down(&root());
    screenshot("quick-view-disk-image-light");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::ForceDark);
    screenshot("quick-view-disk-image-dark");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::ForceLight);

    // An image that cannot be opened shows its format and the reason.
    h.select("zchild.qcow2");
    h.wait("failure row", &|| {
        row("metadata-field-disk.failure").is_some()
    });
    assert_eq!(
        row("metadata-field-disk.failure").as_deref(),
        Some("The parent image qcow2-v3.qcow2 of this differencing image was not found")
    );

    // A disc image: volume and the first root entries.
    h.select("zdisc.iso");
    h.wait("disc image", &|| row("metadata-field-disc.label").is_some());
    assert_eq!(
        row("metadata-field-disc.label").as_deref(),
        Some("LCMD CUE")
    );
    assert_eq!(
        row("metadata-field-contents.1").as_deref(),
        Some("README.TXT – 23 B")
    );

    // A CUE sheet: its tracks.
    h.select("zmixed.cue");
    h.wait("cue tracks", &|| row("metadata-field-track.3").is_some());
    assert_eq!(
        row("metadata-field-disc.title").as_deref(),
        Some("Mixed mode")
    );
    assert!(row("metadata-field-track.2").is_some_and(|text| text.starts_with("Audio")));
    scroll_metadata_down(&root());
    screenshot("quick-view-cue-image-light");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::ForceDark);
    screenshot("quick-view-cue-image-dark");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::ForceLight);
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn viewer_window_follows_the_size_units_setting() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::new("viewsizeunits", ViewerOpenIn::SeparateWindow);
    // A binary file opens in the metadata mode.
    h.open("zbig.bin");
    let root = || -> gtk::Widget { h.viewer_window().expect("viewer window").child().unwrap() };
    h.press(&["4"]);
    h.wait("metadata mode", &|| {
        mode_active(&root(), "viewer-mode-metadata")
    });
    h.wait("metadata rows", &|| {
        row_subtitle(&root(), "metadata-file-size").is_some()
    });
    h.window
        .save_config_setting("general.size_units", &"fixed_kib")
        .unwrap();
    let expected = format!(
        "{} (1048576 bytes)",
        lcmd_core::SizeFormat::FixedKib.format(1_048_576)
    );
    h.wait("viewer window follows the setting", &|| {
        row_subtitle(&root(), "metadata-file-size").as_deref() == Some(expected.as_str())
    });
    h.press(&["Escape"]);
    h.assert_closed("escape closes the viewer");
    h.window.close();
}

// ---- Quick view: stable while the cursor moves ----

fn flac_with_title(title: &str) -> Vec<u8> {
    let mut out = b"fLaC".to_vec();
    out.extend_from_slice(&[0, 0, 0, 34]);
    out.extend_from_slice(&4096_u16.to_be_bytes());
    out.extend_from_slice(&4096_u16.to_be_bytes());
    out.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    let packed: u64 = (44_100 << 44) | (1 << 41) | (15 << 36) | 0x1_5888;
    out.extend_from_slice(&packed.to_be_bytes());
    out.extend_from_slice(&[0; 16]);
    let mut comment = Vec::new();
    comment.extend_from_slice(&4_u32.to_le_bytes());
    comment.extend_from_slice(b"lcmd");
    let entries = [
        format!("TITLE={title}"),
        "ARTIST=Someone".to_owned(),
        "ALBUM=Test album".to_owned(),
    ];
    comment.extend_from_slice(&u32::try_from(entries.len()).unwrap().to_le_bytes());
    for entry in &entries {
        comment.extend_from_slice(&u32::try_from(entry.len()).unwrap().to_le_bytes());
        comment.extend_from_slice(entry.as_bytes());
    }
    let len = u32::try_from(comment.len()).unwrap().to_be_bytes();
    out.extend_from_slice(&[0x84, len[1], len[2], len[3]]);
    out.extend(comment);
    out.extend_from_slice(&[0xFF, 0xF8, 0x69, 0x18, 0, 0]);
    out.extend(vec![0; 64]);
    out
}

/// An MP3 with an ID3v2.3 tag (title and artist) and a few MPEG frames.
fn mp3_with_title(title: &str) -> Vec<u8> {
    let frame = |id: &[u8; 4], text: &str| {
        let mut body = vec![3_u8]; // UTF-8
        body.extend_from_slice(text.as_bytes());
        let mut out = id.to_vec();
        out.extend_from_slice(&u32::try_from(body.len()).unwrap().to_be_bytes());
        out.extend_from_slice(&[0, 0]);
        out.extend(body);
        out
    };
    let mut frames = frame(b"TIT2", title);
    frames.extend(frame(b"TPE1", "Someone"));
    let size = frames.len();
    let mut out = b"ID3\x04\x00\x00".to_vec();
    out.extend_from_slice(&[
        u8::try_from((size >> 21) & 0x7F).unwrap(),
        u8::try_from((size >> 14) & 0x7F).unwrap(),
        u8::try_from((size >> 7) & 0x7F).unwrap(),
        u8::try_from(size & 0x7F).unwrap(),
    ]);
    out.extend(frames);
    for _ in 0..8 {
        // MPEG-1 Layer III, 128 kbit/s, 44.1 kHz, 417 bytes per frame.
        out.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
        out.extend(vec![0; 413]);
    }
    out
}

/// What the quick view shows right now, as a short description. Subtrees that
/// are invisible or fully transparent do not count (a pending preview is
/// built that way).
fn quick_view_state(root: &gtk::Widget) -> String {
    use libadwaita::prelude::{ActionRowExt, PreferencesRowExt};
    fn walk(widget: &gtk::Widget, out: &mut Vec<gtk::Widget>) {
        if !widget.is_visible() || widget.opacity() == 0.0 {
            return;
        }
        out.push(widget.clone());
        let mut child = widget.first_child();
        while let Some(current) = child {
            walk(&current, out);
            child = current.next_sibling();
        }
    }
    if root.first_child().is_none() {
        return "empty".to_owned();
    }
    let mut all = Vec::new();
    walk(root, &mut all);
    let named = |name: &str| all.iter().find(|widget| widget.widget_name() == name);
    if all.iter().any(|widget| {
        widget
            .downcast_ref::<gtk::Label>()
            .is_some_and(|label| label.text() == "Loading preview…")
    }) {
        return "loading".to_owned();
    }
    if let Some(row) =
        named("metadata-file-name").and_then(|w| w.downcast_ref::<libadwaita::ActionRow>())
    {
        let name = row.subtitle().unwrap_or_default();
        return match named("metadata-field-tags.title")
            .and_then(|w| w.downcast_ref::<libadwaita::ActionRow>())
        {
            Some(title) => format!("meta:{name}:{}", title.subtitle().unwrap_or_default()),
            None => format!("meta-partial:{name}"),
        };
    }
    if all.iter().any(|widget| {
        widget
            .downcast_ref::<libadwaita::ActionRow>()
            .is_some_and(|row| row.title() == "Reading metadata…")
    }) {
        return "spinner".to_owned();
    }
    for widget in &all {
        if let Some(list) = widget.downcast_ref::<gtk::ListView>()
            && let Some(model) = list.model()
            && model.n_items() > 0
        {
            let first = model
                .item(0)
                .and_downcast::<gtk::StringObject>()
                .map(|item| item.string().to_string())
                .unwrap_or_default();
            return format!("text:{}", first.trim());
        }
    }
    "blank".to_owned()
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn quick_view_stays_stable_while_the_cursor_moves() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let long: String = "Very long title without any break ".repeat(30);
    let unbroken = "x".repeat(300);
    let h = Harness::with_setup("quicksmooth", ViewerOpenIn::WindowOverlay, &|work, _| {
        std::fs::write(work.join("m1.flac"), flac_with_title("Short flac")).unwrap();
        std::fs::write(work.join("m2.flac"), flac_with_title(&long)).unwrap();
        std::fs::write(work.join("m3.mp3"), mp3_with_title(&unbroken)).unwrap();
        std::fs::write(work.join("m4.mp3"), mp3_with_title("Plain mp3")).unwrap();
    });
    h.select("m1.flac");
    crate::viewer::viewer_integration::toggle_quick_view(&h.window);
    let root = || quick_view_root(&h);
    h.wait("first metadata", &|| {
        quick_view_state(&root()) == "meta:m1.flac:Short flac"
    });
    Harness::pump(Duration::from_millis(500));

    // Sample every frame.
    let states_log: Rc<RefCell<Vec<String>>> = Rc::default();
    let widths: Rc<RefCell<std::collections::BTreeSet<(i32, i32)>>> = Rc::default();
    let quick = root();
    let other = h
        .window
        .panel(h.window.active())
        .clone()
        .upcast::<gtk::Widget>();
    let tick = {
        let (states_log, widths, quick) = (states_log.clone(), widths.clone(), quick.clone());
        h.window.add_tick_callback(move |_, _| {
            let state = quick_view_state(&quick);
            let mut seen = states_log.borrow_mut();
            if seen.last() != Some(&state) {
                seen.push(state);
            }
            widths.borrow_mut().insert((quick.width(), other.width()));
            glib::ControlFlow::Continue
        })
    };
    let order = [
        "m2.flac", "m3.mp3", "m4.mp3", "m1.flac", "a.txt", "b.txt", "m2.flac", "m4.mp3",
    ];
    let mut per_move = Vec::new();
    for name in order {
        let before = states_log.borrow().len();
        h.select(name);
        h.wait("new item shown", &|| {
            let state = quick_view_state(&root());
            if name.starts_with(['a', 'b']) {
                state.starts_with("text:")
            } else {
                state.starts_with(&format!("meta:{name}:"))
            }
        });
        Harness::pump(Duration::from_millis(200));
        per_move.push((name, states_log.borrow()[before..].to_vec()));
    }
    tick.remove();
    let mut intermediate = 0;
    for (name, states) in &per_move {
        eprintln!(
            "QUICKSTATES {name}: {:?}",
            states
                .iter()
                .map(|s| s.chars().take(24).collect::<String>())
                .collect::<Vec<_>>()
        );
        intermediate += states
            .iter()
            .filter(|state| !(state.starts_with("meta:") || state.starts_with("text:")))
            .count();
    }
    eprintln!("QUICKSTATES intermediate total: {intermediate}");
    eprintln!("QUICKSTATES widths (quick, other): {:?}", widths.borrow());
    if let Some(dir) = std::env::var_os("LCMD_SHOT_DIR") {
        let lines: Vec<String> = per_move
            .iter()
            .map(|(name, states)| format!("{name}: {states:?}").chars().take(300).collect())
            .collect();
        let report = format!(
            "intermediate: {intermediate}\nwidths: {:?}\n{}\n",
            widths.borrow(),
            lines.join("\n")
        );
        let _ = std::fs::write(std::path::Path::new(&dir).join("quickstates.txt"), report);
    }
    screenshot("quick-view-audio-light");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::ForceDark);
    screenshot("quick-view-audio-dark");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::ForceLight);
    assert_eq!(intermediate, 0, "intermediate states (see QUICKSTATES)");
    assert_eq!(
        widths.borrow().len(),
        1,
        "pane widths changed: {:?}",
        widths.borrow()
    );
    h.window.close();
}

/// A PNG larger than the viewer window, with a 3:2 aspect ratio.
fn write_large_png(path: &std::path::Path, width: i32, height: i32) {
    let pixbuf =
        gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, true, 8, width, height)
            .unwrap();
    pixbuf.fill(0x3584_e4ff);
    // A red block in the top-left and a green one in the bottom-right corner
    // show that the whole image is visible.
    let (block_w, block_h) = (width / 4, height / 4);
    pixbuf
        .new_subpixbuf(0, 0, block_w, block_h)
        .fill(0xe01b_24ff);
    pixbuf
        .new_subpixbuf(width - block_w, height - block_h, block_w, block_h)
        .fill(0x33d1_7aff);
    pixbuf.savev(path, "png", &[]).unwrap();
}

fn image_widgets(window: &gtk::Widget) -> (gtk::ScrolledWindow, gtk::Picture) {
    (
        find_named(window, "viewer-image-scroll")
            .and_downcast::<gtk::ScrolledWindow>()
            .expect("image scroll"),
        find_named(window, "viewer-image")
            .and_downcast::<gtk::Picture>()
            .expect("picture"),
    )
}

/// The picture sits in the middle of the viewport in each direction where it
/// is smaller than the viewport.
fn assert_centred(scroll: &gtk::ScrolledWindow, picture: &gtk::Picture) {
    let point = picture
        .compute_point(scroll, &gtk::graphene::Point::new(0.0, 0.0))
        .expect("picture and scroll share a root");
    for (offset, page, size, axis) in [
        (
            f64::from(point.x()),
            scroll.hadjustment().page_size(),
            f64::from(picture.width()),
            "x",
        ),
        (
            f64::from(point.y()),
            scroll.vadjustment().page_size(),
            f64::from(picture.height()),
            "y",
        ),
    ] {
        if size < page {
            assert!(
                (offset - (page - size) / 2.0).abs() <= 1.5,
                "centred in {axis}: offset {offset}, viewport {page}, image {size}"
            );
        }
    }
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn large_image_opens_fitted_follows_resize_and_f_toggles_original_size() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("viewimagefit", ViewerOpenIn::WindowOverlay, &|work, _| {
        write_large_png(&work.join("zlarge.png"), 3000, 2000);
        write_large_png(&work.join("zsmall.png"), 40, 30);
    });
    h.open("zlarge.png");
    let window: gtk::Widget = h.window.clone().upcast();
    let (scroll, picture) = image_widgets(&window);
    h.wait("image shown fitted", &|| {
        picture.paintable().is_some()
            && picture.width() > 100
            && f64::from(picture.width()) <= scroll.hadjustment().page_size()
            && f64::from(picture.height()) <= scroll.vadjustment().page_size()
    });
    let ratio = f64::from(picture.width()) / f64::from(picture.height());
    assert!((ratio - 1.5).abs() < 0.02, "aspect ratio kept: {ratio}");
    assert!(picture.width() < 3000, "scaled down: {}", picture.width());
    assert_eq!(
        scroll.hadjustment().upper().round(),
        scroll.hadjustment().page_size().round()
    );
    assert_centred(&scroll, &picture);
    screenshot("viewer-image-fit");
    // A smaller window shows it smaller still.
    let before = picture.width();
    h.window.set_default_size(700, 500);
    h.wait("follows the resize", &|| picture.width() < before);
    assert!(f64::from(picture.width()) <= scroll.hadjustment().page_size());
    // F shows it 1:1 (scrolling), F again fits.
    h.press(&["f"]);
    h.wait("original size", &|| picture.width() == 3000);
    assert_eq!(picture.height(), 2000);
    h.press(&["f"]);
    h.wait("fitted again", &|| picture.width() < 3000);
    h.press(&["Escape"]);
    h.assert_closed("Esc closes the viewer");
    // A small image is never enlarged.
    h.open("zsmall.png");
    let (_, small) = image_widgets(&window);
    h.wait("small image at 1:1", &|| small.paintable().is_some());
    Harness::pump(Duration::from_millis(300));
    assert_eq!((small.width(), small.height()), (40, 30));
    let (small_scroll, _) = image_widgets(&window);
    assert_centred(&small_scroll, &small);
    h.press(&["Escape"]);
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn image_scale_setting_original_shows_large_image_one_to_one() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup(
        "viewimageorig",
        ViewerOpenIn::WindowOverlay,
        &|work, store| {
            write_large_png(&work.join("zlarge.png"), 3000, 2000);
            store.set("viewer.image_scale", "original").unwrap();
        },
    );
    h.open("zlarge.png");
    let window: gtk::Widget = h.window.clone().upcast();
    let (scroll, picture) = image_widgets(&window);
    h.wait("image shown", &|| picture.paintable().is_some());
    Harness::pump(Duration::from_millis(300));
    assert_eq!((picture.width(), picture.height()), (3000, 2000));
    assert!(scroll.hadjustment().upper() >= 3000.0, "scrolls sideways");
    h.press(&["f"]);
    h.wait("fitted", &|| picture.width() < 3000);
    h.press(&["Escape"]);
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn quick_view_fits_a_large_image_and_follows_the_setting() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("quickimagefit", ViewerOpenIn::WindowOverlay, &|work, _| {
        write_large_png(&work.join("zlarge.png"), 3000, 2000);
    });
    h.select("zlarge.png");
    crate::viewer::viewer_integration::toggle_quick_view(&h.window);
    h.wait("quick view image page", &|| {
        find_named(&quick_view_root(&h), "viewer-image").is_some()
    });
    let (scroll, picture) = image_widgets(&quick_view_root(&h));
    h.wait("quick view fits the image", &|| {
        picture.paintable().is_some()
            && picture.width() > 50
            && f64::from(picture.width()) <= scroll.hadjustment().page_size()
            && f64::from(picture.height()) <= scroll.vadjustment().page_size()
    });
    assert!(picture.width() < 3000, "scaled down: {}", picture.width());
    assert_centred(&scroll, &picture);
    screenshot("quick-view-image-fit");
    h.window
        .save_config_setting("viewer.image_scale", &"original")
        .unwrap();
    h.wait("quick view shows it 1:1", &|| picture.width() == 3000);
    h.window.close();
}

/// The scrolled window of the Quick View that holds the text.
fn quick_view_text_scroll(root: &gtk::Widget) -> Option<gtk::ScrolledWindow> {
    descendants(root)
        .into_iter()
        .filter(gtk::Widget::is_mapped)
        .filter_map(|widget| widget.downcast::<gtk::ScrolledWindow>().ok())
        .find(|scroll| {
            descendants(scroll.upcast_ref())
                .iter()
                .any(|widget| widget.is::<gtk::TextView>() || widget.is::<gtk::ListView>())
        })
}

fn quick_view_focused(h: &Harness) -> bool {
    crate::viewer::viewer_integration::quick_view_has_focus(&h.window)
}

/// Tab goes into the Quick View, which keeps its side while the arrow and page
/// keys scroll it; Tab again returns to the panel on its cursor row.
fn tab_scrolls_quick_view(h: &Harness, name: &str) {
    h.select(name);
    crate::viewer::viewer_integration::toggle_quick_view(&h.window);
    let root = || quick_view_root(h);
    h.wait("quick view text", &|| {
        quick_view_text_scroll(&root()).is_some_and(|scroll| scroll.vadjustment().upper() > 500.0)
    });
    Harness::pump(Duration::from_millis(500));
    let active = h.window.active();
    let side = crate::viewer::viewer_integration::quick_view_side(&h.window);
    assert!(side.is_some());
    assert!(h.focus_in_panel());
    h.press(&["Tab"]);
    assert!(
        quick_view_focused(h),
        "Tab moves the focus into the preview"
    );
    assert_eq!(h.window.active(), active, "the active panel stays");
    assert_eq!(
        crate::viewer::viewer_integration::quick_view_side(&h.window),
        side
    );
    let scroll = quick_view_text_scroll(&root()).expect("text scroll");
    let before = scroll.vadjustment().value();
    h.press(&["Page_Down", "Down", "Down"]);
    let after = scroll.vadjustment().value();
    assert!(
        after > before,
        "keys scroll the preview: {before} -> {after}"
    );
    assert!(
        quick_view_focused(h),
        "focus after scrolling: {:?}",
        h.focus()
    );
    assert_eq!(h.selected_name(), name, "the panel cursor did not move");
    h.press(&["End"]);
    assert!(scroll.vadjustment().value() >= after, "End scrolls on");
    // Tab, Shift+Tab and Escape return to the panel.
    for key in ["Tab", "Shift_L+Tab", "Escape"] {
        h.press(&[key]);
        assert!(h.focus_in_panel(), "{key} returns to the panel");
        assert!(!quick_view_focused(h));
        assert_eq!(h.window.active(), active);
        assert_eq!(
            crate::viewer::viewer_integration::quick_view_side(&h.window),
            side
        );
        assert_eq!(h.selected_name(), name);
        h.press(&["Tab"]);
        assert!(quick_view_focused(h), "Tab enters again after {key}");
    }
    // Ctrl+Q closes the Quick View and gives the panel the focus.
    h.press(&["Control_L+q"]);
    assert_eq!(
        crate::viewer::viewer_integration::quick_view_side(&h.window),
        None
    );
    assert!(h.focus_in_panel(), "Ctrl+Q leaves the focus in the panel");
    assert_eq!(h.window.active(), active);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn tab_moves_into_a_local_quick_view_and_back() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::new("quicktablocal", ViewerOpenIn::WindowOverlay);
    tab_scrolls_quick_view(&h, "zbig.txt");
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn tab_moves_into_a_quick_view_of_an_archive_member() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("quicktabmember", ViewerOpenIn::WindowOverlay, &|work, _| {
        let text = "member row\n".repeat(400);
        crate::tests::test_input::write_zip(
            &work.join("zarc.zip"),
            &[
                ("a.txt", b"first".to_vec()),
                ("long.txt", text.into_bytes()),
            ],
        );
    });
    h.select("zarc.zip");
    h.window.activate_selected();
    h.wait("archive listing", &|| {
        h.window
            .panel(h.window.active())
            .entries()
            .iter()
            .any(|entry| entry.name == "long.txt")
    });
    tab_scrolls_quick_view(&h, "long.txt");
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn tab_without_quick_view_still_switches_panels() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::new("quicktabnone", ViewerOpenIn::WindowOverlay);
    let active = h.window.active();
    h.press(&["Tab"]);
    assert_ne!(h.window.active(), active, "Tab switches the panel");
    h.press(&["Tab"]);
    assert_eq!(h.window.active(), active);
    h.window.close();
}

// ----- syntax colours ---------------------------------------------------------

const A_TOML: &str = "# A comment\nname = \"demo\"\ncount = 42\n\n[package]\nenabled = true\n";
const B_JSON: &str = "{\n  \"name\": \"demo\",\n  \"count\": 42,\n  \"tags\": [\"a\", \"b\"],\n  \"ok\": true,\n  \"none\": null\n}\n";
const C_YAML: &str = "# CI settings\nname: demo\nversion: 1.2\non:\n  push:\n    branches: [main, dev]\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - name: Build\n        run: |\n          cargo build\n          cargo test\n      - uses: \"actions/cache@v4\"\n";
const D_DIFF: &str = "diff --git a/src/main.rs b/src/main.rs\nindex 83db48f..bf2a3c1 100644\n--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1,4 +1,5 @@ fn main() {\n fn main() {\n-    println!(\"old\");\n+    println!(\"new\");\n+    println!(\"more\");\n }\n";
const F_SH: &str = "#!/bin/bash\n# Deploy\nNAME=\"demo\"\ngreet() {\n  echo \"Hello, $NAME\" # say hi\n}\nif [ -f \"$NAME.txt\" ]; then\n  cat <<EOF > out.txt\nName: $NAME\nEOF\nfi\n";
const G_XML: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!-- A comment -->\n<project xmlns=\"http://example.com/ns\">\n  <name id='a'>Fish &amp; Chips</name>\n  <data><![CDATA[ if (a < b) {} ]]></data>\n  <empty attr=\"x\"/>\n</project>\n";
const H_MD: &str = "# Title\nSome *emphasis*, **strong** text and `inline code`.\nA [link](https://example.com) and a list:\n- item one\n- [x] done\n> A quote\n\n```python\ndef f(x):\n    return x  # done\n```\n";
const I_CSV: &str =
    "id,name,price,note\n1,\"Smith, John\",9.99,\"said \"\"hi\"\"\"\n2,\"multi\nline\",3,plain\n";
const J_RS: &str = "//! A small crate\nuse std::collections::HashMap;\n\n/* a /* nested */ comment */\n#[derive(Debug, Clone)]\npub struct Point<'a> {\n    name: &'a str,\n    x: f64,\n}\n\nimpl<'a> Point<'a> {\n    pub fn new(name: &'a str) -> Self {\n        let raw = r#\"a \"quoted\" word\"#;\n        let n = 0xFF_u8 + 1_000;\n        println!(\"{} {raw}\", name);\n        Self { name, x: 1.5 } // done\n    }\n}\n";
const K_TS: &str = "// TypeScript\ninterface User {\n  readonly id: number;\n  name?: string;\n}\n\nexport class Repo<T extends { id: number }> {\n  @Log()\n  async find(id: number): Promise<T | undefined> {\n    const label = `item-${id}`;\n    const ok = /^\\d+$/.test(label) && id / 2 > 1;\n    return this.items.get(id) ?? undefined;\n  }\n}\n";
const L_SQL: &str = "-- Users and their orders\nCREATE TABLE IF NOT EXISTS users (\n    id SERIAL PRIMARY KEY,\n    name VARCHAR(100) NOT NULL DEFAULT 'it''s'\n);\n\n/* report */\nselect u.id, count(*) as total, 1.5e3\nfrom users u\nleft join orders o on o.user_id = u.id\nwhere u.name like 'a%' and u.age >= 18\ngroup by u.id;\n";
const E_LOG: &str = "2024-03-05T10:15:30.123Z INFO  server started on 127.0.0.1:8080 pid=4242\n2024-03-05 10:15:31,456 ERROR failed to open \"/var/db/file\": Permission denied\nMar  5 10:15:32 myhost sshd[1234]: WARNING: login from 192.168.1.20 refused\n2024-03-05 10:15:33 DEBUG cache hit key=user:42\n[2024-03-05T10:15:34+0100] [ALPM] installed foo (1.0-1)\n";

/// A TOML file of 6000 lines with a multi-line string over lines 2031 to 2071
/// (across the checkpoint at line 2049).
fn big_toml() -> String {
    use std::fmt::Write as _;
    let mut text = String::from("# big\n");
    for index in 1..6000 {
        match index {
            2030 => text.push_str("blob = \"\"\"\n"),
            2031..=2069 => {
                let _ = writeln!(text, "  continuation text {index}");
            }
            2070 => text.push_str("\"\"\"\n"),
            _ => {
                let _ = writeln!(text, "key{index} = {index}");
            }
        }
    }
    text
}

/// A shell script of 6000 lines with a here document over lines 2031 to 2071
/// (across the checkpoint at line 2049): its lines look like commands.
fn big_shell() -> String {
    use std::fmt::Write as _;
    let mut text = String::from("#!/bin/sh\n");
    for index in 1..6000 {
        match index {
            2030 => text.push_str("cat <<EOF\n"),
            2031..=2069 => {
                let _ = writeln!(text, "echo continuation {index}");
            }
            2070 => text.push_str("EOF\n"),
            _ => {
                let _ = writeln!(text, "echo line {index}");
            }
        }
    }
    text
}

fn syntax_files(work: &std::path::Path, store: &mut ConfigStore) {
    for (name, text) in [
        ("a.toml", A_TOML),
        ("b.json", B_JSON),
        ("c.yaml", C_YAML),
        ("d.diff", D_DIFF),
        ("e.log", E_LOG),
        ("f.sh", F_SH),
        ("g.xml", G_XML),
        ("h.md", H_MD),
        ("i.csv", I_CSV),
        ("j.rs", J_RS),
        ("k.ts", K_TS),
        ("l.sql", L_SQL),
    ] {
        std::fs::write(work.join(name), text).unwrap();
    }
    std::fs::write(work.join("big.toml"), big_toml()).unwrap();
    std::fs::write(work.join("big.sh"), big_shell()).unwrap();
    // Larger than the 1 MiB limit set below.
    let huge = (0..120_000).fold(String::new(), |mut text, index| {
        use std::fmt::Write as _;
        let _ = writeln!(text, "key{index} = {index}");
        text
    });
    std::fs::write(work.join("huge.toml"), huge).unwrap();
    store.set("viewer.highlight_limit_mib", 1_u32).unwrap();
}

/// The text label of the row of 1-based line `number`, if it is loaded.
fn row_label(root: &gtk::Widget, number: u64) -> Option<gtk::Label> {
    let name = format!("viewer-line-{number}");
    descendants(root)
        .into_iter()
        .find(|widget| widget.widget_name() == name && widget.is::<gtk::Label>())
        .and_then(|label| label.next_sibling())
        .and_downcast::<gtk::Label>()
}

/// The foreground colours of a label: start byte, end byte and colour.
fn foregrounds(label: &gtk::Label) -> Vec<(u32, u32, (u16, u16, u16))> {
    let Some(list) = label.attributes() else {
        return Vec::new();
    };
    list.attributes()
        .iter()
        .filter(|attribute| attribute.type_() == gtk::pango::AttrType::Foreground)
        .filter_map(|attribute| {
            let color = attribute.downcast_ref::<gtk::pango::AttrColor>()?.color();
            Some((
                attribute.start_index(),
                attribute.end_index(),
                (color.red(), color.green(), color.blue()),
            ))
        })
        .collect()
}

fn syntax_colour(kind: lcmd_core::viewer::syntax::TokenKind) -> (u16, u16, u16) {
    crate::viewer::viewer_widget::palette_color(kind).expect("palette colour")
}

fn viewer_root(h: &Harness) -> gtk::Widget {
    h.viewer_window()
        .expect("viewer open")
        .child()
        .expect("child")
}

fn syntax_list(root: &gtk::Widget) -> gtk::DropDown {
    descendants(root)
        .into_iter()
        .find(|widget| widget.widget_name() == "viewer-syntax")
        .and_downcast::<gtk::DropDown>()
        .expect("syntax list")
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn viewer_colours_a_toml_file_and_follows_the_syntax_choice() {
    use lcmd_core::viewer::syntax::TokenKind;
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("syntaxtoml", ViewerOpenIn::WindowOverlay, &syntax_files);
    h.open("a.toml");
    let root = viewer_root(&h);
    h.wait("coloured rows", &|| {
        row_label(&root, 2).is_some_and(|label| !foregrounds(&label).is_empty())
    });
    // `name = "demo"`: the key, then the string; the comment line is italic grey.
    let line2 = foregrounds(&row_label(&root, 2).unwrap());
    assert!(
        line2.contains(&(0, 4, syntax_colour(TokenKind::Key))),
        "{line2:?}"
    );
    assert!(
        line2.contains(&(7, 13, syntax_colour(TokenKind::String))),
        "{line2:?}"
    );
    assert_ne!(
        syntax_colour(TokenKind::Key),
        syntax_colour(TokenKind::String)
    );
    let line1 = foregrounds(&row_label(&root, 1).unwrap());
    assert_eq!(line1, vec![(0, 11, syntax_colour(TokenKind::Comment))]);
    let line5 = foregrounds(&row_label(&root, 5).unwrap());
    assert!(
        line5.contains(&(1, 8, syntax_colour(TokenKind::Tag))),
        "{line5:?}"
    );
    let list = syntax_list(&root);
    assert_eq!(list.selected(), 0);
    assert_eq!(
        list.selected_item()
            .and_downcast::<gtk::StringObject>()
            .unwrap()
            .string(),
        "Auto-detect (TOML)"
    );

    // Plain text: no colours; Auto again: colours.
    list.set_selected(1);
    h.wait("plain rows", &|| {
        row_label(&root, 2).is_some_and(|label| label.attributes().is_none())
    });
    list.set_selected(0);
    h.wait("coloured rows again", &|| {
        row_label(&root, 2).is_some_and(|label| !foregrounds(&label).is_empty())
    });
    // Another syntax by hand: the same text read as JSON has no key.
    let json = lcmd_core::viewer::syntax::languages()
        .iter()
        .position(|language| language.id == "json")
        .unwrap();
    list.set_selected(u32::try_from(json + 2).unwrap());
    h.wait("rows coloured as JSON", &|| {
        row_label(&root, 2).is_some_and(|label| {
            foregrounds(&label)
                .iter()
                .all(|(_, _, c)| *c != syntax_colour(TokenKind::Key))
        })
    });
    list.set_selected(0);
    h.wait("auto again", &|| {
        row_label(&root, 2).is_some_and(|label| {
            foregrounds(&label)
                .iter()
                .any(|(_, _, c)| *c == syntax_colour(TokenKind::Key))
        })
    });

    // S opens the list and Esc closes only the list, not the viewer.
    h.press(&["s"]);
    h.wait("the list opens", &|| {
        descendants(list.upcast_ref())
            .into_iter()
            .any(|widget| widget.is::<gtk::Popover>() && widget.is_mapped())
    });
    h.press(&["Escape"]);
    h.wait("the list closes", &|| {
        !descendants(list.upcast_ref())
            .into_iter()
            .any(|widget| widget.is::<gtk::Popover>() && widget.is_mapped())
    });
    assert!(h.viewer_window().is_some(), "the viewer stays open");
    h.press(&["Escape"]);
    h.assert_closed("closed with Escape");
    h.window.close();
}

const MAIL: &str = "Subject: Lunch\nContent-Type: multipart/mixed; boundary=frontier\n\n\
    --frontier\n\n> Noon?\nYes.\n--frontier--\n";

/// A file name of a Maildir whose host name ends like a Perl script.
const MAILDIR_NAME: &str = "1700000000.M1P2.mail.example.pl";

fn mail_files(work: &std::path::Path, _: &mut ConfigStore) {
    std::fs::write(work.join("mail.eml"), MAIL).unwrap();
    std::fs::write(work.join("notes"), "Subject: things to do\n\n> milk\n").unwrap();
    std::fs::create_dir(work.join("cur")).unwrap();
    std::fs::write(work.join("cur").join(MAILDIR_NAME), MAIL).unwrap();
    crate::tests::test_input::write_zip(
        &work.join("zmail.zip"),
        &[(&format!("cur/{MAILDIR_NAME}"), MAIL.as_bytes().to_vec())],
    );
}

/// The rows of `MAIL` have their colours, and the syntax list says why.
fn assert_mail_colours(h: &Harness) {
    use lcmd_core::viewer::syntax::TokenKind;
    let root = viewer_root(h);
    h.wait("coloured message", &|| {
        has_colour(&root, 1, TokenKind::Key) && has_colour(&root, 6, TokenKind::Keyword)
    });
    assert!(has_colour(&root, 1, TokenKind::String));
    assert!(has_colour(&root, 4, TokenKind::Changed), "border");
    assert!(has_colour(&root, 8, TokenKind::Changed), "last border");
    assert_eq!(
        syntax_list(&root)
            .selected_item()
            .and_downcast::<gtk::StringObject>()
            .unwrap()
            .string(),
        "Auto-detect (E-mail message)"
    );
}

/// Enters the folder `name` of the active panel, which has a `child`.
fn enter(h: &Harness, name: &str, child: &str) {
    h.select(name);
    h.window.activate_selected();
    h.wait("folder listing", &|| {
        h.window
            .panel(h.window.active())
            .entries()
            .iter()
            .any(|entry| entry.name.to_string_lossy() == child)
    });
}

fn close_viewer(h: &Harness) {
    h.press(&["Escape"]);
    h.assert_closed("closed with Escape");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn viewer_colours_the_source_of_a_message() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("syntaxmail", ViewerOpenIn::WindowOverlay, &mail_files);
    h.open("mail.eml");
    assert_mail_colours(&h);
    screenshot("viewer-message-light");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::ForceDark);
    Harness::pump(Duration::from_millis(500));
    assert_mail_colours(&h);
    screenshot("viewer-message-dark");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::ForceLight);
    close_viewer(&h);

    // The same start outside a Maildir, in a file whose name says nothing.
    h.open("notes");
    let root = viewer_root(&h);
    h.wait("rows", &|| row_label(&root, 3).is_some());
    for line in [1, 3] {
        assert_eq!(foregrounds(&row_label(&root, line).unwrap()).len(), 0);
    }
    close_viewer(&h);

    // A file of a Maildir in an archive, whose copy has no folder.
    enter(&h, "zmail.zip", "cur");
    enter(&h, "cur", MAILDIR_NAME);
    h.open(MAILDIR_NAME);
    assert_mail_colours(&h);
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn viewer_colours_a_message_of_a_maildir() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("syntaxmaildir", ViewerOpenIn::WindowOverlay, &mail_files);
    enter(&h, "cur", MAILDIR_NAME);
    h.open(MAILDIR_NAME);
    assert_mail_colours(&h);
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn viewer_keeps_a_multi_line_string_after_a_jump_into_a_large_file() {
    use lcmd_core::viewer::syntax::TokenKind;
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("syntaxjump", ViewerOpenIn::WindowOverlay, &syntax_files);
    h.open("big.toml");
    let root = viewer_root(&h);
    h.wait("first rows coloured", &|| {
        row_label(&root, 2).is_some_and(|label| !foregrounds(&label).is_empty())
    });
    // A jump into the middle of the multi-line string: the page starts at line
    // 2051 and must know it is inside the string (a lexer started there would
    // take `continuation` for a key).
    let search = h.search_entry();
    search.set_text("continuation text 2051");
    search.emit_activate();
    h.wait("the match is shown", &|| {
        row_label(&root, 2052).is_some_and(|label| !foregrounds(&label).is_empty())
    });
    assert!(
        row_label(&root, 3).is_none(),
        "the window moved to the middle"
    );
    let row = foregrounds(&row_label(&root, 2052).unwrap());
    let string = syntax_colour(TokenKind::String);
    assert!(
        row.iter()
            .any(|(start, _, colour)| *start == 0 && *colour == string),
        "{row:?}"
    );
    assert!(
        row.iter()
            .all(|(_, _, colour)| *colour != syntax_colour(TokenKind::Key)),
        "{row:?}"
    );
    // A following line inside the string is a string; the closing line too.
    let next = foregrounds(&row_label(&root, 2053).unwrap());
    assert_eq!(
        next.first().map(|(_, _, colour)| *colour),
        Some(string),
        "{next:?}"
    );
    // After the string, keys are keys again.
    h.press(&["Control_L+End"]);
    h.wait("the end is shown", &|| row_label(&root, 5999).is_some());
    h.wait("end rows coloured", &|| {
        row_label(&root, 5999).is_some_and(|label| !foregrounds(&label).is_empty())
    });
    let last = foregrounds(&row_label(&root, 5999).unwrap());
    assert!(
        last.iter()
            .any(|(start, _, colour)| *start == 0 && *colour == syntax_colour(TokenKind::Key)),
        "{last:?}"
    );
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn viewer_keeps_a_here_document_after_a_jump_into_a_large_script() {
    use lcmd_core::viewer::syntax::TokenKind;
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("syntaxheredoc", ViewerOpenIn::WindowOverlay, &syntax_files);
    h.open("big.sh");
    let root = viewer_root(&h);
    h.wait("first rows coloured", &|| {
        row_label(&root, 2).is_some_and(|label| !foregrounds(&label).is_empty())
    });
    // A jump into the middle of the here document: a lexer started there would
    // take `echo` for a command.
    let search = h.search_entry();
    search.set_text("continuation 2051");
    search.emit_activate();
    h.wait("the match is shown", &|| {
        row_label(&root, 2052).is_some_and(|label| !foregrounds(&label).is_empty())
    });
    assert!(
        row_label(&root, 3).is_none(),
        "the window moved to the middle"
    );
    let string = syntax_colour(TokenKind::String);
    let row = foregrounds(&row_label(&root, 2052).unwrap());
    assert!(
        row.iter()
            .any(|(start, _, colour)| *start == 0 && *colour == string),
        "{row:?}"
    );
    assert!(
        row.iter()
            .all(|(_, _, colour)| *colour != syntax_colour(TokenKind::Keyword)),
        "{row:?}"
    );
    // After the end word, commands are commands again.
    h.press(&["Control_L+End"]);
    h.wait("the end is shown", &|| row_label(&root, 5999).is_some());
    h.wait("end rows coloured", &|| {
        row_label(&root, 5999).is_some_and(|label| !foregrounds(&label).is_empty())
    });
    let last = foregrounds(&row_label(&root, 5999).unwrap());
    assert!(
        last.iter()
            .any(|(start, _, colour)| *start == 0 && *colour == syntax_colour(TokenKind::Keyword)),
        "{last:?}"
    );
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn search_match_stays_on_top_of_syntax_colours() {
    use lcmd_core::viewer::syntax::TokenKind;
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("syntaxmatch", ViewerOpenIn::WindowOverlay, &syntax_files);
    h.open("a.toml");
    let root = viewer_root(&h);
    h.wait("coloured rows", &|| {
        row_label(&root, 2).is_some_and(|label| !foregrounds(&label).is_empty())
    });
    let search = h.search_entry();
    search.set_text("demo");
    search.emit_activate();
    h.wait("the match is marked", &|| {
        row_label(&root, 2).is_some_and(|label| {
            foregrounds(&label)
                .iter()
                .any(|(start, end, _)| (*start, *end) == (8, 12))
        })
    });
    let row = foregrounds(&row_label(&root, 2).unwrap());
    let string = syntax_colour(TokenKind::String);
    // The string `"demo"` is cut around the match; the match has its own colour.
    assert!(row.contains(&(7, 8, string)), "{row:?}");
    assert!(row.contains(&(12, 13, string)), "{row:?}");
    assert!(
        row.iter()
            .filter(|(start, end, _)| *start < 12 && *end > 8)
            .all(|(start, end, colour)| (*start, *end) == (8, 12) && *colour != string),
        "no syntax colour under the match: {row:?}"
    );
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn big_files_and_the_setting_switch_colours_off_and_a_chosen_syntax_overrides_the_limit() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("syntaxlimit", ViewerOpenIn::WindowOverlay, &syntax_files);
    // Larger than the limit of 1 MiB: plain, and the list says why, until a
    // syntax is chosen by hand.
    h.open("huge.toml");
    let root = viewer_root(&h);
    h.wait("rows", &|| row_label(&root, 2).is_some());
    Harness::pump(Duration::from_millis(500));
    assert!(
        row_label(&root, 2).unwrap().attributes().is_none(),
        "plain above the limit"
    );
    let list = syntax_list(&root);
    let toml = lcmd_core::viewer::syntax::languages()
        .iter()
        .position(|language| language.id == "toml")
        .unwrap();
    let chosen = |list: &gtk::DropDown| {
        list.selected_item()
            .and_downcast::<gtk::StringObject>()
            .map(|item| item.string().to_string())
            .unwrap_or_default()
    };
    h.wait("the found syntax says it is too large", &|| {
        chosen(&list) == "Auto-detect (TOML, too large to color)"
    });
    assert_eq!(
        list.tooltip_text().unwrap(),
        "Syntax highlighting (S)\nFiles larger than 1.00 MiB are shown without colors. \
         Choose a syntax here to color this one anyway."
    );
    list.set_selected(u32::try_from(toml + 2).unwrap());
    h.wait("coloured by hand", &|| {
        row_label(&root, 2).is_some_and(|label| !foregrounds(&label).is_empty())
    });
    assert_eq!(chosen(&list), "TOML");
    assert_eq!(list.tooltip_text().unwrap(), "Syntax highlighting (S)");
    h.press(&["Escape"]);
    h.assert_closed("closed");

    // The setting turns colours off for new viewers and the quick view.
    h.select("a.toml");
    crate::viewer::viewer_integration::toggle_quick_view(&h.window);
    h.wait("quick view rows coloured", &|| {
        row_label(&quick_view_root(&h), 2).is_some_and(|label| !foregrounds(&label).is_empty())
    });
    h.window
        .save_config_setting("viewer.highlight_syntax", &false)
        .unwrap();
    h.wait("quick view rows plain", &|| {
        row_label(&quick_view_root(&h), 2).is_some_and(|label| label.attributes().is_none())
    });
    h.window
        .save_config_setting("viewer.highlight_syntax", &true)
        .unwrap();
    h.wait("quick view rows coloured again", &|| {
        row_label(&quick_view_root(&h), 2).is_some_and(|label| !foregrounds(&label).is_empty())
    });
    h.window.close();
}

/// The files of the screenshots: one per family of lexers.
const SHOT_FILES: [&str; 12] = [
    "a.toml", "b.json", "c.yaml", "d.diff", "e.log", "f.sh", "g.xml", "h.md", "i.csv", "j.rs",
    "k.ts", "l.sql",
];

fn syntax_shots(id: &str, theme: &str) {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup(id, ViewerOpenIn::WindowOverlay, &syntax_files);
    h.window
        .save_config_setting("appearance.theme", &theme)
        .unwrap();
    Harness::pump(Duration::from_millis(800));
    for name in SHOT_FILES {
        h.open(name);
        Harness::pump(Duration::from_millis(500));
        screenshot(&format!("{id}-viewer-{name}"));
        h.press(&["Escape"]);
        h.assert_closed("closed");
    }
    for name in SHOT_FILES {
        h.select(name);
        if !h.window.quick_view_state().borrow().is_some() {
            crate::viewer::viewer_integration::toggle_quick_view(&h.window);
        }
        h.wait("quick view text", &|| {
            row_label(&quick_view_root(&h), 1).is_some_and(|label| label.attributes().is_some())
        });
        Harness::pump(Duration::from_millis(500));
        screenshot(&format!("{id}-quick-{name}"));
    }
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn viewer_syntax_screenshots_light() {
    syntax_shots("syntaxshotlight", "light");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn viewer_syntax_screenshots_dark() {
    syntax_shots("syntaxshotdark", "dark");
}

// ---- Next and previous file ----

/// Distinct texts for the first files, so a test sees which one is shown.
fn nav_setup(work: &std::path::Path, _: &mut ConfigStore) {
    std::fs::write(work.join("a.txt"), "alpha one\nalpha two\n").unwrap();
    std::fs::write(work.join("b.txt"), "bravo one\nbravo two\n").unwrap();
    std::fs::write(work.join("c.txt"), "charlie one\n").unwrap();
    std::fs::create_dir_all(work.join("m-dir")).unwrap();
}

/// The loaded text rows of the viewer, one string.
fn shown_text(h: &Harness) -> String {
    let Some(window) = h.viewer_window() else {
        return String::new();
    };
    let root: gtk::Widget = window.child().expect("child");
    descendants(&root)
        .into_iter()
        .find_map(|widget| widget.downcast::<gtk::ListView>().ok())
        .and_then(|list| list.model())
        .map(|model| {
            (0..model.n_items())
                .filter_map(|index| model.item(index).and_downcast::<gtk::StringObject>())
                .map(|row| row.string().to_string())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

/// The notice beside the buttons ("This is the last file"), when visible.
fn file_notice(h: &Harness) -> Option<String> {
    let window = h.viewer_window()?;
    let root: gtk::Widget = window.child()?;
    find_named(&root, "viewer-file-notice")
        .and_downcast::<gtk::Label>()
        .filter(WidgetExt::is_visible)
        .map(|label| label.text().to_string())
}

fn nav_button(h: &Harness, name: &str) -> gtk::Button {
    let root: gtk::Widget = h.viewer_window().expect("viewer").child().expect("child");
    find_named(&root, name)
        .and_downcast::<gtk::Button>()
        .unwrap_or_else(|| panic!("missing {name}"))
}

/// Waits for the viewer to show the file `name` with `text` in it.
fn wait_for_file(h: &Harness, name: &str, text: &str) {
    h.wait(&format!("{name} in the viewer"), &|| {
        h.viewer_title().ends_with(name) && shown_text(h).contains(text)
    });
}

fn nav_scenario(id: &str, mode: ViewerOpenIn) {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup(id, mode, &nav_setup);
    h.open("a.txt");
    wait_for_file(&h, "a.txt", "alpha");
    assert!(
        nav_button(&h, "viewer-next-file").is_sensitive()
            && !nav_button(&h, "viewer-previous-file").is_sensitive(),
        "the first file has no previous one"
    );
    assert_eq!(
        nav_button(&h, "viewer-next-file").tooltip_text().as_deref(),
        Some("Next file (N)")
    );

    // N shows the next file: content, title and the panel's cursor follow.
    h.press(&["n"]);
    wait_for_file(&h, "b.txt", "bravo");
    assert!(!shown_text(&h).contains("alpha"));
    assert_eq!(h.selected_name(), "b.txt", "the cursor follows the file");
    // Alt+Page Down is the second key of the command; P and Alt+Page Up go back.
    h.press(&["Alt_L+Page_Down"]);
    wait_for_file(&h, "c.txt", "charlie");
    h.press(&["p"]);
    wait_for_file(&h, "b.txt", "bravo");
    h.press(&["Alt_L+Page_Up"]);
    wait_for_file(&h, "a.txt", "alpha");
    assert_eq!(h.selected_name(), "a.txt");

    // Nothing before the first file: the viewer says so, and stays.
    h.press(&["p"]);
    assert_eq!(file_notice(&h).as_deref(), Some("This is the first file"));
    assert!(h.viewer_title().ends_with("a.txt"));
    assert_eq!(h.selected_name(), "a.txt");

    // The buttons do the same.
    nav_button(&h, "viewer-next-file").emit_clicked();
    wait_for_file(&h, "b.txt", "bravo");
    nav_button(&h, "viewer-previous-file").emit_clicked();
    wait_for_file(&h, "a.txt", "alpha");

    // Keys typed into the find bar are text, not commands.
    h.press(&["Control_L+f"]);
    h.wait("find entry focused", &|| {
        h.viewer_focus().is_some_and(|f| f.is::<gtk::Editable>())
    });
    h.press(&["n", "p"]);
    assert_eq!(h.search_entry().text(), "np");
    assert!(h.viewer_title().ends_with("a.txt"));
    h.press(&["Escape", "Escape"]);
    h.wait("find bar left", &|| {
        !h.viewer_focus().is_some_and(|f| f.is::<gtk::Editable>())
    });

    // After the last file the viewer says so; closing leaves the cursor on
    // the file that was shown.
    h.press(&["n", "n"]);
    wait_for_file(&h, "c.txt", "charlie");
    h.press(&["Escape"]);
    h.assert_closed("Esc closes the viewer");
    assert_eq!(h.selected_name(), "c.txt");
    assert!(h.focus_in_panel());
    // The focus frame goes with the cursor, not back to the row it was on.
    // (Without a window manager the main window is not active again after a
    // viewer window of its own, and a list moves no focus there.)
    if mode == ViewerOpenIn::WindowOverlay {
        h.wait("frame on the cursor", &|| h.focus_row_shows("c.txt"));
    }
    h.open("zwide.txt");
    h.press(&["n"]);
    assert_eq!(file_notice(&h).as_deref(), Some("This is the last file"));
    assert!(h.viewer_title().ends_with("zwide.txt"));
    h.press(&["Escape"]);
    h.assert_closed("closed at the last file");
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn separate_viewer_steps_through_the_files_of_the_panel() {
    nav_scenario("navsep", ViewerOpenIn::SeparateWindow);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn inline_viewer_steps_through_the_files_of_the_panel() {
    nav_scenario("navinline", ViewerOpenIn::WindowOverlay);
}

/// With marked files only those are visited, in the panel's order, also when
/// the viewer was opened on an unmarked one.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn viewer_steps_through_the_marked_files_only() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("navmarks", ViewerOpenIn::SeparateWindow, &nav_setup);
    for name in ["a.txt", "c.txt", "zbig.txt"] {
        let panel = h.window.panel(h.window.active());
        let entry = panel
            .entries()
            .into_iter()
            .find(|entry| entry.name == name)
            .expect("entry");
        h.window
            .dispatch(lcmd_core::Msg::ToggleMarkEntry(entry.key()));
    }
    Harness::pump(Duration::from_millis(300));
    h.open("b.txt");
    wait_for_file(&h, "b.txt", "bravo");
    h.press(&["n"]);
    wait_for_file(&h, "c.txt", "charlie");
    h.press(&["n"]);
    h.wait("zbig.txt", &|| h.viewer_title().ends_with("zbig.txt"));
    // No marked file after it: zwide.txt, unmarked, is not visited.
    h.press(&["n"]);
    assert_eq!(file_notice(&h).as_deref(), Some("This is the last file"));
    assert!(h.viewer_title().ends_with("zbig.txt"));
    h.press(&["p", "p"]);
    wait_for_file(&h, "a.txt", "alpha");
    h.press(&["p"]);
    assert_eq!(file_notice(&h).as_deref(), Some("This is the first file"));
    h.press(&["Escape"]);
    h.assert_closed("closed");
    assert_eq!(h.selected_name(), "a.txt");
    h.window.close();
}

/// In an archive the keys step through its files, as F3 reads them there.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn viewer_steps_through_the_members_of_an_archive() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("navarchive", ViewerOpenIn::SeparateWindow, &|work, _| {
        crate::tests::test_input::write_zip(
            &work.join("zarc.zip"),
            &[
                ("a.txt", b"first note".to_vec()),
                ("b.txt", b"second note".to_vec()),
            ],
        );
    });
    h.select("zarc.zip");
    h.window.activate_selected();
    h.wait("archive listing", &|| {
        h.window
            .panel(h.window.active())
            .entries()
            .iter()
            .any(|entry| entry.name == "b.txt")
    });
    h.select("a.txt");
    h.press(&["F3"]);
    h.wait("first member", &|| {
        h.viewer_window().is_some() && h.viewer_title().ends_with("a.txt")
    });
    let text = shown_text;
    h.wait("first text", &|| text(&h).contains("first note"));
    h.press(&["n"]);
    h.wait("second member", &|| {
        h.viewer_title().ends_with("b.txt") && text(&h).contains("second note")
    });
    assert_eq!(h.selected_name(), "b.txt");
    h.press(&["n"]);
    assert_eq!(file_notice(&h).as_deref(), Some("This is the last file"));
    h.press(&["p"]);
    h.wait("first member again", &|| {
        h.viewer_title().ends_with("a.txt") && text(&h).contains("first note")
    });
    h.press(&["Escape"]);
    h.assert_closed("closed");
    h.window.close();
}

/// In Quick View the keys move the panel cursor to the next or previous file
/// while the preview has the focus.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn quick_view_steps_through_the_files_while_the_preview_has_the_focus() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("navquick", ViewerOpenIn::WindowOverlay, &nav_setup);
    h.select("a.txt");
    crate::viewer::viewer_integration::toggle_quick_view(&h.window);
    let root = || quick_view_root(&h);
    h.wait("quick view text", &|| {
        quick_view_text_scroll(&root()).is_some()
    });
    Harness::pump(Duration::from_millis(500));
    h.press(&["Tab"]);
    assert!(
        quick_view_focused(&h),
        "Tab moves the focus into the preview"
    );
    h.press(&["n"]);
    assert_eq!(h.selected_name(), "b.txt");
    h.press(&["Alt_L+Page_Down"]);
    assert_eq!(h.selected_name(), "c.txt");
    h.press(&["p"]);
    assert_eq!(h.selected_name(), "b.txt");
    h.press(&["Alt_L+Page_Up"]);
    assert_eq!(h.selected_name(), "a.txt");
    h.press(&["p"]);
    assert_eq!(h.selected_name(), "a.txt", "nothing before the first file");
    Harness::pump(Duration::from_millis(600));
    assert!(
        quick_view_focused(&h),
        "the preview keeps the focus: {:?}",
        h.focus()
    );
    h.press(&["n"]);
    assert_eq!(h.selected_name(), "b.txt", "the keys still work");
    h.window.close();
}

fn nav_shots(id: &str, theme: &str) {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup(id, ViewerOpenIn::SeparateWindow, &nav_setup);
    h.window
        .save_config_setting("appearance.theme", &theme)
        .unwrap();
    Harness::pump(Duration::from_millis(800));
    h.open("b.txt");
    wait_for_file(&h, "b.txt", "bravo");
    screenshot(&format!("{id}-middle"));
    h.press(&["p", "p"]);
    wait_for_file(&h, "a.txt", "alpha");
    screenshot(&format!("{id}-first"));
    h.press(&["Escape"]);
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn viewer_navigation_screenshots_light() {
    nav_shots("navshotlight", "light");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn viewer_navigation_screenshots_dark() {
    nav_shots("navshotdark", "dark");
}

// ---- Formatted view ----

const MIN_JSON: &str =
    "{\"name\":\"lcmd\",\"items\":[1,2,{\"deep\":true}],\"empty\":{},\"z\":1,\"a\":2}";
const MIN_XML: &str = "<?xml version=\"1.0\"?><root><item id=\"1\"><name>one</name></item><mixed>a <b>b</b> c</mixed><empty/><data><![CDATA[ x ]]></data></root>";

/// Two JSON files, a TOML file and an XML file, one after the other in the panel.
fn format_setup(work: &std::path::Path, _: &mut ConfigStore) {
    std::fs::write(work.join("m1.json"), MIN_JSON).unwrap();
    std::fs::write(work.join("m2.json"), "{\"second\":[true,false]}").unwrap();
    std::fs::write(work.join("m3.toml"), "[table]\nkey = \"value\"\n").unwrap();
    std::fs::write(work.join("m4.xml"), MIN_XML).unwrap();
}

fn formatted_button(root: &gtk::Widget) -> gtk::ToggleButton {
    find_named(root, "viewer-mode-formatted")
        .and_downcast::<gtk::ToggleButton>()
        .expect("the Formatted button")
}

fn offset_entry(root: &gtk::Widget) -> gtk::Entry {
    descendants(root)
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Entry>().ok())
        .find(|entry| entry.placeholder_text().as_deref() == Some("Go to offset (decimal or 0x…)"))
        .expect("offset entry")
}

/// Paging on at the end of a file asks for further lines again and again;
/// the empty answers must not push the text out of the view.
#[test]
#[ignore = "requires Xvfb"]
fn viewer_keeps_the_text_when_paging_past_its_end() {
    let h = Harness::new("pastend", ViewerOpenIn::WindowOverlay);
    h.open("a.txt");
    h.wait("text rows", &|| h.text_window().1 == 200);
    // More presses than the pages the viewer keeps.
    for _ in 0..24 {
        h.press(&["Page_Down"]);
    }
    assert_eq!(h.text_window(), (1, 200));
}

fn status_text(root: &gtk::Widget) -> String {
    find_named(root, "viewer-status")
        .and_downcast::<gtk::Label>()
        .expect("status")
        .text()
        .to_string()
}

/// The text of every line the viewer shows, without the line numbers.
fn shown_lines(h: &Harness) -> Vec<String> {
    shown_text(h)
        .lines()
        .map(|row| {
            let row = row.trim_start_matches('\u{1}');
            row.trim_start()
                .trim_start_matches(|c: char| c.is_ascii_digit())
                .get(2..)
                .unwrap_or_default()
                .to_owned()
        })
        .collect()
}

fn format_json_scenario(id: &str, open_in: ViewerOpenIn) {
    use lcmd_core::viewer::syntax::TokenKind;
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup(id, open_in, &format_setup);
    h.open("m1.json");
    let root = viewer_root(&h);
    h.wait("the minified line", &|| {
        shown_text(&h).contains("\"deep\":true")
    });
    // The toggle is there for JSON, next to Text; it is not the mode yet.
    let button = formatted_button(&root);
    assert!(button.is_mapped() && !button.is_active());
    assert_eq!(button.label().as_deref(), Some("Formatted"));
    assert_eq!(button.tooltip_text().as_deref(), Some("Formatted view (5)"));
    // Searching the raw text does not find the formatted spelling.
    let search = h.search_entry();
    search.set_text("\"deep\": true");
    search.emit_activate();
    h.wait("no raw match", &|| status_text(&root) == "No match found");

    // The button shows the re-indented text, key order kept.
    search.set_text("");
    formatted_button(&root).emit_clicked();
    h.wait("formatted mode", &|| {
        mode_active(&root, "viewer-mode-formatted")
    });
    h.wait("formatted rows", &|| shown_lines(&h).len() >= 12);
    let lines = shown_lines(&h);
    assert_eq!(lines[0], "{");
    assert_eq!(lines[1], "  \"name\": \"lcmd\",", "{lines:?}");
    assert!(
        lines.contains(&"      \"deep\": true".to_owned()),
        "{lines:?}"
    );
    assert!(lines.contains(&"  \"empty\": {},".to_owned()), "{lines:?}");
    let position = |needle: &str| lines.iter().position(|line| line.contains(needle)).unwrap();
    assert!(position("\"z\"") < position("\"a\""), "key order is kept");
    // It is coloured like the original.
    h.wait("colours", &|| {
        row_label(&root, 2).is_some_and(|label| !foregrounds(&label).is_empty())
    });
    let key = foregrounds(&row_label(&root, 2).unwrap());
    assert!(
        key.iter()
            .any(|(_, _, colour)| *colour == syntax_colour(TokenKind::Key)),
        "{key:?}"
    );
    assert!(
        status_text(&root).contains("formatted"),
        "{}",
        status_text(&root)
    );
    // Search works on the formatted text.
    let search = h.search_entry();
    search.set_text("\"deep\": true");
    search.emit_activate();
    h.wait("formatted match", &|| {
        status_text(&root).starts_with("Offset ")
    });
    // The page of the main window and the text view's wrap button stay.
    assert!(find_named(&root, "viewer-wrap").is_some_and(|wrap| wrap.is_mapped()));

    // Go to offset is an offset of the file's bytes: it shows the raw text.
    offset_entry(&root).set_text("15");
    offset_entry(&root).emit_activate();
    h.wait("text mode again", &|| {
        mode_active(&root, "viewer-mode-text")
    });
    h.wait("raw line", &|| shown_text(&h).contains("\"deep\":true"));
    assert!(!shown_text(&h).contains("\"deep\": true"));

    // The command's key toggles: Formatted, then Text (the raw file) again.
    h.press(&["5"]);
    h.wait("formatted again", &|| {
        mode_active(&root, "viewer-mode-formatted")
    });
    h.press(&["5"]);
    h.wait("text again", &|| mode_active(&root, "viewer-mode-text"));
    assert!(shown_text(&h).contains("{\"name\":\"lcmd\",\"items\""));
    // The hex view shows the bytes of the file, also from the formatted view.
    h.press(&["5"]);
    h.wait("formatted for hex", &|| {
        mode_active(&root, "viewer-mode-formatted")
    });
    h.press(&["2"]);
    h.wait("hex mode", &|| mode_active(&root, "viewer-mode-hex"));
    let hex = descendants(&root)
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::TextView>().ok())
        .map(|view| {
            let buffer = view.buffer();
            buffer
                .text(&buffer.start_iter(), &buffer.end_iter(), false)
                .to_string()
        })
        .find(|text| text.starts_with("0000000000000000"))
        .expect("hex rows");
    assert!(hex.contains("7B 22 6E 61 6D 65 22 3A"), "{hex}");
    h.press(&["Escape"]);
    h.assert_closed("closed");
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn separate_viewer_formats_a_minified_json_file() {
    format_json_scenario("formatjsonsep", ViewerOpenIn::SeparateWindow);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn inline_viewer_formats_a_minified_json_file() {
    format_json_scenario("formatjsoninline", ViewerOpenIn::WindowOverlay);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn viewer_formats_xml_and_keeps_mixed_content() {
    use lcmd_core::viewer::syntax::TokenKind;
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("formatxml", ViewerOpenIn::WindowOverlay, &format_setup);
    h.open("m4.xml");
    let root = viewer_root(&h);
    h.wait("the raw line", &|| shown_text(&h).contains("<mixed>"));
    assert!(formatted_button(&root).is_mapped());
    formatted_button(&root).emit_clicked();
    h.wait("formatted mode", &|| {
        mode_active(&root, "viewer-mode-formatted")
    });
    h.wait("formatted rows", &|| shown_lines(&h).len() >= 8);
    assert_eq!(
        shown_lines(&h),
        [
            "<?xml version=\"1.0\"?>",
            "<root>",
            "  <item id=\"1\">",
            "    <name>one</name>",
            "  </item>",
            "  <mixed>a <b>b</b> c</mixed>",
            "  <empty/>",
            "  <data><![CDATA[ x ]]></data>",
            "</root>",
        ]
    );
    h.wait("colours", &|| {
        row_label(&root, 2).is_some_and(|label| !foregrounds(&label).is_empty())
    });
    assert!(
        foregrounds(&row_label(&root, 2).unwrap())
            .iter()
            .any(|(_, _, colour)| *colour == syntax_colour(TokenKind::Tag))
    );
    let search = h.search_entry();
    search.set_text("<name>one");
    search.emit_activate();
    h.wait("formatted match", &|| {
        status_text(&root).starts_with("Offset ")
    });
    formatted_button(&root).set_active(false);
    h.window.close();
}

/// The status line keeps the position of a match, a Go to and a jump to the
/// end: the pages loaded for the jump do not replace it with the line count.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn viewer_status_keeps_the_position_of_a_jump() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("jumpstatus", ViewerOpenIn::WindowOverlay, &|work, _| {
        let lines: Vec<String> = (1..=5000).map(|line| format!("row {line:04};")).collect();
        std::fs::write(work.join("long.txt"), lines.join("\n")).unwrap();
    });
    h.open("long.txt");
    let root = viewer_root(&h);
    let counted = || status_text(&root).ends_with("5000 lines");
    let kept = |line: u32| {
        // The page at the target and the one above it are loaded by now.
        Harness::pump(Duration::from_secs(1));
        let status = status_text(&root);
        assert!(status.starts_with("Offset "), "{status}");
        assert!(status.ends_with(&format!("line {line}")), "{status}");
    };
    let shows = |line: u32| shown_text(&h).contains(&format!("row {line:04};"));
    h.wait("the line count", &counted);

    let search = h.search_entry();
    search.set_text("row 3000;");
    search.emit_activate();
    h.wait("the match", &|| shows(3000) && !shows(1));
    kept(3000);
    // Another mode, and back: the line count again.
    h.press(&["2"]);
    h.wait("hex", &|| mode_active(&root, "viewer-mode-hex"));
    h.press(&["1"]);
    h.wait("the line count after a mode change", &counted);

    offset_entry(&root).set_text("10000");
    offset_entry(&root).emit_activate();
    h.wait("the offset", &|| shows(1001));
    kept(1001);
    // Scrolling on to further pages shows the line count.
    for _ in 0..40 {
        if counted() {
            break;
        }
        h.press(&["Page_Down"]);
        Harness::pump(Duration::from_millis(100));
    }
    h.wait("the line count after scrolling", &counted);

    h.press(&["End"]);
    h.wait("the end", &|| shows(5000));
    kept(5000);
    find_named(&root, "viewer-wrap")
        .and_downcast::<gtk::ToggleButton>()
        .expect("the wrap button")
        .set_active(true);
    h.wait("the line count after wrapping", &counted);

    // Wrapped lines.
    offset_entry(&root).set_text("0");
    offset_entry(&root).emit_activate();
    h.wait("the start", &|| shows(1));
    search.set_text("row 2000;");
    search.emit_activate();
    h.wait("the wrapped match", &|| shows(2000) && !shows(5000));
    kept(2000);
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn formatted_toggle_is_absent_for_toml_and_follows_the_files_of_the_panel() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("formatnav", ViewerOpenIn::SeparateWindow, &format_setup);
    // TOML is readable as it is: no toggle, and the key does nothing.
    h.open("m3.toml");
    let root = viewer_root(&h);
    h.wait("toml text", &|| shown_text(&h).contains("key"));
    assert!(!formatted_button(&root).is_visible());
    h.press(&["5"]);
    Harness::pump(Duration::from_millis(400));
    assert!(mode_active(&root, "viewer-mode-text"));
    h.press(&["Escape"]);
    h.assert_closed("closed");

    // Formatted stays while the next file can be formatted, and falls back to
    // Text on the file that cannot.
    h.open("m1.json");
    let root = viewer_root(&h);
    // The key does nothing before the file is loaded.
    h.wait("json text", &|| shown_text(&h).contains("\"deep\":true"));
    h.press(&["5"]);
    h.wait("formatted", &|| mode_active(&root, "viewer-mode-formatted"));
    h.wait("rows", &|| shown_lines(&h).len() >= 8);
    h.press(&["n"]);
    wait_for_file(&h, "m2.json", "second");
    let root = viewer_root(&h);
    h.wait("formatted kept", &|| {
        mode_active(&root, "viewer-mode-formatted")
            && shown_lines(&h).contains(&"  \"second\": [".to_owned())
    });
    h.press(&["n"]);
    wait_for_file(&h, "m3.toml", "key");
    let root = viewer_root(&h);
    assert!(mode_active(&root, "viewer-mode-text"));
    assert!(!formatted_button(&root).is_visible());
    h.press(&["n"]);
    wait_for_file(&h, "m4.xml", "mixed");
    // The Text view was the mode of the TOML file: it stays.
    assert!(mode_active(&viewer_root(&h), "viewer-mode-text"));
    h.press(&["Escape"]);
    h.assert_closed("closed");
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn quick_view_toggles_the_formatted_view_with_its_key() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("formatquick", ViewerOpenIn::WindowOverlay, &format_setup);
    h.select("m1.json");
    crate::viewer::viewer_integration::toggle_quick_view(&h.window);
    let root = || quick_view_root(&h);
    h.wait("quick view text", &|| {
        quick_view_text_scroll(&root()).is_some()
    });
    Harness::pump(Duration::from_millis(500));
    h.press(&["Tab"]);
    h.wait("focus in Quick View", &|| quick_view_focused(&h));
    h.press(&["5"]);
    h.wait("formatted preview", &|| {
        mode_active(&root(), "viewer-mode-formatted")
    });
    h.wait("formatted rows", &|| {
        row_label(&root(), 2).is_some_and(|label| label.text().contains("\"name\": \"lcmd\""))
    });
    h.press(&["5"]);
    h.wait("text preview", &|| mode_active(&root(), "viewer-mode-text"));
    h.window.close();
}

fn format_shots(id: &str, theme: &str) {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup(id, ViewerOpenIn::SeparateWindow, &|work, store| {
        format_setup(work, store);
        std::fs::write(
            work.join("m5.json"),
            "{\"name\":\"lcmd\",\"version\":\"0.3.4\",\"keys\":{\"open\":\"F3\",\"edit\":\"F4\"},\"items\":[1,2.5,null,true,{\"deep\":[\"a\",\"b\"]}],\"empty\":[]}",
        )
        .unwrap();
        std::fs::write(
            work.join("m6.xml"),
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><!-- Settings --><config xmlns=\"http://example.com/ns\"><server host=\"localhost\" port=\"8080\"><name>demo</name><note>Fish <b>&amp;</b> chips</note></server><data><![CDATA[ if (a < b) {} ]]></data><empty attr=\"x\"/></config>",
        )
        .unwrap();
    });
    h.window
        .save_config_setting("appearance.theme", &theme)
        .unwrap();
    Harness::pump(Duration::from_millis(800));
    for name in ["m5.json", "m6.xml"] {
        h.open(name);
        let root = viewer_root(&h);
        formatted_button(&root).emit_clicked();
        h.wait("formatted mode", &|| {
            mode_active(&root, "viewer-mode-formatted")
        });
        h.wait("colours", &|| {
            row_label(&root, 2).is_some_and(|label| !foregrounds(&label).is_empty())
        });
        Harness::pump(Duration::from_millis(500));
        screenshot(&format!("{id}-formatted-{name}"));
        h.press(&["Escape"]);
        h.assert_closed("closed");
    }
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn viewer_formatted_screenshots_light() {
    format_shots("formatshotlight", "light");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn viewer_formatted_screenshots_dark() {
    format_shots("formatshotdark", "dark");
}

// ---- Files of archives in the full viewer ----

/// The little ELF-like blob and the picture of the archive fixture.
fn member_png() -> Vec<u8> {
    gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, true, 8, 8, 5)
        .unwrap()
        .save_to_bufferv("png", &[])
        .unwrap()
}

/// `zarc.zip` with a folder `data`: JSON (pretty and minified), Rust, a shell
/// script, a picture, a binary and a text longer than the preview limit
/// (4 KiB, set below).
fn member_setup(work: &std::path::Path, store: &mut ConfigStore) {
    let long = "row text\n".repeat(2000) + "the very end\n";
    crate::tests::test_input::write_zip(
        &work.join("zarc.zip"),
        &[
            ("data/b.json", B_JSON.as_bytes().to_vec()),
            ("data/m1.json", MIN_JSON.as_bytes().to_vec()),
            ("data/j.rs", J_RS.as_bytes().to_vec()),
            ("data/f.sh", F_SH.as_bytes().to_vec()),
            ("data/pic.png", member_png()),
            ("data/blob.bin", (0..=255).collect::<Vec<u8>>()),
            ("data/long.txt", long.into_bytes()),
        ],
    );
    store.set("archives.max_preview_bytes", 4096_u64).unwrap();
}

/// Enters the archive of `member_setup` and its folder.
fn enter_member_folder(h: &Harness) {
    let names = || -> Vec<String> {
        h.window
            .panel(h.window.active())
            .entries()
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect()
    };
    h.select("zarc.zip");
    h.window.activate_selected();
    h.wait("archive listing", &|| names().contains(&"data".to_owned()));
    h.select("data");
    h.window.activate_selected();
    h.wait("folder listing", &|| names().contains(&"b.json".to_owned()));
}

/// The copies of members that are in the temporary folder now.
fn member_copies() -> usize {
    std::fs::read_dir(std::env::temp_dir())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("lcmd-member-")
        })
        .count()
}

fn has_colour(root: &gtk::Widget, line: u64, kind: lcmd_core::viewer::syntax::TokenKind) -> bool {
    row_label(root, line).is_some_and(|label| {
        foregrounds(&label)
            .iter()
            .any(|(_, _, colour)| *colour == syntax_colour(kind))
    })
}

fn member_json_scenario(id: &str, open_in: ViewerOpenIn) {
    use lcmd_core::viewer::syntax::TokenKind;
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup(id, open_in, &member_setup);
    enter_member_folder(&h);
    let before = member_copies();
    h.open("b.json");
    let root = viewer_root(&h);
    // Coloured as JSON, with the name of the member (not of its copy) shown.
    h.wait("coloured rows", &|| has_colour(&root, 2, TokenKind::Key));
    assert!(has_colour(&root, 2, TokenKind::String) || has_colour(&root, 3, TokenKind::Number));
    assert_eq!(
        syntax_list(&root)
            .selected_item()
            .and_downcast::<gtk::StringObject>()
            .unwrap()
            .string(),
        "Auto-detect (JSON)"
    );
    let status = status_text(&root);
    assert!(
        status.contains("zarc.zip!")
            && status.contains("b.json")
            && !status.contains("lcmd-member-"),
        "{status}"
    );
    assert_eq!(member_copies(), before + 1, "one temporary copy while open");
    // The Formatted view is offered for a minified JSON member, and works.
    // Stepping to the next file drops the copy of this one.
    h.press(&["n"]);
    wait_for_file(&h, "blob.bin", "");
    h.wait("one copy", &|| member_copies() == before + 1);
    h.press(&["Escape"]);
    h.assert_closed("closed");
    h.wait("the copy is removed", &|| member_copies() == before);
    h.open("m1.json");
    let root = viewer_root(&h);
    h.wait("the minified line", &|| shown_text(&h).contains("deep"));
    let button = formatted_button(&root);
    assert!(button.is_mapped(), "Formatted is offered");
    button.emit_clicked();
    h.wait("formatted mode", &|| {
        mode_active(&root, "viewer-mode-formatted")
    });
    h.wait("formatted rows", &|| shown_lines(&h).len() >= 12);
    assert_eq!(shown_lines(&h)[1], "  \"name\": \"lcmd\",");
    h.wait("formatted colours", &|| {
        has_colour(&root, 2, TokenKind::Key)
    });
    // The key toggles back to the raw text.
    h.press(&["5"]);
    h.wait("text again", &|| mode_active(&root, "viewer-mode-text"));
    // The Hex view shows the bytes of the member.
    h.press(&["2"]);
    h.wait("hex mode", &|| mode_active(&root, "viewer-mode-hex"));
    assert!(
        descendants(&root)
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::TextView>().ok())
            .any(|view| {
                let buffer = view.buffer();
                buffer
                    .text(&buffer.start_iter(), &buffer.end_iter(), false)
                    .contains("7B 22 6E 61 6D 65")
            }),
        "hex rows of the member"
    );
    h.press(&["Escape"]);
    h.assert_closed("closed");
    h.wait("the copy is removed", &|| member_copies() == before);
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn separate_viewer_colours_formats_and_dumps_a_member_of_an_archive() {
    member_json_scenario("memberjsonsep", ViewerOpenIn::SeparateWindow);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn inline_viewer_colours_formats_and_dumps_a_member_of_an_archive() {
    member_json_scenario("memberjsoninline", ViewerOpenIn::WindowOverlay);
}

/// The process ends without dropping what a window shows, so closing the window
/// itself has to remove the copies.
fn closing_removes_the_copy(id: &str, quit: bool, open: &dyn Fn(&Harness)) {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup(id, ViewerOpenIn::WindowOverlay, &member_setup);
    enter_member_folder(&h);
    let before = member_copies();
    open(&h);
    h.wait("one copy", &|| member_copies() == before + 1);
    if quit {
        gtk::prelude::WidgetExt::activate_action(&h.window, "win.quit", None).unwrap();
    } else {
        h.window.close();
    }
    h.wait("the copy is removed", &|| member_copies() == before);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn closing_the_window_removes_the_copy_of_the_viewed_member() {
    closing_removes_the_copy("memberclose", false, &|h| h.open("b.json"));
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn quitting_removes_the_copy_of_the_viewed_member() {
    closing_removes_the_copy("memberquit", true, &|h| h.open("b.json"));
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn closing_the_window_removes_the_copy_of_a_previewed_member() {
    closing_removes_the_copy("memberclosequick", false, &|h| {
        h.select("b.json");
        crate::viewer::viewer_integration::toggle_quick_view(&h.window);
    });
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn viewer_colours_rust_and_shell_members_and_shows_a_picture_and_a_binary() {
    use lcmd_core::viewer::syntax::TokenKind;
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("membertypes", ViewerOpenIn::WindowOverlay, &member_setup);
    enter_member_folder(&h);
    let before = member_copies();
    h.open("j.rs");
    let root = viewer_root(&h);
    h.wait("rust colours", &|| has_colour(&root, 1, TokenKind::Comment));
    assert!(has_colour(&root, 2, TokenKind::Keyword));
    h.press(&["Escape"]);
    h.assert_closed("closed");
    // The shell script is recognised by its name and its `#!` line.
    h.open("f.sh");
    let root = viewer_root(&h);
    h.wait("shell colours", &|| {
        has_colour(&root, 2, TokenKind::Comment)
    });
    h.press(&["Escape"]);
    h.assert_closed("closed");
    // A picture opens as a picture.
    h.open("pic.png");
    let root = viewer_root(&h);
    h.wait("image mode", &|| mode_active(&root, "viewer-mode-preview"));
    h.wait("the picture", &|| {
        find_named(&root, "viewer-image")
            .and_downcast::<gtk::Picture>()
            .is_some_and(|picture| picture.paintable().is_some())
    });
    h.press(&["Escape"]);
    h.assert_closed("closed");
    // A binary opens as Hex or Metadata, not as text.
    h.open("blob.bin");
    let root = viewer_root(&h);
    h.wait("binary mode", &|| {
        mode_active(&root, "viewer-mode-hex") || mode_active(&root, "viewer-mode-metadata")
    });
    h.press(&["Escape"]);
    h.assert_closed("closed");
    h.wait("the copies are removed", &|| member_copies() == before);
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn viewer_says_when_a_member_is_longer_than_the_preview_limit() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("memberlimit", ViewerOpenIn::WindowOverlay, &member_setup);
    enter_member_folder(&h);
    h.open("long.txt");
    let root = viewer_root(&h);
    h.wait("the start of the member", &|| {
        shown_text(&h).contains("row text")
    });
    let status = status_text(&root);
    assert!(
        status.contains("first 4 KiB only") || status.contains("first 4.00 KiB only"),
        "{status}"
    );
    // Nothing past the limit is shown or can be reached.
    h.press(&["End"]);
    Harness::pump(Duration::from_millis(500));
    assert!(
        !shown_text(&h).contains("the very end"),
        "{}",
        shown_text(&h)
    );
    h.press(&["Escape"]);
    h.assert_closed("closed");
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn quick_view_colours_a_member_of_an_archive_and_removes_its_copies() {
    use lcmd_core::viewer::syntax::TokenKind;
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("memberquick", ViewerOpenIn::WindowOverlay, &member_setup);
    enter_member_folder(&h);
    let before = member_copies();
    h.select("b.json");
    crate::viewer::viewer_integration::toggle_quick_view(&h.window);
    let root = || quick_view_root(&h);
    h.wait("coloured preview", &|| {
        has_colour(&root(), 2, TokenKind::Key)
    });
    screenshot("member-quick-view");
    // The next member replaces it; the old copy goes.
    h.select("j.rs");
    h.wait("rust preview", &|| {
        has_colour(&root(), 1, TokenKind::Comment)
    });
    h.wait("one copy", &|| member_copies() == before + 1);
    assert!(h.focus_in_panel(), "the preview did not take the focus");
    crate::viewer::viewer_integration::toggle_quick_view(&h.window);
    h.wait("the copies are removed", &|| member_copies() == before);
    h.window.close();
}

fn member_shots(id: &str, theme: &str) {
    use lcmd_core::viewer::syntax::TokenKind;
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup(id, ViewerOpenIn::SeparateWindow, &member_setup);
    h.window
        .save_config_setting("appearance.theme", &theme)
        .unwrap();
    Harness::pump(Duration::from_millis(800));
    enter_member_folder(&h);
    h.open("b.json");
    let root = viewer_root(&h);
    h.wait("coloured rows", &|| has_colour(&root, 2, TokenKind::Key));
    screenshot(&format!("{id}-text"));
    h.press(&["Escape"]);
    h.assert_closed("closed");
    h.open("m1.json");
    let root = viewer_root(&h);
    h.wait("the minified line", &|| shown_text(&h).contains("deep"));
    formatted_button(&root).emit_clicked();
    h.wait("formatted rows", &|| shown_lines(&h).len() >= 12);
    h.wait("formatted colours", &|| {
        has_colour(&root, 2, TokenKind::Key)
    });
    screenshot(&format!("{id}-formatted"));
    h.press(&["Escape"]);
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn viewer_member_screenshots_light() {
    member_shots("membershotlight", "light");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn viewer_member_screenshots_dark() {
    member_shots("membershotdark", "dark");
}

fn slideshow_setup(work: &std::path::Path, _: &mut ConfigStore) {
    write_large_png(&work.join("p1.png"), 3000, 2000);
    std::fs::write(work.join("p2.txt"), "not a picture\n").unwrap();
    // The name of a picture, but nothing a decoder can read.
    std::fs::write(work.join("p3.png"), b"\x89PNG\r\n\x1a\nbroken").unwrap();
    write_large_png(&work.join("p4.png"), 40, 30);
}

/// What holds the viewer and carries the full-screen look, while it does.
fn full_screen_holder(h: &Harness) -> Option<gtk::Widget> {
    let root: gtk::Widget = h.viewer_window()?.upcast();
    descendants(&root)
        .into_iter()
        .find(|widget| widget.has_css_class("viewer-full-screen"))
}

fn header_shown(window: &LcmdWindow) -> bool {
    window
        .header_bar()
        .ancestor(libadwaita::ToolbarView::static_type())
        .and_downcast::<libadwaita::ToolbarView>()
        .expect("toolbar view")
        .reveals_top_bars()
}

fn shown(h: &Harness, name: &str) -> bool {
    let root: gtk::Widget = h.viewer_window().expect("viewer").upcast();
    find_named(&root, name).is_some_and(|widget| widget.is_mapped())
}

/// The image of the file `name` is on screen, inside the view.
fn wait_for_picture(h: &Harness, name: &str, width: i32) {
    h.wait(&format!("picture of {name}"), &|| {
        if !h.viewer_title().ends_with(name) {
            return false;
        }
        let root: gtk::Widget = h.viewer_window().expect("viewer").upcast();
        let (scroll, picture) = image_widgets(&root);
        picture
            .paintable()
            .is_some_and(|paintable| paintable.intrinsic_width() == width)
            && picture.width() > 0
            && f64::from(picture.width()) <= scroll.hadjustment().page_size()
            && f64::from(picture.height()) <= scroll.vadjustment().page_size()
    });
}

#[allow(clippy::too_many_lines)]
fn full_screen_scenario(id: &str, mode: ViewerOpenIn) {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup(id, mode, &slideshow_setup);
    let inline = mode == ViewerOpenIn::WindowOverlay;
    // Outside the viewer F11 does nothing.
    h.press(&["F11"]);
    assert!(header_shown(&h.window) && h.viewer_window().is_none());

    // A text file: no full screen.
    h.open("p2.txt");
    h.press(&["F11"]);
    assert!(full_screen_holder(&h).is_none() && shown(&h, "viewer-status"));
    h.press(&["Escape"]);
    h.assert_closed("Esc closes the viewer of a text");

    h.open("p1.png");
    wait_for_picture(&h, "p1.png", 3000);
    assert!(shown(&h, "viewer-full-screen") && shown(&h, "viewer-status"));
    h.press(&["F11"]);
    h.wait("full screen", &|| {
        full_screen_holder(&h).is_some()
            && !shown(&h, "viewer-status")
            && !shown(&h, "viewer-mode-preview")
            && !shown(&h, "viewer-next-file")
    });
    assert_eq!(header_shown(&h.window), !inline);
    wait_for_picture(&h, "p1.png", 3000);
    let holder = full_screen_holder(&h).unwrap();
    h.wait("the pointer hides", &|| {
        holder
            .cursor()
            .and_then(|cursor| cursor.name())
            .is_some_and(|name| name == "none")
    });
    screenshot(&format!("viewer-full-screen-{id}"));

    // The keys of the next and previous file step over the text. The next
    // image is decoded away from the main loop: kept from being decoded, the
    // window goes on and shows the previous one meanwhile.
    let decoding = crate::viewer::viewer_widget::DECODING.lock().unwrap();
    h.press(&["n"]);
    h.wait("the previous image stays", &|| {
        h.viewer_title().ends_with("p3.png") && shown(&h, "viewer-image-held")
    });
    drop(decoding);
    h.wait("the broken picture", &|| {
        h.viewer_title().ends_with("p3.png") && shown(&h, "viewer-image-error")
    });
    assert!(!shown(&h, "viewer-status") && full_screen_holder(&h).is_some());
    screenshot(&format!("viewer-full-screen-broken-{id}"));
    h.press(&["n"]);
    wait_for_picture(&h, "p4.png", 40);
    assert!(!shown(&h, "viewer-image-held"));
    assert_eq!(h.selected_name(), "p4.png", "the cursor follows");
    // The last image: it stays.
    h.press(&["n"]);
    Harness::pump(Duration::from_millis(500));
    assert!(h.viewer_title().ends_with("p4.png"));
    h.press(&["p"]);
    h.wait("back to the broken one", &|| {
        h.viewer_title().ends_with("p3.png")
    });
    h.press(&["Alt_L+Page_Up"]);
    wait_for_picture(&h, "p1.png", 3000);
    // The zoom key works; the mode keys do nothing here.
    h.press(&["f"]);
    let root: gtk::Widget = h.viewer_window().unwrap().upcast();
    let (_, picture) = image_widgets(&root);
    h.wait("original size", &|| picture.width() == 3000);
    h.press(&["f"]);
    wait_for_picture(&h, "p1.png", 3000);
    h.press(&["2"]);
    assert!(shown(&h, "viewer-image-scroll"));

    // Esc leaves full screen, not the viewer.
    h.press(&["Escape"]);
    h.wait("left full screen", &|| {
        full_screen_holder(&h).is_none() && shown(&h, "viewer-status")
    });
    assert!(h.viewer_window().is_some() && header_shown(&h.window));
    wait_for_picture(&h, "p1.png", 3000);
    // The text files are visited again.
    h.press(&["n"]);
    wait_for_file(&h, "p2.txt", "not a picture");
    h.press(&["p"]);
    wait_for_picture(&h, "p1.png", 3000);

    // The button, the menu of the image and F11 again.
    nav_button(&h, "viewer-full-screen").emit_clicked();
    h.wait("full screen by the button", &|| {
        full_screen_holder(&h).is_some()
    });
    h.press(&["F11"]);
    h.wait("F11 leaves", &|| full_screen_holder(&h).is_none());
    h.press(&["Shift_L+F10"]);
    h.wait("the image's menu", &|| {
        let root: gtk::Widget = h.viewer_window().expect("still open").upcast();
        descendants(&root).into_iter().any(|widget| {
            widget.is::<gtk::PopoverMenu>() && widget.is_visible() && widget.is_mapped()
        })
    });
    screenshot(&format!("viewer-full-screen-menu-{id}"));
    h.press(&["Return"]);
    h.wait("full screen by the menu", &|| {
        full_screen_holder(&h).is_some()
    });

    // A broken image in full screen turns into bytes on leaving.
    h.press(&["n"]);
    h.wait("the broken picture", &|| shown(&h, "viewer-image-error"));
    h.press(&["F11"]);
    h.wait("bytes of the broken file", &|| {
        full_screen_holder(&h).is_none() && !shown(&h, "viewer-image-error")
    });
    let root: gtk::Widget = h.viewer_window().unwrap().upcast();
    assert!(mode_active(&root, "viewer-mode-hex"));

    // Q in full screen closes the viewer and puts the window back.
    h.press(&["n"]);
    wait_for_picture(&h, "p4.png", 40);
    h.press(&["F11"]);
    h.wait("full screen", &|| full_screen_holder(&h).is_some());
    h.press(&["q"]);
    h.assert_closed("Q closes the viewer");
    assert!(header_shown(&h.window));
    assert!(h.focus_in_panel());
    h.window.close();
}

/// Stepping faster than files are read must not lose the image on screen.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_viewer_still_waiting_for_its_file_passes_the_held_image_on() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    libadwaita::init().expect("GTK");
    let path = std::env::temp_dir().join(format!("lcmd-held-{}.png", std::process::id()));
    write_large_png(&path, 40, 30);
    let pixels = glib::Bytes::from_owned(vec![0_u8; 4]);
    let image = gtk::gdk::MemoryTexture::new(1, 1, gtk::gdk::MemoryFormat::R8g8b8a8, &pixels, 4);
    // The main loop does not run, so nothing about the file has arrived.
    let viewer = crate::viewer::viewer_widget::ViewerWidget::new(&path);
    viewer.hold_image(image.upcast_ref());
    assert_eq!(viewer.shown_image(), Some(image.upcast()));
    std::fs::remove_file(path).unwrap();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn inline_viewer_full_screen_slideshow() {
    full_screen_scenario("fullinline", ViewerOpenIn::WindowOverlay);
}

/// Going full screen makes a narrow window wide, which changes the layout:
/// full screen has to stay through that.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn full_screen_of_a_narrow_window_stays() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("fullnarrow", ViewerOpenIn::WindowOverlay, &slideshow_setup);
    h.window.set_default_size(700, 500);
    h.wait("narrow layout", &|| h.window.layout().is_narrow());
    h.open("p1.png");
    wait_for_picture(&h, "p1.png", 3000);
    h.press(&["F11"]);
    h.wait("full screen", &|| full_screen_holder(&h).is_some());
    // No window manager here: resize the window as going full screen would.
    h.window.set_default_size(1400, 900);
    h.wait("wide", &|| !h.window.layout().is_narrow());
    let settled = std::time::Instant::now();
    h.wait("a moment", &|| settled.elapsed().as_millis() > 800);
    assert!(full_screen_holder(&h).is_some(), "full screen was left");
    h.press(&["F11"]);
    h.wait("left", &|| full_screen_holder(&h).is_none());
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn separate_viewer_full_screen_slideshow() {
    full_screen_scenario("fullwindow", ViewerOpenIn::SeparateWindow);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn full_screen_slideshow_in_an_archive_keeps_the_image_scale() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup(
        "fullarchive",
        ViewerOpenIn::WindowOverlay,
        &|work, store| {
            write_large_png(&work.join("one.png"), 2000, 1500);
            let png = std::fs::read(work.join("one.png")).unwrap();
            crate::tests::test_input::write_zip(
                &work.join("zarc.zip"),
                &[("a.png", &png[..]), ("b.txt", b"text"), ("c.png", &png[..])],
            );
            store.set("viewer.image_scale", "original").unwrap();
        },
    );
    h.select("zarc.zip");
    h.press(&["Return"]);
    h.wait("inside the archive", &|| h.selected_name() != "zarc.zip");
    h.open("a.png");
    let root: gtk::Widget = h.window.clone().upcast();
    h.wait("original size", &|| {
        find_named(&root, "viewer-image")
            .is_some_and(|picture| picture.is_mapped() && picture.width() == 2000)
    });
    h.press(&["F11"]);
    wait_for_picture(&h, "a.png", 2000);
    h.press(&["n"]);
    wait_for_picture(&h, "c.png", 2000);
    assert!(full_screen_holder(&h).is_some() && !shown(&h, "viewer-status"));
    // Focus followed the new file: Esc leaves full screen only.
    h.press(&["Escape"]);
    h.wait("original size again", &|| {
        find_named(&root, "viewer-image").is_some_and(|picture| picture.width() == 2000)
            && shown(&h, "viewer-status")
    });
    h.press(&["Escape"]);
    h.assert_closed("Esc closes the viewer");
    h.window.close();
}

/// Quick View shows a viewer when it reports its first content; an empty file
/// has none, and was waited for until the time limit.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn an_empty_file_is_ready_at_once_and_says_so() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    libadwaita::init().expect("GTK");
    let path = std::env::temp_dir().join(format!("lcmd-empty-{}.txt", std::process::id()));
    std::fs::write(&path, b"").unwrap();
    let viewer = crate::viewer::viewer_widget::ViewerWidget::new(&path);
    let ready = std::rc::Rc::new(std::cell::Cell::new(false));
    viewer.set_ready_handler({
        let ready = ready.clone();
        move || ready.set(true)
    });
    let context = glib::MainContext::default();
    let deadline = std::time::Instant::now() + PATIENCE;
    while !ready.get() && std::time::Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    std::fs::remove_file(path).unwrap();
    assert!(ready.get(), "the empty file was never ready");
    let mut widgets = vec![viewer.widget().clone().upcast::<gtk::Widget>()];
    let mut status = None;
    while let Some(widget) = widgets.pop() {
        if widget.widget_name() == "viewer-status" {
            status = widget.downcast::<gtk::Label>().ok();
            break;
        }
        let mut child = widget.first_child();
        while let Some(next) = child {
            child = next.next_sibling();
            widgets.push(next);
        }
    }
    assert_eq!(status.expect("status").text(), "Empty file");
}

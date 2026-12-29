//! GUI test of the panel filter chip. Ignored: it must run in its own process
//! on an isolated X11 display (see `places_tests`).
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Mask, Msg, Side};

use crate::{
    dialogs::pattern_dialog::find_pattern_entry,
    places::gui_tests::places_tests::screenshot,
    window::{LcmdWindow, WindowOptions},
};

struct Harness {
    window: LcmdWindow,
    _app: libadwaita::Application,
}

impl Harness {
    fn new(id: &str) -> Self {
        Self::with_config(id, None)
    }

    fn with_config(id: &str, config_text: Option<&str>) -> Self {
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
        std::fs::create_dir_all(work.join("sub")).unwrap();
        for name in [
            "file1.txt",
            "file22.txt",
            "file.txt",
            "filex.txt",
            "other.md",
            "a.PNG",
            "b.jpg",
        ] {
            std::fs::write(work.join(name), name).unwrap();
        }
        if let Some(text) = config_text {
            std::fs::write(directory.join("config/lcmd.toml"), text).unwrap();
        }
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&work), Location::local(&work)),
            WindowOptions {
                show_parent: true,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1100, 800);
        window.present();
        let harness = Self { window, _app: app };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.press(&[]);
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

    fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(250));
    }

    fn type_text(&self, text: &str) {
        for character in text.chars() {
            let key = if character == ' ' {
                "space".to_owned()
            } else {
                character.to_string()
            };
            self.press(&[&key]);
        }
    }

    /// A real pointer click in the middle of `widget`.
    fn click(&self, widget: &impl IsA<gtk::Widget>) {
        // Let a running reveal animation finish: the position changes with it.
        Self::pump(Duration::from_millis(500));
        let widget = widget.upcast_ref::<gtk::Widget>();
        let bounds = widget
            .compute_bounds(&self.window)
            .expect("widget has bounds");
        let (dx, dy) = crate::tests::test_input::surface_offset(&self.window);
        let status = crate::tests::test_input::command("send_click")
            .arg((f64::from(bounds.x() + bounds.width() / 2.0) + dx).to_string())
            .arg((f64::from(bounds.y() + bounds.height() / 2.0) + dy).to_string())
            .status()
            .expect("python3");
        assert!(status.success(), "click injection failed");
        Self::pump(Duration::from_millis(300));
    }

    fn chip(&self, side: Side) -> (gtk::Box, gtk::Button, gtk::Button, gtk::Label) {
        self.window.panel(side).filter_chip()
    }

    fn chip_label(&self, side: Side) -> Option<String> {
        let (bar, _, _, label) = self.chip(side);
        (bar.is_visible() && bar.is_mapped()).then(|| label.label().to_string())
    }

    fn visible(&self, side: Side) -> usize {
        self.window
            .state_snapshot()
            .panel(side)
            .active_tab()
            .visible_entries()
            .count()
    }

    fn focus_list(&self) {
        self.window.dispatch(Msg::SwitchActiveTo(Side::Left));
        self.window.panel(Side::Left).view().grab_focus();
        Self::pump(Duration::from_millis(200));
    }

    fn quick_filter(&self, text: &str) {
        self.focus_list();
        self.press(&["Control_L+s"]);
        self.wait("quick filter focus", &|| {
            self.window.quick_filter_has_focus()
        });
        self.type_text(text);
    }

    fn pattern_open(&self) -> bool {
        find_pattern_entry(&self.window).is_some()
    }
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn filter_chip_follows_quick_and_pattern_filters() {
    let h = Harness::new("filterchip");
    assert_eq!(h.chip_label(Side::Left), None, "no chip while unfiltered");
    let all = h.visible(Side::Left);
    assert_eq!(all, 8);

    // Quick filter: the chip stays after focus moves back to the list.
    h.quick_filter("file");
    assert_eq!(h.visible(Side::Left), 4);
    h.focus_list();
    assert!(!h.window.quick_filter_has_focus());
    assert_eq!(h.chip_label(Side::Left).as_deref(), Some("Filter: file"));
    assert_eq!(h.chip_label(Side::Right), None, "other panel is unfiltered");
    let status = h.window.panel(Side::Left).status_text();
    assert!(
        status.contains("(4 of 8 shown, filtered)"),
        "status: {status}"
    );
    assert!(
        !h.window
            .panel(Side::Right)
            .status_text()
            .contains("filtered")
    );
    assert_eq!(
        h.chip(Side::Left).0.tooltip_text().as_deref(),
        Some("Quick filter (starts with): file\nClick to edit, × to clear")
    );
    screenshot("filter-chip-quick-left");

    // Tabs: a new tab inherits the panel quick filter; the pattern filter is
    // per tab and the chip follows the active tab.
    h.window.dispatch(Msg::OpenTab);
    Harness::pump(Duration::from_millis(300));
    h.window
        .dispatch(Msg::SetFilter(Mask::parse("*.txt").unwrap()));
    h.wait("both filters in chip", &|| {
        h.chip_label(Side::Left).as_deref() == Some("Filter: *.txt · file")
    });
    let tab_count = h.window.state_snapshot().panel(Side::Left).tabs.len();
    assert_eq!(tab_count, 2);
    h.window.dispatch(Msg::SelectTab {
        side: Side::Left,
        index: 0,
    });
    h.wait("first tab chip", &|| {
        h.chip_label(Side::Left).as_deref() == Some("Filter: file")
    });
    h.window.dispatch(Msg::SelectTab {
        side: Side::Left,
        index: 1,
    });
    h.wait("second tab chip", &|| {
        h.chip_label(Side::Left).as_deref() == Some("Filter: *.txt · file")
    });
    // Navigation keeps both filters (and the chip).
    h.window.dispatch(Msg::GoParent);
    Harness::pump(Duration::from_millis(400));
    assert!(
        h.chip_label(Side::Left).is_some(),
        "chip survives navigation"
    );
    h.window.dispatch(Msg::HistoryBack);
    Harness::pump(Duration::from_millis(400));
    let id = h.window.state_snapshot().panel(Side::Left).active_tab().id;
    h.window.dispatch(Msg::CloseTab {
        side: Side::Left,
        tab_id: id,
    });
    h.wait("one tab left", &|| {
        h.window.state_snapshot().panel(Side::Left).tabs.len() == 1
    });
    h.wait("chip after tab close", &|| {
        h.chip_label(Side::Left).as_deref() == Some("Filter: file")
    });

    // Real pointer click on the x button clears the filter.
    h.click(&h.chip(Side::Left).2);
    h.wait("chip cleared by x", &|| h.chip_label(Side::Left).is_none());
    assert_eq!(h.visible(Side::Left), all, "full listing returns");
    assert!(
        !h.window
            .panel(Side::Left)
            .status_text()
            .contains("filtered")
    );

    // Escape in the entry still clears and closes the filter.
    h.quick_filter("file");
    h.wait("chip while typing", &|| h.chip_label(Side::Left).is_some());
    h.press(&["Escape"]);
    h.wait("chip cleared by Escape", &|| {
        h.chip_label(Side::Left).is_none()
    });
    assert_eq!(h.visible(Side::Left), all);

    // Keyboard path: the "Clear filter" command from the palette.
    h.quick_filter("file");
    h.focus_list();
    assert!(h.chip_label(Side::Left).is_some());
    h.press(&["Control_L+Shift_L+p"]);
    h.wait("palette open", &|| {
        crate::commands::command_palette::view().is_some_and(|view| view.visible)
    });
    h.type_text("clear filter");
    h.press(&["Return"]);
    h.wait("chip cleared by command", &|| {
        h.chip_label(Side::Left).is_none()
    });
    assert_eq!(h.visible(Side::Left), all);

    // Pattern filter alone: chip, click re-opens the dialog, then clear.
    h.window
        .dispatch(Msg::SetFilter(Mask::parse("*.md;*.jpg").unwrap()));
    h.wait("pattern chip", &|| {
        h.chip_label(Side::Left).as_deref() == Some("Filter: *.md;*.jpg")
    });
    assert_eq!(h.visible(Side::Left), 2);
    assert!(
        h.window
            .panel(Side::Left)
            .status_text()
            .contains("(2 of 8 shown, filtered)")
    );
    screenshot("filter-chip-pattern-left");
    h.click(&h.chip(Side::Left).1);
    h.wait("pattern dialog", &|| h.pattern_open());
    Harness::pump(Duration::from_millis(300));
    assert_eq!(find_pattern_entry(&h.window).unwrap().text(), "*.md;*.jpg");
    h.press(&["Escape"]);
    h.wait("pattern dialog closed", &|| !h.pattern_open());
    h.click(&h.chip(Side::Left).2);
    h.wait("pattern chip cleared", &|| {
        h.chip_label(Side::Left).is_none()
    });
    assert_eq!(h.visible(Side::Left), all);

    // Narrow window: the chip still fits and ellipsizes.
    crate::tests::test_input::resize_shown_window(&h.window, 420, 600);
    h.window.dispatch(Msg::SetFilter(
        Mask::parse("*.md;*.jpg;*.png;*.gif;*.svg;*.webp;*.tiff").unwrap(),
    ));
    h.wait("pattern chip in the narrow window", &|| {
        h.chip_label(Side::Left).is_some()
    });
    screenshot("filter-chip-narrow");
}

fn quick_filter_enabled(h: &Harness) -> bool {
    h.window
        .state_snapshot()
        .panel(Side::Left)
        .active_tab()
        .filter
        .quick_filter
        .enabled()
}

fn list_has_focus(h: &Harness) -> bool {
    let view = h.window.panel(Side::Left).view();
    gtk::prelude::GtkWindowExt::focus(&h.window)
        .is_some_and(|focus| focus == view || focus.is_ancestor(&view))
}

fn activate_search(h: &Harness) {
    gio::prelude::ActionGroupExt::activate_action(&h.window, "search", None);
    Harness::pump(Duration::from_millis(250));
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn search_command_toggles_the_quick_filter() {
    let h = Harness::new("filtertoggle");
    h.focus_list();
    let all = h.visible(Side::Left);

    // Focus in the entry: the command closes and clears the filter and the
    // cursor stays on its row.
    activate_search(&h);
    h.wait("quick filter focus", &|| h.window.quick_filter_has_focus());
    h.type_text("file");
    assert!(quick_filter_enabled(&h));
    assert!(h.visible(Side::Left) < all);
    let cursor = h
        .window
        .panel(Side::Left)
        .selected_entry()
        .map(|e| e.name.clone());
    assert!(cursor.is_some());
    activate_search(&h);
    assert!(!quick_filter_enabled(&h));
    assert_eq!(h.visible(Side::Left), all);
    assert!(!h.window.quick_filter_has_focus());
    assert!(list_has_focus(&h));
    assert_eq!(
        h.window
            .panel(Side::Left)
            .selected_entry()
            .map(|e| e.name.clone()),
        cursor
    );

    // Focus moved to the panel while open: the command closes it too.
    activate_search(&h);
    h.wait("quick filter focus again", &|| {
        h.window.quick_filter_has_focus()
    });
    h.type_text("file");
    h.focus_list();
    assert!(quick_filter_enabled(&h));
    activate_search(&h);
    assert!(!quick_filter_enabled(&h));
    assert_eq!(h.visible(Side::Left), all);
    assert!(list_has_focus(&h));

    // Closed: it opens again.
    activate_search(&h);
    assert!(quick_filter_enabled(&h));
    assert!(h.window.quick_filter_has_focus());
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn configured_shortcut_toggles_the_quick_filter() {
    let h = Harness::with_config(
        "filtertogglekey",
        Some("version = 4\n[keymap.bindings]\n'panel.quick-search' = ['<Control>j']\n"),
    );
    h.focus_list();
    h.press(&["Control_L+j"]);
    h.wait("quick filter focus", &|| h.window.quick_filter_has_focus());
    h.type_text("file");
    assert!(quick_filter_enabled(&h));
    h.press(&["Control_L+j"]);
    assert!(!quick_filter_enabled(&h));
    assert!(!h.window.quick_filter_has_focus());
}

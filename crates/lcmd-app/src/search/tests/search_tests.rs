//! GUI tests of the redesigned search window and the "Search results" chip.
//! Ignored: each must run in its own process on an isolated X11 display (see
//! `filter_indicator_tests`); keys and clicks are real XTEST events.
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Mask, Msg, Side};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::{
    places::gui_tests::places_tests::screenshot,
    search::search_form,
    search::search_results,
    search::search_window::{self, last_window, widget},
    window::{LcmdWindow, WindowOptions},
};

struct Harness {
    inline: bool,
    window: LcmdWindow,
    work: std::path::PathBuf,
    _app: adw::Application,
}

fn keysym(character: char) -> String {
    match character {
        '\\' => "backslash".into(),
        '.' => "period".into(),
        '$' => "Shift_L+4".into(),
        '*' => "asterisk".into(),
        '^' => "asciicircum".into(),
        '(' => "parenleft".into(),
        '[' => "bracketleft".into(),
        ' ' => "space".into(),
        other => other.to_string(),
    }
}

impl Harness {
    fn new(id: &str, inline: bool) -> Self {
        adw::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let provider = gtk::CssProvider::new();
        provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(),
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let app = adw::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        std::fs::create_dir_all(directory.join("config")).unwrap();
        let work = directory.join("work");
        std::fs::create_dir_all(work.join("sub")).unwrap();
        std::fs::create_dir_all(work.join("rs_dir.rs")).unwrap();
        for name in ["main.rs", "lib.rs", "Notes.txt", "readme.md", "sub/deep.rs"] {
            std::fs::write(work.join(name), "fn main() { todo }").unwrap();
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
        if !inline {
            window
                .save_config_setting("search.open_in", &"separate_window")
                .unwrap();
        }
        window.set_default_size(1100, 800);
        window.present();
        let harness = Self {
            inline,
            window,
            work,
            _app: app,
        };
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

    fn send(&self, prefix: Option<&str>, keys: &[&str]) {
        let mut command = crate::tests::test_input::command("send_keys");
        command.args(keys);
        if let Some(prefix) = prefix {
            command.env("LCMD_KEYS_TITLE_PREFIX", prefix);
        }
        assert!(command.status().expect("python3").success(), "keys failed");
        Self::pump(Duration::from_millis(250));
    }

    /// Keys to the main window.
    fn press(&self, keys: &[&str]) {
        self.send(None, keys);
    }

    /// Keys to the search window.
    fn press_search(&self, keys: &[&str]) {
        // Inline, the search lives in the main window.
        self.send((!self.inline).then_some("Search files"), keys);
    }

    fn type_search(&self, text: &str) {
        for character in text.chars() {
            self.press_search(&[&keysym(character)]);
        }
    }

    fn click(&self, widget: &impl IsA<gtk::Widget>) {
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

    /// Alt+F7 in the main window; returns the new search window's widgets.
    fn open_search(&self) -> gtk::Builder {
        let before = last_window().map_or(0, |(_, count)| count);
        self.focus_list();
        self.press(&["Alt_L+F7"]);
        self.wait("search window", &|| {
            last_window().is_some_and(|(_, count)| count > before)
        });
        let builder = last_window().unwrap().0;
        let start: gtk::Button = widget(&builder, "start");
        self.wait("search window mapped", &|| start.is_mapped());
        Self::pump(Duration::from_millis(300));
        builder
    }

    /// Whether the search (window or inline page) is still open.
    fn is_open(&self, builder: &gtk::Builder) -> bool {
        if self.inline {
            search_window::inline_search_active(&self.window)
        } else {
            widget::<gtk::Window>(builder, "search_window").is_visible()
        }
    }

    fn close(&self, builder: &gtk::Builder) {
        if self.inline {
            search_window::close_inline(&self.window);
        } else {
            widget::<gtk::Window>(builder, "search_window").close();
        }
    }

    fn focus_list(&self) {
        self.window.dispatch(Msg::SwitchActiveTo(Side::Left));
        self.window.panel(Side::Left).view().grab_focus();
        Self::pump(Duration::from_millis(200));
    }

    fn done(&self, builder: &gtk::Builder) {
        let start: gtk::Button = widget(builder, "start");
        self.wait("search finished", &|| {
            start.is_sensitive()
                && widget::<gtk::Label>(builder, "status")
                    .label()
                    .contains("scanned")
        });
    }

    /// Enter in the focused entry. `GtkButton` delays an activation by about
    /// 250 ms (its pressed look), so the status is reset first and the
    /// search is awaited until it reports again.
    fn search_by_return(&self, builder: &gtk::Builder) {
        widget::<gtk::Label>(builder, "status").set_label("waiting for Enter");
        self.press_search(&["Return"]);
        self.done(builder);
    }

    fn hits(builder: &gtk::Builder) -> u32 {
        widget::<gtk::ColumnView>(builder, "results")
            .model()
            .unwrap()
            .n_items()
    }

    fn names(builder: &gtk::Builder) -> Vec<String> {
        let model = widget::<gtk::ColumnView>(builder, "results")
            .model()
            .unwrap();
        let mut names = crate::search::search_results::names_of(&model);
        names.sort();
        names
    }

    fn search_chip(&self, side: Side) -> Option<String> {
        let (chip, _, _, label) = self.window.panel(side).search_chip();
        (chip.is_visible() && chip.is_mapped()).then(|| label.label().to_string())
    }

    fn filter_chip_shown(&self, side: Side) -> bool {
        let (_, edit, _, _) = self.window.panel(side).filter_chip();
        edit.is_mapped()
    }
}

fn focus_visible_on(builder: &gtk::Builder) -> (gtk::Widget, bool) {
    let root = widget::<gtk::Button>(builder, "start").root().unwrap();
    let focus = gtk::prelude::RootExt::focus(&root).expect("a focused widget");
    let visible = focus.state_flags().contains(gtk::StateFlags::FOCUS_VISIBLE);
    (focus, visible)
}

#[allow(clippy::too_many_lines)]
fn search_keyboard_regex_default_button_and_type_filter(inline: bool) {
    search_form::load_prefs(None);
    let h = Harness::new("searchkeys", inline);
    let builder = h.open_search();
    let mask: gtk::Entry = widget(&builder, "mask");

    // The first entry has the focus, with a visible focus ring.
    let (focus, visible) = focus_visible_on(&builder);
    assert!(focus.is_ancestor(&mask), "focus starts in the name entry");
    assert!(
        visible,
        "focus ring is visible (FOCUS_VISIBLE) on the first entry"
    );
    assert!(mask.state_flags().contains(gtk::StateFlags::FOCUS_WITHIN));
    assert_eq!(
        widget::<gtk::Editable>(&builder, "root").text(),
        h.work.to_string_lossy().as_ref(),
        "the search starts in the active panel's folder"
    );
    screenshot("search-idle-focus-ring");

    // Tab order runs top to bottom: recents, name mode, then the text row.
    let order = |expected: &[&str]| {
        for id in expected {
            h.press_search(&["Tab"]);
            let (focus, visible) = focus_visible_on(&builder);
            let target: gtk::Widget = builder.object(*id).unwrap();
            assert!(
                focus == target || focus.is_ancestor(&target),
                "Tab should reach {id}, focus is {focus:?}"
            );
            assert!(visible, "focus ring visible on {id}");
        }
    };
    order(&["name_mode", "recents", "content"]);
    h.press_search(&["Shift_L+Tab"]);
    h.press_search(&["Shift_L+Tab"]);
    h.press_search(&["Shift_L+Tab"]);
    assert!(focus_visible_on(&builder).0.is_ancestor(&mask));

    // Regular expression mode; typing an incomplete expression is an error.
    widget::<gtk::DropDown>(&builder, "name_mode").set_selected(1);
    h.type_search("\\");
    let start: gtk::Button = widget(&builder, "start");
    let name_error: gtk::Label = widget(&builder, "name_error");
    assert!(name_error.is_visible(), "inline error for the bad regex");
    assert!(name_error.label().starts_with("Invalid file name pattern"));
    assert!(!start.is_sensitive(), "Search is disabled while invalid");
    assert!(mask.has_css_class("error"));
    screenshot("search-invalid-regex");
    h.press_search(&["Return"]);
    assert_eq!(Harness::hits(&builder), 0);
    assert!(
        !widget::<gtk::Label>(&builder, "status")
            .label()
            .contains("Searching"),
        "Enter must not start an invalid search"
    );
    h.type_search(".rs$");
    assert!(!name_error.is_visible(), "valid regex clears the error");
    assert!(start.is_sensitive());

    // Enter in the entry runs the default button: Search.
    h.search_by_return(&builder);
    assert_eq!(
        Harness::names(&builder),
        ["deep.rs", "lib.rs", "main.rs", "rs_dir.rs"]
    );
    screenshot("search-results");

    // Files only / directories only / both.
    let kind: adw::ComboRow = widget(&builder, "kind");
    kind.set_selected(1);
    h.search_by_return(&builder);
    assert_eq!(Harness::names(&builder), ["deep.rs", "lib.rs", "main.rs"]);
    kind.set_selected(2);
    h.search_by_return(&builder);
    assert_eq!(Harness::names(&builder), ["rs_dir.rs"]);
    kind.set_selected(0);
    h.search_by_return(&builder);
    assert_eq!(Harness::hits(&builder), 4);

    // Case: the regex is case-insensitive by default, strict with Match case.
    set_name(&builder, "^notes");
    h.search_by_return(&builder);
    assert_eq!(Harness::names(&builder), ["Notes.txt"]);
    widget::<adw::SwitchRow>(&builder, "case_sensitive").set_active(true);
    h.search_by_return(&builder);
    assert_eq!(Harness::hits(&builder), 0);

    // Content regex, invalid then valid.
    widget::<adw::SwitchRow>(&builder, "case_sensitive").set_active(false);
    set_name(&builder, "");
    widget::<gtk::DropDown>(&builder, "name_mode").set_selected(0);
    widget::<gtk::DropDown>(&builder, "content_mode").set_selected(1);
    widget::<gtk::Editable>(&builder, "content").set_text("fn\\s+(ma");
    assert!(widget::<gtk::Label>(&builder, "content_error").is_visible());
    assert!(!start.is_sensitive());
    widget::<gtk::Editable>(&builder, "content").set_text("fn\\s+main");
    assert!(!widget::<gtk::Label>(&builder, "content_error").is_visible());
    h.search_by_return(&builder);
    assert_eq!(
        Harness::hits(&builder),
        5,
        "the five files (no directories) contain the text"
    );

    // Esc stops a running search (the window stays), a second Esc closes it.
    // A tree big enough that the content search is still running.
    let big_tree = big_tree();
    widget::<gtk::Editable>(&builder, "root").set_text(&big_tree);
    widget::<gtk::Editable>(&builder, "content").set_text("zzzz-never-found-zzzz");
    widget::<gtk::DropDown>(&builder, "content_mode").set_selected(0);
    let stop: gtk::Button = widget(&builder, "stop");
    widget::<gtk::Label>(&builder, "status").set_label("waiting for Enter");
    h.press_search(&["Return"]);
    h.wait("search running", &|| stop.is_sensitive());
    assert!(
        !start.is_sensitive() && stop.is_mapped(),
        "the button turned into Stop"
    );
    screenshot("search-running-stop");
    h.press_search(&["Escape"]);
    h.wait("search stopped by Esc", &|| start.is_sensitive());
    assert!(h.is_open(&builder), "the first Esc only stops the search");
    assert!(
        widget::<gtk::Label>(&builder, "status")
            .label()
            .contains("cancelled")
    );
    h.press_search(&["Escape"]);
    h.wait("window closed", &|| !h.is_open(&builder));
    if inline {
        let focus = gtk::prelude::GtkWindowExt::focus(&h.window).expect("focus");
        let view: gtk::Widget = h.window.panel(Side::Left).view().upcast();
        assert!(
            focus == view || focus.is_ancestor(&view),
            "Esc returns the focus to the panel it came from"
        );
    }
}

fn set_name(builder: &gtk::Builder, name: &str) {
    widget::<gtk::Editable>(builder, "mask").set_text(name);
}

fn search_remembers_options_and_recent_patterns(inline: bool) {
    search_form::load_prefs(None);
    let h = Harness::new("searchprefs", inline);
    let builder = search_window::create(&h.window, None);
    set_name(&builder, "^m.*rs$");
    widget::<gtk::DropDown>(&builder, "name_mode").set_selected(1);
    widget::<adw::ComboRow>(&builder, "kind").set_selected(1);
    widget::<adw::SwitchRow>(&builder, "case_sensitive").set_active(true);
    // "Stay on this file system" is off by default and reaches the core query.
    let one_fs: adw::SwitchRow = widget(&builder, "one_file_system");
    assert!(!one_fs.is_active());
    assert!(
        !search_window::read_form(&builder)
            .to_query()
            .unwrap()
            .one_file_system
    );
    one_fs.set_active(true);
    assert!(
        search_window::read_form(&builder)
            .to_query()
            .unwrap()
            .one_file_system
    );
    widget::<gtk::Button>(&builder, "start").emit_clicked();
    h.done(&builder);
    assert_eq!(Harness::names(&builder), ["main.rs"]);
    h.close(&builder);

    // A new window starts with the last options and offers the recent pattern.
    let builder = search_window::create(&h.window, None);
    assert_eq!(widget::<gtk::Editable>(&builder, "mask").text(), "^m.*rs$");
    assert_eq!(widget::<gtk::DropDown>(&builder, "name_mode").selected(), 1);
    assert_eq!(widget::<adw::ComboRow>(&builder, "kind").selected(), 1);
    assert!(widget::<adw::SwitchRow>(&builder, "case_sensitive").is_active());
    assert!(widget::<adw::SwitchRow>(&builder, "one_file_system").is_active());
    let list: gtk::ListBox = widget(&builder, "recents_list");
    assert!(list.row_at_index(0).is_some());
    set_name(&builder, "");
    list.emit_by_name::<()>("row-activated", &[&list.row_at_index(0).unwrap()]);
    assert_eq!(widget::<gtk::Editable>(&builder, "mask").text(), "^m.*rs$");
    // The options survive in the session representation.
    let stored = search_form::dump_prefs().unwrap();
    search_form::load_prefs(None);
    search_form::load_prefs(Some(&stored));
    assert_eq!(search_form::prefs().recent_names.len(), 1);
    // Invalid content regex and Esc handling are covered by the keyboard test.
    h.close(&builder);
}

fn search_results_chip_feed_leave_and_reopen(inline: bool) {
    search_form::load_prefs(None);
    let h = Harness::new("searchchip", inline);
    assert_eq!(h.search_chip(Side::Left), None, "no chip in a plain folder");
    let builder = h.open_search();
    widget::<gtk::DropDown>(&builder, "name_mode").set_selected(1);
    set_name(&builder, "\\.rs$");
    widget::<gtk::Button>(&builder, "start").emit_clicked();
    h.done(&builder);
    assert_eq!(Harness::hits(&builder), 4);
    widget::<gtk::Button>(&builder, "feed").emit_clicked();
    h.wait("results in panel", &|| {
        matches!(h.window.location(Side::Left), Location::Virtual { .. })
    });
    h.wait("search chip", &|| h.search_chip(Side::Left).is_some());
    h.wait("search closed after feeding", &|| !h.is_open(&builder));
    assert_eq!(
        h.search_chip(Side::Left).as_deref(),
        Some("Search results: /\\.rs$/")
    );
    let folder = h.work.file_name().unwrap().to_string_lossy().into_owned();
    assert_eq!(
        h.window.path_entry().text(),
        format!("Search results: /\\.rs$/ in {folder}"),
        "the path bar shows a readable title"
    );
    let page = h.window.panel(Side::Left).tab_pages()[0].1.clone();
    assert_eq!(
        page.tooltip().as_deref(),
        Some(format!("Search results: /\\.rs$/ in {folder}").as_str()),
        "so does the tooltip of the tab"
    );
    assert_eq!(h.search_chip(Side::Right), None, "other panel unaffected");
    let (chip, _, _, _) = h.window.panel(Side::Left).search_chip();
    let tip = chip.tooltip_text().unwrap().to_string();
    assert!(tip.contains(&format!("In: {}", h.work.display())), "{tip}");
    assert!(!h.filter_chip_shown(Side::Left));
    screenshot("search-chip-panel");

    // A filter on top shows both chips; the search chip stays.
    h.window
        .dispatch(Msg::SetFilter(Mask::parse("*.rs").unwrap()));
    h.wait("both chips", &|| {
        h.search_chip(Side::Left).is_some() && h.filter_chip_shown(Side::Left)
    });
    screenshot("search-chip-and-filter");
    h.window.clear_filters(Side::Left);
    h.wait("filter chip gone", &|| !h.filter_chip_shown(Side::Left));
    assert!(h.search_chip(Side::Left).is_some());

    // The chip follows the tab: a second tab showing the folder has none.
    h.window.dispatch(Msg::OpenTab);
    h.window.dispatch(Msg::Navigate(Location::local(&h.work)));
    h.wait("folder tab without chip", &|| {
        h.window.location(Side::Left) == Location::local(&h.work)
            && h.search_chip(Side::Left).is_none()
    });
    h.window.dispatch(Msg::SelectTab {
        side: Side::Left,
        index: 0,
    });
    h.wait("results tab has the chip", &|| {
        h.search_chip(Side::Left).is_some()
    });

    // Clicking the chip re-opens the search with the same parameters.
    Harness::pump(Duration::from_millis(600));
    let (_, edit, clear, _) = h.window.panel(Side::Left).search_chip();
    let before = last_window().map_or(0, |(_, count)| count);
    h.click(&edit);
    h.wait("search reopened", &|| {
        last_window().is_some_and(|(_, count)| count > before)
    });
    let again = last_window().unwrap().0;
    assert_eq!(widget::<gtk::Editable>(&again, "mask").text(), "\\.rs$");
    assert_eq!(widget::<gtk::DropDown>(&again, "name_mode").selected(), 1);
    assert_eq!(
        widget::<gtk::Editable>(&again, "root").text(),
        h.work.to_string_lossy().as_ref()
    );
    h.close(&again);
    Harness::pump(Duration::from_millis(300));

    // The x button leaves the results and returns to the folder.
    h.click(&clear);
    h.wait("back in the folder", &|| {
        h.window.location(Side::Left) == Location::local(&h.work)
    });
    h.wait("chip gone", &|| h.search_chip(Side::Left).is_none());
    assert!(h.window.panel(Side::Left).entries().len() >= 5);
}

/// Results are kept while a tab can go back to them, and no longer.
fn search_results_are_forgotten_when_out_of_reach(inline: bool) {
    search_form::load_prefs(None);
    let h = Harness::new("searchforget", inline);
    let builder = h.open_search();
    set_name(&builder, "main.rs");
    widget::<gtk::Button>(&builder, "start").emit_clicked();
    h.done(&builder);
    widget::<gtk::Button>(&builder, "feed").emit_clicked();
    h.wait("search closed after feeding", &|| !h.is_open(&builder));
    h.wait("result in panel", &|| {
        h.window.panel(Side::Left).entries().len() == 1
    });
    let results = h.window.location(Side::Left);
    let kept = || {
        crate::panel::results_view::forget_unreachable(&h.window);
        let listed = search_form::results_locations().contains(&results);
        let registered = h.window.registry().unregister(&results);
        assert_eq!(registered.is_some(), listed);
        if let Some(vfs) = registered {
            h.window.registry().register(results.clone(), vfs);
        }
        listed
    };
    assert!(kept(), "shown");
    h.window.dispatch(Msg::HistoryBack);
    h.wait("back in the folder", &|| {
        h.window.location(Side::Left) == Location::local(&h.work)
    });
    assert!(kept(), "Forward shows them again");
    h.window
        .dispatch(Msg::Navigate(Location::local(h.work.join("sub"))));
    h.wait("in the subfolder", &|| {
        h.window.location(Side::Left) == Location::local(h.work.join("sub"))
            && !h.window.is_loading()
    });
    assert!(!kept(), "nothing leads to them");
}

/// F2, multi-rename and their undo list a renamed result under its new name.
fn search_results_follow_renames(inline: bool) {
    search_form::load_prefs(None);
    let h = Harness::new("searchrename", inline);
    let builder = h.open_search();
    widget::<gtk::DropDown>(&builder, "name_mode").set_selected(1);
    set_name(&builder, "main\\.rs$");
    widget::<gtk::Button>(&builder, "start").emit_clicked();
    h.done(&builder);
    widget::<gtk::Button>(&builder, "feed").emit_clicked();
    h.wait("search closed after feeding", &|| !h.is_open(&builder));
    let listed = |name: &str| {
        let entries = h.window.panel(Side::Left).entries();
        entries.len() == 1 && entries[0].name == name
    };
    h.wait("result in panel", &|| listed("main.rs"));

    let entry = h.window.panel(Side::Left).entries()[0].clone();
    h.window
        .operations()
        .rename_entry(Side::Left, &entry, "renamed.rs", true);
    h.wait("new name", &|| {
        h.work.join("renamed.rs").exists() && listed("renamed.rs")
    });

    h.window.operations().undo();
    h.wait("old name after undo", &|| {
        h.work.join("main.rs").exists() && listed("main.rs")
    });

    // A disk that does not say what the item is now holds nothing up: the row
    // gets its name without it.
    let gate =
        crate::tests::gate_vfs::GateVfs::install(&h.window.registry(), &h.work.join("late.rs"));
    gate.hold_stat(true);
    let plan = lcmd_core::RenamePlan {
        items: vec![lcmd_core::RenameItem {
            from: h.work.join("main.rs"),
            to: h.work.join("late.rs"),
            error: None,
            skipped: None,
        }],
    };
    h.window
        .operations()
        .start_multi_rename(plan, Box::new(|_| false));
    h.wait("the new name on the disk", &|| {
        h.work.join("late.rs").exists()
    });
    let started = std::time::Instant::now();
    h.wait("new name without its details", &|| listed("late.rs"));
    assert!(started.elapsed() < std::time::Duration::from_secs(30));
    gate.hold_stat(false);
    h.window
        .registry()
        .unregister(&Location::local(h.work.join("late.rs")));
}

fn search_results_are_saved_as_their_folder_and_restart_without_an_error(inline: bool) {
    search_form::load_prefs(None);
    let h = Harness::new("searchsession", inline);
    let builder = h.open_search();
    widget::<gtk::DropDown>(&builder, "name_mode").set_selected(1);
    set_name(&builder, "\\.rs$");
    widget::<gtk::Button>(&builder, "start").emit_clicked();
    h.done(&builder);
    widget::<gtk::Button>(&builder, "feed").emit_clicked();
    h.wait("results in panel", &|| {
        matches!(h.window.location(Side::Left), Location::Virtual { .. })
    });

    let mut session = lcmd_core::WindowSession::default();
    crate::application::capture_session(&h.window, &mut session);
    let tab = &session.panels[0].tabs[0];
    let work = Location::local(&h.work);
    assert_eq!(tab.location.to_location(), Some(work.clone()));
    assert!(
        tab.history_back
            .iter()
            .chain(&tab.history_forward)
            .all(|saved| !matches!(saved.to_location(), Some(Location::Virtual { .. })))
    );
    let text = toml::to_string(&session).unwrap();
    assert!(
        !text.contains("virtual") && !text.contains("search-"),
        "{text}"
    );

    let store = ConfigStore::open(Some(&h.work.parent().unwrap().join("config"))).unwrap();
    let config = store.config().clone();
    let app = h
        .window
        .application()
        .and_downcast::<libadwaita::Application>()
        .unwrap();
    let second = LcmdWindow::new(
        &app,
        crate::application::restored_state(&session, &work),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    second.present();
    h.wait("the real folder listed", &|| {
        second.location(Side::Left) == work
            && matches!(
                second.state_snapshot().active_tab().load,
                lcmd_core::LoadState::Loaded { .. }
            )
    });
    second.close();
}

fn list_has_focus(builder: &gtk::Builder) -> bool {
    let (focus, _) = focus_visible_on(builder);
    focus.is_ancestor(&widget::<gtk::ColumnView>(builder, "results"))
}

fn sort_by_name(builder: &gtk::Builder, direction: gtk::SortType) {
    let view: gtk::ColumnView = widget(builder, "results");
    let column = view
        .columns()
        .item(0)
        .and_downcast::<gtk::ColumnViewColumn>()
        .unwrap();
    view.sort_by_column(Some(&column), direction);
}

#[allow(clippy::too_many_lines)]
fn search_keys_move_between_bar_and_results(inline: bool) {
    search_form::load_prefs(None);
    let h = Harness::new("searchflow", inline);
    let builder = h.open_search();
    let mask: gtk::Editable = widget(&builder, "mask");
    assert!(focus_visible_on(&builder).0.is_ancestor(&mask));

    // Enter starts the search from the name field; the focus stays there.
    set_name(&builder, "*.rs");
    h.search_by_return(&builder);
    assert_eq!(Harness::hits(&builder), 4);
    assert!(focus_visible_on(&builder).0.is_ancestor(&mask));
    sort_by_name(&builder, gtk::SortType::Ascending);
    Harness::pump(Duration::from_millis(300));
    assert_eq!(
        search_results::names_of(
            &widget::<gtk::ColumnView>(&builder, "results")
                .model()
                .unwrap()
        ),
        ["deep.rs", "lib.rs", "main.rs", "rs_dir.rs"]
    );

    // Down moves into the results with the first one selected; Alt+N back.
    h.press_search(&["Down"]);
    assert!(list_has_focus(&builder), "Down enters the results");
    screenshot("search-flow-results-focus");
    h.press_search(&["Alt_L+n"]);
    assert!(
        focus_visible_on(&builder).0.is_ancestor(&mask),
        "Alt+N returns to the name"
    );
    h.press_search(&["Alt_L+t"]);
    assert!(
        focus_visible_on(&builder)
            .0
            .is_ancestor(&widget::<gtk::Editable>(&builder, "content"))
    );
    h.press_search(&["Alt_L+d"]);
    assert!(
        focus_visible_on(&builder)
            .0
            .is_ancestor(&widget::<gtk::Editable>(&builder, "root"))
    );

    // Typing in the list filters it; Esc clears the filter first.
    h.press_search(&["Down"]);
    assert!(list_has_focus(&builder));
    h.type_search("lib");
    let filter: gtk::SearchEntry = widget(&builder, "results_filter");
    assert_eq!(
        filter.text(),
        "lib",
        "typing in the list reaches the filter"
    );
    assert_eq!(
        widget::<gtk::ColumnView>(&builder, "results")
            .model()
            .unwrap()
            .n_items(),
        1
    );
    assert!(
        widget::<gtk::Label>(&builder, "status")
            .label()
            .starts_with("1 of 4 results"),
        "{}",
        widget::<gtk::Label>(&builder, "status").label()
    );
    h.press_search(&["Escape"]);
    assert_eq!(filter.text(), "");
    assert!(h.is_open(&builder), "the first Esc only clears the filter");
    assert_eq!(Harness::hits(&builder), 4);
    assert!(list_has_focus(&builder));

    // Enter on a result goes to the file and closes the search.
    h.press_search(&["Home"]);
    h.press_search(&["Return"]);
    h.wait("search closed", &|| !h.is_open(&builder));
    h.wait("file selected", &|| {
        h.window
            .panel(Side::Left)
            .selected_entry()
            .is_some_and(|entry| entry.name.to_string_lossy() == "deep.rs")
    });
}

/// Every item of the open context menu can be chosen and fits in it.
fn assert_menu_complete(open: &gtk::PopoverMenu) {
    let mut last = None;
    let mut widgets = vec![open.clone().upcast::<gtk::Widget>()];
    while let Some(widget) = widgets.pop() {
        if widget.type_().name() == "GtkModelButton" {
            assert!(widget.is_sensitive(), "a menu item is greyed out");
            let bottom = widget.compute_bounds(open).expect("bounds").y()
                + widget.compute_bounds(open).expect("bounds").height();
            last = Some(last.map_or(bottom, |last: f32| last.max(bottom)));
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            child = current.next_sibling();
            widgets.push(current);
        }
    }
    let last = last.expect("menu items");
    let scrolled = {
        let mut child = open.first_child();
        loop {
            let Some(widget) = child else { break None };
            if widget.is::<gtk::ScrolledWindow>() {
                break Some(widget);
            }
            child = widget.first_child().or_else(|| widget.next_sibling());
        }
    };
    let visible = scrolled.map_or_else(
        || f64::from(open.height()),
        |scrolled| {
            let bounds = scrolled.compute_bounds(open).expect("bounds");
            f64::from(bounds.y() + bounds.height())
        },
    );
    assert!(
        f64::from(last) <= visible,
        "the menu is cut off: items down to {last}, shown to {visible}"
    );
}

fn search_sorting_menu_and_copy(inline: bool) {
    search_form::load_prefs(None);
    let h = Harness::new("searchmenu", inline);
    let builder = h.open_search();
    set_name(&builder, "*.rs");
    h.search_by_return(&builder);
    let model = || {
        widget::<gtk::ColumnView>(&builder, "results")
            .model()
            .unwrap()
    };
    for (direction, expected) in [
        (
            gtk::SortType::Descending,
            ["rs_dir.rs", "main.rs", "lib.rs", "deep.rs"],
        ),
        (
            gtk::SortType::Ascending,
            ["deep.rs", "lib.rs", "main.rs", "rs_dir.rs"],
        ),
    ] {
        sort_by_name(&builder, direction);
        h.wait("sorted", &|| search_results::names_of(&model()) == expected);
    }

    // Shift+F10 opens the context menu on the list; Esc closes only it.
    h.press_search(&["Down"]);
    h.press_search(&["Shift_L+F10"]);
    let results: gtk::ColumnView = widget(&builder, "results");
    let menu = || {
        let holder = results.ancestor(gtk::Box::static_type())?;
        let mut widgets = vec![holder];
        while let Some(widget) = widgets.pop() {
            if let Some(popover) = widget.downcast_ref::<gtk::PopoverMenu>() {
                return Some(popover.clone());
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                child = current.next_sibling();
                widgets.push(current);
            }
        }
        None
    };
    h.wait("context menu", &|| {
        menu().is_some_and(|menu| menu.is_mapped())
    });
    screenshot("search-context-menu");
    let open = menu().expect("context menu");
    Harness::pump(Duration::from_millis(300));
    assert_menu_complete(&open);
    h.press_search(&["Escape"]);
    h.wait("context menu closed", &|| {
        menu().is_none_or(|menu| !menu.is_mapped())
    });
    assert!(h.is_open(&builder), "Esc closed only the menu");

    // Copy path copies every selected result, one per line.
    let selection = model().downcast::<gtk::MultiSelection>().unwrap();
    selection.select_all();
    results.activate_action("results.copy-path", None).unwrap();
    let copied = Rc::new(RefCell::new(None));
    let sink = copied.clone();
    results
        .clipboard()
        .read_text_async(None::<&gio::Cancellable>, move |text| {
            *sink.borrow_mut() = Some(text.ok().flatten().map(|text| text.to_string()));
        });
    h.wait("clipboard", &|| copied.borrow().is_some());
    let text = copied.borrow().clone().flatten().unwrap();
    assert_eq!(text.lines().count(), 4, "{text}");
    assert!(text.contains("main.rs"));

    // Show selected in panel lists only those.
    selection.unselect_all();
    selection.select_item(1, true);
    results
        .activate_action("results.show-selected", None)
        .unwrap();
    h.wait("results in panel", &|| {
        matches!(h.window.location(Side::Left), Location::Virtual { .. })
    });
    h.wait("one result listed", &|| {
        h.window.panel(Side::Left).entries().len() == 1
    });
}

/// A folder whose content search takes much longer than the test.
fn big_tree() -> String {
    std::env::var("SystemRoot").unwrap_or_else(|_| "/usr".to_owned())
}

fn search_empty_states(inline: bool) {
    search_form::load_prefs(None);
    let h = Harness::new("searchempty", inline);
    let builder = h.open_search();
    let stack: gtk::Stack = widget(&builder, "results_stack");
    let page: adw::StatusPage = widget(&builder, "empty");
    assert_eq!(stack.visible_child_name().as_deref(), Some("empty"));
    assert_eq!(page.title(), "Search for files");
    set_name(&builder, "*.nothing-like-this");
    h.search_by_return(&builder);
    assert_eq!(stack.visible_child_name().as_deref(), Some("empty"));
    assert_eq!(page.title(), "No results");
    screenshot("search-no-results");
    set_name(&builder, "");
    // Stopping before anything was found says so.
    let big_tree = big_tree();
    widget::<gtk::Editable>(&builder, "root").set_text(&big_tree);
    widget::<gtk::Editable>(&builder, "content").set_text("zzzz-never-found-zzzz");
    widget::<gtk::Label>(&builder, "status").set_label("waiting for Enter");
    h.press_search(&["Return"]);
    let stop: gtk::Button = widget(&builder, "stop");
    h.wait("running", &|| stop.is_sensitive());
    assert_eq!(page.title(), "Searching…");
    screenshot("search-searching-empty");
    h.press_search(&["Escape"]);
    h.wait("stopped", &|| {
        widget::<gtk::Button>(&builder, "start").is_sensitive()
    });
    assert_eq!(page.title(), "Search stopped");
}

/// A big result set streams in while the window keeps answering: a timer on
/// the main loop is never late by much, and Esc stops the search at once.
fn search_stays_responsive_while_results_stream(inline: bool) {
    search_form::load_prefs(None);
    let h = Harness::new("searchstream", inline);
    let big = h.work.parent().unwrap().join("big");
    std::fs::create_dir_all(&big).unwrap();
    for index in 0..30_000 {
        std::fs::write(big.join(format!("f{index}.dat")), "").unwrap();
    }
    let builder = h.open_search();
    widget::<gtk::Editable>(&builder, "root").set_text(&big.to_string_lossy());
    set_name(&builder, "*");
    let gap = Rc::new(std::cell::Cell::new(Duration::ZERO));
    let running = Rc::new(std::cell::Cell::new(true));
    {
        let (gap, running) = (gap.clone(), running.clone());
        let last = std::cell::Cell::new(Instant::now());
        glib::timeout_add_local(Duration::from_millis(10), move || {
            let now = Instant::now();
            gap.set(gap.get().max(now - last.replace(now)));
            if running.get() {
                glib::ControlFlow::Continue
            } else {
                glib::ControlFlow::Break
            }
        });
    }
    let began = Instant::now();
    h.press_search(&["Return"]);
    h.wait("first results", &|| Harness::hits(&builder) > 0);
    eprintln!("first result after {:?}", began.elapsed());
    h.wait("search finished", &|| {
        widget::<gtk::Button>(&builder, "start").is_sensitive() && Harness::hits(&builder) == 30_001
    });
    running.set(false);
    assert!(
        gap.get() < Duration::from_millis(500),
        "the main loop stalled for {:?} while results streamed in",
        gap.get()
    );

    // Esc during a search of a big tree stops it within moments.
    widget::<gtk::Editable>(&builder, "root").set_text(&big_tree());
    widget::<gtk::Editable>(&builder, "content").set_text("zzzz-never-found-zzzz");
    h.press_search(&["Return"]);
    let stop: gtk::Button = widget(&builder, "stop");
    h.wait("running", &|| stop.is_sensitive());
    let pressed = Instant::now();
    h.press_search(&["Escape"]);
    h.wait("stopped", &|| {
        widget::<gtk::Button>(&builder, "start").is_sensitive()
    });
    assert!(
        pressed.elapsed() < Duration::from_secs(3),
        "stopping took {:?}",
        pressed.elapsed()
    );
}

macro_rules! both_modes {
    ($($name:ident => $inline_test:ident, $separate_test:ident;)*) => {$(
        #[test]
        #[ignore = "requires isolated X11 and a dedicated GTK thread"]
        fn $inline_test() {
            $name(true);
        }

        #[test]
        #[ignore = "requires isolated X11 and a dedicated GTK thread"]
        fn $separate_test() {
            $name(false);
        }
    )*};
}

both_modes! {
    search_keys_move_between_bar_and_results
        => inline_search_keys_move_between_bar_and_results,
           separate_search_keys_move_between_bar_and_results;
    search_sorting_menu_and_copy
        => inline_search_sorting_menu_and_copy,
           separate_search_sorting_menu_and_copy;
    search_empty_states
        => inline_search_empty_states,
           separate_search_empty_states;
    search_stays_responsive_while_results_stream
        => inline_search_stays_responsive_while_results_stream,
           separate_search_stays_responsive_while_results_stream;
    search_keyboard_regex_default_button_and_type_filter
        => inline_search_keyboard_regex_default_button_and_type_filter,
           separate_search_keyboard_regex_default_button_and_type_filter;
    search_remembers_options_and_recent_patterns
        => inline_search_remembers_options_and_recent_patterns,
           separate_search_remembers_options_and_recent_patterns;
    search_results_chip_feed_leave_and_reopen
        => inline_search_results_chip_feed_leave_and_reopen,
           separate_search_results_chip_feed_leave_and_reopen;
    search_results_are_forgotten_when_out_of_reach
        => inline_search_results_are_forgotten_when_out_of_reach,
           separate_search_results_are_forgotten_when_out_of_reach;
    search_results_follow_renames
        => inline_search_results_follow_renames,
           separate_search_results_follow_renames;
    search_results_are_saved_as_their_folder_and_restart_without_an_error
        => inline_search_results_session_restart,
           separate_search_results_session_restart;
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn search_inside_archives_lists_the_members_found() {
    search_form::load_prefs(None);
    let h = Harness::new("searchinarchives", true);
    crate::tests::test_input::write_zip(
        &h.work.join("box.zip"),
        &[
            ("inner-note.txt", "a needle in a box"),
            ("aaa.txt", "other"),
        ],
    );
    let builder = h.open_search();
    widget::<adw::SwitchRow>(&builder, "archives").set_active(true);
    set_name(&builder, "inner*");
    widget::<gtk::Button>(&builder, "start").emit_clicked();
    h.done(&builder);
    assert_eq!(Harness::names(&builder), ["box.zip!inner-note.txt"]);

    set_name(&builder, "inner*");
    widget::<gtk::Editable>(&builder, "content").set_text("needle");
    widget::<gtk::Button>(&builder, "start").emit_clicked();
    h.wait("search started again", &|| {
        !widget::<gtk::Label>(&builder, "status").label().is_empty()
    });
    h.done(&builder);
    assert_eq!(Harness::names(&builder), ["box.zip!inner-note.txt"]);

    // Go to file enters the archive and puts the cursor on the member.
    widget::<gtk::Button>(&builder, "go").emit_clicked();
    h.wait("member selected", &|| {
        matches!(h.window.location(Side::Left), Location::Archive { .. })
            && h.window
                .panel(Side::Left)
                .selected_entry()
                .is_some_and(|entry| entry.name.to_string_lossy() == "inner-note.txt")
    });

    // In a panel of results a member is copied out, and nothing complains
    // when the results are read again afterwards.
    h.window.dispatch(Msg::Navigate(Location::local(&h.work)));
    h.wait("left the archive", &|| {
        matches!(h.window.location(Side::Left), Location::Local(_))
    });
    let builder = h.open_search();
    widget::<gtk::Editable>(&builder, "content").set_text("");
    set_name(&builder, "inner*");
    widget::<gtk::Button>(&builder, "start").emit_clicked();
    h.done(&builder);
    widget::<gtk::Button>(&builder, "feed").emit_clicked();
    h.wait("member listed in the panel", &|| {
        matches!(h.window.location(Side::Left), Location::Virtual { .. })
            && h.window
                .panel(Side::Left)
                .selected_entry()
                .is_some_and(|entry| entry.name.to_string_lossy() == "inner-note.txt")
    });
    h.window.panel(Side::Left).view().grab_focus();
    h.press(&["F5"]);
    Harness::pump(Duration::from_millis(500));
    h.press(&["Return"]);
    h.wait("member copied", &|| h.work.join("inner-note.txt").exists());
    Harness::pump(Duration::from_secs(1));
    assert_eq!(complaints(h.window.upcast_ref()), Vec::<String>::new());
}

fn complaints(widget: &gtk::Widget) -> Vec<String> {
    let mut found = Vec::new();
    if let Some(label) = widget.downcast_ref::<gtk::Label>()
        && label.label().starts_with("Could not")
    {
        found.push(label.label().to_string());
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        found.extend(complaints(&current));
        child = current.next_sibling();
    }
    found
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn space_toggles_the_switch_rows_of_the_filters_popover() {
    search_form::load_prefs(None);
    let h = Harness::new("searchfilterkeys", false);
    let builder = h.open_search();
    let popover: gtk::Popover = widget(&builder, "filters_popover");
    widget::<gtk::MenuButton>(&builder, "filters_button").popup();
    h.wait("filters popover", &|| popover.is_mapped());
    Harness::pump(Duration::from_millis(300));
    for id in ["whole_word", "archives"] {
        let row: adw::SwitchRow = widget(&builder, id);
        row.grab_focus();
        Harness::pump(Duration::from_millis(100));
        let before = row.is_active();
        h.press_search(&["space"]);
        assert_eq!(row.is_active(), !before, "Space on {id}");
        assert!(popover.is_mapped(), "the popover stays open");
    }
    // In an entry row Space is a character.
    let entry: adw::EntryRow = widget(&builder, "exclude");
    entry.grab_focus();
    h.press_search(&["a", "space", "b"]);
    assert_eq!(entry.text(), "a b");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn inline_search_owns_keys_title_viewer_return_and_go_to_file() {
    search_form::load_prefs(None);
    let h = Harness::new("inlineown", true);
    let builder = h.open_search();
    assert!(search_window::inline_search_active(&h.window));
    assert_eq!(
        h.window.content_stack().visible_child_name().as_deref(),
        Some("search")
    );
    assert!(
        h.window
            .title()
            .is_some_and(|title| title.starts_with("Search — ")),
        "title: {:?}",
        h.window.title()
    );
    screenshot("search-inline-idle");

    // Panel shortcuts are inert: Ctrl+H would toggle hidden files.
    let hidden = || h.window.state_snapshot().active_tab().filter.show_hidden;
    let before = hidden();
    widget::<gtk::Button>(&builder, "start").grab_focus();
    h.press(&["Control_L+h"]);
    assert_eq!(hidden(), before, "a panel shortcut fired under the search");
    // Alt+F7 again focuses the open search instead of opening another one.
    let created = last_window().map_or(0, |(_, count)| count);
    h.press(&["Alt_L+F7"]);
    assert_eq!(last_window().map_or(0, |(_, count)| count), created);
    let (focus, _) = focus_visible_on(&builder);
    assert!(focus.is_ancestor(&widget::<gtk::Editable>(&builder, "mask")));

    // Results, then F3 views the selected one inside the window.
    set_name(&builder, "main.rs");
    h.search_by_return(&builder);
    assert_eq!(Harness::names(&builder), ["main.rs"]);
    widget::<gtk::Editable>(&builder, "mask").grab_focus();
    h.press(&["F3"]);
    h.wait("viewer over the search", &|| {
        h.window.content_stack().visible_child_name().as_deref() == Some("viewer")
    });
    assert!(search_window::inline_search_active(&h.window));
    // Esc closes the viewer and returns to the search, results intact.
    h.press(&["Escape"]);
    h.wait("back to the search", &|| {
        h.window.content_stack().visible_child_name().as_deref() == Some("search")
    });
    assert_eq!(Harness::hits(&builder), 1);
    assert!(
        h.window
            .title()
            .is_some_and(|title| title.starts_with("Search — "))
    );
    screenshot("search-inline-results");

    // Go to file closes the search and selects the file in the panel.
    widget::<gtk::Button>(&builder, "go").emit_clicked();
    h.wait("search closed", &|| !h.is_open(&builder));
    h.wait("file selected", &|| {
        h.window
            .panel(Side::Left)
            .selected_entry()
            .is_some_and(|entry| entry.name.to_string_lossy() == "main.rs")
    });
    assert!(
        h.window
            .title()
            .is_some_and(|title| title.starts_with("lcmd"))
    );
    assert_eq!(
        h.window.content_stack().visible_child_name().as_deref(),
        Some("panels")
    );
}

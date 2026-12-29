//! GUI tests of the tools shown inside the main window (Preferences,
//! multi-rename, synchronize directories, and the viewer over the search).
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
use libadwaita as adw;

use crate::window::inline_host;
use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    dir: PathBuf,
    _app: libadwaita::Application,
}

impl Harness {
    /// A window whose config sets each `(key, value)` first.
    fn new(id: &str, settings: &[(&str, &str)]) -> Self {
        Self::sized(id, settings, (1100, 800))
    }

    fn sized(id: &str, settings: &[(&str, &str)], size: (i32, i32)) -> Self {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = libadwaita::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let dir = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let left = dir.join("left");
        let right = dir.join("right");
        for root in [&left, &right] {
            std::fs::create_dir_all(root).unwrap();
            std::fs::write(root.join("a.txt"), "x").unwrap();
            std::fs::write(root.join("b.txt"), "y").unwrap();
        }
        std::fs::create_dir_all(dir.join("config")).unwrap();
        let mut store = ConfigStore::open(Some(&dir.join("config"))).unwrap();
        for (key, value) in settings {
            store.set(key, *value).unwrap();
        }
        let config = store.config().clone();
        let state = AppState::new(Location::local(&left), Location::local(&right));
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
        window.set_default_size(size.0, size.1);
        window.present();
        let harness = Self {
            window,
            dir,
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

    fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(300));
    }

    /// Sends keys to the separate tool window (the headless X server has no
    /// window manager, so the keys go to the largest window otherwise).
    fn press_to_tool_window(&self, keys: &[&str]) {
        let title = gtk::Window::list_toplevels()
            .iter()
            .filter_map(|w| w.downcast_ref::<gtk::Window>())
            .filter(|w| !w.is::<LcmdWindow>() && w.is_visible())
            .find_map(gtk::prelude::GtkWindowExt::title)
            .expect("a tool window with a title");
        let status = crate::tests::test_input::command("send_keys")
            .env("LCMD_KEYS_TITLE_PREFIX", title.as_str())
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(300));
    }

    fn open(&self, tool: &str) {
        match tool {
            "preferences" => {
                gio::prelude::ActionGroupExt::activate_action(&self.window, "preferences", None);
            }
            "multi-rename" => {
                if !inline_host::any_active(&self.window) {
                    let state = self.window.state_snapshot();
                    let entries = state
                        .panel(state.active)
                        .active_tab()
                        .listing
                        .entries
                        .clone();
                    for entry in entries
                        .iter()
                        .filter(|e| e.name.to_string_lossy().ends_with(".txt"))
                    {
                        if !state
                            .panel(state.active)
                            .active_tab()
                            .marks
                            .contains(&entry.key())
                        {
                            self.window
                                .dispatch(lcmd_core::Msg::ToggleMarkEntry(entry.key()));
                        }
                    }
                }
                self.window.operations().multi_rename();
            }
            "sync" => crate::sync_window::open(&self.window),
            other => panic!("unknown tool {other}"),
        }
        Self::pump(Duration::from_millis(500));
    }

    fn toplevels() -> usize {
        gtk::Window::list_toplevels().len()
    }

    fn focus_in_panel(&self) -> bool {
        let Some(focus) = gtk::prelude::GtkWindowExt::focus(&self.window) else {
            return false;
        };
        [Side::Left, Side::Right].into_iter().any(|side| {
            let panel: gtk::Widget = self.window.panel(side).clone().upcast();
            focus == panel || focus.is_ancestor(&panel)
        })
    }

    fn back_button(&self) -> Option<gtk::Button> {
        fn find(widget: &gtk::Widget) -> Option<gtk::Button> {
            if widget.widget_name() == "inline-back" {
                return widget.clone().downcast().ok();
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                if let Some(found) = find(&current) {
                    return Some(found);
                }
                child = current.next_sibling();
            }
            None
        }
        find(self.window.header_bar().upcast_ref())
    }

    /// The label and tooltip of the back button.
    fn back(&self) -> Option<(String, String)> {
        let button = self.back_button()?;
        let content = button.child().and_downcast::<libadwaita::ButtonContent>()?;
        Some((
            content.label().to_string(),
            button.tooltip_text().unwrap_or_default().to_string(),
        ))
    }

    fn closed(&self) -> bool {
        !inline_host::any_active(&self.window)
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.window.close();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn page_id(tool: &str) -> &'static str {
    match tool {
        "preferences" => "preferences",
        "multi-rename" => "multi-rename",
        "search" => "search",
        _ => "sync",
    }
}

/// Opens `tool` inside the window, checks the back button, then leaves by the
/// button, Esc and Alt+Left (where the page allows it).
fn inline_scenario(tool: &str, alt_left: bool) {
    let h = Harness::new(&format!("inlinetool{}", tool.replace('-', "")), &[]);
    let toplevels = Harness::toplevels();
    h.open(tool);
    assert!(
        inline_host::is_active(&h.window, page_id(tool)),
        "{tool} inline"
    );
    assert_eq!(Harness::toplevels(), toplevels, "{tool} opened a window");
    assert_eq!(
        h.window.content_stack().visible_child_name().as_deref(),
        Some(page_id(tool))
    );
    assert!(!h.window.main_menu_button().is_sensitive());
    assert_eq!(
        h.back(),
        Some(("Panels".to_owned(), "Back to panels (Esc)".to_owned()))
    );
    assert!(h.back_button().unwrap().is_mapped());

    // A second request focuses the page instead of opening another one.
    h.open(tool);
    assert_eq!(Harness::toplevels(), toplevels);

    h.back_button().unwrap().emit_clicked();
    h.wait("closed by the button", &|| h.closed());
    assert!(h.window.main_menu_button().is_sensitive());
    assert!(h.back_button().is_none());
    h.wait("focus back in a panel", &|| h.focus_in_panel());

    h.open(tool);
    assert!(!h.closed());
    h.press(&["Escape"]);
    h.wait("closed by Esc", &|| h.closed());
    h.wait("focus back in a panel after Esc", &|| h.focus_in_panel());

    if alt_left {
        h.open(tool);
        h.press(&["Alt_L+Left"]);
        h.wait("closed by Alt+Left", &|| h.closed());
        h.wait("focus back in a panel after Alt+Left", &|| {
            h.focus_in_panel()
        });
    }
}

/// With the option set to a separate window the tool opens one.
fn separate_scenario(tool: &str, key: &str) {
    let h = Harness::new(
        &format!("separatetool{}", tool.replace('-', "")),
        &[(key, "separate_window")],
    );
    let toplevels = Harness::toplevels();
    h.open(tool);
    assert!(
        !inline_host::any_active(&h.window),
        "{tool} must be separate"
    );
    assert_eq!(Harness::toplevels(), toplevels + 1, "{tool} window");
    assert!(h.back_button().is_none());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn inline_preferences_opens_in_the_window_and_goes_back() {
    inline_scenario("preferences", true);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn inline_multi_rename_opens_in_the_window_and_goes_back() {
    inline_scenario("multi-rename", true);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn inline_sync_opens_in_the_window_and_goes_back() {
    // Alt+Left deletes on the left side inside the synchronization.
    inline_scenario("sync", false);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn separate_preferences_opens_a_dialog() {
    let h = Harness::new(
        "separateprefs",
        &[("tool_windows.preferences", "separate_window")],
    );
    h.open("preferences");
    assert!(!inline_host::any_active(&h.window));
    assert!(
        adw::prelude::AdwApplicationWindowExt::visible_dialog(&h.window).is_some(),
        "dialog presented"
    );
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn separate_multi_rename_opens_a_window() {
    separate_scenario("multi-rename", "tool_windows.multi_rename");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn separate_sync_opens_a_window() {
    separate_scenario("sync", "tool_windows.sync");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn viewer_over_the_search_names_the_search_on_the_back_button() {
    let h = Harness::new("inlineviewerback", &[]);
    crate::search::search_window::open(&h.window);
    Harness::pump(Duration::from_millis(500));
    assert_eq!(
        h.back(),
        Some(("Panels".to_owned(), "Back to panels (Esc)".to_owned()))
    );
    crate::viewer::viewer_integration::open_location(
        &h.window,
        &Location::local(h.dir.join("left").join("a.txt")),
    );
    h.wait("viewer over the search", &|| {
        inline_host::top_id(&h.window) == Some("viewer")
    });
    assert_eq!(
        h.back(),
        Some(("Search".to_owned(), "Back to search (Esc)".to_owned()))
    );
    h.press(&["Escape"]);
    h.wait("back in the search", &|| {
        inline_host::top_id(&h.window) == Some("search")
    });
    assert_eq!(
        h.back(),
        Some(("Panels".to_owned(), "Back to panels (Esc)".to_owned()))
    );
    h.press(&["Escape"]);
    h.wait("back in the panels", &|| h.closed());
    h.wait("focus in a panel", &|| h.focus_in_panel());
}

/// Every descendant of `root` of type `T`, in tree order.
fn descendants<T: IsA<gtk::Widget>>(root: &gtk::Widget) -> Vec<T> {
    let mut found = Vec::new();
    let mut child = root.first_child();
    while let Some(current) = child {
        if let Some(typed) = current.downcast_ref::<T>() {
            found.push(typed.clone());
        }
        found.extend(descendants::<T>(&current));
        child = current.next_sibling();
    }
    found
}

#[test]
#[ignore = "GUI: run in its own process on an isolated display"]
fn inline_sync_enter_in_a_path_field_compares_again() {
    let harness = Harness::new("sync-enter-again", &[]);
    harness.open("sync");
    let root: gtk::Widget = harness.window.clone().upcast();
    let button = |label: &str| {
        descendants::<gtk::Button>(&root)
            .into_iter()
            .find(|b| b.label().is_some_and(|l| l == label))
            .expect("button")
    };
    let synchronize = button("S_ynchronize");
    let left = descendants::<gtk::Entry>(&root)
        .into_iter()
        .find(|e| {
            e.placeholder_text()
                .is_some_and(|text| text == "Left folder")
        })
        .expect("left field");
    std::fs::create_dir_all(harness.dir.join("left/sub")).unwrap();
    std::fs::write(harness.dir.join("left/sub/c.txt"), "z").unwrap();
    left.grab_focus();
    harness.press(&["Return"]);
    harness.wait("first comparison", &|| synchronize.is_sensitive());
    left.grab_focus();
    left.set_text(&harness.dir.join("left/sub").to_string_lossy());
    assert!(!synchronize.is_sensitive(), "the results are out of date");
    harness.press(&["Return"]);
    harness.wait("second comparison", &|| synchronize.is_sensitive());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn inline_preferences_closes_with_esc_from_any_focus() {
    let h = Harness::new("inlineprefsesc", &[]);
    for place in ["initial", "sidebar", "switch", "dropdown-closed"] {
        h.open("preferences");
        let root = inline_host::content(&h.window, "preferences").unwrap();
        match place {
            "sidebar" => {
                let rows = descendants::<gtk::ListBoxRow>(&root);
                assert!(rows.first().unwrap().grab_focus(), "sidebar focus");
            }
            "switch" => {
                let switches = descendants::<adw::SwitchRow>(&root);
                assert!(
                    switches
                        .iter()
                        .find(|s| s.is_mapped()
                            && s.is_focusable()
                            && s.is_sensitive()
                            && s.is_child_visible())
                        .unwrap()
                        .grab_focus(),
                    "switch focus"
                );
            }
            "dropdown-closed" => {
                let drops = descendants::<adw::ComboRow>(&root);
                assert!(
                    drops
                        .iter()
                        .find(|s| s.is_mapped()
                            && s.is_focusable()
                            && s.is_sensitive()
                            && s.is_child_visible())
                        .unwrap()
                        .grab_focus(),
                    "dropdown focus"
                );
            }
            _ => {}
        }
        Harness::pump(Duration::from_millis(200));
        h.press(&["Escape"]);
        h.wait(&format!("closed by Esc from {place}"), &|| h.closed());
        h.wait("focus back in a panel", &|| h.focus_in_panel());
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn inline_preferences_search_text_is_cleared_before_leaving() {
    let h = Harness::new("inlineprefssearch", &[]);
    h.open("preferences");
    let root = inline_host::content(&h.window, "preferences").unwrap();
    let entries = descendants::<gtk::SearchEntry>(&root);
    let search = entries
        .iter()
        .find(|entry| entry.placeholder_text().as_deref() == Some("Search settings"))
        .unwrap_or_else(|| panic!("search entry among {}", entries.len()))
        .clone();
    let grabbed = search.grab_focus();
    search.set_text("x");
    Harness::pump(Duration::from_millis(300));
    assert_eq!(
        search.text(),
        "x",
        "grabbed {grabbed}, focus {:?}",
        gtk::prelude::GtkWindowExt::focus(&h.window)
    );
    h.press(&["Escape"]);
    assert_eq!(
        search.text(),
        "",
        "first Esc clears the search (closed {}, focus {:?})",
        h.closed(),
        gtk::prelude::GtkWindowExt::focus(&h.window)
    );
    assert!(!h.closed(), "first Esc keeps Preferences open");
    h.press(&["Escape"]);
    h.wait("closed by the second Esc", &|| h.closed());
    h.wait("focus back in a panel", &|| h.focus_in_panel());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn separate_preferences_closes_with_esc_from_any_focus() {
    let h = Harness::new(
        "separateprefsesc",
        &[("tool_windows.preferences", "separate_window")],
    );
    for place in ["initial", "sidebar", "switch"] {
        h.open("preferences");
        let dialog = adw::prelude::AdwApplicationWindowExt::visible_dialog(&h.window)
            .unwrap_or_else(|| panic!("dialog for {place}"));
        let root: gtk::Widget = dialog.clone().upcast();
        match place {
            "sidebar" => {
                assert!(descendants::<gtk::ListBoxRow>(&root)[0].grab_focus());
            }
            "switch" => {
                assert!(
                    descendants::<adw::SwitchRow>(&root)
                        .iter()
                        .find(|s| s.is_mapped()
                            && s.is_focusable()
                            && s.is_sensitive()
                            && s.is_child_visible())
                        .unwrap()
                        .grab_focus()
                );
            }
            _ => {}
        }
        Harness::pump(Duration::from_millis(200));
        h.press(&["Escape"]);
        h.wait(&format!("dialog closed by Esc from {place}"), &|| {
            adw::prelude::AdwApplicationWindowExt::visible_dialog(&h.window).is_none()
        });
    }
}

/// Esc leaves a tool that opens in its own window, from the initial focus.
fn separate_escape_scenario(tool: &str, key: &str) {
    let h = Harness::new(
        &format!("separateesc{}", tool.replace('-', "")),
        &[(key, "separate_window")],
    );
    let toplevels = Harness::toplevels();
    h.open(tool);
    assert_eq!(Harness::toplevels(), toplevels + 1, "{tool} window");
    h.press_to_tool_window(&["Escape"]);
    h.wait(&format!("{tool} window closed by Esc"), &|| {
        Harness::toplevels() == toplevels
    });
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn separate_multi_rename_closes_with_esc() {
    separate_escape_scenario("multi-rename", "tool_windows.multi_rename");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn separate_sync_closes_with_esc() {
    separate_escape_scenario("sync", "tool_windows.sync");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn inline_search_closes_with_esc() {
    let h = Harness::new("searchesc", &[]);
    crate::search::search_window::open(&h.window);
    Harness::pump(Duration::from_millis(500));
    assert!(inline_host::is_active(&h.window, "search"));
    h.press(&["Escape"]);
    h.wait("inline search closed by Esc", &|| h.closed());
    h.wait("focus back in a panel", &|| h.focus_in_panel());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn separate_search_closes_with_esc() {
    let h = Harness::new("searchescwindow", &[("search.open_in", "separate_window")]);
    let toplevels = Harness::toplevels();
    crate::search::search_window::open(&h.window);
    Harness::pump(Duration::from_millis(500));
    assert_eq!(Harness::toplevels(), toplevels + 1, "search window");
    h.press_to_tool_window(&["Escape"]);
    h.wait("search window closed by Esc", &|| {
        Harness::toplevels() == toplevels
    });
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn control_comma_opens_preferences() {
    let h = Harness::new("prefskey", &[]);
    h.wait("the panel focused", &|| h.focus_in_panel());
    h.press(&["Control_L+comma"]);
    h.wait("Preferences", &|| {
        inline_host::is_active(&h.window, "preferences")
    });
}

/// The buttons under each tool's content, and in them what they do.
fn bottom_buttons(tool: &str) -> &'static [&'static str] {
    match tool {
        "multi-rename" => &["Undo last", "Rename"],
        "sync" => &["S_ynchronize"],
        _ => &["Show in _panel", "_Go to file"],
    }
}

/// In a very low window what is above the bottom row of a tool scrolls and the
/// buttons stay in sight.
fn low_window_scenario(tool: &str) {
    let shots = std::env::var_os("LCMD_SHOT_DIR").map(PathBuf::from);
    for (width, height) in [(360, 294), (700, 294)] {
        let id = format!("lowtool{}{width}", tool.replace('-', ""));
        // On X11 without a compositor GTK draws a frame of 5 px into the size;
        // on Windows there is none.
        let frame = if cfg!(windows) { 0 } else { 10 };
        let h = Harness::sized(&id, &[], (width + frame, height + frame));
        // Shown for good when the tests run as administrator, and it takes a row.
        h.window.elevation_banner().set_revealed(false);
        let provider = gtk::CssProvider::new();
        provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
        gtk::style_context_add_provider_for_display(
            &gtk::prelude::WidgetExt::display(&h.window),
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        Harness::pump(Duration::from_millis(900));
        assert_eq!((h.window.width(), h.window.height()), (width, height));
        if tool == "search" {
            crate::search::search_window::create(&h.window, None);
        } else {
            h.open(tool);
        }
        Harness::pump(Duration::from_millis(800));
        assert_eq!(h.window.height(), height, "{tool}: the window grew");
        if let Some(shots) = &shots {
            crate::devtools::window_texture(&h.window)
                .expect("window texture")
                .save_to_png(shots.join(format!("{tool}-{width}x{height}.png")))
                .expect("PNG");
        }
        let page = inline_host::content(&h.window, page_id(tool)).expect("the page");
        let buttons = descendants::<gtk::Button>(&page);
        for label in bottom_buttons(tool) {
            let button = buttons
                .iter()
                .find(|button| button.label().as_deref() == Some(label))
                .unwrap_or_else(|| panic!("no button {label}"));
            assert!(button.is_mapped(), "{tool} {width}x{height}: {label}");
            let bounds = button.compute_bounds(&h.window).expect("bounds");
            assert!(
                bounds.y() >= 0.0
                    && bounds.x() >= 0.0
                    && f64::from(bounds.y() + bounds.height()) <= f64::from(height)
                    && f64::from(bounds.x() + bounds.width()) <= f64::from(width),
                "{tool} {width}x{height}: {label} is at {bounds:?}"
            );
        }
    }
}

#[test]
#[ignore = "GUI: run in its own process on an isolated display"]
fn inline_multi_rename_keeps_its_buttons_in_a_low_window() {
    low_window_scenario("multi-rename");
}

#[test]
#[ignore = "GUI: run in its own process on an isolated display"]
fn inline_sync_keeps_its_button_in_a_low_window() {
    low_window_scenario("sync");
}

#[test]
#[ignore = "GUI: run in its own process on an isolated display"]
fn inline_search_keeps_its_buttons_in_a_low_window() {
    low_window_scenario("search");
}

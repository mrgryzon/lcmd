//! GUI tests of "Compare by content" and "Compare folders". Ignored: each
//! must run in its own process on an isolated X11 display (see `places_tests`).
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant, SystemTime},
};

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Entry, Location, Msg, Side};
use libadwaita as adw;

use crate::places::gui_tests::places_tests::screenshot;
use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    _app: adw::Application,
    root: PathBuf,
}

/// A file with the given content and modification time (seconds after 2020).
fn write(dir: &Path, name: &str, content: &[u8], age: u64) {
    let path = dir.join(name);
    std::fs::write(&path, content).unwrap();
    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000 + age);
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(time)
        .unwrap();
}

impl Harness {
    /// `fill` creates the files of the left and right folders; `separate`
    /// opens the compare view in its own window instead of inside the main one.
    fn new(id: &str, separate: bool, fill: &dyn Fn(&Path, &Path)) -> Self {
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
        let root = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let left = root.join("left");
        let right = root.join("right");
        for dir in [&left, &right, &root.join("config")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        fill(&left, &right);
        let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&left), Location::local(&right)),
            WindowOptions {
                show_parent: false,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        // The window reads its settings from the store, not from the copy it
        // was given.
        if separate {
            window
                .save_config_setting("tool_windows.sync", &"separate_window")
                .unwrap();
        }
        window.set_default_size(1000, 700);
        window.present();
        let harness = Self {
            window,
            _app: app,
            root,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        let wanted = |side: Side| {
            std::fs::read_dir(harness.root.join(dir_name(side)))
                .unwrap()
                .count()
        };
        harness.wait("listings", &|| {
            [Side::Left, Side::Right].into_iter().all(|side| {
                harness.window.panel(side).entries().len() >= wanted(side) && wanted(side) > 0
            })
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

    /// The widget named `name` in the main window or any other window.
    fn find(&self, name: &str) -> Option<gtk::Widget> {
        fn walk(widget: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
            if widget.widget_name() == name {
                return Some(widget.clone());
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                if let Some(found) = walk(&current, name) {
                    return Some(found);
                }
                child = current.next_sibling();
            }
            None
        }
        gtk::Window::list_toplevels()
            .iter()
            .find_map(|window| walk(window, name))
    }

    /// Whether the compare view is on screen.
    fn compare_shown(&self) -> bool {
        self.find("compare-page")
            .is_some_and(|page| page.is_mapped())
    }

    fn pane(&self, name: &str) -> Vec<String> {
        let view = self
            .find(name)
            .and_downcast::<gtk::TextView>()
            .unwrap_or_else(|| panic!("no pane {name}"));
        let buffer = view.buffer();
        let (start, end) = buffer.bounds();
        let mut lines: Vec<String> = buffer
            .text(&start, &end, false)
            .split('\n')
            .map(str::to_owned)
            .collect();
        lines.pop();
        lines
    }

    fn status(&self) -> String {
        self.find("compare-status")
            .and_downcast::<gtk::Label>()
            .map(|label| label.label().to_string())
            .unwrap_or_default()
    }

    fn act(&self, action: &str) {
        gio::prelude::ActionGroupExt::activate_action(&self.window, action, None);
    }

    fn entry(&self, side: Side, name: &str) -> Entry {
        self.wait(&format!("{name} listed"), &|| {
            self.window
                .panel(side)
                .entries()
                .iter()
                .any(|entry| entry.name == name)
        });
        self.window
            .panel(side)
            .entries()
            .iter()
            .find(|entry| entry.name == name)
            .map(|entry| (**entry).clone())
            .unwrap()
    }

    /// Puts the cursor on `name` of `side` and makes that panel active.
    fn cursor_on(&self, side: Side, name: &str) {
        let entry = self.entry(side, name);
        self.window.dispatch(Msg::SwitchActiveTo(side));
        self.window.panel(side).select_location(&entry.location);
        Self::pump(Duration::from_millis(100));
    }

    fn mark(&self, side: Side, name: &str) {
        let entry = self.entry(side, name);
        self.window.dispatch(Msg::SwitchActiveTo(side));
        self.window.dispatch(Msg::ToggleMarkEntry(entry.key()));
    }

    fn marked(&self, side: Side) -> Vec<String> {
        let state = self.window.state_snapshot();
        let tab = state.panel(side).active_tab();
        let mut names: Vec<String> = tab
            .listing
            .entries
            .iter()
            .filter(|entry| tab.marks.contains(&entry.key()))
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn toasts(&self) -> Vec<String> {
        fn collect(widget: &gtk::Widget, inside: bool, found: &mut Vec<String>) {
            let inside = inside || widget.css_name() == "toast";
            if inside && let Some(label) = widget.downcast_ref::<gtk::Label>() {
                found.push(label.text().to_string());
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                collect(&current, inside, found);
                child = current.next_sibling();
            }
        }
        let mut found = Vec::new();
        collect(self.window.upcast_ref(), false, &mut found);
        found
    }

    /// The button labelled `label` of the toast.
    fn toast_button(&self, label: &str) -> gtk::Button {
        fn walk(widget: &gtk::Widget, label: &str) -> Option<gtk::Button> {
            if let Some(button) = widget.downcast_ref::<gtk::Button>()
                && button.label().as_deref() == Some(label)
            {
                return Some(button.clone());
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                if let Some(found) = walk(&current, label) {
                    return Some(found);
                }
                child = current.next_sibling();
            }
            None
        }
        walk(self.window.upcast_ref(), label).unwrap_or_else(|| panic!("no button {label}"))
    }

    fn wait_toast(&self, text: &str) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + PATIENCE;
        while !self.toasts().iter().any(|toast| toast == text) {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for toast {text:?}; shown: {:?}",
                self.toasts()
            );
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Real key events through XTEST, so GTK routes them like a keyboard.
    fn press(&self, title_prefix: Option<&str>, keys: &[&str]) {
        let mut command = crate::tests::test_input::command("send_keys");
        command.args(keys);
        if let Some(prefix) = title_prefix {
            command.env("LCMD_KEYS_TITLE_PREFIX", prefix);
        }
        assert!(command.status().expect("python3").success(), "keys failed");
        Self::pump(Duration::from_millis(300));
    }
}

fn dir_name(side: Side) -> &'static str {
    match side {
        Side::Left => "left",
        Side::Right => "right",
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn labels(menu: &gio::MenuModel) -> Vec<String> {
    let mut found = Vec::new();
    for index in 0..menu.n_items() {
        if let Some(label) = menu
            .item_attribute_value(index, "label", None)
            .and_then(|value| value.str().map(str::to_owned))
        {
            found.push(label);
        }
        for link in ["section", "submenu"] {
            if let Some(inner) = menu.item_link(index, link) {
                found.extend(labels(&inner));
            }
        }
    }
    found
}

fn text_files(left: &Path, right: &Path) {
    write(left, "a.txt", b"one\ntwo\nthree\nfour\nfive\n", 10);
    write(right, "a.txt", b"one\n2\nthree\nfour\nfive\nsix\n", 20);
    write(left, "b.txt", b"bee\n", 10);
    write(right, "c.txt", b"sea\n", 10);
    write(left, "data.bin", &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9], 10);
    write(right, "data.bin", &[0, 1, 2, 9, 4, 5, 6, 7, 8, 9], 10);
    std::fs::create_dir(left.join("folder")).unwrap();
    std::fs::create_dir(right.join("folder")).unwrap();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn compare_by_content_shows_the_text_diff_and_esc_goes_back() {
    let h = Harness::new("cmpfiles", false, &text_files);
    assert!(h.window.has_action("compare"));
    // The cursor file of each panel.
    h.cursor_on(Side::Right, "a.txt");
    h.cursor_on(Side::Left, "a.txt");
    h.act("compare");
    h.wait("compare view", &|| h.compare_shown());
    h.wait("text loaded", &|| !h.pane("compare-left").is_empty());
    let joined_left = h.pane("compare-left").join("\n");
    let joined_right = h.pane("compare-right").join("\n");
    assert!(joined_left.contains("two"), "{joined_left}");
    assert!(
        joined_right.contains('2') && joined_right.contains("six"),
        "{joined_right}"
    );
    assert!(h.status().contains("Change 1 of"), "{}", h.status());
    // There is no list to go back to, and no next file.
    for hidden in ["compare-back", "compare-prev-file", "compare-next-file"] {
        assert!(!h.find(hidden).unwrap().is_visible(), "{hidden}");
    }
    screenshot("compare-files-text");
    h.press(None, &["Escape"]);
    h.wait("view closed", &|| !h.compare_shown());
    assert!(h.window.panel(Side::Left).entries().len() >= 3);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn compare_by_content_picks_two_marked_files_and_shows_binary_rows() {
    let h = Harness::new("cmptwo", false, &text_files);
    h.mark(Side::Left, "a.txt");
    h.mark(Side::Left, "b.txt");
    h.act("compare");
    h.wait("compare view", &|| h.compare_shown());
    h.wait("title", &|| {
        h.find("compare-title")
            .and_downcast::<gtk::Label>()
            .is_some_and(|label| label.label().contains("a.txt"))
    });
    let title = h
        .find("compare-title")
        .and_downcast::<gtk::Label>()
        .unwrap()
        .label()
        .to_string();
    assert_eq!(title, "a.txt \u{2194} b.txt");
    h.wait("text loaded", &|| !h.pane("compare-left").is_empty());
    h.press(None, &["Escape"]);
    h.wait("first view closed", &|| !h.compare_shown());

    // The same-named file of the other folder when the other panel has no file
    // under its cursor.
    h.window.dispatch(Msg::ClearMarks);
    h.cursor_on(Side::Right, "folder");
    h.cursor_on(Side::Left, "data.bin");
    h.act("compare");
    h.wait("compare view", &|| h.compare_shown());
    h.wait("binary rows", &|| h.status().contains("Binary files"));
    assert!(h.status().contains("difference 1 of 1"), "{}", h.status());
    screenshot("compare-files-binary");
    h.press(None, &["Escape"]);
    h.wait("second view closed", &|| !h.compare_shown());
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn compare_by_content_says_what_to_select() {
    let h = Harness::new("cmperrors", false, &text_files);
    // A folder is refused and points to Synchronize folders.
    h.cursor_on(Side::Left, "folder");
    h.act("compare");
    h.wait_toast("Folders cannot be compared by content. Use Synchronize folders.");
    assert!(!h.compare_shown());
    // Three marked files.
    for name in ["a.txt", "b.txt", "data.bin"] {
        h.mark(Side::Left, name);
    }
    h.act("compare");
    h.wait_toast("Select exactly two files to compare");
    assert!(!h.compare_shown());
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn compare_by_content_is_in_the_context_menu_when_the_selection_fits() {
    let h = Harness::new("cmpmenu", false, &text_files);
    h.cursor_on(Side::Right, "a.txt");
    h.cursor_on(Side::Left, "a.txt");
    let entry = h.entry(Side::Left, "a.txt");
    let menu = h.window.interactions().test_item_menu(&entry);
    assert!(
        labels(menu.upcast_ref())
            .iter()
            .any(|l| l == "Compare by content"),
        "{:?}",
        labels(menu.upcast_ref())
    );
    // Three marked files: no pair to offer.
    for name in ["a.txt", "b.txt", "data.bin"] {
        h.mark(Side::Left, name);
    }
    let menu = h.window.interactions().test_item_menu(&entry);
    assert!(
        !labels(menu.upcast_ref())
            .iter()
            .any(|l| l == "Compare by content")
    );
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn compare_by_content_in_its_own_window_closes_with_esc() {
    let h = Harness::new("cmpwindow", true, &text_files);
    h.cursor_on(Side::Right, "a.txt");
    h.cursor_on(Side::Left, "a.txt");
    h.act("compare");
    h.wait("compare view", &|| h.compare_shown());
    h.wait("text loaded", &|| !h.pane("compare-left").is_empty());
    let compare_windows = || {
        gtk::Window::list_toplevels()
            .iter()
            .filter_map(|window| window.downcast_ref::<gtk::Window>())
            .filter(|window| {
                // The main window's title can be the same while a page shows.
                window.is_visible()
                    && !window.is::<LcmdWindow>()
                    && window.title().as_deref() == Some("Compare by content")
            })
            .count()
    };
    assert_eq!(compare_windows(), 1, "the compare window is separate");
    screenshot("compare-files-window");
    h.press(Some("Compare by content"), &["Escape"]);
    h.wait("window closed", &|| !h.compare_shown());
    assert_eq!(compare_windows(), 0);
}

fn directory_files(left: &Path, right: &Path) {
    // Identical in both folders.
    write(left, "same.txt", b"same", 10);
    write(right, "same.txt", b"same", 10);
    // Only on one side.
    write(left, "only-left.txt", b"l", 10);
    write(right, "only-right.txt", b"r", 10);
    // Newer on the left, newer on the right.
    write(left, "newer-left.txt", b"new", 30);
    write(right, "newer-left.txt", b"old", 10);
    write(left, "newer-right.txt", b"old", 10);
    write(right, "newer-right.txt", b"new", 30);
    // Same time, different size.
    write(left, "size.txt", b"short", 10);
    write(right, "size.txt", b"much longer", 10);
    // Folders: on both sides (not compared) and on one side.
    std::fs::create_dir(left.join("both")).unwrap();
    std::fs::create_dir(right.join("both")).unwrap();
    std::fs::create_dir(left.join("dir-left")).unwrap();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn shift_f2_marks_the_differing_entries_in_both_panels() {
    let h = Harness::new("cmpdirs", false, &directory_files);
    assert!(h.window.has_action("compare-dirs"));
    // Marks that were there are replaced.
    h.mark(Side::Left, "same.txt");
    h.window.panel(Side::Left).view().grab_focus();
    h.press(None, &["Shift_L+F2"]);
    h.wait_toast("7 differences");
    assert_eq!(
        h.marked(Side::Left),
        ["dir-left", "newer-left.txt", "only-left.txt", "size.txt"]
    );
    assert_eq!(
        h.marked(Side::Right),
        ["newer-right.txt", "only-right.txt", "size.txt"]
    );
    screenshot("compare-dirs");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn compare_directories_without_differences_clears_the_marks() {
    let h = Harness::new("cmpsame", false, &|left, right| {
        for dir in [left, right] {
            write(dir, "a.txt", b"a", 10);
            write(dir, "b.txt", b"b", 10);
            std::fs::create_dir(dir.join("d")).unwrap();
        }
    });
    h.mark(Side::Left, "a.txt");
    h.mark(Side::Right, "b.txt");
    h.act("compare-dirs");
    // It says that the subfolders were not looked into.
    h.wait_toast("No differences in this folder (subfolders not compared)");
    assert_eq!(h.marked(Side::Left).len(), 0);
    assert_eq!(h.marked(Side::Right).len(), 0);
    screenshot("compare-dirs-same");
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    screenshot("compare-dirs-same-dark");
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::Default);
    // And offers to compare everything below.
    h.toast_button("Synchronize…").emit_clicked();
    h.wait("synchronize", &|| {
        crate::window::inline_host::is_active(&h.window, "sync")
    });
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn compare_directories_without_subfolders_says_no_differences_in_the_folder() {
    let h = Harness::new("cmpflat", false, &|left, right| {
        for dir in [left, right] {
            write(dir, "a.txt", b"a", 10);
        }
    });
    h.act("compare-dirs");
    h.wait_toast("No differences in this folder");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn compare_directories_marks_nothing_when_a_folder_cannot_be_opened() {
    let h = Harness::new("cmpfailed", false, &directory_files);
    h.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    h.window
        .dispatch(Msg::Navigate(Location::local(h.root.join("missing"))));
    h.wait("the failed listing", &|| {
        matches!(
            h.window
                .state_snapshot()
                .panel(Side::Right)
                .active_tab()
                .load,
            lcmd_core::LoadState::Failed { .. }
        )
    });
    gio::prelude::ActionGroupExt::activate_action(&h.window, "compare-dirs", None);
    Harness::pump(Duration::from_millis(300));
    let state = h.window.state_snapshot();
    for side in [Side::Left, Side::Right] {
        assert!(state.panel(side).active_tab().marks.is_empty(), "{side:?}");
    }
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn compare_directories_is_refused_in_a_results_view() {
    let h = Harness::new("cmpvirtual", false, &directory_files);
    // Branch view of the left panel: a virtual listing.
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    crate::tools::branch_view::open(&h.window);
    h.wait("results view", &|| {
        crate::panel::results_view::active_is_results(&h.window)
    });
    // The command is greyed out; its key says why.
    h.wait("the command is greyed out", &|| {
        !h.window.is_action_enabled("compare-dirs")
    });
    h.window.panel(Side::Left).view().grab_focus();
    h.press(None, &["Shift_L+F2"]);
    h.wait_toast("Search results and disk usage views cannot be compared as folders");
    assert_eq!(h.marked(Side::Left).len(), 0);
    assert_eq!(h.marked(Side::Right).len(), 0);
}

/// Quit asks about unsaved edits of a compare view; agreeing closes the
/// viewer's window without a second question.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn quit_asks_about_unsaved_edits_of_the_compare_view() {
    let h = Harness::new("compare-quit", true, &|left, right| {
        write(left, "notes.txt", b"one\n", 0);
        write(right, "notes.txt", b"two\n", 0);
    });
    let tool_windows = || {
        gtk::Window::list_toplevels()
            .iter()
            .filter_map(|window| window.downcast_ref::<gtk::Window>())
            .filter(|window| window.is_visible() && !window.is::<LcmdWindow>())
            .count()
    };
    h.cursor_on(Side::Right, "notes.txt");
    h.cursor_on(Side::Left, "notes.txt");
    h.act("compare");
    h.wait("text loaded", &|| !h.pane("compare-left").is_empty());
    assert_eq!(tool_windows(), 1, "the compare window is separate");
    h.find("compare-copy-right")
        .and_downcast::<gtk::Button>()
        .expect("copy button")
        .emit_clicked();
    h.wait("edited", &|| h.pane("compare-right") == ["one"]);
    // A logout is told.
    #[cfg(not(windows))]
    h.wait("the logout inhibitor", &|| {
        crate::window::logout::held_reason().as_deref() == Some("Unsaved edits")
    });
    let question = || {
        h.window
            .visible_dialog()
            .filter(|dialog| dialog.widget_name() == "quit-question")
            .and_downcast::<crate::dialogs::question_dialog::QuestionDialog>()
    };
    h.act("quit");
    h.wait("the question", &|| question().is_some());
    question().unwrap().respond("cancel");
    h.wait("closed", &|| question().is_none());
    assert!(h.compare_shown());
    h.act("quit");
    h.wait("the question", &|| question().is_some());
    question().unwrap().respond("quit");
    h.wait("the compare window closed", &|| tool_windows() == 0);
    assert_eq!(
        std::fs::read(h.root.join("right/notes.txt")).unwrap(),
        b"two\n"
    );
    h.window.close();
}

/// Closing the page while its files still load, with a dialog closed just
/// before, must not end in a crash in the text views.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn compare_by_content_closed_while_loading_is_dropped() {
    let h = Harness::new("cmpearly", false, &text_files);
    let (left, right) = (h.entry(Side::Left, "a.txt"), h.entry(Side::Right, "a.txt"));
    for _ in 0..3 {
        let dialog = adw::Dialog::builder()
            .title("Before")
            .child(&gtk::Button::with_label("Close"))
            .build();
        dialog.present(Some(&h.window));
        h.wait("dialog", &|| h.window.visible_dialog().is_some());
        dialog.close();
        let weak = h.window.downgrade();
        let (left, right) = (left.clone(), right.clone());
        glib::idle_add_local_once(move || {
            crate::sync_window::open_pair(&weak.upgrade().unwrap(), &left, &right);
        });
        h.wait("page", &|| h.find("compare-page").is_some());
        crate::window::inline_host::close(&h.window, "compare-files");
        Harness::pump(Duration::from_millis(800));
        assert!(!h.compare_shown());
    }
}

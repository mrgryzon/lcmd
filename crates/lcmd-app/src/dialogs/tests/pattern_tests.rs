//! GUI test of the select / filter pattern dialog. Ignored: it must run in its
//! own process on an isolated X11 display (see `places_tests`).
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, PatternKind, Side};

use crate::{
    dialogs::pattern_dialog::find_pattern_entry,
    places::gui_tests::places_tests::screenshot,
    window::{LcmdWindow, WindowOptions},
};

pub(crate) struct Harness {
    pub(crate) window: LcmdWindow,
    _app: libadwaita::Application,
    pub(crate) directory: std::path::PathBuf,
}

impl Harness {
    fn new(id: &str) -> Self {
        Self::with_setup(id, |_| {})
    }

    /// `setup` changes the files of the working folder before the window lists it.
    pub(crate) fn with_setup(id: &str, setup: impl FnOnce(&std::path::Path)) -> Self {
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
        setup(&work);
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
        let harness = Self {
            window,
            _app: app,
            directory,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.press(&[]);
        harness
    }

    pub(crate) fn pump(duration: Duration) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + duration;
        while Instant::now() < deadline {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[track_caller]
    pub(crate) fn wait(&self, what: &str, condition: &dyn Fn() -> bool) {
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

    pub(crate) fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(250));
    }

    /// A widget of the open dialog (or its popovers) by widget name.
    pub(crate) fn find(&self, name: &str) -> Option<gtk::Widget> {
        fn walk(widget: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
            if widget.widget_name() == name {
                return Some(widget.clone());
            }
            if let Some(popover) = widget
                .downcast_ref::<gtk::MenuButton>()
                .and_then(gtk::MenuButton::popover)
                && let Some(found) = walk(popover.upcast_ref(), name)
            {
                return Some(found);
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
        walk(self.window.upcast_ref(), name)
    }

    pub(crate) fn get<T: IsA<gtk::Widget>>(&self, name: &str) -> T {
        self.find(name)
            .unwrap_or_else(|| panic!("missing widget {name}"))
            .downcast::<T>()
            .unwrap_or_else(|_| panic!("widget {name} has another type"))
    }

    pub(crate) fn open(&self, key: &str) -> gtk::Entry {
        self.window
            .dispatch(lcmd_core::Msg::SwitchActiveTo(Side::Left));
        self.window.panel(Side::Left).view().grab_focus();
        self.press(&[key]);
        self.wait("dialog open", &|| {
            find_pattern_entry(&self.window).is_some()
        });
        Self::pump(Duration::from_millis(300));
        find_pattern_entry(&self.window).unwrap()
    }

    pub(crate) fn closed(&self) -> bool {
        find_pattern_entry(&self.window).is_none()
    }

    pub(crate) fn marked(&self) -> Vec<String> {
        let state = self.window.state_snapshot();
        let tab = state.panel(Side::Left).active_tab();
        let mut names: Vec<_> = tab
            .visible_entries()
            .filter(|entry| tab.marks.contains(&entry.key()))
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn visible(&self) -> Vec<String> {
        let state = self.window.state_snapshot();
        let mut names: Vec<_> = state
            .panel(Side::Left)
            .active_tab()
            .visible_entries()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn saved_names(&self) -> Vec<String> {
        self.window
            .config_snapshot()
            .patterns
            .saved
            .into_iter()
            .map(|item| item.name)
            .collect()
    }

    fn label(&self, name: &str) -> gtk::Label {
        self.get(name)
    }

    /// Opens a recents/saved popover and waits until a row has keyboard focus.
    fn open_popover(&self, button: &str, list: &str) {
        let menu: gtk::MenuButton = self.get(button);
        menu.popup();
        self.wait("popover mapped", &|| {
            menu.popover().is_some_and(|popover| popover.is_mapped())
        });
        Self::pump(Duration::from_millis(300));
        let list: gtk::ListBox = self.get(list);
        self.wait("row focused", &|| {
            gtk::prelude::GtkWindowExt::focus(&self.window).is_some_and(|focus| {
                focus.ancestor(gtk::ListBox::static_type()).as_ref() == Some(list.upcast_ref())
            })
        });
    }

    fn select_row(list: &str, harness: &Harness, index: i32) {
        let list: gtk::ListBox = harness.get(list);
        let row = list.row_at_index(index).expect("row");
        list.select_row(Some(&row));
        row.grab_focus();
        Self::pump(Duration::from_millis(150));
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn pattern_dialog_regex_recents_saved_patterns_and_filter() {
    let h = Harness::new("patterndialog");
    let regex = r"^file[0-9]+\.txt$";

    screenshot("pattern-panel-initial");
    // Num+ with a regular expression selects exactly the numbered files.
    let entry = h.open("KP_Add");
    assert_eq!(entry.text(), "*", "first open defaults to *");
    h.get::<gtk::ToggleButton>("pattern-regex").set_active(true);
    entry.set_text(regex);
    assert!(h.label("pattern-preview").label().contains("Matches 2 of"));
    screenshot("pattern-regex-preview");
    h.press(&["Return"]);
    h.wait("dialog closed", &|| h.closed());
    assert_eq!(h.marked(), ["file1.txt", "file22.txt"]);

    // The next open offers the pattern as the most recent one, regex mode kept.
    let history = h.window.pattern_history();
    assert_eq!(history[0].text, regex);
    assert_eq!(history[0].kind, PatternKind::Regex);
    let entry = h.open("KP_Add");
    assert_eq!(entry.text(), regex);
    assert!(h.get::<gtk::ToggleButton>("pattern-regex").is_active());

    // An invalid regex shows an inline error and blocks Enter.
    entry.set_text("a(");
    assert!(h.label("pattern-error").is_visible());
    assert!(!h.get::<gtk::Button>("pattern-apply").is_sensitive());
    screenshot("pattern-invalid-regex");
    h.press(&["Return"]);
    assert!(!h.closed(), "Enter does not apply an invalid pattern");
    entry.set_text("^other");
    assert!(!h.label("pattern-error").is_visible());
    h.press(&["Return"]);
    h.wait("closed", &|| h.closed());
    assert_eq!(h.window.pattern_history().len(), 2);

    // Down opens the recents; Enter picks one; Delete removes one.
    let entry = h.open("KP_Subtract");
    entry.grab_focus();
    h.press(&["Down"]);
    h.wait("recents open", &|| {
        h.get::<gtk::MenuButton>("pattern-recents")
            .popover()
            .is_some_and(|popover| popover.is_mapped())
    });
    h.open_popover("pattern-recents", "pattern-recents-list");
    screenshot("pattern-recents-dropdown");
    h.press(&["Down"]);
    h.press(&["Return"]);
    assert_eq!(entry.text(), regex, "second recent was picked");
    h.open_popover("pattern-recents", "pattern-recents-list");
    h.press(&["Delete"]);
    assert_eq!(h.window.pattern_history().len(), 1);
    h.press(&["Escape"]);
    assert!(!h.closed(), "Escape closed only the popover");
    h.get::<gtk::MenuButton>("pattern-recents").popdown();

    // Save the current pattern, then edit and delete it.
    let defaults = h.saved_names().len();
    entry.set_text("*.md");
    h.get::<gtk::ToggleButton>("pattern-glob").set_active(true);
    h.get::<gtk::Button>("pattern-save").emit_clicked();
    h.wait("name field", &|| {
        gtk::prelude::WidgetExt::is_visible(&h.get::<gtk::Entry>("pattern-save-name"))
    });
    h.get::<gtk::Entry>("pattern-save-name").set_text("Notes");
    h.press(&["Return"]);
    assert_eq!(h.saved_names().len(), defaults + 1);
    assert_eq!(h.saved_names().last().map(String::as_str), Some("Notes"));
    let saved = h
        .window
        .config_snapshot()
        .patterns
        .saved
        .last()
        .cloned()
        .unwrap();
    assert_eq!(
        (saved.kind, saved.text.as_str()),
        (PatternKind::Glob, "*.md")
    );

    h.open_popover("pattern-saved", "pattern-saved-list");
    screenshot("pattern-saved-list");
    Harness::select_row("pattern-saved-list", &h, i32::try_from(defaults).unwrap());
    h.press(&["F2"]);
    let name_entry = h.get::<gtk::Entry>("pattern-save-name");
    assert_eq!(name_entry.text(), "Notes");
    name_entry.set_text("Docs");
    h.get::<gtk::Entry>("pattern-entry").set_text("*.md;*.txt");
    h.press(&["Return"]);
    let saved = h
        .window
        .config_snapshot()
        .patterns
        .saved
        .last()
        .cloned()
        .unwrap();
    assert_eq!(
        (saved.name.as_str(), saved.text.as_str()),
        ("Docs", "*.md;*.txt")
    );
    assert_eq!(h.saved_names().len(), defaults + 1);

    h.open_popover("pattern-saved", "pattern-saved-list");
    Harness::select_row("pattern-saved-list", &h, i32::try_from(defaults).unwrap());
    h.press(&["Delete"]);
    assert_eq!(h.saved_names().len(), defaults);
    assert!(!h.saved_names().contains(&"Docs".to_owned()));
    // Escape closes the message with Undo first, then the popover, then the
    // dialog.
    let popover = h.get::<gtk::MenuButton>("pattern-saved").popover().unwrap();
    h.press(&["Escape"]);
    assert!(popover.is_mapped() && !h.closed());
    h.press(&["Escape"]);
    h.wait("popover closed", &|| !popover.is_mapped());
    assert!(!h.closed());
    h.get::<gtk::Entry>("pattern-entry").grab_focus();
    h.press(&["Escape"]);
    h.wait("closed", &|| h.closed());

    // The filter (Ctrl+F) with the saved "Images" pattern (case-insensitive).
    h.open("Control_L+f");
    h.open_popover("pattern-saved", "pattern-saved-list");
    Harness::select_row("pattern-saved-list", &h, 0);
    h.press(&["Return"]);
    assert!(
        h.get::<gtk::Entry>("pattern-entry")
            .text()
            .contains("*.png"),
        "saved pattern filled the entry"
    );
    assert!(!h.get::<gtk::CheckButton>("pattern-case").is_active());
    h.press(&["Return"]);
    h.wait("closed", &|| h.closed());
    assert_eq!(h.visible(), ["a.PNG", "b.jpg"]);
    screenshot("pattern-panel-filtered");

    // Clearing the filter restores every entry; the parent row keeps its text.
    let entry = h.open("Control_L+f");
    entry.set_text("*");
    h.get::<gtk::ToggleButton>("pattern-glob").set_active(true);
    h.press(&["Return"]);
    h.wait("closed", &|| h.closed());
    assert_eq!(h.visible().len(), 8);
    screenshot("pattern-panel-filter-cleared");
}

fn all_widgets(root: &gtk::Widget, found: &mut Vec<gtk::Widget>) {
    found.push(root.clone());
    let mut child = root.first_child();
    while let Some(current) = child {
        child = current.next_sibling();
        all_widgets(&current, found);
    }
}

/// All widgets of type `T` with the given widget name, in tree order.
fn named<T: IsA<gtk::Widget>>(window: &LcmdWindow, name: &str) -> Vec<T> {
    let mut widgets = Vec::new();
    all_widgets(window.upcast_ref(), &mut widgets);
    widgets
        .into_iter()
        .filter(|widget| widget.widget_name() == name)
        .filter_map(|widget| widget.downcast::<T>().ok())
        .collect()
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn preferences_edit_saved_patterns() {
    let h = Harness::new("patternprefs");
    gio::prelude::ActionGroupExt::activate_action(
        &h.window,
        "preferences-page",
        Some(&"panels".to_variant()),
    );
    h.wait("preferences open", &|| {
        !named::<gtk::Button>(&h.window, "saved-pattern-add").is_empty()
    });
    Harness::pump(Duration::from_millis(500));
    let defaults = h.saved_names().len();
    assert_eq!(
        named::<gtk::Entry>(&h.window, "saved-pattern-name").len(),
        defaults
    );

    // Add, with an invalid regex first (rejected), then a valid one.
    named::<gtk::Button>(&h.window, "saved-pattern-add")[0].emit_clicked();
    h.wait("new row", &|| {
        named::<gtk::Entry>(&h.window, "saved-pattern-name").len() == defaults + 1
    });
    let name = named::<gtk::Entry>(&h.window, "saved-pattern-name")
        .pop()
        .unwrap();
    let text = named::<gtk::Entry>(&h.window, "saved-pattern-text")
        .pop()
        .unwrap();
    name.set_text("Numbered");
    text.set_text(r"^file[0-9]+\.txt$");
    let kinds = named::<gtk::DropDown>(&h.window, "saved-pattern-kind");
    kinds.last().unwrap().set_selected(1);
    let add = named::<gtk::Button>(&h.window, "saved-pattern-add")[0].clone();
    let mut parent = add.parent();
    while let Some(widget) = parent.take() {
        if let Some(window) = widget.downcast_ref::<gtk::ScrolledWindow>() {
            let adjustment = window.vadjustment();
            let y = add
                .compute_bounds(&window.child().and_then(|view| view.first_child()).unwrap())
                .map_or(0.0, |bounds| f64::from(bounds.y()));
            adjustment.set_value((y - 450.0).max(0.0));
            break;
        }
        parent = widget.parent();
    }
    Harness::pump(Duration::from_millis(500));
    screenshot("pattern-preferences");
    text.set_text("a(");
    named::<gtk::Button>(&h.window, "saved-pattern-save")
        .pop()
        .unwrap()
        .emit_clicked();
    assert_eq!(h.saved_names().len(), defaults, "invalid regex rejected");
    text.set_text(r"^file[0-9]+\.txt$");
    named::<gtk::Button>(&h.window, "saved-pattern-save")
        .pop()
        .unwrap()
        .emit_clicked();
    h.wait("saved", &|| h.saved_names().len() == defaults + 1);
    let saved = h.window.config_snapshot().patterns.saved.pop().unwrap();
    assert_eq!(
        (saved.name.as_str(), saved.kind, saved.text.as_str()),
        ("Numbered", PatternKind::Regex, r"^file[0-9]+\.txt$")
    );

    // Move up, then remove it.
    Harness::pump(Duration::from_millis(300));
    named::<gtk::Button>(&h.window, "saved-pattern-up")
        .pop()
        .unwrap()
        .emit_clicked();
    h.wait("moved", &|| {
        h.saved_names().get(defaults - 1).map(String::as_str) == Some("Numbered")
    });
    named::<gtk::Button>(&h.window, "saved-pattern-remove")[defaults - 1].emit_clicked();
    h.wait("removed", &|| h.saved_names().len() == defaults);
    assert!(!h.saved_names().contains(&"Numbered".to_owned()));
}

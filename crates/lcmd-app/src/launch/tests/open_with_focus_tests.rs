//! GUI tests of the "Open with other application…" chooser that also run on
//! Windows (the other chooser tests need a fake desktop application):
//! closing the dialog leaves no focused text field behind (on Windows a
//! focused entry finalized without its input-method focus-out leaves a
//! dangling message filter and crashes GTK later, see
//! `window/ime_focus.rs`), and the list offers only real applications.
//! Ignored: each must run in its own process (`tools/test-in-container.sh
//! --ignored`, `tools\test-windows.ps1 -Ignored`).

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
use libadwaita::prelude::*;

use crate::window::{LcmdWindow, WindowOptions};

thread_local! {
    /// Warnings and criticals `GLib` logged, for the focus assertions.
    static LOGGED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

struct Harness {
    window: LcmdWindow,
    root: PathBuf,
    _app: adw::Application,
}

impl Harness {
    fn new(id: &str) -> Self {
        glib::log_set_default_handler(|_, level, message| {
            if matches!(level, glib::LogLevel::Critical | glib::LogLevel::Warning) {
                LOGGED.with(|logged| logged.borrow_mut().push(message.to_owned()));
            }
            eprintln!("{message}");
        });
        let root = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let left = root.join("left");
        let right = root.join("right");
        for dir in [&left, &right, &root.join("config")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        for name in ["bbb.txt", "thing.lcmdzzz"] {
            std::fs::write(left.join(name), name).unwrap();
        }
        adw::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = adw::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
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
        window.set_default_size(1100, 800);
        window.present();
        let harness = Self {
            window,
            root,
            _app: app,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.wait("the listing", &|| {
            harness.window.panel(Side::Left).entries().len() >= 2
        });
        harness.window.panel(Side::Left).focus_list();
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

    /// Real keys (XTEST on X11, `SendInput` on Windows).
    fn press(keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("send keys");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(300));
    }

    fn select(&self, name: &str) {
        self.wait(&format!("{name} listed"), &|| {
            self.window
                .panel(Side::Left)
                .entries()
                .iter()
                .any(|entry| entry.name == name)
        });
        let entry = self
            .window
            .panel(Side::Left)
            .entries()
            .iter()
            .find(|entry| entry.name == name)
            .map(|entry| (**entry).clone())
            .unwrap();
        self.window
            .panel(Side::Left)
            .select_location(&entry.location);
        Self::pump(Duration::from_millis(100));
    }

    fn open_chooser(&self) -> adw::Dialog {
        gio::prelude::ActionGroupExt::activate_action(&self.window, "open-with-other", None);
        self.wait("chooser open", &|| {
            Self::dialog().is_some_and(|d| d.is_mapped())
        });
        Self::pump(Duration::from_millis(500));
        Self::dialog().unwrap()
    }

    fn dialog() -> Option<adw::Dialog> {
        crate::launch::open_with::OPEN_CHOOSER.with(|slot| slot.borrow().as_ref()?.upgrade())
    }

    /// The window's focus widget; fails the test when it is a text field
    /// (a focused entry that the closed dialog left behind) or inside one.
    fn assert_no_text_has_focus(&self, what: &str) {
        let focus = GtkWindowExt::focus(&self.window);
        let on_text = focus
            .as_ref()
            .is_some_and(|widget| widget.is::<gtk::Text>() || widget.is::<gtk::TextView>());
        assert!(
            !on_text,
            "{what}: a text field keeps the focus: {:?}",
            focus.map(|widget| widget.type_().name())
        );
        let logged = LOGGED.with(|logged| logged.borrow().clone());
        assert!(
            !logged.iter().any(|message| message.contains("IM_CONTEXT")),
            "{what}: input-method warnings: {logged:?}"
        );
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn find(widget: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
    if widget.widget_name() == name {
        return Some(widget.clone());
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        if let Some(found) = find(&current, name) {
            return Some(found);
        }
        child = current.next_sibling();
    }
    None
}

fn widget(dialog: &adw::Dialog, name: &str) -> gtk::Widget {
    find(&dialog.child().expect("dialog content"), name)
        .unwrap_or_else(|| panic!("no widget named {name}"))
}

#[cfg(windows)]
fn row_titles(dialog: &adw::Dialog) -> Vec<String> {
    let list = widget(dialog, "open-with-list")
        .downcast::<gtk::ListBox>()
        .unwrap();
    let mut titles = Vec::new();
    let mut index = 0;
    while let Some(row) = list.row_at_index(index) {
        if let Some(row) = row.downcast_ref::<adw::ActionRow>() {
            titles.push(row.title().to_string());
        }
        index += 1;
    }
    titles
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn closing_the_chooser_leaves_no_text_field_focused() {
    let h = Harness::new("owfocus");
    h.select("bbb.txt");
    // Typed text, then Escape twice (the first clears the search).
    let dialog = h.open_chooser();
    let search = widget(&dialog, "open-with-search");
    assert!(
        GtkWindowExt::focus(&h.window)
            .is_some_and(|focus| focus.is::<gtk::Text>() && focus.is_ancestor(&search)),
        "the search entry takes the focus"
    );
    Harness::press(&["a", "b"]);
    Harness::press(&["Escape"]);
    Harness::press(&["Escape"]);
    h.wait("chooser closed", &|| Harness::dialog().is_none());
    Harness::pump(Duration::from_millis(500));
    h.assert_no_text_has_focus("after Escape in the search");

    // The custom command entry has the focus, Cancel closes.
    let dialog = h.open_chooser();
    let custom = widget(&dialog, "open-with-custom");
    custom.grab_focus();
    Harness::pump(Duration::from_millis(300));
    assert!(
        GtkWindowExt::focus(&h.window)
            .is_some_and(|focus| focus.is::<gtk::Text>() && focus.is_ancestor(&custom)),
        "the custom command takes the focus"
    );
    Harness::press(&["x"]);
    Harness::press(&["Escape"]);
    h.wait("chooser closed again", &|| Harness::dialog().is_none());
    Harness::pump(Duration::from_millis(500));
    h.assert_no_text_has_focus("after Escape in the custom command");

    // Reopening and closing quickly, again and again.
    for round in 0..5 {
        let _ = h.open_chooser();
        Harness::press(&["q"]);
        Harness::press(&["Escape"]);
        Harness::press(&["Escape"]);
        h.wait("chooser closed in a round", &|| Harness::dialog().is_none());
        h.assert_no_text_has_focus(&format!("round {round}"));
    }
}

/// Windows: GIO also lists package entry points that cannot open files (the
/// account dialog, Windows feature packs, several Stores). The list shows each
/// application once and none of those.
#[cfg(windows)]
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_chooser_lists_real_applications_once() {
    let h = Harness::new("owreal");
    for file in ["bbb.txt", "thing.lcmdzzz"] {
        h.select(file);
        let dialog = h.open_chooser();
        let titles = row_titles(&dialog);
        let mut lowered: Vec<String> = titles.iter().map(|title| title.to_lowercase()).collect();
        lowered.sort();
        let before = lowered.len();
        lowered.dedup();
        assert_eq!(
            before,
            lowered.len(),
            "{file}: duplicate names in {titles:?}"
        );
        for junk in [
            "your account",
            "windows feature experience pack",
            "microsoft store",
            "app resolver",
        ] {
            assert!(
                !lowered.iter().any(|title| title.contains(junk)),
                "{file}: {junk} listed in {titles:?}"
            );
        }
        assert!(
            titles.iter().all(|title| !title.contains(['\\', '/'])),
            "{file}: a path as a name in {titles:?}"
        );
        Harness::press(&["Escape"]);
        Harness::press(&["Escape"]);
        h.wait("chooser closed", &|| Harness::dialog().is_none());
    }
}

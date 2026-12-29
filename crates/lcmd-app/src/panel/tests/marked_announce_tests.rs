//! GUI tests of "marked": what a screen reader is told when the cursor lands
//! on a marked item (real keys). Ignored: each test must run in its own
//! process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use adw::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Side};
use libadwaita as adw;

use crate::a11y::take_announcements;
use crate::window::{LcmdWindow, WindowOptions};

const NAMES: [&str; 5] = ["alpha", "beta", "gamma", "omega", "zeta"];

struct Harness {
    window: LcmdWindow,
    root: PathBuf,
    _app: adw::Application,
}

impl Harness {
    fn new(id: &str) -> Self {
        adw::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = adw::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let root = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        for side in ["left", "right"] {
            std::fs::create_dir_all(root.join(side)).unwrap();
            for name in NAMES {
                std::fs::write(root.join(side).join(name), "x").unwrap();
            }
        }
        std::fs::create_dir_all(root.join("config")).unwrap();
        let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(
                Location::local(root.join("left")),
                Location::local(root.join("right")),
            ),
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
        Self::pump(Duration::from_millis(200));
        let deadline = Instant::now() + PATIENCE;
        while h.window.panel(Side::Left).entries().len() < NAMES.len() && Instant::now() < deadline
        {
            Self::pump(Duration::from_millis(50));
        }
        h.window.panel(Side::Left).focus_list();
        Self::pump(Duration::from_millis(600));
        take_announcements();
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

    /// Presses the keys one right after the other and returns everything a
    /// screen reader was told by the time the cursor has rested.
    #[allow(clippy::unused_self)]
    fn press(&self, keys: &[&str]) -> Vec<String> {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(800));
        take_announcements()
    }

    fn cursor(&self, side: Side) -> String {
        self.window
            .panel(side)
            .selected_entry()
            .map_or_else(String::new, |entry| {
                entry.name.to_string_lossy().into_owned()
            })
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.window.close();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_screen_reader_is_told_marked_when_the_cursor_lands_on_a_marked_item() {
    let h = Harness::new("markedannounce");
    // The cursor starts on "..": mark alpha and beta with Space, which moves
    // on. Only the status line with the counts is said, also when the cursor
    // lands on an item that is marked already.
    assert_eq!(h.press(&["Down"]), Vec::<String>::new());
    let said = h.press(&["space"]);
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].starts_with("1 of 5"), "{said:?}");
    let said = h.press(&["space"]);
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!(h.cursor(Side::Left), "gamma");

    // Landing on a marked item says so, once; on another nothing.
    assert_eq!(h.press(&["Up"]), ["marked"]);
    assert_eq!(h.press(&["Down"]), Vec::<String>::new());
    // Several steps in a row (a held key): only where the cursor rests.
    assert_eq!(h.press(&["Up", "Up"]), ["marked"]);
    assert_eq!(h.cursor(Side::Left), "alpha");
    assert_eq!(h.press(&["Down", "Down", "Down"]), Vec::<String>::new());
    assert_eq!(h.press(&["Up", "Up", "Up"]), ["marked"]);
    // Unmarking the item moves on to another marked one: the counts only.
    let said = h.press(&["space"]);
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!(h.cursor(Side::Left), "beta");

    // The other panel has no marks; coming back to a marked item says so.
    assert_eq!(h.press(&["Tab"]), Vec::<String>::new());
    assert_eq!(h.press(&["Down"]), Vec::<String>::new());
    assert_eq!(h.press(&["Tab"]), ["marked"]);

    // A folder being read again (after an operation) has no counts to tell:
    // they are those of a list that is still coming.
    take_announcements();
    h.window.dispatch(lcmd_core::Msg::Refresh);
    Harness::pump(Duration::from_millis(800));
    assert_eq!(take_announcements(), Vec::<String>::new());
    // Marking afterwards is told again.
    assert_eq!(h.press(&["space"]).len(), 1);
}

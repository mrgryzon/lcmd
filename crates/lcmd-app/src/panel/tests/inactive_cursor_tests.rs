//! GUI tests of the "hide the cursor in the inactive panel" setting.
//! Ignored: each must run in its own process on an isolated X11 display.
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Side};

use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    _app: libadwaita::Application,
}

impl Harness {
    /// A freshly started window whose session said `active` was active.
    fn new(id: &str, active: Side) -> Self {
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
        let left = directory.join("left");
        let right = directory.join("right");
        for (root, tag) in [(&left, "l"), (&right, "r")] {
            std::fs::create_dir_all(root.join("aaa")).unwrap();
            std::fs::write(root.join("aaa").join(format!("inner-{tag}.txt")), "x").unwrap();
            std::fs::write(root.join("zzz.txt"), "x").unwrap();
            std::fs::write(root.join("yyy.txt"), "x").unwrap();
        }
        std::fs::create_dir_all(directory.join("config")).unwrap();
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        let mut state = AppState::new(Location::local(&left), Location::local(&right));
        state.active = active;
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
        if std::env::var_os("LCMD_INACTIVE_DARK").is_some() {
            libadwaita::StyleManager::default()
                .set_color_scheme(libadwaita::ColorScheme::ForceDark);
        }
        window.present();
        let harness = Self { window, _app: app };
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

    /// Real XTEST keys; nothing is focused or activated by the test itself.
    fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(300));
    }

    fn setting(&self, on: bool) {
        self.window
            .save_config_setting("appearance.hide_inactive_cursor", &on)
            .unwrap();
        self.window
            .apply_settings_update("appearance.hide_inactive_cursor");
        Self::pump(Duration::from_millis(200));
    }

    fn cursor(&self, side: Side) -> Option<String> {
        self.window
            .panel(side)
            .selected_entry()
            .map(|e| e.name.to_string_lossy().into_owned())
    }

    /// Number of rows carrying the `marked` class in a panel's widget tree.
    fn marked_rows(&self, side: Side) -> usize {
        fn count(widget: &gtk::Widget) -> usize {
            let mut total = usize::from(widget.has_css_class("marked"));
            let mut child = widget.first_child();
            while let Some(current) = child {
                total += count(&current);
                child = current.next_sibling();
            }
            total
        }
        count(self.window.panel(side).upcast_ref())
    }

    /// The panel looks inactive-without-cursor: window class on and the panel
    /// not `active`.
    fn cursor_hidden(&self, side: Side) -> bool {
        self.window.has_css_class("hide-inactive-cursor")
            && self.window.panel(side).has_css_class("inactive")
            && !self.window.panel(side).has_css_class("active")
    }

    /// With `LCMD_INACTIVE_SHOTS=DIR`, saves a picture of the window.
    fn shot(&self, name: &str) {
        let Some(dir) = std::env::var_os("LCMD_INACTIVE_SHOTS") else {
            return;
        };
        let paintable = gtk::WidgetPaintable::new(Some(&self.window));
        let snapshot = gtk::Snapshot::new();
        paintable.snapshot(
            &snapshot,
            f64::from(self.window.width()),
            f64::from(self.window.height()),
        );
        let node = snapshot.to_node().expect("render node");
        let renderer = self.window.native().and_then(|n| n.renderer()).unwrap();
        let texture = renderer.render_texture(&node, None);
        texture
            .save_to_png(std::path::Path::new(&dir).join(format!("{name}.png")))
            .unwrap();
    }

    fn scenario(&self, name: &str) {
        // Mark two rows in the right panel, then give the left one the focus.
        self.press(&["Tab"]);
        assert_eq!(self.window.active(), Side::Right);
        self.press(&["Down", "Insert", "Insert"]);
        let cursor = self.cursor(Side::Right);
        let marked = self.marked_rows(Side::Right);
        assert!(marked >= 2, "marks missing in the active panel: {marked}");
        self.press(&["Tab"]);
        assert_eq!(self.window.active(), Side::Left);
        assert!(self.cursor_hidden(Side::Right));
        assert!(!self.cursor_hidden(Side::Left));
        self.shot(name);
        assert_eq!(self.cursor(Side::Right), cursor, "cursor position lost");
        assert_eq!(self.marked_rows(Side::Right), marked, "marks vanished");
        self.press(&["Tab"]);
        assert!(self.window.panel(Side::Right).has_css_class("active"));
        assert_eq!(self.cursor(Side::Right), cursor, "cursor jumped");
        assert_eq!(self.marked_rows(Side::Right), marked);
        self.press(&["Tab"]);
        self.setting(false);
        self.shot(&format!("{name}-off"));
        assert!(!self.window.has_css_class("hide-inactive-cursor"));
        assert_eq!(self.cursor(Side::Right), cursor);
        self.setting(true);
        assert!(self.cursor_hidden(Side::Right));
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn inactive_cursor_is_hidden_by_default_and_toggles_live_in_full_view() {
    let harness = Harness::new("inactivecursorfull", Side::Left);
    assert!(
        harness
            .window
            .config_snapshot()
            .appearance
            .hide_inactive_cursor
    );
    harness.scenario("full");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn inactive_cursor_is_hidden_in_brief_view() {
    let harness = Harness::new("inactivecursorbrief", Side::Left);
    gio::prelude::ActionGroupExt::activate_action(&harness.window, "brief", None);
    Harness::pump(Duration::from_millis(500));
    harness.scenario("brief");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn inactive_cursor_is_hidden_in_miller_view() {
    let harness = Harness::new("inactivecursormiller", Side::Left);
    gio::prelude::ActionGroupExt::activate_action(&harness.window, "miller", None);
    harness.wait("Miller mode", &|| {
        harness.window.panel(Side::Left).is_miller()
    });
    Harness::pump(Duration::from_millis(300));
    harness.scenario("miller");
}

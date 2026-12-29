//! GUI tests of the panel key routing (`panel::key_routing`): the panel keys
//! follow the active panel, whatever widget GTK focused after a click or a
//! tab change, and the buttons of a panel's status pages take Enter and Space.
//! Regression tests for: Left/Right resizing the panels after a click on the
//! key icon that leaves administrator mode; Right acting on (and focusing) the
//! other panel after Ctrl+T; Enter doing nothing on a focused "Open as
//! administrator" button. Real XTEST keys and clicks; each test is ignored and
//! runs in its own process on an isolated X11 display.
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::cell::RefCell;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, LoadState, Location, Msg, Side};

use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    root: PathBuf,
    _app: libadwaita::Application,
}

impl Harness {
    fn new(id: &str) -> Self {
        crate::elevate::set_available_for_test(true);
        crate::elevate::set_mount_result_for_test(Ok(()));
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = libadwaita::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let root = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let work = root.join("work");
        let other = root.join("other");
        for dir in [&work, &other] {
            std::fs::create_dir_all(dir.join("alpha")).unwrap();
            std::fs::write(dir.join("alpha").join("inner.txt"), "i").unwrap();
            std::fs::create_dir_all(dir.join("beta")).unwrap();
            std::fs::write(dir.join("z.txt"), "z").unwrap();
        }
        let locked = work.join("locked");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        assert!(
            std::fs::read_dir(&locked).is_err(),
            "the tests must not run as root"
        );
        std::fs::create_dir_all(root.join("config")).unwrap();
        let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&work), Location::local(&other)),
            WindowOptions {
                show_parent: true,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1200, 800);
        window.present();
        let harness = Self {
            window,
            root,
            _app: app,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        for side in [Side::Left, Side::Right] {
            harness.wait("listing", &|| harness.listed(side, "z.txt"));
        }
        harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
        harness.window.panel(Side::Left).focus_list();
        Self::pump(Duration::from_millis(200));
        harness
    }

    fn work(&self) -> PathBuf {
        self.root.join("work")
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
        let deadline = Instant::now() + PATIENCE;
        while !condition() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            Self::pump(Duration::from_millis(20));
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

    fn click(&self, widget: &impl IsA<gtk::Widget>) {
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

    fn listed(&self, side: Side, name: &str) -> bool {
        self.window
            .panel(side)
            .entries()
            .iter()
            .any(|entry| entry.name == name)
    }

    fn select(&self, side: Side, name: &str) {
        let panel = self.window.panel(side);
        let find = || {
            (0..panel.selection().n_items()).find(|&index| {
                panel
                    .selection()
                    .item(index)
                    .and_downcast::<crate::panel::EntryObject>()
                    .is_some_and(|row| row.name() == name)
            })
        };
        self.wait(name, &|| find().is_some());
        panel.selection().set_selected(find().unwrap());
        panel.focus_cursor_row();
        Self::pump(Duration::from_millis(200));
    }

    fn cursor(&self, side: Side) -> Option<String> {
        self.window
            .panel(side)
            .selected_entry()
            .map(|entry| entry.name.to_string_lossy().into_owned())
    }

    fn failed(&self, side: Side) -> bool {
        matches!(
            self.window.state_snapshot().panel(side).active_tab().load,
            LoadState::Failed { .. }
        )
    }

    /// The focus is in the visible list of the panel on `side`.
    fn list_focused(&self, side: Side) -> bool {
        self.window.panel(side).list_has_focus()
    }

    /// Waits until the list of `side` has the focus; names the focus widget
    /// on failure.
    fn wait_list_focus(&self, what: &str, side: Side) {
        let deadline = Instant::now() + PATIENCE;
        while !self.list_focused(side) && Instant::now() < deadline {
            Self::pump(Duration::from_millis(20));
        }
        assert!(
            self.list_focused(side),
            "{what}: the focus is on {}, not in the list",
            self.focus_name()
        );
    }

    fn focus_name(&self) -> String {
        let Some(focus) = gtk::prelude::GtkWindowExt::focus(&self.window) else {
            return "nothing".to_owned();
        };
        let mut path = Vec::new();
        let mut widget = Some(focus);
        while let Some(current) = widget {
            let side = [Side::Left, Side::Right]
                .into_iter()
                .find(|side| *self.window.panel(*side) == current);
            path.push(side.map_or_else(
                || current.type_().name().to_owned(),
                |side| format!("panel {side:?}"),
            ));
            widget = current.parent();
        }
        path.join(" < ")
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::set_permissions(
            self.root.join("work").join("locked"),
            std::fs::Permissions::from_mode(0o755),
        );
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn admin(path: &Path) -> Location {
    lcmd_gio::admin::elevated(&Location::local(path)).expect("admin form")
}

/// A click on the key icon (back to normal rights) gives the focus back to
/// the list: Right enters the folder under the cursor and Left goes back, and
/// the panels are never resized by the arrows.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn panel_keys_after_clicking_the_admin_badge() {
    let harness = Harness::new("panel-keys-badge-click");
    let work = harness.work();
    harness.window.dispatch(Msg::Navigate(admin(&work)));
    harness.wait("badge", &|| harness.window.elevated_badge_shown(Side::Left));
    let badge = harness.window.elevated_badge_button(Side::Left);
    harness.wait("badge mapped", &|| badge.is_mapped());
    let position = harness.window.panels().position();
    harness.click(&badge);
    harness.wait("normal rights", &|| {
        harness.window.location(Side::Left) == Location::local(&work)
    });
    harness.wait("listing", &|| harness.listed(Side::Left, "alpha"));
    harness.wait_list_focus("focus back in the list", Side::Left);
    harness.select(Side::Left, "alpha");
    harness.press(&["Right"]);
    harness.wait("entered alpha", &|| {
        harness.window.location(Side::Left) == Location::local(work.join("alpha"))
    });
    harness.press(&["Left"]);
    harness.wait("back", &|| {
        harness.window.location(Side::Left) == Location::local(&work)
    });
    assert_eq!(harness.window.panels().position(), position, "no resize");
    assert_eq!(harness.window.active(), Side::Left);
    assert!(
        harness.list_focused(Side::Left),
        "focus in the left list, not {}",
        harness.focus_name()
    );
}

/// Ctrl+T in the left panel: the new tab gets the focus, and Down, Right and
/// Left act on it; the right panel never takes the focus or the keys.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn panel_keys_after_a_new_tab() {
    let harness = Harness::new("panel-keys-new-tab");
    let work = harness.work();
    let other = Location::local(harness.root.join("other"));
    assert!(harness.list_focused(Side::Left));
    harness.press(&["Control_L+t"]);
    harness.wait("new tab", &|| {
        harness.window.state_snapshot().panel(Side::Left).tabs.len() == 2
    });
    harness.wait("new tab listed", &|| harness.listed(Side::Left, "alpha"));
    harness.wait_list_focus("focus in the new tab", Side::Left);
    assert!(
        !harness.list_focused(Side::Right),
        "the right panel has no focus"
    );
    harness.press(&["Down"]);
    assert_eq!(harness.cursor(Side::Left).as_deref(), Some("alpha"));
    harness.press(&["Right"]);
    harness.wait("entered alpha", &|| {
        harness.window.location(Side::Left) == Location::local(work.join("alpha"))
    });
    assert_eq!(harness.window.active(), Side::Left);
    assert_eq!(harness.window.location(Side::Right), other);
    harness.wait_list_focus("focus in the left list", Side::Left);
    // On a file Right does nothing, in neither panel.
    harness.wait("alpha listed", &|| harness.listed(Side::Left, "inner.txt"));
    harness.press(&["Down"]);
    assert_eq!(harness.cursor(Side::Left).as_deref(), Some("inner.txt"));
    harness.press(&["Right"]);
    Harness::pump(Duration::from_millis(300));
    assert_eq!(
        harness.window.location(Side::Left),
        Location::local(work.join("alpha"))
    );
    assert_eq!(harness.window.location(Side::Right), other);
    assert_eq!(harness.window.active(), Side::Left);
    harness.press(&["Left"]);
    harness.wait("back", &|| {
        harness.window.location(Side::Left) == Location::local(&work)
    });
    assert_eq!(harness.cursor(Side::Left).as_deref(), Some("alpha"));
    assert!(
        harness.list_focused(Side::Left),
        "focus in the left list, not {}",
        harness.focus_name()
    );
    // Switching tabs keeps the keys in the panel too.
    harness.press(&["Control_L+Tab"]);
    harness.wait("first tab", &|| {
        harness.window.state_snapshot().panel(Side::Left).active_tab == 0
    });
    harness.wait_list_focus("focus after the tab switch", Side::Left);
    harness.select(Side::Left, "beta");
    harness.press(&["Right"]);
    harness.wait("entered beta", &|| {
        harness.window.location(Side::Left) == Location::local(work.join("beta"))
    });
    assert_eq!(harness.window.location(Side::Right), other);
}

/// Enter, Space and keypad Enter press the focused button of the error page.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn panel_keys_enter_and_space_press_error_page_buttons() {
    let harness = Harness::new("panel-keys-error-buttons");
    let locked = harness.work().join("locked");
    harness.select(Side::Left, "locked");
    harness.press(&["Return"]);
    harness.wait("error page", &|| harness.failed(Side::Left));
    let panel = harness.window.panel(Side::Left);
    let elevate = panel.elevate_button();
    harness.wait("button focused", &|| elevate.is_focus());
    // As after the shortcuts are changed in Preferences: the window gets a
    // new shortcut controller, which must not take Enter from the button.
    crate::commands::shortcuts::install(
        &harness.window,
        &harness.window.config_snapshot().keymap.bindings,
    );
    // Nothing can authenticate here: the admin location fails too.
    crate::elevate::set_mount_result_for_test(Err("Not authorized (test)".to_owned()));
    harness.press(&["Return"]);
    harness.wait("admin location", &|| {
        harness.window.location(Side::Left) == admin(&locked)
    });
    assert_eq!(crate::elevate::mounts_for_test(), 1);
    harness.wait("failed", &|| harness.failed(Side::Left));
    let retry = panel.retry_button();
    harness.wait("retry shown", &|| retry.is_mapped());
    retry.grab_focus();
    harness.press(&["space"]);
    harness.wait("space retries", &|| crate::elevate::mounts_for_test() == 2);
    harness.wait("failed again", &|| harness.failed(Side::Left));
    retry.grab_focus();
    harness.press(&["KP_Enter"]);
    harness.wait("keypad Enter retries", &|| {
        crate::elevate::mounts_for_test() == 3
    });
    harness.wait("failed again", &|| harness.failed(Side::Left));
    retry.grab_focus();
    harness.press(&["Return"]);
    harness.wait("Enter retries", &|| crate::elevate::mounts_for_test() == 4);
    // Left still goes back from the page.
    harness.wait("failed again", &|| harness.failed(Side::Left));
    retry.grab_focus();
    harness.press(&["Left"]);
    harness.wait("parent", &|| {
        harness.window.location(Side::Left) == admin(&harness.work())
    });
}

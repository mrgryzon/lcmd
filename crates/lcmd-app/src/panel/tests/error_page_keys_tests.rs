//! GUI tests of the keyboard on the pages a panel shows instead of its list: after
//! entering a folder that cannot be read (mode 000, tests run as a normal user) the
//! focus stays in the panel and Left and Backspace go back to the folder it came
//! from, the cursor on the entry that failed. Each test is ignored and runs in its
//! own process on an isolated X11 display.
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::cell::RefCell;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Msg, Side};

use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    root: PathBuf,
    _app: libadwaita::Application,
}

impl Harness {
    fn new(id: &str, side: Side, mode: &str) -> Self {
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
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("a.txt"), "a").unwrap();
            std::fs::write(dir.join("z.txt"), "z").unwrap();
        }
        let locked = work.join("locked");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        std::fs::create_dir_all(root.join("config")).unwrap();
        let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
        let config = store.config().clone();
        let (left, right) = match side {
            Side::Left => (&work, &other),
            Side::Right => (&other, &work),
        };
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(left), Location::local(right)),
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
        harness.wait("listing", &|| {
            harness
                .window
                .panel(side)
                .entries()
                .iter()
                .any(|entry| entry.name == "z.txt")
        });
        harness.window.dispatch(Msg::SwitchActiveTo(side));
        if mode != "full" {
            gio::prelude::ActionGroupExt::activate_action(&harness.window, mode, None);
            harness.wait("view mode", &|| match mode {
                "brief" => harness.window.panel(side).is_brief(),
                "miller" => harness.window.panel(side).is_miller(),
                _ => harness.window.panel(side).is_thumbnail_mode(),
            });
        }
        harness.window.panel(side).view().grab_focus();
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

    fn failed(&self, side: Side) -> bool {
        matches!(
            self.window.state_snapshot().panel(side).active_tab().load,
            lcmd_core::LoadState::Failed { .. }
        )
    }

    fn focus_in(&self, side: Side) -> bool {
        let panel: gtk::Widget = self.window.panel(side).clone().upcast();
        gtk::prelude::GtkWindowExt::focus(&self.window)
            .is_some_and(|focus| focus == panel || focus.is_ancestor(&panel))
    }

    fn cursor(&self, side: Side) -> Option<String> {
        self.window
            .panel(side)
            .selected_entry()
            .map(|entry| entry.name.to_string_lossy().into_owned())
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

/// Enter the unreadable folder with `enter`, then leave with `back`: the focus
/// stays in the panel, the panel is back in its folder with the cursor on the
/// entry that failed.
fn run(id: &str, side: Side, mode: &str, enter: &str, back: &str) {
    let harness = Harness::new(id, side, mode);
    let work = Location::local(harness.root.join("work"));
    harness.select(side, "locked");
    harness.press(&[enter]);
    harness.wait("error page", &|| harness.failed(side));
    assert_eq!(harness.window.active(), side);
    assert!(
        harness.focus_in(side),
        "focus stays in the panel on the error page"
    );
    harness.press(&[back]);
    harness.wait("back in the folder", &|| {
        harness.window.location(side) == work && !harness.failed(side)
    });
    assert_eq!(
        harness.window.active(),
        side,
        "the other panel did not take over"
    );
    harness.wait("cursor", &|| {
        harness.cursor(side).as_deref() == Some("locked")
    });
    assert!(
        harness.focus_in(side),
        "focus is in the panel after going back"
    );
}

macro_rules! cases {
    ($($name:ident: $side:ident, $mode:expr, $enter:expr, $back:expr;)*) => {$(
        #[test]
        #[ignore = "requires a graphical display; run in its own process"]
        fn $name() {
            run(stringify!($name), Side::$side, $mode, $enter, $back);
        }
    )*};
}

cases! {
    error_keys_right_full_left: Right, "full", "Right", "Left";
    error_keys_right_full_enter_backspace: Right, "full", "Return", "BackSpace";
    error_keys_left_full_left: Left, "full", "Right", "Left";
    error_keys_right_brief_left: Right, "brief", "Return", "Left";
    error_keys_right_thumbnails_left: Right, "thumbnails", "Return", "Left";
    error_keys_right_miller_left: Right, "miller", "Right", "Left";
}

/// The page quotes the path, and its description is markup: a name with `&`
/// or `<` is shown as it is, not as an empty page.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn error_page_shows_markup_characters_of_a_path() {
    fn shows(widget: &gtk::Widget, text: &str) -> bool {
        if widget
            .downcast_ref::<gtk::Label>()
            .is_some_and(|label| label.is_mapped() && label.text().contains(text))
        {
            return true;
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            if shows(&current, text) {
                return true;
            }
            child = current.next_sibling();
        }
        false
    }
    let harness = Harness::new("errorpagemarkup", Side::Left, "full");
    let odd = harness.root.join("a&b <1>");
    std::fs::create_dir_all(&odd).unwrap();
    std::fs::set_permissions(&odd, std::fs::Permissions::from_mode(0o000)).unwrap();
    harness
        .window
        .dispatch(Msg::Navigate(Location::local(&odd)));
    harness.wait("error page", &|| harness.failed(Side::Left));
    harness.wait("the path on the page", &|| {
        shows(harness.window.panel(Side::Left).upcast_ref(), "a&b <1>")
    });
    std::fs::set_permissions(&odd, std::fs::Permissions::from_mode(0o755)).unwrap();
}

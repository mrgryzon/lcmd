//! GUI test of ISO disc images: Enter opens one like a folder, the panel shows its
//! volume label, a folder inside opens, writing commands are refused, and F5
//! copies a file out with the same content. Ignored: run in its own process on an
//! isolated X11 display.
#![allow(clippy::unused_self, dead_code)]

#[path = "../../../../lcmd-formats/tests/support/iso_builder.rs"]
mod iso_builder;

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::location::ArchivePath;
use lcmd_core::{AppState, ConfigStore, LoadState, Location, Msg, Side};

use crate::window::{LcmdWindow, WindowOptions};

const GUIDE: &[u8] = b"The guide inside the disc image.\n";

struct Harness {
    window: LcmdWindow,
    image: PathBuf,
    right: PathBuf,
    _app: libadwaita::Application,
}

impl Harness {
    fn new(id: &str) -> Self {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = libadwaita::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        let left = directory.join("left");
        let right = directory.join("right");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        let image = left.join("disc.iso");
        std::fs::write(
            &image,
            iso_builder::IsoBuilder::new("Test disc")
                .file("readme.txt", b"readme")
                .file("docs/guide.txt", GUIDE)
                .file("docs/other.txt", b"other")
                .symlink("latest", "docs/guide.txt")
                .build()
                .bytes,
        )
        .unwrap();
        std::fs::create_dir_all(directory.join("config")).unwrap();
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&left), Location::local(&right)),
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
            image,
            right,
            _app: app,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.wait("left listing", &|| {
            harness
                .window
                .panel(Side::Left)
                .entries()
                .iter()
                .any(|entry| entry.name == "disc.iso")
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

    /// Real XTEST keys.
    fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(300));
    }

    fn at(&self, inner: &str) -> Location {
        Location::Archive {
            container: Box::new(Location::local(&self.image)),
            inner: ArchivePath(inner.into()),
        }
    }

    fn loaded(&self, location: &Location) -> bool {
        let state = self.window.state_snapshot();
        let tab = state.panel(Side::Left).active_tab();
        tab.location == *location && matches!(tab.load, LoadState::Loaded { .. })
    }

    /// Puts the cursor of the left panel on the row called `name`.
    fn select(&self, name: &str) {
        let panel = self.window.panel(Side::Left);
        self.wait(name, &|| {
            (0..panel.selection().n_items()).any(|index| {
                panel
                    .selection()
                    .item(index)
                    .and_downcast::<crate::panel::EntryObject>()
                    .is_some_and(|row| row.name() == name)
            })
        });
        let row = (0..panel.selection().n_items())
            .find(|&index| {
                panel
                    .selection()
                    .item(index)
                    .and_downcast::<crate::panel::EntryObject>()
                    .is_some_and(|row| row.name() == name)
            })
            .unwrap();
        panel.selection().set_selected(row);
        Self::pump(Duration::from_millis(100));
    }

    fn enabled(&self, action: &str) -> bool {
        self.window
            .lookup_action(action)
            .unwrap_or_else(|| panic!("no action {action}"))
            .is_enabled()
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn iso_images_open_like_folders_and_f5_copies_a_file_out() {
    let harness = Harness::new("isocopy");
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select("disc.iso");
    // Enter on an .iso opens it like a folder.
    harness.window.activate_selected();
    harness.wait("image root", &|| harness.loaded(&harness.at("")));
    let mut names: Vec<String> = harness
        .window
        .panel(Side::Left)
        .entries()
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["docs", "latest", "readme.txt"]);
    harness.wait("volume label", &|| {
        harness.window.panel(Side::Left).space_info() == "Volume label: Test disc"
    });
    harness.wait("policy info", &|| {
        harness.window.panel_fs_info(Side::Left).is_some()
    });
    // Read-only: nothing can be created, renamed or deleted inside.
    for action in ["mkdir", "rename", "move", "delete"] {
        assert!(!harness.enabled(action), "{action} inside an ISO image");
    }
    assert!(harness.enabled("copy"));

    // Enter a folder, then F5 copies the file under the cursor to the other panel.
    harness.select("docs");
    harness.window.activate_selected();
    harness.wait("docs folder", &|| harness.loaded(&harness.at("docs")));
    harness.select("guide.txt");
    harness.window.panel(Side::Left).view().grab_focus();
    Harness::pump(Duration::from_millis(200));
    harness.press(&["F5"]);
    harness.wait("copy dialog", &|| {
        harness.window.operations().test_has_form()
    });
    Harness::pump(Duration::from_millis(500));
    harness.press(&["Return"]);
    let copied = harness.right.join("guide.txt");
    harness.wait("copied file", &|| {
        std::fs::read(&copied).is_ok_and(|data| data == GUIDE)
    });
    assert_eq!(std::fs::read(&copied).unwrap(), GUIDE);
}

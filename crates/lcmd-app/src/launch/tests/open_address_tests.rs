//! GUI tests of the command line's locations that the path bar accepts too:
//! the trash and places inside archives.
//! Ignored: each must run in its own process on an isolated X11 display.
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    ffi::OsStr,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Side};
use libadwaita as adw;

use crate::launch::open::{Initial, apply_cold, open_in_running, parse_argument};
use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    _app: adw::Application,
    root: PathBuf,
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
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::create_dir_all(root.join("work/plain")).unwrap();
        crate::tests::test_input::write_zip(
            &root.join("work/box.zip"),
            &[("dir/inner.txt", "hello")],
        );
        let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(
                Location::local(root.join("work/plain")),
                Location::local(root.join("work/plain")),
            ),
            WindowOptions {
                show_parent: false,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.present();
        let harness = Self {
            window,
            _app: app,
            root,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness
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

    fn work(&self) -> PathBuf {
        self.root.join("work")
    }

    fn lists(&self, side: Side, name: &str) -> bool {
        self.window
            .panel(side)
            .entries()
            .iter()
            .any(|entry| entry.name == name)
    }

    /// The panel shows the folder `dir` of `box.zip`.
    fn inside_archive(&self, side: Side) -> bool {
        matches!(
            self.window.location(side),
            Location::Archive { ref inner, .. } if inner.0 == std::path::Path::new("dir")
        ) && self.lists(side, "inner.txt")
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_running_lcmd_opens_the_trash_and_places_inside_archives() {
    let h = Harness::new("openaddress");
    let parse = |text: &str| parse_argument(OsStr::new(text), &h.work()).unwrap();
    let side = h.window.active();
    let tabs = || h.window.state_snapshot().panel(side).tabs.len();

    open_in_running(&h.window, &[parse("box.zip!dir")]);
    h.wait("the folder in the archive", &|| h.inside_archive(side));
    assert_eq!(tabs(), 2, "in a new tab");

    open_in_running(&h.window, &[parse("trash:///")]);
    h.wait("the trash", &|| {
        lcmd_core::trash::is_trash(&h.window.location(side))
    });
    assert_eq!(tabs(), 3, "in a new tab");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_start_opens_a_quoted_address_inside_an_archive_and_the_trash() {
    let h = Harness::new("openaddresscold");
    let parse = |text: &str| parse_argument(OsStr::new(text), &h.work()).unwrap();
    let quoted = format!("\"{}!dir\"", h.work().join("box.zip").display());
    let initial = Initial::assign(Some(parse("trash:///")), Some(parse(&quoted)), Vec::new());
    apply_cold(&h.window, &initial);
    h.wait("the trash on the left", &|| {
        lcmd_core::trash::is_trash(&h.window.location(Side::Left))
    });
    h.wait("the archive on the right", &|| {
        h.inside_archive(Side::Right)
    });
    assert_eq!(h.window.active(), Side::Left);
}

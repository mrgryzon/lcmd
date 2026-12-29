//! GUI tests of archives and disk images next to Enter and the arrow keys: Enter
//! follows "Open archives and disk images with Enter" for every kind, Right
//! always opens them like folders in the Full view and Left leaves them with the
//! cursor on the file. Ignored: each runs in its own process on an isolated X11
//! display.
#![allow(
    clippy::unused_self,
    clippy::too_many_lines,
    clippy::duplicate_mod,
    dead_code
)]

#[path = "../../../../lcmd-formats/tests/support/fat_builder.rs"]
mod fat_builder;
#[path = "../../../../lcmd-formats/tests/support/iso_builder.rs"]
mod iso_builder;
#[path = "../../../../lcmd-formats/tests/support/vdisk_builder.rs"]
mod vdisk_builder;

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Side};

use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    left: PathBuf,
    log: PathBuf,
    _app: libadwaita::Application,
}

impl Harness {
    /// A folder with one file of every kind; `*` files are "opened" by a script
    /// that appends their path to a log, so no real application starts.
    fn new(id: &str, enter_to_browse: bool) -> Self {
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
        std::fs::create_dir_all(directory.join("config")).unwrap();

        crate::tests::test_input::write_zip(&left.join("a.zip"), &[("a.txt", "a")]);
        std::fs::write(
            left.join("b.iso"),
            iso_builder::IsoBuilder::new("Test disc")
                .file("readme.txt", b"readme")
                .build()
                .bytes,
        )
        .unwrap();
        let volume = || {
            fat_builder::FatBuilder::floppy()
                .label("TEST DISK")
                .file("README.TXT", b"readme")
                .build()
                .bytes
        };
        std::fs::write(left.join("c.img"), volume()).unwrap();
        std::fs::write(
            left.join("d.vhd"),
            vdisk_builder::MbrDisk::new()
                .primary(0x01, 2048, &volume())
                .build()
                .bytes,
        )
        .unwrap();
        std::fs::write(left.join("e.txt"), "text").unwrap();

        let log = directory.join("opened.log");
        let script = opener_script(&directory, &log);
        std::fs::write(
            directory.join("config").join("lcmd.toml"),
            format!(
                "[archives]\nenter_to_browse = {enter_to_browse}\n\n\
                 [[associations]]\nmask = \"*\"\ncommand = '{}'\n",
                script.display()
            ),
        )
        .unwrap();
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        assert_eq!(config.archives.enter_to_browse, enter_to_browse);
        assert_eq!(config.associations.len(), 1);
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
            left,
            log,
            _app: app,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.wait("left listing", &|| {
            harness
                .window
                .panel(Side::Left)
                .entries()
                .iter()
                .any(|entry| entry.name == "e.txt")
        });
        harness
            .window
            .dispatch(lcmd_core::Msg::SwitchActiveTo(Side::Left));
        harness.window.panel(Side::Left).view().grab_focus();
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
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}; opened {:?}, cursor {:?}, at {}",
                self.opened(),
                self.cursor_name(),
                self.location()
            );
            Self::pump(Duration::from_millis(20));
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

    fn location(&self) -> Location {
        self.window.location(Side::Left)
    }

    fn in_archive_of(&self, name: &str) -> bool {
        matches!(
            self.location(),
            Location::Archive { container, inner }
                if inner.0.as_os_str().is_empty()
                    && *container == Location::local(self.left.join(name))
        )
    }

    fn cursor_name(&self) -> Option<String> {
        self.window
            .panel(Side::Left)
            .selected_entry()
            .map(|entry| entry.name.to_string_lossy().into_owned())
    }

    fn select(&self, name: &str) {
        let panel = self.window.panel(Side::Left);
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
        Self::pump(Duration::from_millis(100));
    }

    fn opened(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(|line| {
                std::path::Path::new(line)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    }
}

/// A program that appends its first argument to `log` (a shell script, or a
/// batch file on Windows).
fn opener_script(directory: &std::path::Path, log: &std::path::Path) -> std::path::PathBuf {
    #[cfg(windows)]
    {
        let script = directory.join("open.cmd");
        std::fs::write(
            &script,
            format!("@echo off\r\n>> \"{}\" echo %~1\r\n", log.display()),
        )
        .unwrap();
        script
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let script = directory.join("open.sh");
        std::fs::write(
            &script,
            format!("#!/bin/sh\necho \"$1\" >> '{}'\n", log.display()),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn enter_off_opens_archives_and_disk_images_in_the_default_application() {
    let harness = Harness::new("arrowenteroff", false);
    let left = Location::local(&harness.left);
    let mut expected = Vec::new();
    for name in ["a.zip", "b.iso", "c.img", "d.vhd", "e.txt"] {
        harness.select(name);
        harness.window.activate_selected();
        expected.push(name.to_owned());
        harness.wait(name, &|| harness.opened() == expected);
        assert_eq!(harness.location(), left, "{name} stays a file");
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn enter_on_browses_archives_and_disk_images() {
    let harness = Harness::new("arrowenteron", true);
    let left = Location::local(&harness.left);
    for name in ["a.zip", "b.iso", "c.img", "d.vhd"] {
        harness.select(name);
        harness.window.activate_selected();
        harness.wait(name, &|| harness.in_archive_of(name));
        harness.window.dispatch(lcmd_core::Msg::GoParent);
        harness.wait("back", &|| harness.location() == left);
    }
    assert!(harness.opened().is_empty(), "{:?}", harness.opened());
    // A plain file still goes to the application.
    harness.select("e.txt");
    harness.window.activate_selected();
    harness.wait("text", &|| harness.opened() == ["e.txt"]);
}

fn right_and_left(id: &str, enter_to_browse: bool) {
    let harness = Harness::new(id, enter_to_browse);
    let left = Location::local(&harness.left);
    for name in ["a.zip", "b.iso", "c.img", "d.vhd"] {
        harness.select(name);
        harness.press(&["Right"]);
        harness.wait(name, &|| harness.in_archive_of(name));
        harness.wait("listing", &|| {
            !harness.window.panel(Side::Left).entries().is_empty()
        });
        // Left at the archive root leaves it, the cursor on the file.
        harness.press(&["Left"]);
        harness.wait("back", &|| harness.location() == left);
        harness.wait("cursor", &|| harness.cursor_name().as_deref() == Some(name));
    }
    // Other files: Right does nothing.
    harness.select("e.txt");
    harness.press(&["Right"]);
    assert_eq!(harness.location(), left);
    assert_eq!(harness.cursor_name().as_deref(), Some("e.txt"));
    assert!(harness.opened().is_empty(), "{:?}", harness.opened());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn right_opens_and_left_leaves_archives_with_enter_on() {
    right_and_left("arrowrighton", true);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn right_opens_and_left_leaves_archives_with_enter_off() {
    right_and_left("arrowrightoff", false);
}

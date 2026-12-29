//! GUI tests: Enter and Right on a `.img` file of a remote (`GVfs`) location
//! decide by content, like locally: a disk image browses like a folder, a plain
//! file with the same name is opened as any file. The remote location is a
//! `file://` URI, which GIO serves like any remote scheme, so no network is
//! involved. Ignored: it must run in its own process on an isolated X11 display.
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Msg, Side};

use crate::window::{LcmdWindow, WindowOptions};

/// An MBR with one Linux partition, 64 KiB long.
fn mbr_image() -> Vec<u8> {
    let mut image = vec![0; 64 * 1024];
    image[446 + 4] = 0x83;
    image[446 + 8..446 + 12].copy_from_slice(&1_u32.to_le_bytes());
    image[446 + 12..446 + 16].copy_from_slice(&100_u32.to_le_bytes());
    image[510] = 0x55;
    image[511] = 0xAA;
    image
}

struct Harness {
    window: LcmdWindow,
    directory: PathBuf,
    _app: libadwaita::Application,
}

impl Harness {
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

    fn select(&self, name: &str) {
        self.window.dispatch(Msg::SwitchActiveTo(Side::Right));
        let panel = self.window.panel(Side::Right);
        let position = || {
            (0..panel.selection().n_items()).find(|&index| {
                panel
                    .selection()
                    .item(index)
                    .and_downcast::<crate::panel::EntryObject>()
                    .is_some_and(|row| row.name() == name)
            })
        };
        self.wait(name, &|| position().is_some());
        panel.selection().set_selected(position().unwrap());
    }

    fn in_archive(&self) -> bool {
        matches!(self.window.location(Side::Right), Location::Archive { .. })
    }

    /// A real XTEST Right key.
    fn press_right(&self) {
        let status = crate::tests::test_input::command("send_keys")
            .arg("Right")
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
    }

    /// Lets queued work run for a moment (nothing is expected to happen).
    fn settle(&self) {
        let context = glib::MainContext::default();
        let until = Instant::now() + Duration::from_millis(1500);
        while Instant::now() < until {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn harness(root: &Path) -> Harness {
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = libadwaita::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.remoteimage")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    std::fs::create_dir_all(root.join("config")).unwrap();
    let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
    let config = store.config().clone();
    let remote = Location::Remote {
        uri: gio::File::for_path(root.join("remote")).uri().to_string(),
    };
    let window = LcmdWindow::new(
        &app,
        AppState::new(Location::local(root.join("local")), remote),
        WindowOptions {
            show_parent: false,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.set_default_size(1100, 800);
    window.present();
    Harness {
        window,
        directory: root.to_path_buf(),
        _app: app,
    }
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn enter_and_right_browse_a_remote_disk_image_but_not_a_plain_file() {
    let root = std::env::temp_dir().join(format!("lcmd-remote-image-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("local")).unwrap();
    std::fs::create_dir_all(root.join("remote")).unwrap();
    std::fs::write(root.join("remote/disk.img"), mbr_image()).unwrap();
    std::fs::write(root.join("remote/notes.img"), b"plain text, no image").unwrap();
    let h = harness(&root);
    h.wait("window mapped", &|| h.window.is_mapped());

    // A plain file named like an image stays a plain file.
    h.select("notes.img");
    h.window.activate_selected();
    h.settle();
    assert!(!h.in_archive(), "a plain .img file was browsed");

    // Enter on the disk image browses it.
    h.select("disk.img");
    h.window.activate_selected();
    h.wait("disk image browsed", &|| h.in_archive());

    // Back in the folder, Right browses it too.
    h.window.dispatch(Msg::Navigate(Location::Remote {
        uri: gio::File::for_path(root.join("remote")).uri().to_string(),
    }));
    h.wait("back in the folder", &|| !h.in_archive());
    h.select("disk.img");
    h.press_right();
    h.wait("disk image browsed with Right", &|| h.in_archive());

    h.window.close();
    let _ = std::fs::remove_dir_all(&h.directory);
}

//! GUI tests of floppy disk images: Enter opens a FAT image like a folder, the
//! panel shows its volume label, a folder with a long name opens, writing
//! commands are refused in a read-only image file with the reason, and F5
//! copies a fragmented file out with the same content; in a writable image F5
//! copies a file in, F7 creates a folder, F2 renames and F8 deletes, and the
//! image stays a consistent FAT volume. Ignored: run in its own process on an
//! isolated X11 display.
#![allow(clippy::unused_self, dead_code)]

#[path = "../../../../lcmd-formats/tests/support/fat_builder.rs"]
mod fat_builder;

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::location::ArchivePath;
use lcmd_core::vfs::ArchiveVfs;
use lcmd_core::{AppState, ConfigStore, LoadState, Location, Msg, Side, Vfs};

use crate::window::{LcmdWindow, WindowOptions};

fn guide() -> Vec<u8> {
    (0..6000_u32)
        .map(|index| b"The guide inside the floppy image.\n"[index as usize % 35])
        .collect()
}

struct Harness {
    window: LcmdWindow,
    image: PathBuf,
    right: PathBuf,
    _app: libadwaita::Application,
}

impl Harness {
    fn new(id: &str) -> Self {
        Self::with(id, false, false)
    }

    /// `read_only`: the image file is read-only; `image_right`: the right panel
    /// starts inside the image (the left one shows the folder with the image
    /// and `notes.txt`).
    fn with(id: &str, read_only: bool, image_right: bool) -> Self {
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
        let image = left.join("floppy.img");
        std::fs::write(
            &image,
            fat_builder::FatBuilder::floppy()
                .label("TEST DISK")
                .file("README.TXT", b"readme")
                .file("Documents/Guide with a long name.txt", &guide())
                .fragmented("Documents/Guide with a long name.txt")
                .file("Documents/OTHER.TXT", b"other")
                .build()
                .bytes,
        )
        .unwrap();
        std::fs::write(left.join("notes.txt"), b"notes copied into the floppy").unwrap();
        if read_only {
            let mut permissions = std::fs::metadata(&image).unwrap().permissions();
            permissions.set_readonly(true);
            std::fs::set_permissions(&image, permissions).unwrap();
        }
        std::fs::create_dir_all(directory.join("config")).unwrap();
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        let right_location = if image_right {
            Location::Archive {
                container: Box::new(Location::local(&image)),
                inner: ArchivePath(PathBuf::new()),
            }
        } else {
            Location::local(&right)
        };
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&left), right_location),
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
                .any(|entry| entry.name == "floppy.img")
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

    /// Waits until no job runs. An image shows a change before the job that
    /// makes it has finished writing, so reading it back is safe only then.
    fn wait_jobs_done(&self) {
        self.wait("jobs done", &|| self.window.operations().test_jobs_idle());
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
        self.select_in(Side::Left, name);
    }

    fn names(&self, side: Side) -> Vec<String> {
        let mut names: Vec<String> = self
            .window
            .panel(side)
            .entries()
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// Puts the cursor of the panel on `side` on the row called `name`.
    fn select_in(&self, side: Side, name: &str) {
        let panel = self.window.panel(side);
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
fn floppy_images_open_like_folders_and_f5_copies_a_file_out() {
    let harness = Harness::with("floppycopy", true, false);
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select("floppy.img");
    // Enter on a floppy image opens it like a folder.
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
    assert_eq!(names, ["Documents", "README.TXT"]);
    harness.wait("volume label", &|| {
        harness.window.panel(Side::Left).space_info() == "Volume label: TEST DISK"
    });
    harness.wait("policy info", &|| {
        harness.window.panel_fs_info(Side::Left).is_some()
    });
    // A read-only image file: nothing can be created, renamed or deleted
    // inside, and the commands say why.
    for action in ["mkdir", "new-file", "rename", "move", "delete"] {
        assert!(!harness.enabled(action), "{action} inside a floppy image");
    }
    let reason = harness.window.action_denial("mkdir").unwrap().reason;
    assert!(reason.contains("permission"), "{reason}");
    assert!(harness.enabled("copy"));

    // Enter a folder, then F5 copies the file under the cursor to the other panel.
    harness.select("Documents");
    harness.window.activate_selected();
    harness.wait("folder", &|| harness.loaded(&harness.at("Documents")));
    harness.select("Guide with a long name.txt");
    harness.window.panel(Side::Left).view().grab_focus();
    Harness::pump(Duration::from_millis(200));
    harness.press(&["F5"]);
    harness.wait("copy dialog", &|| {
        harness.window.operations().test_has_form()
    });
    Harness::pump(Duration::from_millis(500));
    harness.press(&["Return"]);
    let copied = harness.right.join("Guide with a long name.txt");
    harness.wait("copied file", &|| {
        std::fs::read(&copied).is_ok_and(|data| data == guide())
    });
    assert_eq!(std::fs::read(&copied).unwrap(), guide());
}

/// The image read back from the file (a fresh file system: no cached index).
fn image_names(image: &std::path::Path, inner: &str) -> Vec<String> {
    let mut names = Vec::new();
    ArchiveVfs::default()
        .read_dir(
            &Location::Archive {
                container: Box::new(Location::local(image)),
                inner: ArchivePath(inner.into()),
            },
            &lcmd_core::CancelToken::default(),
            &mut |chunk| {
                names.extend(
                    chunk
                        .iter()
                        .map(|entry| entry.name.to_string_lossy().into_owned()),
                );
            },
        )
        .unwrap();
    names.sort();
    names
}

/// The FAT writer's own check of the image: safe to change, no lost clusters.
fn assert_consistent(image: &std::path::Path) {
    use lcmd_core::vfs::archive::fat::{Limits, Region, write::FatWriter};
    let file = std::fs::File::open(image).unwrap();
    let size = file.metadata().unwrap().len();
    let cancel = lcmd_core::CancelToken::default();
    let mut writer = FatWriter::open(file, Region::whole(size), true, Limits::default(), &cancel)
        .expect("a consistent FAT volume");
    assert_eq!(writer.check(&cancel).unwrap().lost, 0);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
#[allow(clippy::too_many_lines)]
fn writable_floppy_images_take_f5_f7_rename_and_f8() {
    let harness = Harness::with("floppywrite", false, true);
    let image = harness.image.clone();
    let right = Side::Right;
    harness.wait("image listing", &|| {
        harness.names(right) == ["Documents", "README.TXT"]
    });
    harness.wait("policy info", &|| {
        harness.window.panel_fs_info(right).is_some()
            && harness.window.panel_fs_info(Side::Left).is_some()
    });
    harness.wait("free space", &|| {
        harness
            .window
            .panel(right)
            .space_info()
            .contains("TEST DISK")
            && harness.window.panel(right).space_info().contains("free")
    });

    // F5 from the left panel copies a file into the image.
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select("notes.txt");
    assert!(harness.enabled("copy"), "copy into a writable image");
    harness.window.panel(Side::Left).view().grab_focus();
    Harness::pump(Duration::from_millis(200));
    harness.press(&["F5"]);
    harness.wait("copy dialog", &|| {
        harness.window.operations().test_has_form()
    });
    Harness::pump(Duration::from_millis(500));
    harness.press(&["Return"]);
    harness.wait("image panel refreshed", &|| {
        harness.names(right).contains(&"notes.txt".to_owned())
    });
    harness.wait_jobs_done();
    assert!(image_names(&image, "").contains(&"notes.txt".to_owned()));

    // In the image panel every writing command is available.
    harness.window.dispatch(Msg::SwitchActiveTo(right));
    harness.select_in(right, "notes.txt");
    for action in ["mkdir", "new-file", "rename", "move", "delete", "copy"] {
        assert!(harness.enabled(action), "{action} inside a writable image");
    }

    // F7 creates a folder.
    harness.window.panel(right).view().grab_focus();
    Harness::pump(Duration::from_millis(200));
    harness.press(&["F7"]);
    harness.wait("mkdir dialog", &|| {
        harness.window.operations().test_has_form()
    });
    Harness::pump(Duration::from_millis(500));
    let form = harness.window.operations().test_form().unwrap();
    let entry = descendants(form.upcast_ref())
        .into_iter()
        .find_map(|widget| widget.downcast::<gtk::Entry>().ok())
        .expect("name field");
    entry.set_text("New folder");
    harness.press(&["Return"]);
    harness.wait("folder listed", &|| {
        harness.names(right).contains(&"New folder".to_owned())
    });
    harness.wait_jobs_done();
    assert!(image_names(&image, "").contains(&"New folder".to_owned()));

    // The cursor follows the new folder once it is listed; then F2 renames
    // the copied file in place.
    harness.wait("cursor on the new folder", &|| {
        harness
            .window
            .panel(right)
            .selected_entry()
            .is_some_and(|entry| entry.name == "New folder")
    });
    // Focus first: the list puts its cursor back on the row it last focused.
    harness.window.panel(right).view().grab_focus();
    Harness::pump(Duration::from_millis(200));
    harness.select_in(right, "notes.txt");
    harness.press(&["F2"]);
    harness.wait("name editor", &|| {
        harness.window.panel(right).editing_name_cell().is_some()
    });
    let editor = harness.window.panel(right).editing_name_cell().unwrap();
    editor.set_text("Renamed notes.txt");
    harness.press(&["Return"]);

    // F8 deletes the folder (permanently: images have no trash).
    harness.wait("renamed listed", &|| {
        harness
            .names(right)
            .contains(&"Renamed notes.txt".to_owned())
    });
    harness.wait_jobs_done();
    let renamed = image_names(&image, "");
    assert!(renamed.contains(&"Renamed notes.txt".to_owned()));
    assert!(!renamed.contains(&"notes.txt".to_owned()));
    harness.window.panel(right).view().grab_focus();
    Harness::pump(Duration::from_millis(200));
    harness.select_in(right, "New folder");
    harness.press(&["F8"]);
    harness.wait("delete confirmation", &|| {
        harness.window.operations().test_has_alert()
    });
    harness.window.operations().test_confirm_delete();
    harness.wait_jobs_done();
    harness.wait("deletion listed", &|| {
        !harness.names(right).contains(&"New folder".to_owned())
    });

    // Read back: the file copied in and renamed, the rest as before.
    assert_eq!(
        image_names(&image, ""),
        ["Documents", "README.TXT", "Renamed notes.txt"]
    );
    let mut data = Vec::new();
    let mut reader = ArchiveVfs::default()
        .open_read(&harness.at("Renamed notes.txt"))
        .unwrap();
    std::io::Read::read_to_end(&mut reader, &mut data).unwrap();
    assert_eq!(data, b"notes copied into the floppy");
    assert_consistent(&image);
}

fn descendants(widget: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut all = vec![widget.clone()];
    let mut index = 0;
    while index < all.len() {
        let mut child = all[index].first_child();
        while let Some(current) = child {
            child = current.next_sibling();
            all.push(current);
        }
        index += 1;
    }
    all
}

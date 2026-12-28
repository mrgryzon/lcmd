//! GUI test of virtual hard disk images: Enter opens a dynamic VHD like a
//! folder, the partitions are listed as folders (writing commands refused
//! there), a FAT partition (writable) and a folder in it open, and F5 copies
//! a fragmented file out with the same content; QCOW2, VHDX and VMDK images
//! open the same way, and so do the ext4 partition of a QCOW2 image made by
//! mkfs.ext4 (with a link and a file copied out), exFAT volumes (bare, and in
//! a partition) and the Btrfs partition of a QCOW2 image made by mkfs.btrfs
//! (with a link, a subvolume and a compressed file copied out) and a bare
//! Btrfs volume image. The FAT partitions of a QCOW2 image, of a dynamic
//! VHD and of a VHDX image can be changed: F5 copies a file into them, F7
//! creates a folder and F8 deletes it; a bare exFAT volume image takes F5, F7, F2 and F8 too.
//! LVM2 logical volumes open like folders inside their physical volume's
//! folder; F5 copies a file into a FAT logical volume and F8 deletes one there.
//! A LUKS partition asks for its password first (then F5, F7 and F8 work in
//! it, encrypted); so does a `BitLocker` one
//! (its recovery key opens it too; then F5, F7 and F8 work in it, encrypted),
//! unless it is suspended (a clear key: it opens read-only), and
//! so does an encrypted QCOW2 image (whose files F3 then shows). Unpack and
//! Test of such images ask in the job's dialog, which also offers "Skip this volume".
//! An encrypted folder of an ext4 partition (fscrypt) asks for its passphrase
//! when entered, then lists its real names and F3 shows a decrypted file.
//! F3 and F5 on an NTFS file encrypted with EFS ask for a certificate file
//! and its password (a wrong one says so), then show or copy the file; F5's
//! dialog also offers to skip such files.
//! Ignored: run in its own process on an isolated X11 display.
#![allow(clippy::unused_self, dead_code)]

#[path = "../../../../lcmd-formats/tests/support/exfat_builder.rs"]
mod exfat_builder;
#[path = "../../../../lcmd-formats/tests/support/fat_builder.rs"]
pub(crate) mod fat_builder;
#[path = "../../../../lcmd-formats/tests/support/qcow2_builder.rs"]
mod qcow2_builder;
#[path = "../../../../lcmd-formats/tests/support/qcow2_check.rs"]
mod qcow2_check;
#[path = "../../../../lcmd-formats/tests/support/vdisk_builder.rs"]
mod vdisk_builder;
#[path = "../../../../lcmd-formats/tests/support/vhdx_vmdk_builder.rs"]
mod vhdx_vmdk_builder;

use std::{
    cell::RefCell,
    io::Read,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::location::ArchivePath;
use lcmd_core::{AppState, ConfigStore, LoadState, Location, Msg, Side, ViewerOpenIn};
use libadwaita::prelude::*;

use crate::window::{LcmdWindow, WindowOptions};

fn guide() -> Vec<u8> {
    (0..6000_u32)
        .map(|index| b"The guide inside the disk image.\n"[index as usize % 33])
        .collect()
}

struct Harness {
    window: LcmdWindow,
    image: PathBuf,
    right: PathBuf,
    _app: libadwaita::Application,
}

impl Harness {
    /// A dynamic VHD `machine.vhd` in the left panel.
    fn new(id: &str) -> Self {
        Self::with_image(id, "machine.vhd", |disk| {
            vdisk_builder::vhd_dynamic(disk, 64 * 1024).bytes
        })
    }

    /// The disk image `name`, made of the test disk by `image`, in the left
    /// panel.
    fn with_image(id: &str, name: &str, image: fn(&[u8]) -> Vec<u8>) -> Self {
        let volume = fat_builder::FatBuilder::floppy()
            .label("TEST DISK")
            .file("README.TXT", b"readme")
            .file("Documents/Guide with a long name.txt", &guide())
            .fragmented("Documents/Guide with a long name.txt")
            .file("Documents/OTHER.TXT", b"other")
            .build()
            .bytes;
        let mut ext4 = vec![0_u8; 64 * 1024];
        ext4[1080..1082].copy_from_slice(&[0x53, 0xEF]);
        ext4[1024 + 0x60] = 0x40;
        let disk = vdisk_builder::MbrDisk::new()
            .primary(0x01, 2048, &volume)
            .primary(0x83, 8192, &ext4)
            .build();
        Self::with_bytes(id, name, &image(&disk.bytes))
    }

    /// The disk image `name` with the content `bytes` in the left panel.
    fn with_bytes(id: &str, name: &str, bytes: &[u8]) -> Self {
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
        let path = left.join(name);
        std::fs::write(&path, bytes).unwrap();
        std::fs::create_dir_all(directory.join("config")).unwrap();
        let mut store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        // F3 shows files inside the window (where the tests look for them).
        store
            .set("viewer.open_in", ViewerOpenIn::WindowOverlay.as_str())
            .unwrap();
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
            image: path,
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
                .any(|entry| entry.name == name)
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

    /// A change to an image shows only when its job is done, which has the
    /// image synced to the disk (`sync_data`) two to four times: milliseconds
    /// each, but several seconds while other programs write a lot.
    fn wait(&self, what: &str, condition: &dyn Fn() -> bool) {
        self.wait_for(what, Duration::from_secs(60), condition);
    }

    /// Waits for the verdict on a password or certificate. The dialog checks
    /// it on a worker thread, which derives the key: `BitLocker` stretches the
    /// password with a million SHA-256 rounds, about a second in a debug build
    /// (sha2 is optimised in `Cargo.toml`; it was 4 s) and several times that
    /// when the host is busy, once for the wrong password and once for the
    /// right one. The UI stays responsive meanwhile; only the test waits.
    fn wait_unlock(&self, what: &str, condition: &dyn Fn() -> bool) {
        self.wait_for(what, Duration::from_secs(60), condition);
    }

    /// The condition may stop holding again (an image cannot be read while a
    /// job writes it), so it is not evaluated again once it has held.
    fn wait_for(&self, what: &str, timeout: Duration, condition: &dyn Fn() -> bool) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + timeout;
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

    /// Waits until the open form has the keyboard focus: a key sent before
    /// goes to the panel behind it, which a busy host makes likely.
    fn wait_form_focused(&self) {
        self.wait("form focused", &|| {
            self.window
                .operations()
                .test_form()
                .is_some_and(|form| form.is_mapped() && form.focus().is_some())
        });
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

    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .window
            .panel(Side::Left)
            .entries()
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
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

const PARTITION: &str = "Partition 1 – FAT12 – 1.41 MiB";

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn vhd_images_open_like_folders_and_f5_copies_a_file_out() {
    let harness = Harness::new("vdiskcopy");
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select("machine.vhd");
    // Enter on a VHD opens it like a folder: one folder per partition.
    harness.window.activate_selected();
    harness.wait("image root", &|| harness.loaded(&harness.at("")));
    let names = |harness: &Harness| {
        let mut names: Vec<String> = harness
            .window
            .panel(Side::Left)
            .entries()
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    assert_eq!(names(&harness), [PARTITION, "Partition 2 – ext4 – 64 KiB"]);
    harness.wait("policy info", &|| {
        harness.window.panel_fs_info(Side::Left).is_some()
    });
    // The partition list is read-only: nothing can be created, renamed or
    // deleted there.
    for action in ["mkdir", "rename", "move", "delete"] {
        assert!(!harness.enabled(action), "{action} inside a disk image");
    }
    assert!(harness.enabled("copy"));

    // Enter the FAT partition and a folder in it.
    harness.select(PARTITION);
    harness.window.activate_selected();
    harness.wait("partition", &|| harness.loaded(&harness.at(PARTITION)));
    assert_eq!(names(&harness), ["Documents", "README.TXT"]);
    harness.select("Documents");
    harness.window.activate_selected();
    let folder = format!("{PARTITION}/Documents");
    harness.wait("folder", &|| harness.loaded(&harness.at(&folder)));
    // The FAT partition of a dynamic VHD can be changed.
    harness.wait("policy info in the partition", &|| {
        harness.window.panel_fs_info(Side::Left).is_some() && harness.enabled("mkdir")
    });
    for action in ["mkdir", "rename", "move", "delete"] {
        assert!(harness.enabled(action), "{action} inside a partition");
    }
    // F5 copies the file under the cursor to the other panel.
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

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn qcow2_images_open_like_folders() {
    let harness = Harness::with_image("vdiskqcow2", "machine.qcow2", |disk| {
        qcow2_builder::Qcow2 {
            cluster_bits: 12,
            ..qcow2_builder::Qcow2::default()
        }
        .build(disk)
        .bytes
    });
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select("machine.qcow2");
    harness.window.activate_selected();
    harness.wait("image root", &|| harness.loaded(&harness.at("")));
    let names = |harness: &Harness| {
        let mut names: Vec<String> = harness
            .window
            .panel(Side::Left)
            .entries()
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    assert_eq!(names(&harness), [PARTITION, "Partition 2 – ext4 – 64 KiB"]);
    harness.wait("policy info", &|| {
        harness.window.panel_fs_info(Side::Left).is_some()
    });
    for action in ["mkdir", "rename", "move", "delete"] {
        assert!(!harness.enabled(action), "{action} inside a QCOW2 image");
    }
    harness.select(PARTITION);
    harness.window.activate_selected();
    harness.wait("partition", &|| harness.loaded(&harness.at(PARTITION)));
    assert_eq!(names(&harness), ["Documents", "README.TXT"]);
    harness.select("Documents");
    harness.window.activate_selected();
    let folder = format!("{PARTITION}/Documents");
    harness.wait("folder", &|| harness.loaded(&harness.at(&folder)));
    assert_eq!(names(&harness), ["Guide with a long name.txt", "OTHER.TXT"]);
}

/// Enter on the image `name` lists its partitions, which are read-only, and
/// the FAT partition opens.
fn opens_like_a_folder(harness: &Harness, name: &str) {
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select(name);
    harness.window.activate_selected();
    harness.wait("image root", &|| harness.loaded(&harness.at("")));
    assert_eq!(
        harness.names(),
        [PARTITION, "Partition 2 – ext4 – 64 KiB"],
        "{name}"
    );
    harness.wait("policy info", &|| {
        harness.window.panel_fs_info(Side::Left).is_some()
    });
    for action in ["mkdir", "rename", "move", "delete"] {
        assert!(!harness.enabled(action), "{action} inside {name}");
    }
    harness.select(PARTITION);
    harness.window.activate_selected();
    harness.wait("partition", &|| harness.loaded(&harness.at(PARTITION)));
    assert_eq!(harness.names(), ["Documents", "README.TXT"], "{name}");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn vhdx_images_open_like_folders() {
    let harness = Harness::with_image("vdiskvhdx", "machine.vhdx", |disk| {
        vhdx_vmdk_builder::vhdx(disk, 1 << 20, false).bytes
    });
    opens_like_a_folder(&harness, "machine.vhdx");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn vmdk_images_open_like_folders() {
    let harness = Harness::with_image("vdiskvmdk", "machine.vmdk", |disk| {
        vhdx_vmdk_builder::vmdk_sparse(disk, &vhdx_vmdk_builder::VmdkOptions::default()).bytes
    });
    opens_like_a_folder(&harness, "machine.vmdk");
}

/// The fixture `ext4-gpt.qcow2` of lcmd-core (a GPT disk as QCOW2 with an ext4
/// partition made by mkfs.ext4 -d; see its README), decompressed.
fn ext4_image() -> Vec<u8> {
    let compressed: &[u8] =
        include_bytes!("../../../../lcmd-formats/tests/fixtures/vdisk/ext4-gpt.qcow2.zst");
    let mut bytes = Vec::new();
    lcmd_core::vfs::archive::Codec::Zstd
        .decoder(Box::new(std::io::Cursor::new(compressed)))
        .unwrap()
        .read_to_end(&mut bytes)
        .unwrap();
    bytes
}

const EXT4_PARTITION: &str = "linux – ext4 – 2 MiB";

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn ext4_partitions_open_like_folders() {
    let harness = Harness::with_bytes("vdiskext4", "linux.qcow2", &ext4_image());
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select("linux.qcow2");
    harness.window.activate_selected();
    harness.wait("image root", &|| harness.loaded(&harness.at("")));
    let names = |harness: &Harness| {
        let mut names: Vec<String> = harness
            .window
            .panel(Side::Left)
            .entries()
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    assert_eq!(names(&harness), [EXT4_PARTITION]);
    harness.select(EXT4_PARTITION);
    harness.window.activate_selected();
    harness.wait("partition", &|| harness.loaded(&harness.at(EXT4_PARTITION)));
    let listed = names(&harness);
    for name in [
        "nested",
        "readme.txt",
        "link",
        "Grüße – ünïcödé.txt",
        "lost+found",
    ] {
        assert!(
            listed.iter().any(|listed| listed == name),
            "{name} in {listed:?}"
        );
    }
    // The link is listed as a link to a file inside the volume.
    let entries = harness.window.panel(Side::Left).entries();
    let link = entries.iter().find(|entry| entry.name == "link").unwrap();
    assert!(
        matches!(
            &link.kind,
            lcmd_core::EntryKind::Symlink { broken: false, .. }
        ),
        "{:?}",
        link.kind
    );
    for action in ["mkdir", "rename", "move", "delete"] {
        assert!(
            !harness.enabled(action),
            "{action} inside an ext4 partition"
        );
    }
    harness.select("nested");
    harness.window.activate_selected();
    let folder = format!("{EXT4_PARTITION}/nested");
    harness.wait("folder", &|| harness.loaded(&harness.at(&folder)));
    assert_eq!(names(&harness), ["deeper", "numbers.txt"]);
    // F5 copies a file out with the same content.
    harness.select("numbers.txt");
    harness.window.panel(Side::Left).view().grab_focus();
    Harness::pump(Duration::from_millis(200));
    harness.press(&["F5"]);
    harness.wait("copy dialog", &|| {
        harness.window.operations().test_has_form()
    });
    Harness::pump(Duration::from_millis(500));
    harness.press(&["Return"]);
    let numbers: Vec<u8> = (1..=1100)
        .flat_map(|n| format!("{n:05} {}\n", ".".repeat(60)).into_bytes())
        .collect();
    let copied = harness.right.join("numbers.txt");
    harness.wait("copied file", &|| {
        std::fs::read(&copied).is_ok_and(|data| data == numbers)
    });
}

fn exfat_volume() -> Vec<u8> {
    exfat_builder::ExFatBuilder::new()
        .label("Camera")
        .file("README.TXT", b"readme")
        .file("DCIM/Guide with a long name.txt", &guide())
        .fragmented("DCIM/Guide with a long name.txt")
        .file("DCIM/Contiguous.bin", b"contiguous")
        .no_fat_chain("DCIM/Contiguous.bin")
        .build()
        .bytes
}

/// Enter opens a bare exFAT volume image (an SD card dump, which can be
/// changed), a folder in it, and an exFAT partition of a disk image; F5 copies
/// a fragmented file out.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn exfat_images_open_like_folders() {
    let harness = Harness::with_bytes("vdiskexfat", "card.img", &exfat_volume());
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select("card.img");
    harness.window.activate_selected();
    harness.wait("image root", &|| harness.loaded(&harness.at("")));
    assert_eq!(harness.names(), ["DCIM", "README.TXT"]);
    harness.wait("policy info", &|| {
        harness.window.panel_fs_info(Side::Left).is_some()
    });
    harness.select("README.TXT");
    harness.wait("mkdir enabled", &|| harness.enabled("mkdir"));
    for action in ["mkdir", "rename", "move", "delete"] {
        assert!(harness.enabled(action), "{action} inside an exFAT image");
    }
    harness.select("DCIM");
    harness.window.activate_selected();
    harness.wait("folder", &|| harness.loaded(&harness.at("DCIM")));
    assert_eq!(
        harness.names(),
        ["Contiguous.bin", "Guide with a long name.txt"]
    );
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

    // An exFAT partition of a disk image next to it.
    let disk = vdisk_builder::MbrDisk::new()
        .primary(0x07, 2048, &exfat_volume())
        .build();
    let image = harness.image.with_file_name("disk.img");
    std::fs::write(&image, &disk.bytes).unwrap();
    let partition = "Partition 1 – exFAT – 1 MiB";
    let inside = |inner: &str| Location::Archive {
        container: Box::new(Location::local(&image)),
        inner: ArchivePath(inner.into()),
    };
    harness.window.dispatch(Msg::Navigate(inside(partition)));
    harness.wait("partition", &|| {
        let state = harness.window.state_snapshot();
        let tab = state.panel(Side::Left).active_tab();
        tab.location == inside(partition) && matches!(tab.load, LoadState::Loaded { .. })
    });
    assert_eq!(harness.names(), ["DCIM", "README.TXT"]);
}

/// The fixture `name` of lcmd-core's `tests/fixtures/vdisk` (made by real
/// tools; see its README), decompressed.
fn fixture(compressed: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    lcmd_core::vfs::archive::Codec::Zstd
        .decoder(Box::new(std::io::Cursor::new(compressed.to_vec())))
        .unwrap()
        .read_to_end(&mut bytes)
        .unwrap();
    bytes
}

const BTRFS_PARTITION: &str = "linux – Btrfs – 128 MiB";

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn btrfs_partitions_open_like_folders() {
    let image = fixture(include_bytes!(
        "../../../../lcmd-formats/tests/fixtures/vdisk/btrfs-gpt.qcow2.zst"
    ));
    let harness = Harness::with_bytes("vdiskbtrfs", "linux.qcow2", &image);
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select("linux.qcow2");
    harness.window.activate_selected();
    harness.wait("image root", &|| harness.loaded(&harness.at("")));
    assert_eq!(harness.names(), [BTRFS_PARTITION]);
    harness.select(BTRFS_PARTITION);
    harness.window.activate_selected();
    harness.wait("partition", &|| {
        harness.loaded(&harness.at(BTRFS_PARTITION))
    });
    let listed = harness.names();
    for name in ["nested", "readme.txt", "link", "sub", "Grüße – ünïcödé.txt"] {
        assert!(
            listed.iter().any(|listed| listed == name),
            "{name} in {listed:?}"
        );
    }
    // The link is listed as a link to a file inside the volume.
    let entries = harness.window.panel(Side::Left).entries();
    let link = entries.iter().find(|entry| entry.name == "link").unwrap();
    assert!(
        matches!(
            &link.kind,
            lcmd_core::EntryKind::Symlink { broken: false, .. }
        ),
        "{:?}",
        link.kind
    );
    for action in ["mkdir", "rename", "move", "delete"] {
        assert!(
            !harness.enabled(action),
            "{action} inside a Btrfs partition"
        );
    }
    // The subvolume opens like a folder.
    harness.select("sub");
    harness.window.activate_selected();
    let subvolume = format!("{BTRFS_PARTITION}/sub");
    harness.wait("subvolume", &|| harness.loaded(&harness.at(&subvolume)));
    assert_eq!(harness.names(), ["inner"]);
    let folder = format!("{BTRFS_PARTITION}/nested");
    harness.window.dispatch(Msg::Navigate(harness.at(&folder)));
    harness.wait("folder", &|| harness.loaded(&harness.at(&folder)));
    assert_eq!(harness.names(), ["deeper", "numbers.txt"]);
    // F5 copies a file of several extents out with the same content.
    harness.select("numbers.txt");
    harness.window.panel(Side::Left).view().grab_focus();
    Harness::pump(Duration::from_millis(200));
    harness.press(&["F5"]);
    harness.wait("copy dialog", &|| {
        harness.window.operations().test_has_form()
    });
    Harness::pump(Duration::from_millis(500));
    harness.press(&["Return"]);
    let numbers: Vec<u8> = (1..=3000)
        .flat_map(|n| format!("{n:05} {}\n", ".".repeat(60)).into_bytes())
        .collect();
    let copied = harness.right.join("numbers.txt");
    harness.wait("copied file", &|| {
        std::fs::read(&copied).is_ok_and(|data| data == numbers)
    });
}

/// Enter opens a bare Btrfs volume image (no partition table) and its
/// subvolume.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn bare_btrfs_images_open_like_folders() {
    let image = fixture(include_bytes!(
        "../../../../lcmd-formats/tests/fixtures/vdisk/btrfs-bare.img.zst"
    ));
    let harness = Harness::with_bytes("vdiskbtrfsbare", "volume.img", &image);
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select("volume.img");
    harness.window.activate_selected();
    harness.wait("image root", &|| harness.loaded(&harness.at("")));
    let listed = harness.names();
    for name in ["nested", "readme.txt", "link", "sub"] {
        assert!(
            listed.iter().any(|listed| listed == name),
            "{name} in {listed:?}"
        );
    }
    harness.select("sub");
    harness.window.activate_selected();
    harness.wait("subvolume", &|| harness.loaded(&harness.at("sub")));
    assert_eq!(harness.names(), ["inner"]);
}

const LVM_GROUP: &str = "Partition 2 – LVM2 (vg0)";
const LVM_ROOT: &str = "root – ext4 – 1 MiB";
const LVM_DATA: &str = "data – FAT12 – 512 KiB";

/// Enter opens a partition holding an LVM2 physical volume: it lists the
/// group's logical volumes (read-only), and a logical volume opens like a
/// folder of its file system: ext4 read-only, F5 copies a file out of it;
/// FAT writable, F5 copies a file into it and F8 deletes one.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn lvm_logical_volumes_open_like_folders() {
    let image = fixture(include_bytes!(
        "../../../../lcmd-formats/tests/fixtures/vdisk/lvm-gpt.img.zst"
    ));
    let harness = Harness::with_bytes("vdisklvm", "lvm.img", &image);
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select("lvm.img");
    harness.window.activate_selected();
    harness.wait("image root", &|| harness.loaded(&harness.at("")));
    assert_eq!(
        harness.names(),
        ["Partition 1 – FAT12 – 512 KiB", LVM_GROUP]
    );
    harness.select(LVM_GROUP);
    harness.window.activate_selected();
    harness.wait("volume group", &|| harness.loaded(&harness.at(LVM_GROUP)));
    assert_eq!(
        harness.names(),
        [
            "data – FAT12 – 512 KiB",
            "pool – thin-pool – 64 KiB",
            LVM_ROOT
        ]
    );
    for action in ["mkdir", "rename", "delete"] {
        assert!(!harness.enabled(action), "{action} in a volume group");
    }
    // A thin pool shows why it cannot be opened: it holds no files.
    let panel = harness.window.panel(Side::Left);
    harness.select("pool – thin-pool – 64 KiB");
    harness.window.activate_selected();
    harness.wait("details page", &|| panel.diagnosis_page_state().is_some());
    let (_, rows, _) = panel.diagnosis_page_state().unwrap();
    let volume = rows.iter().find(|(row, _)| row == "volume");
    assert!(
        volume.is_some_and(|(_, value)| value.contains("pool") && value.contains("vg0")),
        "{rows:?}"
    );
    assert!(
        rows.iter().any(|(_, value)| value == "thin-pool"),
        "{rows:?}"
    );
    let root = format!("{LVM_GROUP}/{LVM_ROOT}");
    harness.window.dispatch(Msg::Navigate(harness.at(&root)));
    harness.wait("logical volume", &|| harness.loaded(&harness.at(&root)));
    let listed = harness.names();
    for name in ["Docs", "README.TXT"] {
        assert!(
            listed.iter().any(|listed| listed == name),
            "{name} in {listed:?}"
        );
    }
    for action in ["mkdir", "rename", "delete"] {
        assert!(!harness.enabled(action), "{action} in a logical volume");
    }
    // F5 copies a file out of the logical volume.
    harness.select("README.TXT");
    harness.window.panel(Side::Left).view().grab_focus();
    Harness::pump(Duration::from_millis(200));
    harness.press(&["F5"]);
    harness.wait("copy dialog", &|| {
        harness.window.operations().test_has_form()
    });
    Harness::pump(Duration::from_millis(500));
    harness.press(&["Return"]);
    let copied = harness.right.join("README.TXT");
    harness.wait("copied file", &|| {
        std::fs::read(&copied).is_ok_and(|data| data == b"hello from LVM\n")
    });

    fat_logical_volume_takes_f5_and_f8(&harness);
}

/// In the image of [`lvm_logical_volumes_open_like_folders`] (README.TXT
/// copied out into the right panel): the FAT logical volume can be changed,
/// F5 copies the file into it from the right panel and F8 deletes its own
/// file.
fn fat_logical_volume_takes_f5_and_f8(harness: &Harness) {
    let data = format!("{LVM_GROUP}/{LVM_DATA}");
    harness.window.dispatch(Msg::Navigate(harness.at(&data)));
    harness.wait("FAT logical volume", &|| harness.loaded(&harness.at(&data)));
    harness.wait("policy info", &|| {
        harness.window.panel_fs_info(Side::Left).is_some()
    });
    harness.select("DATA.TXT");
    harness.wait("mkdir enabled", &|| harness.enabled("mkdir"));
    for action in ["mkdir", "rename", "delete", "copy"] {
        assert!(harness.enabled(action), "{action} in a FAT logical volume");
    }
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    harness.window.dispatch(Msg::Refresh);
    harness.wait("copied file listed", &|| {
        harness
            .window
            .panel(Side::Right)
            .entries()
            .iter()
            .any(|entry| entry.name == "README.TXT")
    });
    harness.select_in(Side::Right, "README.TXT");
    harness.window.panel(Side::Right).view().grab_focus();
    Harness::pump(Duration::from_millis(200));
    harness.press(&["F5"]);
    harness.wait("copy dialog into the volume", &|| {
        harness.window.operations().test_has_form()
    });
    Harness::pump(Duration::from_millis(500));
    harness.press(&["Return"]);
    let image = harness.image.clone();
    harness.wait("copied into the logical volume", &|| {
        image_lists(&image, &data, "README.TXT") == Some(true)
    });
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.wait("volume panel refreshed", &|| {
        harness.names().contains(&"README.TXT".to_owned())
    });
    harness.window.panel(Side::Left).view().grab_focus();
    Harness::pump(Duration::from_millis(200));
    harness.select("DATA.TXT");
    harness.press(&["F8"]);
    harness.wait("delete confirmation", &|| {
        harness.window.operations().test_has_alert()
    });
    harness.window.operations().test_confirm_delete();
    harness.wait_jobs_done();
    assert_eq!(image_names(&image, &data), ["README.TXT"]);
    let mut read = Vec::new();
    lcmd_core::Vfs::open_read(
        &lcmd_core::vfs::ArchiveVfs::default(),
        &harness.at(&format!("{data}/README.TXT")),
    )
    .unwrap()
    .read_to_end(&mut read)
    .unwrap();
    assert_eq!(read, b"hello from LVM\n");
}

const NTFS_PARTITION: &str = "windows – NTFS – 2 MiB";

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn ntfs_partitions_open_like_folders() {
    let harness = Harness::with_bytes(
        "vdiskntfs",
        "windows.qcow2",
        &fixture(include_bytes!(
            "../../../../lcmd-formats/tests/fixtures/vdisk/ntfs-gpt.qcow2.zst"
        )),
    );
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select("windows.qcow2");
    harness.window.activate_selected();
    harness.wait("image root", &|| harness.loaded(&harness.at("")));
    assert_eq!(harness.names(), [NTFS_PARTITION]);
    harness.select(NTFS_PARTITION);
    harness.window.activate_selected();
    harness.wait("partition", &|| harness.loaded(&harness.at(NTFS_PARTITION)));
    let entries = harness.window.panel(Side::Left).entries();
    let listed: Vec<String> = entries
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect();
    for name in [
        "Docs",
        "readme.txt",
        "Zażółć gęślą jaźń.txt",
        "link to numbers",
    ] {
        assert!(
            listed.iter().any(|listed| listed == name),
            "{name} in {listed:?}"
        );
    }
    // System files are not listed.
    assert!(
        !listed.iter().any(|name| name.starts_with('$')),
        "{listed:?}"
    );
    // The hidden attribute hides.
    let hidden = entries
        .iter()
        .find(|entry| entry.name == "hidden.txt")
        .map(|entry| entry.attrs.hidden);
    assert_ne!(hidden, Some(false), "hidden.txt in {listed:?}");
    for action in ["mkdir", "rename", "move", "delete"] {
        assert!(
            !harness.enabled(action),
            "{action} inside an NTFS partition"
        );
    }
    harness.select("Docs");
    harness.window.activate_selected();
    let folder = format!("{NTFS_PARTITION}/Docs");
    harness.wait("folder", &|| harness.loaded(&harness.at(&folder)));
    let mut docs = harness.names();
    docs.sort();
    assert_eq!(docs, ["Nested", "numbers.txt", "readme link.txt"]);
    // F5 copies a file out with the same content.
    harness.select("numbers.txt");
    harness.window.panel(Side::Left).view().grab_focus();
    Harness::pump(Duration::from_millis(200));
    harness.press(&["F5"]);
    harness.wait("copy dialog", &|| {
        harness.window.operations().test_has_form()
    });
    Harness::pump(Duration::from_millis(500));
    harness.press(&["Return"]);
    let numbers: Vec<u8> = (1..=1200)
        .flat_map(|n| format!("{n:05} {}\n", ".".repeat(52)).into_bytes())
        .collect();
    let copied = harness.right.join("numbers.txt");
    harness.wait("copied file", &|| {
        std::fs::read(&copied).is_ok_and(|data| data == numbers)
    });
}

/// The names in the folder `inner` of `image`, read back from the file (a
/// fresh file system: no cached index). An error while a job is still
/// writing the image ("archive changed while indexing") is returned, so that
/// polls wait instead of failing.
fn try_image_names(
    image: &std::path::Path,
    inner: &str,
) -> Result<Vec<String>, lcmd_core::VfsError> {
    try_image_names_unlocked(image, inner, None)
}

/// [`try_image_names`] with the encrypted folder `locked` (the first part of
/// `inner`) unlocked with `password` first, when one is given.
fn try_image_names_unlocked(
    image: &std::path::Path,
    inner: &str,
    password: Option<&str>,
) -> Result<Vec<String>, lcmd_core::VfsError> {
    thread_local! {
        static KEYED: lcmd_core::vfs::ArchiveVfs = lcmd_core::vfs::ArchiveVfs::default();
    }
    match password {
        None => names_in(&lcmd_core::vfs::ArchiveVfs::default(), image, inner, None),
        // One file system for every check, which keeps the unlocked key
        // (a BitLocker password is stretched a million times per unlock).
        Some(_) => KEYED.with(|vfs| names_in(vfs, image, inner, password)),
    }
}

/// [`try_image_names_unlocked`] through `vfs`.
fn names_in(
    vfs: &lcmd_core::vfs::ArchiveVfs,
    image: &std::path::Path,
    inner: &str,
    password: Option<&str>,
) -> Result<Vec<String>, lcmd_core::VfsError> {
    use lcmd_core::Vfs;
    if let Some(password) = password {
        let at = |inner: &str| Location::Archive {
            container: Box::new(Location::local(image)),
            inner: ArchivePath(inner.into()),
        };
        vfs.read_dir(&at(""), &lcmd_core::CancelToken::default(), &mut |_| {})?;
        let locked = inner.split('/').next().unwrap_or(inner);
        vfs.check_password(
            &at(locked),
            &lcmd_core::Password::new(password),
            &lcmd_core::CancelToken::default(),
        )?;
    }
    let mut names = Vec::new();
    vfs.read_dir(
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
    )?;
    names.sort();
    Ok(names)
}

/// [`try_image_names`] of an image no job writes any more.
fn image_names(image: &std::path::Path, inner: &str) -> Vec<String> {
    try_image_names(image, inner).unwrap()
}

/// Whether the folder `inner` of `image` lists `name`; `None` while the image
/// is being written (it cannot be read consistently yet).
fn image_lists(image: &std::path::Path, inner: &str, name: &str) -> Option<bool> {
    image_lists_unlocked(image, inner, name, None)
}

/// [`image_lists`] with the encrypted folder of `inner` unlocked with
/// `password`, when one is given.
fn image_lists_unlocked(
    image: &std::path::Path,
    inner: &str,
    name: &str,
    password: Option<&str>,
) -> Option<bool> {
    try_image_names_unlocked(image, inner, password)
        .ok()
        .map(|names| names.iter().any(|listed| listed == name))
}

/// F5 copies a file into the FAT partition of a QCOW2 image, F7 creates a
/// folder there and F8 deletes it; the image stays a consistent QCOW2 image.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn fat_partitions_of_qcow2_images_take_f5_f7_and_f8() {
    // Made by qemu-img (with a refcount table, which images of the test
    // builder lack).
    let qcow2 = fixture(include_bytes!(
        "../../../../lcmd-formats/tests/fixtures/vdisk/qcow2-v3.qcow2.zst"
    ));
    let image = fat_partition_takes_f5_f7_and_f8("vdiskwrite", "machine.qcow2", &qcow2);
    let check = qcow2_check::check(&std::fs::read(&image).unwrap());
    assert_eq!(check, qcow2_check::Check::default());
}

/// The same in the FAT partition of a dynamic VHD (the raw disk of the QCOW2
/// image above in 4 KiB blocks, blocks of zeros left out): the copied file
/// and the folder need new blocks, appended before the footer, which moves
/// to the new end; its copy at the start stays.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn fat_partitions_of_dynamic_vhds_take_f5_f7_and_f8() {
    let raw = fixture(include_bytes!(
        "../../../../lcmd-formats/tests/fixtures/vdisk/qcow2-mbr.img.zst"
    ));
    let vhd = vdisk_builder::vhd_dynamic(&raw, 4096).bytes;
    let image = fat_partition_takes_f5_f7_and_f8("vdiskvhdwrite", "machine.vhd", &vhd);
    let after = std::fs::read(&image).unwrap();
    assert!(after.len() > vhd.len(), "new blocks");
    assert_eq!(after[..512], vhd[..512]);
    assert_eq!(after[after.len() - 512..], vhd[vhd.len() - 512..]);
}

/// The same in the FAT partition of a dynamic VHDX image made by qemu-img
/// (1 MiB blocks): both headers get new write GUIDs and sequence numbers
/// before the first change, and the image reads back.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn fat_partitions_of_vhdx_images_take_f5_f7_and_f8() {
    let vhdx = fixture(include_bytes!(
        "../../../../lcmd-formats/tests/fixtures/vdisk/qcow2-mbr.vhdx.zst"
    ));
    let image = fat_partition_takes_f5_f7_and_f8("vdiskvhdxwrite", "machine.vhdx", &vhdx);
    let after = std::fs::read(&image).unwrap();
    assert!(after.len() >= vhdx.len());
    for header in [64 << 10, 128 << 10] {
        let sequence =
            |bytes: &[u8]| u64::from_le_bytes(bytes[header + 8..header + 16].try_into().unwrap());
        assert!(sequence(&after) > sequence(&vhdx), "header at {header}");
        assert_ne!(
            after[header + 16..header + 48],
            vhdx[header + 16..header + 48]
        );
    }
}

/// Opens the image `name` (`bytes`) in the left panel, then F5 copies a file
/// into its FAT partition, F7 creates a folder there and F8 deletes it; the
/// files read back. Returns the image's path.
fn fat_partition_takes_f5_f7_and_f8(id: &str, name: &str, bytes: &[u8]) -> PathBuf {
    partition_takes_f5_f7_and_f8(id, name, bytes, "FAT12", None)
}

/// [`fat_partition_takes_f5_f7_and_f8`] for the partition whose folder name
/// contains `kind`, unlocked with `password` (asked when it is entered) if
/// one is given.
#[allow(clippy::too_many_lines)]
fn partition_takes_f5_f7_and_f8(
    id: &str,
    name: &str,
    bytes: &[u8],
    kind: &str,
    password: Option<&str>,
) -> PathBuf {
    let harness = Harness::with_bytes(id, name, bytes);
    let image = harness.image.clone();
    std::fs::write(
        harness.right.join("notes.txt"),
        b"notes copied into the disk",
    )
    .unwrap();
    let names = |side: Side| {
        let mut names: Vec<String> = harness
            .window
            .panel(side)
            .entries()
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    harness.window.dispatch(Msg::Refresh);
    harness.wait("notes listed", &|| {
        names(Side::Right).contains(&"notes.txt".to_owned())
    });

    // Open the FAT partition in the left panel.
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select(name);
    harness.window.activate_selected();
    harness.wait("image root", &|| harness.loaded(&harness.at("")));
    let partition = names(Side::Left)
        .into_iter()
        .find(|name| name.contains(kind))
        .expect("a FAT partition");
    let partition = partition.as_str();
    harness.select(partition);
    harness.window.activate_selected();
    if let Some(password) = password {
        let dialog = wait_password_dialog(&harness);
        type_password(&dialog, password);
        harness.wait_unlock("dialog closed", &|| password_dialog(&harness).is_none());
    }
    harness.wait("partition", &|| harness.loaded(&harness.at(partition)));
    harness.wait("policy info", &|| {
        harness.window.panel_fs_info(Side::Left).is_some()
    });
    let mut expected = names(Side::Left);
    expected.push("notes.txt".to_owned());
    expected.sort();
    harness.select("README.TXT");
    let denial = || {
        harness
            .window
            .action_denial("mkdir")
            .map(|denial| denial.reason)
    };
    harness.wait(&format!("mkdir enabled ({:?})", denial()), &|| {
        harness.enabled("mkdir")
    });
    for action in ["mkdir", "new-file", "rename", "move", "delete", "copy"] {
        assert!(harness.enabled(action), "{action} in a FAT partition");
    }

    // F5 from the right panel copies a file into the partition.
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    harness.select_in(Side::Right, "notes.txt");
    harness.window.panel(Side::Right).view().grab_focus();
    Harness::pump(Duration::from_millis(200));
    harness.press(&["F5"]);
    harness.wait("copy dialog", &|| {
        harness.window.operations().test_has_form()
    });
    harness.wait_form_focused();
    Harness::pump(Duration::from_millis(500));
    harness.press(&["Return"]);
    harness.wait("copied into the partition", &|| {
        image_lists_unlocked(&image, partition, "notes.txt", password) == Some(true)
    });
    harness.wait("partition panel refreshed", &|| {
        names(Side::Left).contains(&"notes.txt".to_owned())
    });

    // F7 creates a folder.
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.window.panel(Side::Left).view().grab_focus();
    Harness::pump(Duration::from_millis(200));
    harness.press(&["F7"]);
    harness.wait("mkdir dialog", &|| {
        harness.window.operations().test_has_form()
    });
    harness.wait_form_focused();
    Harness::pump(Duration::from_millis(500));
    let form = harness.window.operations().test_form().unwrap();
    let entry = descendants(form.upcast_ref())
        .into_iter()
        .find_map(|widget| widget.downcast::<gtk::Entry>().ok())
        .expect("name field");
    entry.set_text("New folder");
    harness.press(&["Return"]);
    harness.wait("folder in the partition", &|| {
        image_lists_unlocked(&image, partition, "New folder", password) == Some(true)
    });
    harness.wait("folder listed", &|| {
        names(Side::Left).contains(&"New folder".to_owned())
    });

    // F8 deletes it (permanently: images have no trash).
    harness.window.panel(Side::Left).view().grab_focus();
    Harness::pump(Duration::from_millis(200));
    harness.select("New folder");
    harness.press(&["F8"]);
    harness.wait("delete confirmation", &|| {
        harness.window.operations().test_has_alert()
    });
    harness.window.operations().test_confirm_delete();
    harness.wait_jobs_done();
    harness.wait("deletion listed", &|| {
        !names(Side::Left).contains(&"New folder".to_owned())
    });

    // Read back: the copied file, the rest as before, a consistent image.
    assert_eq!(
        try_image_names_unlocked(&image, partition, password).unwrap(),
        expected
    );
    let vfs = lcmd_core::vfs::ArchiveVfs::default();
    if let Some(password) = password {
        let _ = lcmd_core::Vfs::read_dir(
            &vfs,
            &harness.at(""),
            &lcmd_core::CancelToken::default(),
            &mut |_| {},
        );
        vfs.check_password(
            &harness.at(partition),
            &lcmd_core::Password::new(password),
            &lcmd_core::CancelToken::default(),
        )
        .unwrap();
    }
    let mut data = Vec::new();
    lcmd_core::Vfs::open_read(&vfs, &harness.at(&format!("{partition}/notes.txt")))
        .unwrap()
        .read_to_end(&mut data)
        .unwrap();
    assert_eq!(data, b"notes copied into the disk");
    image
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

/// A disk whose partitions cannot be browsed: an ext4 volume that uses
/// Lustre's `dirdata`, an F2FS volume (recognised only) and one of unknown
/// bytes.
fn unsupported_disk() -> Vec<u8> {
    let mut ext4 = vec![0_u8; 2 << 20];
    let sb = 1024;
    let put32 = |volume: &mut Vec<u8>, at: usize, value: u32| {
        volume[sb + at..sb + at + 4].copy_from_slice(&value.to_le_bytes());
    };
    put32(&mut ext4, 0x00, 128);
    put32(&mut ext4, 0x04, 512);
    put32(&mut ext4, 0x14, 1);
    put32(&mut ext4, 0x18, 1);
    put32(&mut ext4, 0x20, 8192);
    put32(&mut ext4, 0x28, 128);
    put32(&mut ext4, 0x4C, 1);
    put32(&mut ext4, 0x54, 11);
    // dirdata (Lustre's folder data): not read.
    put32(&mut ext4, 0x60, 0x2 | 0x40 | 0x1000);
    ext4[sb + 0x38..sb + 0x3A].copy_from_slice(&0xEF53_u16.to_le_bytes());
    ext4[sb + 0x58..sb + 0x5A].copy_from_slice(&256_u16.to_le_bytes());
    let mut f2fs = vec![0_u8; 1 << 20];
    f2fs[1024..1028].copy_from_slice(&[0x10, 0x20, 0xF5, 0xF2]);
    f2fs[1028..1030].copy_from_slice(&1_u16.to_le_bytes());
    f2fs[1030..1032].copy_from_slice(&15_u16.to_le_bytes());
    let unknown: Vec<u8> = (0..(1_u32 << 20)).map(|i| (i * 7 % 251) as u8).collect();
    vdisk_builder::MbrDisk::new()
        .primary(0x83, 2048, &ext4)
        .primary(0x83, 8192, &f2fs)
        .primary(0x83, 16384, &unknown)
        .build()
        .bytes
}

const DIRDATA_PARTITION: &str = "Partition 1 – ext4 – 2 MiB";

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn partitions_that_cannot_be_browsed_show_their_details() {
    let harness = Harness::with_bytes("vdiskdetails", "odd.img", &unsupported_disk());
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select("odd.img");
    harness.window.activate_selected();
    harness.wait("image root", &|| harness.loaded(&harness.at("")));
    let panel = harness.window.panel(Side::Left);
    assert!(panel.diagnosis_page_state().is_none());
    // The ext4 volume with Lustre's folder data: the feature and its raw
    // value.
    harness.select(DIRDATA_PARTITION);
    harness.window.activate_selected();
    harness.wait("details page", &|| panel.diagnosis_page_state().is_some());
    let (title, rows, retry) = panel.diagnosis_page_state().unwrap();
    assert_eq!(title, "ext4 features not supported");
    let row = |name: &str| {
        rows.iter()
            .find(|(row, _)| row == name)
            .unwrap_or_else(|| panic!("no row {name} in {rows:?}"))
            .1
            .clone()
    };
    assert_eq!(row("item-dirdata"), "0x1000");
    assert!(row("fact-incompatible-features").contains("dirdata"));
    assert_eq!(row("name"), "ext4");
    assert_eq!(row("number"), "1 (MBR)");
    assert_eq!(row("format"), "Raw disk image");
    assert!(!retry, "Retry is hidden for a deterministic refusal");
    // LCMD_DETAILS_SHOTS=DIR also writes light and dark screenshots of the page.
    if let Some(directory) = std::env::var_os("LCMD_DETAILS_SHOTS") {
        for (scheme, name) in [
            (libadwaita::ColorScheme::ForceLight, "details-light"),
            (libadwaita::ColorScheme::ForceDark, "details-dark"),
        ] {
            libadwaita::StyleManager::default().set_color_scheme(scheme);
            Harness::pump(Duration::from_millis(500));
            crate::devtools::window_texture(&harness.window)
                .unwrap()
                .save_to_png(PathBuf::from(&directory).join(format!("{name}.png")))
                .unwrap();
        }
        libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::Default);
    }
    // Copy details puts the plain-text report on the clipboard.
    panel.diagnosis_copy_button().emit_clicked();
    let copied = Rc::new(RefCell::new(None));
    let sink = copied.clone();
    gtk::gdk::Display::default()
        .unwrap()
        .clipboard()
        .read_text_async(None::<&gio::Cancellable>, move |text| {
            *sink.borrow_mut() = Some(text);
        });
    harness.wait("clipboard", &|| copied.borrow().is_some());
    let report = copied
        .borrow_mut()
        .take()
        .unwrap()
        .unwrap()
        .unwrap()
        .to_string();
    assert!(report.contains("- dirdata: 0x1000"), "{report}");
    assert!(
        report.contains("File system: ext4 (driver ext)"),
        "{report}"
    );
    assert!(report.contains("Partition: 1 (MBR)"), "{report}");
    assert!(report.contains("lcmd "), "{report}");
    // Backspace leaves the partition as usual.
    harness.window.panel(Side::Left).view().grab_focus();
    harness.press(&["BackSpace"]);
    harness.wait("image root again", &|| harness.loaded(&harness.at("")));
    assert!(panel.diagnosis_page_state().is_none());
    // F2FS: recognised, not supported.
    harness.select("Partition 2 – F2FS – 1 MiB");
    harness.window.activate_selected();
    harness.wait("f2fs page", &|| panel.diagnosis_page_state().is_some());
    let (title, rows, _) = panel.diagnosis_page_state().unwrap();
    assert_eq!(title, "F2FS is not supported yet");
    assert!(rows.iter().any(|(name, value)| {
        name == "signature-0" && value.contains("F2FS") && value.contains("10 20 F5 F2")
    }));
    // Left leaves it too (the key controller of the panel, with focus on it).
    harness.window.panel(Side::Left).view().grab_focus();
    harness.press(&["Left"]);
    harness.wait("image root after left", &|| {
        harness.loaded(&harness.at("")) && panel.diagnosis_page_state().is_none()
    });
    // Unknown bytes: what was probed, and the first bytes.
    harness.select("Partition 3 – Linux – 1 MiB");
    harness.window.activate_selected();
    harness.wait("unknown page", &|| panel.diagnosis_page_state().is_some());
    let (title, rows, _) = panel.diagnosis_page_state().unwrap();
    assert_eq!(title, "Unknown file system");
    assert!(
        rows.iter()
            .any(|(name, value)| name == "first-bytes" && value.starts_with("00 07 0E 15"))
    );
    assert!(rows.iter().any(|(name, _)| name == "probed"));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn images_that_cannot_be_opened_show_their_details() {
    let harness = Harness::with_bytes(
        "vdiskrefused",
        "encrypted.qcow2",
        &fixture(include_bytes!(
            "../../../../lcmd-formats/tests/fixtures/vdisk/qcow2-luks.qcow2.zst"
        )),
    );
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select("encrypted.qcow2");
    harness.window.activate_selected();
    let panel = harness.window.panel(Side::Left);
    harness.wait("details page", &|| panel.diagnosis_page_state().is_some());
    let (title, rows, retry) = panel.diagnosis_page_state().unwrap();
    assert_eq!(title, "Encrypted disk image");
    let value = |name: &str| {
        rows.iter()
            .find(|(row, _)| row == name)
            .unwrap_or_else(|| panic!("no row {name} in {rows:?}"))
            .1
            .as_str()
    };
    // The fixture is cut after its header cluster: the LUKS header the
    // header extension points to is missing.
    assert_eq!(value("item-full-disk-encryption-header-offset"), "0x40000");
    assert!(value("format").contains("QCOW2"));
    assert_eq!(value("kind"), "archive/qcow2");
    assert!(!retry);
    // The image is not a volume: no file system group.
    assert!(rows.iter().all(|(name, _)| name != "driver"));
    harness.window.panel(Side::Left).view().grab_focus();
    harness.press(&["BackSpace"]);
    harness.wait("back in the folder", &|| {
        panel.diagnosis_page_state().is_none()
            && harness
                .window
                .state_snapshot()
                .panel(Side::Left)
                .active_tab()
                .location
                == Location::local(harness.image.parent().unwrap())
    });
}

/// F5 copies a file into a bare exFAT volume image, F7 creates a folder, F2
/// renames the file and F8 deletes the folder; the volume stays consistent.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
#[allow(clippy::too_many_lines)]
fn exfat_images_take_f5_f7_f2_and_f8() {
    use lcmd_core::vfs::archive::exfat::{Limits, Region, write::ExFatWriter};
    let harness = Harness::with_bytes("vdiskexfatwrite", "card.img", &exfat_volume());
    let image = harness.image.clone();
    std::fs::write(
        harness.right.join("notes.txt"),
        b"notes copied into the card",
    )
    .unwrap();
    let names = |side: Side| {
        let mut names: Vec<String> = harness
            .window
            .panel(side)
            .entries()
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    harness.window.dispatch(Msg::Refresh);
    harness.wait("notes listed", &|| {
        names(Side::Right).contains(&"notes.txt".to_owned())
    });

    // Open the image in the left panel.
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select("card.img");
    harness.window.activate_selected();
    harness.wait("image root", &|| harness.loaded(&harness.at("")));
    harness.wait("policy info", &|| {
        harness.window.panel_fs_info(Side::Left).is_some()
    });
    harness.select("README.TXT");
    harness.wait("mkdir enabled", &|| harness.enabled("mkdir"));
    for action in ["mkdir", "new-file", "rename", "move", "delete", "copy"] {
        assert!(harness.enabled(action), "{action} in an exFAT image");
    }
    harness.wait("free space", &|| {
        harness
            .window
            .panel(Side::Left)
            .space_info()
            .contains("free")
    });

    // F5 from the right panel copies a file into the image.
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    harness.select_in(Side::Right, "notes.txt");
    harness.window.panel(Side::Right).view().grab_focus();
    Harness::pump(Duration::from_millis(200));
    harness.press(&["F5"]);
    harness.wait("copy dialog", &|| {
        harness.window.operations().test_has_form()
    });
    Harness::pump(Duration::from_millis(500));
    harness.press(&["Return"]);
    harness.wait("copied into the image", &|| {
        image_lists(&image, "", "notes.txt") == Some(true)
    });
    harness.wait("image panel refreshed", &|| {
        names(Side::Left).contains(&"notes.txt".to_owned())
    });

    // F7 creates a folder.
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.window.panel(Side::Left).view().grab_focus();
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
    harness.wait("folder in the image", &|| {
        image_lists(&image, "", "New folder") == Some(true)
    });
    harness.wait("folder listed", &|| {
        names(Side::Left).contains(&"New folder".to_owned())
    });

    // The cursor follows the new folder once it is listed; then F2 renames
    // the copied file in place.
    harness.wait("cursor on the new folder", &|| {
        harness
            .window
            .panel(Side::Left)
            .selected_entry()
            .is_some_and(|entry| entry.name == "New folder")
    });
    // Focus first: the list puts its cursor back on the row it last focused.
    harness.window.panel(Side::Left).view().grab_focus();
    Harness::pump(Duration::from_millis(200));
    harness.select("notes.txt");
    harness.press(&["F2"]);
    harness.wait("name editor", &|| {
        harness
            .window
            .panel(Side::Left)
            .editing_name_cell()
            .is_some()
    });
    let editor = harness
        .window
        .panel(Side::Left)
        .editing_name_cell()
        .unwrap();
    editor.set_text("Ünïcödé notes.txt");
    harness.press(&["Return"]);
    harness.wait("renamed in the image", &|| {
        try_image_names(&image, "").is_ok_and(|names| {
            names.contains(&"Ünïcödé notes.txt".to_owned())
                && !names.contains(&"notes.txt".to_owned())
        })
    });

    // F8 deletes the folder (permanently: images have no trash).
    harness.wait("renamed listed", &|| {
        names(Side::Left).contains(&"Ünïcödé notes.txt".to_owned())
    });
    harness.window.panel(Side::Left).view().grab_focus();
    Harness::pump(Duration::from_millis(200));
    harness.select("New folder");
    harness.press(&["F8"]);
    harness.wait("delete confirmation", &|| {
        harness.window.operations().test_has_alert()
    });
    harness.window.operations().test_confirm_delete();
    harness.wait_jobs_done();
    harness.wait("deletion listed", &|| {
        !names(Side::Left).contains(&"New folder".to_owned())
    });

    // Read back: the file copied in and renamed, the rest as before, a
    // consistent volume.
    assert_eq!(
        image_names(&image, ""),
        ["DCIM", "README.TXT", "Ünïcödé notes.txt"]
    );
    let mut data = Vec::new();
    lcmd_core::Vfs::open_read(
        &lcmd_core::vfs::ArchiveVfs::default(),
        &harness.at("Ünïcödé notes.txt"),
    )
    .unwrap()
    .read_to_end(&mut data)
    .unwrap();
    assert_eq!(data, b"notes copied into the card");
    let file = std::fs::File::open(&image).unwrap();
    let size = file.metadata().unwrap().len();
    let cancel = lcmd_core::CancelToken::default();
    let mut writer = ExFatWriter::open(file, Region::whole(size), Limits::default(), &cancel)
        .expect("a consistent exFAT volume");
    assert_eq!(writer.check(&cancel).unwrap().lost, 0);
}

/// The password dialog shown on `harness`, if any.
fn password_dialog(harness: &Harness) -> Option<libadwaita::Dialog> {
    harness
        .window
        .visible_dialog()
        .filter(|dialog| dialog.widget_name() == "archive-password-dialog")
}

fn dialog_part<T: IsA<gtk::Widget>>(dialog: &libadwaita::Dialog, name: &str) -> T {
    let mut all = vec![dialog.clone().upcast::<gtk::Widget>()];
    let mut index = 0;
    while index < all.len() {
        let mut child = all[index].first_child();
        while let Some(current) = child {
            child = current.next_sibling();
            all.push(current);
        }
        index += 1;
    }
    all.into_iter()
        .find(|widget| widget.widget_name() == name)
        .and_then(|widget| widget.downcast::<T>().ok())
        .unwrap_or_else(|| panic!("no {name}"))
}

fn wait_password_dialog(harness: &Harness) -> libadwaita::Dialog {
    harness.wait("password dialog", &|| password_dialog(harness).is_some());
    password_dialog(harness).unwrap()
}

fn type_password(dialog: &libadwaita::Dialog, password: &str) {
    dialog_part::<gtk::PasswordEntry>(dialog, "archive-password-entry").set_text(password);
    dialog_part::<gtk::Button>(dialog, "archive-password-unlock").emit_clicked();
}

const LUKS_PARTITION: &str = "vault – LUKS2 – 576 KiB";

/// Enter on a LUKS partition asks for its password (naming the partition and
/// the image), says so when it is wrong, then opens the partition; Cancel
/// stays at the image root.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn luks_partitions_ask_for_their_password() {
    let luks = fixture(include_bytes!(
        "../../../../lcmd-formats/tests/fixtures/vdisk/luks2-pbkdf2.img.zst"
    ));
    let disk = vdisk_builder::GptDisk::new()
        .partition("CA7D7CCB-63ED-4C53-861C-1742536059CC", "vault", &luks)
        .build();
    let harness = Harness::with_bytes("vdiskluks", "laptop.img", &disk.bytes);
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select("laptop.img");
    harness.window.activate_selected();
    harness.wait("image root", &|| harness.loaded(&harness.at("")));
    assert_eq!(harness.names(), [LUKS_PARTITION]);

    // Cancel: the panel stays at the image root.
    harness.select(LUKS_PARTITION);
    harness.window.activate_selected();
    let dialog = wait_password_dialog(&harness);
    let body = dialog_part::<gtk::Label>(&dialog, "archive-password-body").label();
    assert!(
        body.contains(LUKS_PARTITION) && body.contains("laptop.img"),
        "{body}"
    );
    dialog_part::<gtk::Button>(&dialog, "archive-password-cancel").emit_clicked();
    harness.wait_unlock("dialog closed", &|| password_dialog(&harness).is_none());
    Harness::pump(Duration::from_millis(300));
    harness.wait("image root again", &|| harness.loaded(&harness.at("")));

    // Wrong, then right.
    harness.select(LUKS_PARTITION);
    harness.window.activate_selected();
    let dialog = wait_password_dialog(&harness);
    type_password(&dialog, "wrong");
    harness.wait_unlock("wrong password shown", &|| {
        dialog_part::<gtk::Label>(&dialog, "archive-password-error").is_visible()
    });
    assert!(password_dialog(&harness).is_some(), "the dialog asks again");
    type_password(&dialog, "secret");
    harness.wait_unlock("dialog closed", &|| password_dialog(&harness).is_none());
    harness.wait("partition", &|| harness.loaded(&harness.at(LUKS_PARTITION)));
    assert_eq!(harness.names(), ["Docs", "README.TXT"]);
    // Once unlocked, its files can be changed (writes are encrypted).
    harness.wait("policy info", &|| {
        harness.window.panel_fs_info(Side::Left).is_some()
    });
    harness.select("README.TXT");
    harness.wait("mkdir enabled", &|| harness.enabled("mkdir"));
    for action in ["mkdir", "rename", "move", "delete"] {
        assert!(harness.enabled(action), "{action} inside a LUKS partition");
    }
}

/// F5 copies a file into the FAT volume of a LUKS2 partition (AES-XTS)
/// once its password was given, F7 creates a folder there and F8 deletes it;
/// the image reads back with the password, and its LUKS header is unchanged.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn luks_partitions_take_f5_f7_and_f8() {
    let luks = fixture(include_bytes!(
        "../../../../lcmd-formats/tests/fixtures/vdisk/luks2-pbkdf2.img.zst"
    ));
    let disk = vdisk_builder::GptDisk::new()
        .partition("CA7D7CCB-63ED-4C53-861C-1742536059CC", "vault", &luks)
        .build();
    let image = partition_takes_f5_f7_and_f8(
        "vdiskluksw",
        "laptop.img",
        &disk.bytes,
        "LUKS2",
        Some("secret"),
    );
    let after = std::fs::read(&image).unwrap();
    let start = disk
        .bytes
        .windows(6)
        .position(|window| window == b"LUKS\xba\xbe")
        .unwrap();
    assert_eq!(
        after[start..start + 16_384],
        disk.bytes[start..start + 16_384]
    );
    assert_ne!(after, disk.bytes);
}

const FSCRYPT_PARTITION: &str = "linux – ext4 – 2 MiB";

/// Enter on an encrypted folder of an ext4 partition (fscrypt) asks for its
/// passphrase (naming the folder and the image), says so when it is wrong,
/// then lists the folder with its real names; F3 shows a decrypted file.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn ext4_encrypted_folders_ask_for_their_passphrase() {
    let bytes = fixture(include_bytes!(
        "../../../../lcmd-formats/tests/fixtures/vdisk/ext-fscrypt.img.zst"
    ));
    let harness = Harness::with_bytes("vdiskfscrypt", "home.img", &bytes);
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select("home.img");
    harness.window.activate_selected();
    harness.wait("image root", &|| harness.loaded(&harness.at("")));
    harness.select(FSCRYPT_PARTITION);
    harness.window.activate_selected();
    harness.wait("partition", &|| {
        harness.loaded(&harness.at(FSCRYPT_PARTITION))
    });
    assert!(
        harness.names().contains(&"v2".to_owned()),
        "{:?}",
        harness.names()
    );

    // Cancel: the panel stays in the partition.
    harness.select("v2");
    harness.window.activate_selected();
    let dialog = wait_password_dialog(&harness);
    let body = dialog_part::<gtk::Label>(&dialog, "archive-password-body").label();
    assert!(body.contains("v2") && body.contains("home.img"), "{body}");
    dialog_part::<gtk::Button>(&dialog, "archive-password-cancel").emit_clicked();
    harness.wait_unlock("dialog closed", &|| password_dialog(&harness).is_none());
    Harness::pump(Duration::from_millis(300));
    harness.wait("partition again", &|| {
        harness.loaded(&harness.at(FSCRYPT_PARTITION))
    });

    // Wrong, then right.
    harness.select("v2");
    harness.window.activate_selected();
    let dialog = wait_password_dialog(&harness);
    type_password(&dialog, "wrong");
    harness.wait_unlock("wrong password shown", &|| {
        dialog_part::<gtk::Label>(&dialog, "archive-password-error").is_visible()
    });
    assert!(password_dialog(&harness).is_some(), "the dialog asks again");
    type_password(&dialog, "correct horse");
    harness.wait_unlock("dialog closed", &|| password_dialog(&harness).is_none());
    let folder = format!("{FSCRYPT_PARTITION}/v2");
    harness.wait("encrypted folder", &|| harness.loaded(&harness.at(&folder)));
    assert_eq!(
        harness.names(),
        [
            "a-long-name-that-takes-several-aes-blocks-when-encrypted.txt",
            "big.bin",
            "exactly-16-bytes",
            "link",
            "nested",
            "readme.txt"
        ]
    );
    for action in ["mkdir", "rename", "move", "delete"] {
        assert!(
            !harness.enabled(action),
            "{action} inside an encrypted folder"
        );
    }
    // F3 shows a file, decrypted.
    harness.select("readme.txt");
    harness.press(&["F3"]);
    harness.wait("viewer shows the file", &|| {
        viewer_text(&harness).contains("secret v2")
    });
    assert!(password_dialog(&harness).is_none());
}

/// The text shown by the inline viewer of `harness`.
fn viewer_text(harness: &Harness) -> String {
    if !crate::viewer::viewer_integration::inline_viewer_active(&harness.window) {
        return String::new();
    }
    let mut all = vec![harness.window.clone().upcast::<gtk::Widget>()];
    let mut index = 0;
    while index < all.len() {
        let mut child = all[index].first_child();
        while let Some(current) = child {
            child = current.next_sibling();
            all.push(current);
        }
        index += 1;
    }
    let mut texts: Vec<String> = all
        .iter()
        .filter_map(|widget| widget.downcast_ref::<gtk::TextView>())
        .map(|view| {
            let buffer = view.buffer();
            buffer
                .text(&buffer.start_iter(), &buffer.end_iter(), false)
                .to_string()
        })
        .collect();
    // The text of the full viewer is the rows of a list.
    for list in all
        .iter()
        .filter_map(|widget| widget.downcast_ref::<gtk::ListView>())
    {
        if let Some(model) = list.model() {
            texts.extend(
                (0..model.n_items())
                    .filter_map(|index| model.item(index).and_downcast::<gtk::StringObject>())
                    .map(|row| row.string().to_string()),
            );
        }
    }
    texts.concat()
}

const QCOW2_CRYPT_PARTITION: &str = "secret – FAT12 – 1008 KiB";

/// Enter on a LUKS-encrypted QCOW2 image asks for the image's password
/// before anything is listed (Cancel stays in the folder of the image, a
/// wrong password asks again), then lists its partition; F3 shows a file of
/// it, and its files can be changed (writes are encrypted).
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn encrypted_qcow2_images_ask_for_their_password() {
    let bytes = fixture(include_bytes!(
        "../../../../lcmd-formats/tests/fixtures/vdisk/qcow2-luks-gpt.qcow2.zst"
    ));
    let harness = Harness::with_bytes("vdiskqcowcrypt", "vm.qcow2", &bytes);
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    let folder = harness
        .window
        .state_snapshot()
        .panel(Side::Left)
        .active_tab()
        .location
        .clone();

    // Cancel: nothing opens, no error page.
    harness.select("vm.qcow2");
    harness.window.activate_selected();
    let dialog = wait_password_dialog(&harness);
    let body = dialog_part::<gtk::Label>(&dialog, "archive-password-body").label();
    assert!(body.contains("vm.qcow2"), "{body}");
    dialog_part::<gtk::Button>(&dialog, "archive-password-cancel").emit_clicked();
    harness.wait_unlock("dialog closed", &|| password_dialog(&harness).is_none());
    Harness::pump(Duration::from_millis(300));
    harness.wait("still in the folder", &|| harness.loaded(&folder));
    assert!(harness.names().contains(&"vm.qcow2".to_owned()));

    // Wrong, then right.
    harness.select("vm.qcow2");
    harness.window.activate_selected();
    let dialog = wait_password_dialog(&harness);
    type_password(&dialog, "wrong");
    harness.wait_unlock("wrong password shown", &|| {
        dialog_part::<gtk::Label>(&dialog, "archive-password-error").is_visible()
    });
    assert!(password_dialog(&harness).is_some(), "the dialog asks again");
    type_password(&dialog, "secret");
    harness.wait_unlock("dialog closed", &|| password_dialog(&harness).is_none());
    harness.wait("image root", &|| harness.loaded(&harness.at("")));
    assert_eq!(harness.names(), [QCOW2_CRYPT_PARTITION]);

    // The partition opens without asking again; once unlocked, its files
    // can be changed.
    harness.select(QCOW2_CRYPT_PARTITION);
    harness.window.activate_selected();
    harness.wait("partition", &|| {
        harness.loaded(&harness.at(QCOW2_CRYPT_PARTITION))
    });
    assert!(password_dialog(&harness).is_none());
    assert_eq!(harness.names(), ["Docs", "README.TXT"]);
    for action in ["mkdir", "rename", "move", "delete"] {
        assert!(
            harness.enabled(action),
            "{action} inside an unlocked encrypted image"
        );
    }

    // F3 shows a file.
    harness.select("README.TXT");
    harness.press(&["F3"]);
    harness.wait("viewer shows the file", &|| {
        viewer_text(&harness).contains("hello from an encrypted QCOW2")
    });
    assert!(password_dialog(&harness).is_none());
}

const BITLOCKER_PARTITION: &str = "stick – BitLocker – 240 KiB";

/// Enter on a `BitLocker` partition asks for its password, hinting that the
/// recovery key works too; a wrong one is refused, the recovery key opens it,
/// and its files can then be changed (writes are encrypted).
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn bitlocker_partitions_ask_for_their_password() {
    let volume = fixture(include_bytes!(
        "../../../../lcmd-formats/tests/fixtures/vdisk/bitlocker-xts128.img.zst"
    ));
    let disk = vdisk_builder::GptDisk::new()
        .partition(vdisk_builder::BASIC_DATA, "stick", &volume)
        .build();
    let harness = Harness::with_bytes("vdiskbitlocker", "usb.img", &disk.bytes);
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select("usb.img");
    harness.window.activate_selected();
    harness.wait("image root", &|| harness.loaded(&harness.at("")));
    assert_eq!(harness.names(), [BITLOCKER_PARTITION]);

    harness.select(BITLOCKER_PARTITION);
    harness.window.activate_selected();
    let dialog = wait_password_dialog(&harness);
    let body = dialog_part::<gtk::Label>(&dialog, "archive-password-body").label();
    assert!(
        body.contains(BITLOCKER_PARTITION) && body.contains("usb.img"),
        "{body}"
    );
    let hint = dialog_part::<gtk::Label>(&dialog, "archive-password-hint");
    assert!(hint.label().contains("recovery key"), "{}", hint.label());
    type_password(&dialog, "wrong");
    harness.wait_unlock("wrong password shown", &|| {
        dialog_part::<gtk::Label>(&dialog, "archive-password-error").is_visible()
    });
    assert!(password_dialog(&harness).is_some(), "the dialog asks again");
    type_password(&dialog, "111111222222333333444444555555666666077770088880");
    harness.wait_unlock("dialog closed", &|| password_dialog(&harness).is_none());
    harness.wait("partition", &|| {
        harness.loaded(&harness.at(BITLOCKER_PARTITION))
    });
    assert_eq!(harness.names(), ["BIG.TXT", "Docs", "README.TXT"]);
    harness.wait("policy info", &|| {
        harness.window.panel_fs_info(Side::Left).is_some()
    });
    harness.select("README.TXT");
    harness.wait("mkdir enabled", &|| harness.enabled("mkdir"));
    for action in ["mkdir", "rename", "move", "delete"] {
        assert!(
            harness.enabled(action),
            "{action} inside a BitLocker partition"
        );
    }
}

/// F5 copies a file into the FAT volume of a `BitLocker` partition
/// (AES-CBC-256 with the Elephant diffuser) once its password was given, F7
/// creates a folder there and F8 deletes it; the image reads back with the
/// password, and the `BitLocker` metadata is unchanged.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn bitlocker_partitions_take_f5_f7_and_f8() {
    let volume = fixture(include_bytes!(
        "../../../../lcmd-formats/tests/fixtures/vdisk/bitlocker-elephant256.img.zst"
    ));
    let disk = vdisk_builder::GptDisk::new()
        .partition(vdisk_builder::BASIC_DATA, "stick", &volume)
        .build();
    let image = partition_takes_f5_f7_and_f8(
        "vdiskbitlockerw",
        "usb.img",
        &disk.bytes,
        "BitLocker",
        Some("secret"),
    );
    let after = std::fs::read(&image).unwrap();
    assert_ne!(after, disk.bytes);
    // The volume header, the zeros after it, and the FVE metadata areas
    // after the FAT volume (40 KiB) and its moved first sectors (8 KiB).
    let start = disk
        .bytes
        .windows(8)
        .position(|window| window == b"-FVE-FS-")
        .unwrap()
        - 3;
    let areas = start + 48 * 1024;
    assert_eq!(after[start..start + 8192], disk.bytes[start..start + 8192]);
    assert_eq!(
        after[areas..areas + 3 * 65_536],
        disk.bytes[areas..areas + 3 * 65_536]
    );
}

/// A suspended `BitLocker` partition (clear key) opens without asking.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn suspended_bitlocker_partitions_open_without_a_password() {
    let volume = fixture(include_bytes!(
        "../../../../lcmd-formats/tests/fixtures/vdisk/bitlocker-cbc128-clear.img.zst"
    ));
    let disk = vdisk_builder::MbrDisk::new()
        .primary(0x0C, 2048, &volume)
        .build();
    let harness = Harness::with_bytes("vdiskbitlockerclear", "stick.img", &disk.bytes);
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select("stick.img");
    harness.window.activate_selected();
    harness.wait("image root", &|| harness.loaded(&harness.at("")));
    let partition = "Partition 1 – BitLocker – 240 KiB";
    assert_eq!(harness.names(), [partition]);
    harness.select(partition);
    harness.window.activate_selected();
    harness.wait("partition", &|| harness.loaded(&harness.at(partition)));
    assert!(password_dialog(&harness).is_none());
    assert_eq!(harness.names(), ["BIG.TXT", "Docs", "README.TXT"]);
    // Read-only, saying why: writing would need BitLocker resumed.
    harness.wait("policy info", &|| {
        harness.window.panel_fs_info(Side::Left).is_some()
    });
    harness.select("README.TXT");
    Harness::pump(Duration::from_millis(300));
    for action in ["mkdir", "rename", "move", "delete"] {
        assert!(
            !harness.enabled(action),
            "{action} inside a suspended BitLocker partition"
        );
    }
    let reason = harness
        .window
        .action_denial("mkdir")
        .map(|denial| denial.reason)
        .unwrap_or_default();
    assert!(reason.contains("suspended"), "{reason}");
}

/// A VDI image encrypted by `VirtualBox`, with its machine file (the key
/// store) next to it, asks for its password like an encrypted QCOW2 image:
/// a wrong password asks again; then its partition lists, F3 shows a file,
/// and its files can be changed (writes are encrypted).
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn encrypted_vdi_images_ask_for_their_password() {
    let bytes = fixture(include_bytes!(
        "../../../../lcmd-formats/tests/fixtures/vdisk/vdi-xts256.vdi.zst"
    ));
    let harness = Harness::with_bytes("vdiskvdicrypt", "vm.vdi", &bytes);
    std::fs::write(
        harness.image.with_file_name("vm.vbox"),
        fixture(include_bytes!(
            "../../../../lcmd-formats/tests/fixtures/vdisk/vdi-crypt.vbox.zst"
        )),
    )
    .unwrap();
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    let folder = harness
        .window
        .state_snapshot()
        .panel(Side::Left)
        .active_tab()
        .location
        .clone();
    harness.window.dispatch(Msg::Refresh);
    harness.wait("machine file listed", &|| {
        harness.loaded(&folder) && harness.names().contains(&"vm.vbox".to_owned())
    });

    // Cancel: nothing opens.
    harness.select("vm.vdi");
    harness.window.activate_selected();
    let dialog = wait_password_dialog(&harness);
    let body = dialog_part::<gtk::Label>(&dialog, "archive-password-body").label();
    assert!(body.contains("vm.vdi"), "{body}");
    dialog_part::<gtk::Button>(&dialog, "archive-password-cancel").emit_clicked();
    harness.wait_unlock("dialog closed", &|| password_dialog(&harness).is_none());
    Harness::pump(Duration::from_millis(300));
    harness.wait("still in the folder", &|| harness.loaded(&folder));

    // Wrong, then right.
    harness.select("vm.vdi");
    harness.window.activate_selected();
    let dialog = wait_password_dialog(&harness);
    type_password(&dialog, "wrong");
    harness.wait_unlock("wrong password shown", &|| {
        dialog_part::<gtk::Label>(&dialog, "archive-password-error").is_visible()
    });
    assert!(password_dialog(&harness).is_some(), "the dialog asks again");
    type_password(&dialog, "secret");
    harness.wait_unlock("dialog closed", &|| password_dialog(&harness).is_none());
    harness.wait("image root", &|| harness.loaded(&harness.at("")));
    assert_eq!(harness.names(), [QCOW2_CRYPT_PARTITION]);

    // The partition opens without asking again; once unlocked, its files
    // can be changed.
    harness.select(QCOW2_CRYPT_PARTITION);
    harness.window.activate_selected();
    harness.wait("partition", &|| {
        harness.loaded(&harness.at(QCOW2_CRYPT_PARTITION))
    });
    assert!(password_dialog(&harness).is_none());
    assert_eq!(harness.names(), ["Docs", "README.TXT"]);
    for action in ["mkdir", "rename", "move", "delete"] {
        assert!(
            harness.enabled(action),
            "{action} inside an unlocked encrypted image"
        );
    }

    // F3 shows a file.
    harness.select("README.TXT");
    harness.press(&["F3"]);
    harness.wait("viewer shows the file", &|| {
        viewer_text(&harness).contains("hello from an encrypted VDI")
    });
    assert!(password_dialog(&harness).is_none());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn slow_images_and_partitions_show_a_loading_page_with_progress() {
    let harness = Harness::new("vdiskloading");
    let panel = harness.window.panel(Side::Left);
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select("machine.vhd");
    // Every entry takes 400 ms: the read outlasts the 300 ms delay.
    lcmd_core::vfs::archive::set_entry_delay_for_tests(400);
    harness.window.activate_selected();
    harness.wait("loading page of the image", &|| {
        panel.test_page().0 == "loading"
    });
    assert_eq!(panel.test_page().1, "Reading disk image…");
    harness.wait("image root", &|| harness.loaded(&harness.at("")));
    assert_eq!(panel.test_page().0, "list");
    assert_eq!(harness.names(), [PARTITION, "Partition 2 – ext4 – 64 KiB"]);

    harness.select(PARTITION);
    harness.window.activate_selected();
    harness.wait("loading page of the partition", &|| {
        panel.test_page().0 == "loading"
    });
    assert_eq!(panel.test_page().1, "Reading partition…");
    harness.wait("entry counter", &|| panel.test_loading_progress().is_some());
    assert!(
        panel
            .test_loading_progress()
            .is_some_and(|text| text.contains("item"))
    );
    harness.wait("partition", &|| harness.loaded(&harness.at(PARTITION)));
    assert_eq!(panel.test_page().0, "list");
    assert_eq!(harness.names(), ["Documents", "README.TXT"]);

    // Fast reads never show the page.
    lcmd_core::vfs::archive::set_entry_delay_for_tests(0);
    harness.select("Documents");
    harness.window.activate_selected();
    let folder = format!("{PARTITION}/Documents");
    harness.wait("folder", &|| harness.loaded(&harness.at(&folder)));
    assert_eq!(panel.test_page().0, "list");
}

/// The counter of the loading page grows while the file system is scanned (the
/// slow part on a network share), and Escape cancels the read: back in the
/// image, with the partition's scan stopped.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn escape_cancels_the_scan_of_a_slow_partition() {
    let harness = Harness::new("vdiskcancel");
    let panel = harness.window.panel(Side::Left);
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select("machine.vhd");
    harness.window.activate_selected();
    harness.wait("image root", &|| harness.loaded(&harness.at("")));
    harness.select(PARTITION);
    // Every scanned entry takes 400 ms.
    lcmd_core::vfs::archive::set_entry_delay_for_tests(400);
    harness.window.activate_selected();
    harness.wait("loading page", &|| panel.test_page().0 == "loading");
    harness.wait("entry counter", &|| panel.test_loading_progress().is_some());
    harness.press(&["Escape"]);
    harness.wait("image root again", &|| harness.loaded(&harness.at("")));
    assert_eq!(panel.test_page().0, "list");
    assert_eq!(harness.names(), [PARTITION, "Partition 2 – ext4 – 64 KiB"]);
    lcmd_core::vfs::archive::set_entry_delay_for_tests(0);
    // The partition opens normally afterwards.
    harness.select(PARTITION);
    harness.window.activate_selected();
    harness.wait("partition", &|| harness.loaded(&harness.at(PARTITION)));
    assert_eq!(harness.names(), ["Documents", "README.TXT"]);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn empty_partitions_show_the_empty_list_not_the_loading_page() {
    let volume = fat_builder::FatBuilder::floppy()
        .label("EMPTY")
        .build()
        .bytes;
    let disk = vdisk_builder::MbrDisk::new()
        .primary(0x01, 2048, &volume)
        .build();
    let image = vdisk_builder::vhd_dynamic(&disk.bytes, 64 * 1024).bytes;
    let harness = Harness::with_bytes("vdiskempty", "empty.vhd", &image);
    let panel = harness.window.panel(Side::Left);
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select("empty.vhd");
    harness.window.activate_selected();
    harness.wait("image root", &|| harness.loaded(&harness.at("")));
    let partition = harness.names().remove(0);
    harness.select(&partition);
    harness.window.activate_selected();
    harness.wait("partition", &|| harness.loaded(&harness.at(&partition)));
    Harness::pump(Duration::from_millis(600));
    assert_eq!(harness.names(), Vec::<String>::new());
    assert_eq!(panel.test_page().0, "list");
}

/// With `LCMD_SHOT_DIR` set, saves the loading page in both colour schemes.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn loading_page_screenshots() {
    let harness = Harness::new("vdiskshots");
    let panel = harness.window.panel(Side::Left);
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select("machine.vhd");
    harness.window.activate_selected();
    harness.wait("image root", &|| harness.loaded(&harness.at("")));
    harness.select(PARTITION);
    lcmd_core::vfs::archive::set_entry_delay_for_tests(1500);
    harness.window.activate_selected();
    harness.wait("loading page", &|| panel.test_page().0 == "loading");
    harness.wait("entry counter", &|| panel.test_loading_progress().is_some());
    for (scheme, name) in [
        (libadwaita::ColorScheme::ForceLight, "light"),
        (libadwaita::ColorScheme::ForceDark, "dark"),
    ] {
        libadwaita::StyleManager::default().set_color_scheme(scheme);
        let (Some(dir), Some(display)) = (
            std::env::var_os("LCMD_SHOT_DIR"),
            std::env::var_os("DISPLAY"),
        ) else {
            continue;
        };
        Harness::pump(Duration::from_millis(300));
        let status = std::process::Command::new("import")
            .arg("-display")
            .arg(display)
            .args(["-window", "root"])
            .arg(std::path::Path::new(&dir).join(format!("loading-{name}.png")))
            .status()
            .expect("import");
        assert!(status.success(), "screenshot failed");
    }
    lcmd_core::vfs::archive::set_entry_delay_for_tests(0);
}

/// A failed read (details page) is not covered by the loading page when the
/// 300 ms delay of that page expires afterwards.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn loading_page_never_covers_the_details_of_a_failed_partition() {
    let harness = Harness::with_bytes("vdiskoverdetails", "odd.img", &unsupported_disk());
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select("odd.img");
    harness.window.activate_selected();
    harness.wait("image root", &|| harness.loaded(&harness.at("")));
    let panel = harness.window.panel(Side::Left);
    harness.select(DIRDATA_PARTITION);
    harness.window.activate_selected();
    harness.wait("details page", &|| panel.diagnosis_page_state().is_some());
    // Past the loading delay and several progress polls.
    let end = std::time::Instant::now() + Duration::from_millis(1200);
    while std::time::Instant::now() < end {
        Harness::pump(Duration::from_millis(50));
        assert_eq!(panel.test_page().0, "diagnosis");
    }
}

/// An archive that fails to open keeps its error page too.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn loading_page_never_covers_the_error_of_a_broken_archive() {
    let harness = Harness::with_bytes("vdiskbrokenzip", "broken.zip", &[0x50, 0x4B, 3, 4, 1, 2, 3]);
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select("broken.zip");
    harness.window.activate_selected();
    let panel = harness.window.panel(Side::Left);
    harness.wait("error page", &|| {
        matches!(panel.test_page().0.as_str(), "error" | "diagnosis")
    });
    let shown = panel.test_page().0;
    let end = std::time::Instant::now() + Duration::from_millis(1200);
    while std::time::Instant::now() < end {
        Harness::pump(Duration::from_millis(50));
        assert_eq!(panel.test_page().0, shown);
    }
}

/// Alt+F9 on the image selected in the left panel, confirmed with Enter.
fn unpack_selected(harness: &Harness, image: &str) {
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select(image);
    harness.window.focus_active_panel();
    harness.press(&["Alt_L+F9"]);
    harness.wait("unpack dialog", &|| {
        harness.window.operations().test_has_form()
    });
    Harness::pump(Duration::from_millis(500));
    harness.press(&["Return"]);
}

/// Forgets the session's passwords and unlocked keys.
fn forget_passwords(harness: &Harness) {
    gio::prelude::ActionGroupExt::activate_action(
        &harness.window,
        "forget-archive-passwords",
        None,
    );
    Harness::pump(Duration::from_millis(300));
}

/// The files named `name` below `root`.
fn find_files(root: &std::path::Path, name: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(folder) = stack.pop() {
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.file_name().is_some_and(|file| file == name) {
                found.push(path);
            }
        }
    }
    found
}

/// Alt+F9 on an image with a LUKS partition asks for its password in the job's
/// dialog: "Skip this volume" leaves it out, a wrong password asks again and
/// the right one unpacks the partition; Test (Alt+Shift+F9) asks too.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn unpacking_an_image_asks_for_the_password_of_a_luks_partition() {
    let luks = fixture(include_bytes!(
        "../../../../lcmd-formats/tests/fixtures/vdisk/luks2-pbkdf2.img.zst"
    ));
    let disk = vdisk_builder::GptDisk::new()
        .partition("CA7D7CCB-63ED-4C53-861C-1742536059CC", "vault", &luks)
        .build();
    let harness = Harness::with_bytes("vdiskunpackluks", "laptop.img", &disk.bytes);

    // Skip this volume: nothing is unpacked, the dialog goes away.
    unpack_selected(&harness, "laptop.img");
    let dialog = wait_password_dialog(&harness);
    let body = dialog_part::<gtk::Label>(&dialog, "archive-password-body").label();
    assert!(
        body.contains(LUKS_PARTITION) && body.contains("laptop.img"),
        "{body}"
    );
    dialog_part::<gtk::Button>(&dialog, "archive-password-skip").emit_clicked();
    harness.wait_unlock("dialog closed", &|| password_dialog(&harness).is_none());
    Harness::pump(Duration::from_millis(800));
    assert_eq!(find_files(&harness.right, "README.TXT").len(), 0);

    // Wrong, then right.
    forget_passwords(&harness);
    unpack_selected(&harness, "laptop.img");
    let dialog = wait_password_dialog(&harness);
    type_password(&dialog, "wrong");
    harness.wait_unlock("wrong password shown", &|| {
        dialog_part::<gtk::Label>(&dialog, "archive-password-error").is_visible()
    });
    assert!(password_dialog(&harness).is_some(), "the dialog asks again");
    type_password(&dialog, "secret");
    harness.wait_unlock("dialog closed", &|| password_dialog(&harness).is_none());
    harness.wait("unpacked file", &|| {
        !find_files(&harness.right, "README.TXT").is_empty()
    });
    assert!(find_files(&harness.right, "notes.txt").len() <= 1);

    // Test asks again after the password was forgotten; Cancel ends it.
    forget_passwords(&harness);
    harness.press(&["Alt_L+Shift_L+F9"]);
    let dialog = wait_password_dialog(&harness);
    dialog_part::<gtk::Button>(&dialog, "archive-password-cancel").emit_clicked();
    harness.wait_unlock("dialog closed", &|| password_dialog(&harness).is_none());
}

/// The same for a LUKS-encrypted QCOW2 image: the dialog names the image, the
/// right password unpacks it, and the next job of the session does not ask.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn unpacking_an_encrypted_qcow2_image_asks_for_its_password() {
    let bytes = fixture(include_bytes!(
        "../../../../lcmd-formats/tests/fixtures/vdisk/qcow2-luks-gpt.qcow2.zst"
    ));
    let harness = Harness::with_bytes("vdiskunpackqcow", "vm.qcow2", &bytes);
    unpack_selected(&harness, "vm.qcow2");
    let dialog = wait_password_dialog(&harness);
    let body = dialog_part::<gtk::Label>(&dialog, "archive-password-body").label();
    assert!(body.contains("vm.qcow2"), "{body}");
    type_password(&dialog, "wrong");
    harness.wait_unlock("wrong password shown", &|| {
        dialog_part::<gtk::Label>(&dialog, "archive-password-error").is_visible()
    });
    type_password(&dialog, "secret");
    harness.wait_unlock("dialog closed", &|| password_dialog(&harness).is_none());
    harness.wait("unpacked file", &|| {
        !find_files(&harness.right, "README.TXT").is_empty()
    });
    let content = std::fs::read_to_string(&find_files(&harness.right, "README.TXT")[0]).unwrap();
    assert!(
        content.contains("hello from an encrypted QCOW2"),
        "{content}"
    );

    // Test with the remembered password: no dialog.
    harness.press(&["Alt_L+Shift_L+F9"]);
    Harness::pump(Duration::from_millis(1500));
    assert!(password_dialog(&harness).is_none());
}

/// What the Dates group of the properties shows for a file of a disk image.
#[derive(Clone, Copy)]
struct Shown {
    created: bool,
    accessed: bool,
    changed: bool,
}

/// The subtitle of the row `name` of the open properties dialog, `None` when
/// there is no such row.
fn property_row(harness: &Harness, name: &str) -> Option<String> {
    let dialog = harness.window.visible_dialog()?;
    descendants(dialog.upcast_ref())
        .into_iter()
        .find(|widget| widget.widget_name() == name)
        .and_then(|widget| widget.downcast::<libadwaita::ActionRow>().ok())
        .map(|row| {
            row.subtitle()
                .map(|text| text.to_string())
                .unwrap_or_default()
        })
}

/// Opens the properties of the file `name` in the folder `folder` of the image
/// `image` (opening the image and every folder on the way) and checks that the
/// created, accessed and changed rows show the entry's times where `shown`
/// says the file system keeps them ("Unknown", or no Changed row, where not).
/// Returns the dialog's Special file row, if any.
fn shows_times(
    harness: &Harness,
    image: &str,
    folder: &[&str],
    name: &str,
    shown: Shown,
) -> Option<String> {
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select(image);
    harness.window.activate_selected();
    let root = Location::Archive {
        container: Box::new(Location::local(harness.image.parent().unwrap().join(image))),
        inner: ArchivePath(PathBuf::new()),
    };
    let at = |inner: &str| Location::Archive {
        container: Box::new(Location::local(harness.image.parent().unwrap().join(image))),
        inner: ArchivePath(inner.into()),
    };
    harness.wait(&format!("root of {image}"), &|| harness.loaded(&root));
    let mut inner = String::new();
    for part in folder {
        harness.select(part);
        harness.window.activate_selected();
        if !inner.is_empty() {
            inner.push('/');
        }
        inner.push_str(part);
        harness.wait(part, &|| harness.loaded(&at(&inner)));
    }
    harness.select(name);
    let entry = harness
        .window
        .panel(Side::Left)
        .entries()
        .iter()
        .find(|entry| entry.name == name)
        .map(|entry| (**entry).clone())
        .unwrap();
    harness
        .window
        .interactions()
        .open_properties(crate::properties::Page::General);
    harness.wait("properties", &|| {
        property_row(harness, "properties-created").is_some()
    });
    let text = |time: Option<std::time::SystemTime>| {
        time.and_then(crate::appearance::date_format::format_system_time)
            .unwrap_or_else(|| "Unknown".to_owned())
    };
    let time_of = |key: &str| entry.property(key).and_then(|value| value.as_time());
    let created = property_row(harness, "properties-created").unwrap();
    let accessed = property_row(harness, "properties-accessed").unwrap();
    let changed = property_row(harness, "properties-changed");
    assert_eq!(
        entry.created.is_some(),
        shown.created,
        "{image}: {name} created"
    );
    assert_eq!(created, text(entry.created), "{image}: {name}");
    let accessed_time = time_of(lcmd_core::property::keys::ACCESSED);
    assert_eq!(
        accessed_time.is_some(),
        shown.accessed,
        "{image}: {name} accessed"
    );
    assert_eq!(accessed, text(accessed_time), "{image}: {name}");
    let changed_time = time_of(lcmd_core::property::keys::UNIX_CTIME);
    assert_eq!(
        changed_time.is_some(),
        shown.changed,
        "{image}: {name} changed"
    );
    assert_eq!(
        changed,
        changed_time.map(|time| text(Some(time))),
        "{image}: {name}"
    );
    property_row(harness, "properties-special")
}

/// The extended attribute rows (name, value) of the properties of `name` in
/// the active panel, and the description of their group.
fn xattr_rows(harness: &Harness, name: &str) -> (Vec<(String, String)>, Option<String>) {
    harness.select(name);
    harness
        .window
        .interactions()
        .open_properties(crate::properties::Page::General);
    let rows = || -> Vec<(String, String)> {
        let Some(dialog) = harness.window.visible_dialog() else {
            return Vec::new();
        };
        descendants(dialog.upcast_ref())
            .into_iter()
            .filter(|widget| widget.widget_name() == "properties-xattr")
            .filter_map(|widget| widget.downcast::<libadwaita::ActionRow>().ok())
            .map(|row| {
                (
                    row.title().to_string(),
                    row.subtitle()
                        .map(|text| text.to_string())
                        .unwrap_or_default(),
                )
            })
            .collect()
    };
    harness.wait(&format!("xattrs of {name}"), &|| !rows().is_empty());
    let found = rows();
    let description = harness.window.visible_dialog().and_then(|dialog| {
        descendants(dialog.upcast_ref())
            .into_iter()
            .find(|widget| widget.widget_name() == "properties-xattrs")
            .and_then(|widget| widget.downcast::<libadwaita::PreferencesGroup>().ok())
            .and_then(|group| group.description())
            .map(|text| text.to_string())
            .filter(|text| !text.is_empty())
    });
    if let Some(dialog) = harness.window.visible_dialog() {
        dialog.close();
    }
    harness.wait("properties closed", &|| {
        harness.window.visible_dialog().is_none()
    });
    (found, description)
}

/// The properties of a file in an ext volume list its extended attributes:
/// text values as text, POSIX ACLs decoded as `getfacl` writes them.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn properties_show_the_extended_attributes_of_files_in_disk_images() {
    let harness = Harness::with_bytes(
        "vdiskxattrs",
        "features.img",
        &fixture(include_bytes!(
            "../../../../lcmd-formats/tests/fixtures/vdisk/ext-features.img.zst"
        )),
    );
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select("features.img");
    harness.window.activate_selected();
    let image = Location::local(harness.image.parent().unwrap().join("features.img"));
    let at = |inner: &str| Location::Archive {
        container: Box::new(image.clone()),
        inner: ArchivePath(inner.into()),
    };
    harness.wait("root of features.img", &|| harness.loaded(&at("")));
    let partition = harness
        .window
        .panel(Side::Left)
        .entries()
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .find(|name| name.starts_with("ea_inode"))
        .unwrap();
    harness.select(&partition);
    harness.window.activate_selected();
    harness.wait(&partition, &|| harness.loaded(&at(&partition)));
    let xattrs = |name: &str| xattr_rows(&harness, name).0;
    assert_eq!(
        xattrs("readme.txt"),
        [(
            "system.posix_acl_access".to_owned(),
            "user::rw-,user:1234:r--,group::r--,group:2345:rw-,mask::rw-,other::r--".to_owned()
        )]
    );
    let attrs = xattrs("attrs.txt");
    assert!(
        attrs.contains(&("user.comment".to_owned(), "hello from setfattr".to_owned())),
        "{attrs:?}"
    );
    assert!(
        attrs.contains(&("user.big".to_owned(), "x".repeat(3000))),
        "{attrs:?}"
    );
}

/// The properties of a file in a Btrfs volume list its extended attributes
/// as `getfattr` and `getfacl` give them: the POSIX ACL decoded, text values
/// as text, binary values by their size.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn properties_show_the_extended_attributes_of_btrfs_files() {
    let image = fixture(include_bytes!(
        "../../../../lcmd-formats/tests/fixtures/vdisk/btrfs-bare.img.zst"
    ));
    let harness = Harness::with_bytes("vdiskbtrfsxattrs", "volume.img", &image);
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select("volume.img");
    harness.window.activate_selected();
    harness.wait("image root", &|| harness.loaded(&harness.at("")));
    let (readme, description) = xattr_rows(&harness, "readme.txt");
    assert_eq!(
        readme,
        [
            (
                "system.posix_acl_access".to_owned(),
                "user::rw-,user:1234:r--,group::r--,group:2345:rw-,mask::rw-,other::r--".to_owned()
            ),
            ("user.comment".to_owned(), "hello from setfattr".to_owned()),
        ]
    );
    assert_eq!(description, None);
    let (script, _) = xattr_rows(&harness, "script.sh");
    assert_eq!(script.len(), 2, "{script:?}");
    assert_eq!(script[0], ("user.big".to_owned(), "x".repeat(3000)));
    assert_eq!(script[1].0, "user.binary");
    assert!(script[1].1.starts_with("Binary data"), "{script:?}");
}

/// The properties of a file of an NTFS volume list its named streams with
/// their sizes (`Zone.Identifier` among them), and name what a reparse point
/// other than a link makes of a file (an app execution alias with its
/// program, an online-only cloud file).
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn properties_show_named_streams_and_reparse_points_of_ntfs_files() {
    let harness = Harness::with_bytes(
        "vdiskstreams",
        "meta.img",
        &fixture(include_bytes!(
            "../../../../lcmd-formats/tests/fixtures/vdisk/ntfs-meta.img.zst"
        )),
    );
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select("meta.img");
    harness.window.activate_selected();
    let image = Location::local(harness.image.parent().unwrap().join("meta.img"));
    let at = |inner: &str| Location::Archive {
        container: Box::new(image.clone()),
        inner: ArchivePath(inner.into()),
    };
    harness.wait("root of meta.img", &|| harness.loaded(&at("")));
    let properties = |name: &str| {
        harness.select(name);
        harness
            .window
            .interactions()
            .open_properties(crate::properties::Page::General);
        harness.wait(&format!("properties of {name}"), &|| {
            harness.window.visible_dialog().is_some()
        });
    };
    let close = || {
        if let Some(dialog) = harness.window.visible_dialog() {
            dialog.close();
        }
        harness.wait("properties closed", &|| {
            harness.window.visible_dialog().is_none()
        });
    };
    properties("streams.txt");
    let rows = || -> Vec<(String, String)> {
        let Some(dialog) = harness.window.visible_dialog() else {
            return Vec::new();
        };
        descendants(dialog.upcast_ref())
            .into_iter()
            .filter(|widget| widget.widget_name() == "properties-stream")
            .filter_map(|widget| widget.downcast::<libadwaita::ActionRow>().ok())
            .map(|row| {
                (
                    row.title().to_string(),
                    row.subtitle()
                        .map(|text| text.to_string())
                        .unwrap_or_default(),
                )
            })
            .collect()
    };
    harness.wait("named streams", &|| !rows().is_empty());
    let streams = rows();
    let names: Vec<&str> = streams.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["big", "empty", "sparse", "Zone.Identifier"]);
    assert!(streams[3].1.contains("56"), "{streams:?}");
    assert_eq!(streams[0].1, "85.9 KiB", "{streams:?}");
    assert_eq!(property_row(&harness, "properties-reparse"), None);
    close();
    // More streams than a file may carry: the first 256, and a note.
    properties("many streams.txt");
    let note = || -> Option<String> {
        let dialog = harness.window.visible_dialog()?;
        descendants(dialog.upcast_ref())
            .into_iter()
            .find(|widget| widget.widget_name() == "properties-streams")
            .and_then(|widget| widget.downcast::<libadwaita::PreferencesGroup>().ok())
            .and_then(|group| group.description())
            .map(|text| text.to_string())
            .filter(|text| !text.is_empty())
    };
    harness.wait("streams left out", &|| note().is_some());
    assert_eq!(
        note().as_deref(),
        Some("44 more streams are left out (Unpack skips them)")
    );
    assert_eq!(rows().len(), 256);
    close();
    properties("app.exe");
    let alias = property_row(&harness, "properties-reparse").unwrap_or_default();
    assert!(alias.starts_with("App execution alias of C:\\"), "{alias}");
    assert!(alias.ends_with("wt.exe"), "{alias}");
    close();
    harness.select("Cloud");
    harness.window.activate_selected();
    harness.wait("Cloud", &|| harness.loaded(&at("Cloud")));
    properties("online-only.txt");
    assert_eq!(
        property_row(&harness, "properties-reparse").as_deref(),
        Some("Cloud file, online-only: data not on this disk")
    );
    close();
}

/// The properties of files in FAT, exFAT, ext4, Btrfs and NTFS volumes show
/// the creation, access and change times their file systems keep (FAT and
/// exFAT keep no change time; `mkfs.btrfs --rootdir` records no creation
/// time), and a FIFO of a Btrfs volume is a special file.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn properties_show_the_times_of_files_in_disk_images() {
    let harness = Harness::new("vdisktimes");
    let left = harness.image.parent().unwrap().to_path_buf();
    std::fs::write(left.join("card.img"), exfat_volume()).unwrap();
    std::fs::write(left.join("linux.qcow2"), ext4_image()).unwrap();
    std::fs::write(
        left.join("btrfs.qcow2"),
        fixture(include_bytes!(
            "../../../../lcmd-formats/tests/fixtures/vdisk/btrfs-gpt.qcow2.zst"
        )),
    )
    .unwrap();
    std::fs::write(
        left.join("windows.qcow2"),
        fixture(include_bytes!(
            "../../../../lcmd-formats/tests/fixtures/vdisk/ntfs-gpt.qcow2.zst"
        )),
    )
    .unwrap();
    let close = |harness: &Harness| {
        if let Some(dialog) = harness.window.visible_dialog() {
            dialog.close();
        }
        harness.wait("properties closed", &|| {
            harness.window.visible_dialog().is_none()
        });
        harness
            .window
            .dispatch(Msg::Navigate(Location::local(&left)));
        harness.wait("left folder", &|| harness.loaded(&Location::local(&left)));
    };
    let dates_only = Shown {
        created: true,
        accessed: true,
        changed: false,
    };
    shows_times(
        &harness,
        "machine.vhd",
        &[PARTITION],
        "README.TXT",
        dates_only,
    );
    close(&harness);
    shows_times(&harness, "card.img", &[], "README.TXT", dates_only);
    close(&harness);
    let all = Shown {
        created: true,
        accessed: true,
        changed: true,
    };
    shows_times(
        &harness,
        "linux.qcow2",
        &[EXT4_PARTITION],
        "readme.txt",
        all,
    );
    close(&harness);
    let btrfs = Shown {
        created: false,
        accessed: true,
        changed: true,
    };
    shows_times(
        &harness,
        "btrfs.qcow2",
        &[BTRFS_PARTITION],
        "readme.txt",
        btrfs,
    );
    close(&harness);
    let special = shows_times(&harness, "btrfs.qcow2", &[BTRFS_PARTITION], "pipe", btrfs);
    assert_eq!(special.as_deref(), Some("FIFO (named pipe)"));
    close(&harness);
    shows_times(
        &harness,
        "windows.qcow2",
        &[NTFS_PARTITION],
        "readme.txt",
        all,
    );
}

/// The certificate dialog of files encrypted with EFS shown on `harness`.
fn certificate_dialog(harness: &Harness) -> Option<libadwaita::Dialog> {
    harness
        .window
        .visible_dialog()
        .filter(|dialog| dialog.widget_name() == "efs-certificate-dialog")
}

fn wait_certificate_dialog(harness: &Harness) -> libadwaita::Dialog {
    harness.wait("certificate dialog", &|| {
        certificate_dialog(harness).is_some()
    });
    certificate_dialog(harness).unwrap()
}

/// Fills in the certificate dialog and opens the certificate.
fn give_certificate(dialog: &libadwaita::Dialog, file: &std::path::Path, password: &str) {
    dialog_part::<gtk::Entry>(dialog, "efs-certificate-file").set_text(&file.display().to_string());
    dialog_part::<gtk::PasswordEntry>(dialog, "efs-certificate-password").set_text(password);
    dialog_part::<gtk::Button>(dialog, "efs-certificate-open").emit_clicked();
}

/// F3 on an NTFS file encrypted with EFS asks for a certificate (naming the
/// file, the image and the user it is for; no "skip" there), says so when
/// its password is wrong, then shows the file; Cancel closes the viewer. F5
/// asks too, with "Skip encrypted files": a certificate copies the file,
/// skipping leaves it out.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
#[allow(clippy::too_many_lines)]
fn ntfs_efs_files_ask_for_a_certificate() {
    let bytes = fixture(include_bytes!(
        "../../../../lcmd-formats/tests/fixtures/vdisk/ntfs-efs.img.zst"
    ));
    let harness = Harness::with_bytes("vdiskefs", "efs.img", &bytes);
    let certificates = harness.right.parent().unwrap().join("certificates");
    std::fs::create_dir_all(&certificates).unwrap();
    let user = certificates.join("user.pfx");
    std::fs::write(
        &user,
        fixture(include_bytes!(
            "../../../../lcmd-formats/tests/fixtures/vdisk/efs-user.pfx.zst"
        )),
    )
    .unwrap();
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select("efs.img");
    harness.window.activate_selected();
    harness.wait("image root", &|| harness.loaded(&harness.at("")));
    harness.select("Secret");
    harness.window.activate_selected();
    harness.wait("folder", &|| harness.loaded(&harness.at("Secret")));

    // F3: asked, no skip; Cancel closes the viewer.
    harness.select("desx.txt");
    harness.window.panel(Side::Left).view().grab_focus();
    Harness::pump(Duration::from_millis(200));
    harness.press(&["F3"]);
    let dialog = wait_certificate_dialog(&harness);
    let body = dialog_part::<gtk::Label>(&dialog, "efs-certificate-body").label();
    assert!(
        body.contains("desx.txt") && body.contains("efs.img") && body.contains("lcmd user"),
        "{body}"
    );
    assert!(
        descendants(dialog.upcast_ref())
            .iter()
            .all(|widget| widget.widget_name() != "efs-certificate-skip"),
        "the viewer cannot skip"
    );
    assert!(!dialog_part::<gtk::Label>(&dialog, "efs-certificate-error").is_visible());
    dialog_part::<gtk::Button>(&dialog, "efs-certificate-cancel").emit_clicked();
    harness.wait_unlock("dialog closed", &|| certificate_dialog(&harness).is_none());
    harness.wait("viewer closed", &|| {
        !crate::viewer::viewer_integration::inline_viewer_active(&harness.window)
    });

    // F3 again: a wrong password, then the right one shows the file.
    harness.select("aes.txt");
    harness.window.panel(Side::Left).view().grab_focus();
    Harness::pump(Duration::from_millis(200));
    harness.press(&["F3"]);
    let dialog = wait_certificate_dialog(&harness);
    give_certificate(&dialog, &user, "wrong");
    harness.wait_unlock("wrong password shown", &|| {
        dialog_part::<gtk::Label>(&dialog, "efs-certificate-error").is_visible()
    });
    let error = dialog_part::<gtk::Label>(&dialog, "efs-certificate-error").label();
    assert!(error.contains("Wrong password"), "{error}");
    assert!(
        certificate_dialog(&harness).is_some(),
        "the dialog asks again"
    );
    give_certificate(&dialog, &user, "Zażółć user");
    harness.wait_unlock("dialog closed", &|| certificate_dialog(&harness).is_none());
    harness.wait("viewer shows the file", &|| {
        viewer_text(&harness).contains("aes 00000 the quick brown fox")
    });
    harness.press(&["Escape"]);
    harness.wait("viewer closed", &|| {
        !crate::viewer::viewer_integration::inline_viewer_active(&harness.window)
    });

    // F5 after the certificates were forgotten: asked, with skip; the
    // certificate copies the file.
    forget_passwords(&harness);
    harness.select("desx.txt");
    harness.window.panel(Side::Left).view().grab_focus();
    Harness::pump(Duration::from_millis(200));
    harness.press(&["F5"]);
    harness.wait("copy dialog", &|| {
        harness.window.operations().test_has_form()
    });
    Harness::pump(Duration::from_millis(500));
    harness.press(&["Return"]);
    let dialog = wait_certificate_dialog(&harness);
    dialog_part::<gtk::Button>(&dialog, "efs-certificate-skip");
    if let Some(dir) = std::env::var_os("LCMD_SHOTS_DIR").map(PathBuf::from) {
        for (name, scheme) in [
            ("light", libadwaita::ColorScheme::ForceLight),
            ("dark", libadwaita::ColorScheme::ForceDark),
        ] {
            libadwaita::StyleManager::default().set_color_scheme(scheme);
            Harness::pump(Duration::from_millis(300));
            crate::devtools::window_texture(&harness.window)
                .expect("window texture")
                .save_to_png(dir.join(format!("efs-certificate-{name}.png")))
                .expect("save");
        }
        libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::Default);
    }
    give_certificate(&dialog, &user, "Zażółć user");
    let copied = harness.right.join("desx.txt");
    harness.wait("copied file", &|| {
        std::fs::read(&copied).is_ok_and(|data| data.starts_with(b"desx 00000 the quick"))
    });
    assert_eq!(std::fs::read(&copied).unwrap().len(), 700);

    // F5 on a file of someone else: skipped, not copied.
    harness.select("stranger.txt");
    harness.window.panel(Side::Left).view().grab_focus();
    Harness::pump(Duration::from_millis(200));
    harness.press(&["F5"]);
    harness.wait("copy dialog", &|| {
        harness.window.operations().test_has_form()
    });
    Harness::pump(Duration::from_millis(500));
    harness.press(&["Return"]);
    let dialog = wait_certificate_dialog(&harness);
    let body = dialog_part::<gtk::Label>(&dialog, "efs-certificate-body").label();
    assert!(body.contains("lcmd stranger"), "{body}");
    dialog_part::<gtk::Button>(&dialog, "efs-certificate-skip").emit_clicked();
    harness.wait_unlock("dialog closed", &|| certificate_dialog(&harness).is_none());
    Harness::pump(Duration::from_millis(1000));
    assert!(!harness.right.join("stranger.txt").exists());
}

/// Every widget below `root`, `root` included.
fn widgets_below(root: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut all = vec![root.clone()];
    let mut child = root.first_child();
    while let Some(widget) = child {
        all.extend(widgets_below(&widget));
        child = widget.next_sibling();
    }
    all
}

/// Quick View reads a file inside a disk image through the VFS, as F3 does
/// (it once showed "Preview is available for local files only" for every
/// file that was not on the local disk).
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn quick_view_shows_a_file_inside_a_disk_image() {
    let harness = Harness::new("vdiskquick");
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select("machine.vhd");
    harness.window.activate_selected();
    harness.wait("image root", &|| harness.loaded(&harness.at("")));
    harness.select(PARTITION);
    harness.window.activate_selected();
    harness.wait("partition", &|| harness.loaded(&harness.at(PARTITION)));
    harness.select("Documents");
    harness.window.activate_selected();
    let folder = format!("{PARTITION}/Documents");
    harness.wait("folder", &|| harness.loaded(&harness.at(&folder)));
    harness.select("Guide with a long name.txt");
    crate::viewer::viewer_integration::toggle_quick_view(&harness.window);
    let shown = || -> String {
        let slot = harness.window.quick_view_state().borrow();
        let Some(view) = slot.as_ref() else {
            return String::new();
        };
        widgets_below(&view.container_widget())
            .iter()
            .filter_map(|widget| {
                if let Some(text) = widget.downcast_ref::<gtk::TextView>() {
                    let buffer = text.buffer();
                    Some(
                        buffer
                            .text(&buffer.start_iter(), &buffer.end_iter(), false)
                            .to_string(),
                    )
                } else {
                    widget
                        .downcast_ref::<gtk::Label>()
                        .map(|l| l.text().to_string())
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    harness.wait("quick view text", &|| {
        shown().contains("The guide inside the disk image.")
    });
    assert!(!shown().contains("local files only"));
    // Another file follows the cursor.
    harness.select("OTHER.TXT");
    harness.wait("quick view follows", &|| shown().contains("other"));
}

fn find_named(root: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
    descendants(root)
        .into_iter()
        .find(|widget| widget.widget_name() == name)
}

fn row_subtitle(root: &gtk::Widget, name: &str) -> Option<String> {
    find_named(root, name)
        .and_downcast::<libadwaita::ActionRow>()
        .and_then(|row| row.subtitle())
        .map(|text| text.to_string())
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn quick_view_shows_metadata_of_files_and_folders_in_disk_images() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let png = gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, true, 8, 8, 5)
        .unwrap()
        .save_to_bufferv("png", &[])
        .unwrap();
    let volume = fat_builder::FatBuilder::floppy()
        .label("TEST DISK")
        .file("PICTURE.PNG", &png)
        .file("Documents/OTHER.TXT", b"other")
        .build()
        .bytes;
    let disk = vdisk_builder::MbrDisk::new()
        .primary(0x01, 2048, &volume)
        .build();
    let image = vdisk_builder::vhd_dynamic(&disk.bytes, 64 * 1024).bytes;
    let harness = Harness::with_bytes("vdiskquickmeta", "machine.vhd", &image);
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.select("machine.vhd");
    harness.window.activate_selected();
    harness.wait("image root", &|| harness.loaded(&harness.at("")));
    harness.select(PARTITION);
    harness.window.activate_selected();
    harness.wait("partition", &|| harness.loaded(&harness.at(PARTITION)));
    crate::viewer::viewer_integration::toggle_quick_view(&harness.window);
    let root = || -> gtk::Widget {
        let slot = harness.window.quick_view_state().borrow();
        slot.as_ref().expect("quick view").container_widget()
    };
    // A folder of the image: counted through the image's VFS.
    harness.select("Documents");
    harness.wait("folder contents", &|| {
        row_subtitle(&root(), "metadata-contents-files").is_some_and(|text| text == "1")
    });
    assert_eq!(
        row_subtitle(&root(), "metadata-file-name").as_deref(),
        Some("Documents")
    );
    assert_eq!(
        row_subtitle(&root(), "metadata-contents-size").as_deref(),
        Some("5 bytes")
    );
    // A file of the image: its entry and the metadata of its content.
    harness.select("PICTURE.PNG");
    harness.wait("member viewer", &|| {
        find_named(&root(), "viewer-mode-metadata").is_some()
    });
    harness.wait("the picture", &|| {
        find_named(&root(), "viewer-mode-preview")
            .and_downcast::<gtk::ToggleButton>()
            .is_some_and(|button| button.is_active())
    });
    find_named(&root(), "viewer-mode-metadata")
        .and_downcast::<gtk::ToggleButton>()
        .expect("metadata button")
        .emit_clicked();
    harness.wait("member metadata", &|| {
        row_subtitle(&root(), "metadata-field-image.dimensions").is_some()
    });
    assert_eq!(
        row_subtitle(&root(), "metadata-field-image.dimensions").as_deref(),
        Some("8 × 5")
    );
    assert_eq!(
        row_subtitle(&root(), "metadata-file-name").as_deref(),
        Some("PICTURE.PNG")
    );
    assert!(row_subtitle(&root(), "metadata-file-modified").is_some());
    assert!(
        row_subtitle(&root(), "metadata-file-size")
            .is_some_and(|text| text.contains(&format!("{} bytes", png.len()))),
        "size of the file in the image"
    );
    harness.window.close();
}

//! GUI tests of files and folders that cannot be read (mode 000; tests run as
//! a normal user) and of "Open as administrator": Enter or Right on an
//! unreadable disk image or archive shows the "Permission denied" page (it
//! used to do nothing: the image was taken for a plain file), Enter on an
//! unreadable plain file says so in a notice naming it; where the `GVfs` admin
//! backend counts as available (a test hook stands for GIO's scheme list) the
//! page, the notice, the context menu and the command palette offer to open
//! the location as administrator, which navigates to its `admin:///` form
//! (mounting is faked: polkit cannot authenticate here) and shows the badge in
//! the path bar; a failed authentication shows its reason on the error page.
//! Each test is ignored and runs in its own process on an isolated X11 display.
#![allow(clippy::unused_self, dead_code)]

#[path = "../../../../lcmd-formats/tests/support/fat_builder.rs"]
mod fat_builder;
#[path = "../../../../lcmd-formats/tests/support/vdisk_builder.rs"]
mod vdisk_builder;

use crate::tests::patience::PATIENCE;
use std::cell::RefCell;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use lcmd_core::location::ArchivePath;
use lcmd_core::{AppState, ConfigStore, LoadState, Location, Msg, Side};

use crate::window::{LcmdWindow, WindowOptions};

/// The names made unreadable in the test folder.
const LOCKED: [&str; 4] = ["locked", "machine.vdi", "files.zip", "secret.txt"];

struct Harness {
    window: LcmdWindow,
    root: PathBuf,
    _app: libadwaita::Application,
}

fn vdi() -> Vec<u8> {
    let floppy = fat_builder::FatBuilder::floppy()
        .file("README.TXT", b"readme")
        .build()
        .bytes;
    let disk = vdisk_builder::MbrDisk::new()
        .primary(0x01, 2048, &floppy)
        .build()
        .bytes;
    vdisk_builder::vdi(&disk, 64 * 1024, vdisk_builder::VDI_NORMAL).bytes
}

impl Harness {
    /// `available`: whether the admin backend counts as available.
    fn new(id: &str, available: bool) -> Self {
        crate::elevate::set_available_for_test(available);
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
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("a.txt"), "a").unwrap();
        }
        std::fs::create_dir_all(work.join("locked")).unwrap();
        std::fs::write(work.join("machine.vdi"), vdi()).unwrap();
        std::fs::write(work.join("files.zip"), b"PK\x05\x06 not read").unwrap();
        std::fs::write(work.join("secret.txt"), b"secret").unwrap();
        for name in LOCKED {
            std::fs::set_permissions(work.join(name), std::fs::Permissions::from_mode(0o000))
                .unwrap();
        }
        assert!(
            std::fs::File::open(work.join("machine.vdi")).is_err(),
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
        harness.wait("listing", &|| harness.listed("secret.txt"));
        harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
        harness.window.panel(Side::Left).view().grab_focus();
        harness
    }

    fn work(&self) -> PathBuf {
        self.root.join("work")
    }

    fn listed(&self, name: &str) -> bool {
        self.window
            .panel(Side::Left)
            .entries()
            .iter()
            .any(|entry| entry.name == name)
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
        Self::pump(Duration::from_millis(200));
    }

    fn entry(&self, name: &str) -> lcmd_core::Entry {
        self.window
            .panel(Side::Left)
            .entries()
            .iter()
            .find(|entry| entry.name == name)
            .map_or_else(|| panic!("{name} not listed"), |entry| (**entry).clone())
    }

    fn failed(&self) -> bool {
        matches!(
            self.window
                .state_snapshot()
                .panel(Side::Left)
                .active_tab()
                .load,
            LoadState::Failed { .. }
        )
    }

    fn location(&self) -> Location {
        self.window.location(Side::Left)
    }

    fn cursor(&self) -> Option<String> {
        self.window
            .panel(Side::Left)
            .selected_entry()
            .map(|entry| entry.name.to_string_lossy().into_owned())
    }

    /// Title, description and "Open as administrator" of the error page, once shown.
    fn error_page(&self) -> (String, String, bool) {
        self.wait("error page", &|| {
            self.window.panel(Side::Left).error_page_state().is_some()
        });
        self.window.panel(Side::Left).error_page_state().unwrap()
    }

    fn menu_offers(&self, name: &str) -> bool {
        fn contains(model: &gio::MenuModel) -> bool {
            (0..model.n_items()).any(|index| {
                model
                    .item_attribute_value(index, "action", None)
                    .and_then(|value| value.get::<String>())
                    .as_deref()
                    == Some("win.open-as-administrator")
                    || ["section", "submenu"].iter().any(|kind| {
                        model
                            .item_link(index, kind)
                            .is_some_and(|linked| contains(&linked))
                    })
            })
        }
        let menu = self.window.interactions().test_item_menu(&self.entry(name));
        contains(menu.upcast_ref())
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        for name in LOCKED {
            let _ = std::fs::set_permissions(
                self.work().join(name),
                std::fs::Permissions::from_mode(0o755),
            );
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn admin(path: &Path) -> Location {
    Location::Remote {
        uri: lcmd_gio::admin::admin_uri(path).unwrap(),
    }
}

fn archive_root(container: Location) -> Location {
    Location::Archive {
        container: Box::new(container),
        inner: ArchivePath(PathBuf::new()),
    }
}

/// Enter (or Right) on an unreadable disk image or archive shows why it
/// cannot be browsed; Left goes back with the cursor on it. Without the admin
/// backend nothing offers administrator rights.
fn unreadable_image(id: &str, name: &str, key: &str) {
    let harness = Harness::new(id, false);
    harness.select(name);
    harness.press(&[key]);
    harness.wait("error page", &|| harness.failed());
    assert_eq!(
        harness.location(),
        archive_root(Location::local(harness.work().join(name)))
    );
    let (title, description, offered) = harness.error_page();
    assert_eq!(title, "Permission denied");
    assert!(description.contains(name), "{description}");
    assert!(!offered, "no admin backend: no button");
    harness.press(&["Left"]);
    harness.wait("back in the folder", &|| {
        harness.location() == Location::local(harness.work()) && !harness.failed()
    });
    harness.wait("cursor", &|| harness.cursor().as_deref() == Some(name));
    assert!(!harness.menu_offers(name));
    assert!(!harness.menu_offers("locked"));
    assert!(!crate::commands::command_palette::available_for_test(
        &harness.window,
        "nav.open-as-administrator"
    ));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn elevate_unreadable_disk_image_enter() {
    unreadable_image("elevate-vdi-enter", "machine.vdi", "Return");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn elevate_unreadable_disk_image_right() {
    unreadable_image("elevate-vdi-right", "machine.vdi", "Right");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn elevate_unreadable_zip_enter() {
    unreadable_image("elevate-zip-enter", "files.zip", "Return");
}

/// "Open as administrator" on the error page of a folder and of a disk image
/// navigates to their `admin:///` form; the path bar shows the badge there.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn elevate_button_opens_folders_and_images_as_administrator() {
    let harness = Harness::new("elevate-button", true);
    let locked = harness.work().join("locked");
    harness.select("locked");
    harness.press(&["Return"]);
    let (title, _, offered) = harness.error_page();
    assert_eq!(title, "Permission denied");
    assert!(offered, "the page offers administrator rights");
    crate::places::gui_tests::places_tests::screenshot("elevate-permission-denied");
    assert!(!harness.window.elevated_badge_shown(Side::Left));
    harness
        .window
        .panel(Side::Left)
        .elevate_button()
        .emit_clicked();
    harness.wait("admin location", &|| harness.location() == admin(&locked));
    assert_eq!(crate::elevate::mounts_for_test(), 1);
    harness.wait("badge", &|| harness.window.elevated_badge_shown(Side::Left));
    // Nothing can authenticate here: the listing fails, on the error page.
    harness.wait("listing fails", &|| harness.failed());
    let (_, _, offered) = harness.error_page();
    assert!(!offered, "already opened as administrator");
    crate::places::gui_tests::places_tests::screenshot("elevate-admin-location");

    harness.window.dispatch(Msg::HistoryBack);
    harness.wait("back to the local folder", &|| {
        harness.location() == Location::local(&locked)
    });
    harness.wait("no badge", &|| {
        !harness.window.elevated_badge_shown(Side::Left)
    });

    harness
        .window
        .dispatch(Msg::Navigate(Location::local(harness.work())));
    harness.wait("listing", &|| harness.listed("machine.vdi"));
    harness.select("machine.vdi");
    harness.press(&["Return"]);
    let (title, _, offered) = harness.error_page();
    assert_eq!(title, "Permission denied");
    assert!(offered);
    harness
        .window
        .panel(Side::Left)
        .elevate_button()
        .emit_clicked();
    let image = archive_root(admin(&harness.work().join("machine.vdi")));
    harness.wait("admin image", &|| harness.location() == image);
    assert_eq!(crate::elevate::mounts_for_test(), 2);
    harness.wait("badge", &|| harness.window.elevated_badge_shown(Side::Left));
}

/// A failed (or cancelled) authentication leaves the panel on the location
/// with the reason; Left goes to its parent like on any error page.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn elevate_failed_authentication_shows_the_reason() {
    let harness = Harness::new("elevate-failed", true);
    crate::elevate::set_mount_result_for_test(Err("Not authorized (test)".to_owned()));
    let locked = harness.work().join("locked");
    harness.select("locked");
    harness.press(&["Return"]);
    harness.error_page();
    harness
        .window
        .panel(Side::Left)
        .elevate_button()
        .emit_clicked();
    harness.wait("admin location", &|| harness.location() == admin(&locked));
    harness.wait("failed", &|| harness.failed());
    let (title, description, offered) = harness.error_page();
    assert_eq!(title, "Unable to open folder");
    assert_eq!(description, "Not authorized (test)");
    assert!(!offered);
    // Retry asks again.
    harness
        .window
        .panel(Side::Left)
        .retry_button()
        .emit_clicked();
    harness.wait("second attempt", &|| crate::elevate::mounts_for_test() == 2);
    harness.wait("failed again", &|| {
        harness
            .window
            .panel(Side::Left)
            .error_page_state()
            .is_some_and(|(_, description, _)| description == "Not authorized (test)")
    });
    harness.window.panel(Side::Left).retry_button().grab_focus();
    harness.press(&["Left"]);
    harness.wait("parent", &|| harness.location() == admin(&harness.work()));
}

/// The command (palette, shortcut) and the context menu: on a folder it opens
/// the folder as administrator; on a plain file the folder, with the cursor
/// on the file. Enter on an unreadable plain file says so, naming it.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn elevate_command_menu_and_notice() {
    let harness = Harness::new("elevate-command", true);
    assert!(harness.menu_offers("locked"));
    assert!(harness.menu_offers("machine.vdi"));
    assert!(harness.menu_offers("files.zip"));
    assert!(!harness.menu_offers("a.txt"));
    harness.select("secret.txt");
    harness.press(&["Return"]);
    harness.wait("notice", &|| !crate::elevate::notices_for_test().is_empty());
    let (text, button) = crate::elevate::notices_for_test().pop().unwrap();
    assert_eq!(text, "Cannot open “secret.txt”: permission denied");
    assert_eq!(button.as_deref(), Some("Open as administrator"));
    assert_eq!(harness.location(), Location::local(harness.work()));
    assert!(!harness.failed());

    harness.select("locked");
    assert!(crate::commands::command_palette::available_for_test(
        &harness.window,
        "nav.open-as-administrator"
    ));
    gio::prelude::ActionGroupExt::activate_action(&harness.window, "open-as-administrator", None);
    harness.wait("admin folder", &|| {
        harness.location() == admin(&harness.work().join("locked"))
    });

    harness
        .window
        .dispatch(Msg::Navigate(Location::local(harness.work())));
    harness.wait("listing", &|| harness.listed("secret.txt"));
    harness.select("a.txt");
    gio::prelude::ActionGroupExt::activate_action(&harness.window, "open-as-administrator", None);
    harness.wait("admin parent", &|| {
        harness.location() == admin(&harness.work())
    });
}

/// The error page is usable from the keyboard: "Open as administrator" has
/// the focus, Up and Down move between the buttons, A and R press them, and
/// the mnemonics are underlined.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn elevate_page_keys() {
    let harness = Harness::new("elevate-page-keys", true);
    let locked = harness.work().join("locked");
    harness.select("locked");
    harness.press(&["Return"]);
    let (_, _, offered) = harness.error_page();
    assert!(offered);
    let panel = harness.window.panel(Side::Left);
    let elevate = panel.elevate_button();
    let retry = panel.retry_button();
    // The underline is part of the label (GTK shows mnemonics only with Alt held).
    let marked = |button: &gtk::Button| {
        button
            .child()
            .and_downcast::<gtk::Label>()
            .map(|label| label.label().to_string())
    };
    assert_eq!(
        marked(&elevate).as_deref(),
        Some("Open as <u>a</u>dministrator")
    );
    assert_eq!(marked(&retry).as_deref(), Some("<u>R</u>etry"));
    assert!(!elevate.uses_underline() && !retry.uses_underline());
    assert!(elevate.is_focus(), "the administrator button has the focus");
    harness.press(&["Down"]);
    assert!(retry.is_focus(), "Down moves to Retry");
    harness.press(&["Up"]);
    assert!(elevate.is_focus(), "Up moves back");
    // A letter that is no mnemonic must not start a search.
    harness.press(&["z"]);
    let search = harness
        .window
        .state_snapshot()
        .active_tab()
        .filter
        .quick_search
        .clone();
    assert_eq!(search, "");
    harness.press(&["r"]);
    harness.error_page();
    harness.press(&["a"]);
    harness.wait("admin location", &|| harness.location() == admin(&locked));
    harness
        .window
        .dispatch(Msg::Navigate(Location::local(&locked)));
    harness
        .window
        .dispatch(Msg::Navigate(Location::local(harness.work())));
    harness.wait("listing", &|| harness.listed("locked"));

    // Both panels: the right one shows the page, the left (active) one a list.
    // Neither the letters nor Alt+letter reach the page of the inactive panel.
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    harness
        .window
        .dispatch(Msg::Navigate(Location::local(&locked)));
    harness.wait("right page", &|| {
        harness
            .window
            .panel(Side::Right)
            .error_page_state()
            .is_some()
    });
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.window.panel(Side::Left).focus_cursor_row();
    let mounts = crate::elevate::mounts_for_test();
    harness.press(&["Alt_L+a"]);
    harness.press(&["Alt_L+r"]);
    assert_eq!(crate::elevate::mounts_for_test(), mounts);
    assert_eq!(harness.location(), Location::local(harness.work()));
    // The right panel active: Alt+A presses its button.
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    harness.press(&["Alt_L+a"]);
    harness.wait("right admin", &|| {
        crate::elevate::mounts_for_test() == mounts + 1
    });
    assert_eq!(harness.location(), Location::local(harness.work()));
}

/// "Open without administrator rights" and a click on the key icon return an
/// elevated panel to normal rights at the same path, also for an archive or
/// disk image; the command is offered only while the panel is elevated.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn elevate_leave_by_command_and_by_the_badge() {
    let harness = Harness::new("elevate-leave", true);
    let palette = |harness: &Harness| {
        crate::commands::command_palette::available_for_test(
            &harness.window,
            "nav.leave-administrator",
        )
    };
    assert!(!palette(&harness), "not elevated: not offered");
    let badge = harness.window.elevated_badge_button(Side::Left);
    assert!(!badge.is_visible());

    let work = harness.work();
    harness
        .window
        .dispatch(Msg::Navigate(admin(&work.join("locked"))));
    harness.wait("badge", &|| harness.window.elevated_badge_shown(Side::Left));
    assert!(palette(&harness));
    assert!(
        badge
            .tooltip_text()
            .is_some_and(|text| text.contains("normal rights"))
    );
    gio::prelude::ActionGroupExt::activate_action(&harness.window, "leave-administrator", None);
    harness.wait("normal location", &|| {
        harness.location() == Location::local(work.join("locked"))
    });
    harness.wait("no badge", &|| {
        !harness.window.elevated_badge_shown(Side::Left)
    });
    // The folder cannot be read: the page offers administrator rights again.
    let (title, _, offered) = harness.error_page();
    assert_eq!(title, "Permission denied");
    assert!(offered);
    assert!(!palette(&harness));

    // A member of a disk image: the same member path, the image opened normally.
    let image = work.join("machine.vdi");
    let member = Location::Archive {
        container: Box::new(admin(&image)),
        inner: ArchivePath(PathBuf::from("Partition 1")),
    };
    harness.window.dispatch(Msg::Navigate(member));
    harness.wait("badge", &|| harness.window.elevated_badge_shown(Side::Left));
    // The click does the same as the command.
    badge.emit_clicked();
    let plain = Location::Archive {
        container: Box::new(Location::local(&image)),
        inner: ArchivePath(PathBuf::from("Partition 1")),
    };
    harness.wait("normal image location", &|| harness.location() == plain);
    harness.wait("no badge", &|| {
        !harness.window.elevated_badge_shown(Side::Left)
    });
}

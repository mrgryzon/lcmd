//! GUI tests of "Split file…" and "Combine files…": the split dialog writes
//! the parts, the `.crc` and `.sha256` files; the combine dialog joins them,
//! reports the verification and offers to delete a result that does not match.
//! Ignored: each must run in its own process on an isolated X11 display (see
//! `places_tests`).
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::checksum::{Algorithm, format_line, hash_bytes};
use lcmd_core::split::{SizeUnit, crc_file_text, part_name};
use lcmd_core::{AppState, ConfigStore, Location, Side};

use crate::{
    places::gui_tests::places_tests::screenshot,
    window::{LcmdWindow, WindowOptions},
};

/// 3.5 parts of one million bytes.
const SIZE: usize = 3_500_000;

fn content() -> Vec<u8> {
    (0..SIZE)
        .map(|index| u8::try_from((index * 31 + index / 977) % 256).unwrap())
        .collect()
}

struct Harness {
    window: LcmdWindow,
    _app: libadwaita::Application,
    directory: std::path::PathBuf,
}

impl Harness {
    fn new(id: &str) -> Self {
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
        std::fs::create_dir_all(directory.join("config")).unwrap();
        let work = directory.join("work");
        std::fs::create_dir_all(work.join("data")).unwrap();
        std::fs::write(work.join("data/a.txt"), "abc").unwrap();
        std::fs::write(work.join("data/big.bin"), content()).unwrap();
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(work.join("data")), Location::local(&work)),
            WindowOptions {
                show_parent: false,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1100, 800);
        window.present();
        let harness = Self {
            window,
            _app: app,
            directory,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.wait("listing", &|| harness.contains("a.txt"));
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

    fn data(&self) -> std::path::PathBuf {
        self.directory.join("work/data")
    }

    fn entries(&self) -> Vec<std::sync::Arc<lcmd_core::Entry>> {
        self.window.panel(Side::Left).entries()
    }

    fn contains(&self, name: &str) -> bool {
        self.entries()
            .iter()
            .any(|entry| entry.name.to_string_lossy() == name)
    }

    /// Puts the cursor of the left panel on the file `name`.
    fn select(&self, name: &str) {
        self.wait(name, &|| self.contains(name));
        let selection = self.window.panel(Side::Left).selection();
        let position = (0..selection.n_items())
            .find(|&index| {
                selection
                    .item(index)
                    .and_downcast::<crate::panel::entry_object::EntryObject>()
                    .and_then(|object| object.entry())
                    .is_some_and(|entry| entry.name.to_string_lossy() == name)
            })
            .unwrap_or_else(|| panic!("{name} not listed"));
        selection.set_selected(position);
        self.window
            .dispatch(lcmd_core::Msg::SwitchActiveTo(Side::Left));
        Self::pump(Duration::from_millis(100));
    }

    fn find(&self, name: &str) -> Option<gtk::Widget> {
        fn walk(widget: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
            if widget.widget_name() == name {
                return Some(widget.clone());
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                if let Some(found) = walk(&current, name) {
                    return Some(found);
                }
                child = current.next_sibling();
            }
            None
        }
        walk(self.window.upcast_ref(), name)
    }

    fn get<T: IsA<gtk::Widget>>(&self, name: &str) -> T {
        self.find(name)
            .unwrap_or_else(|| panic!("missing widget {name}"))
            .downcast::<T>()
            .unwrap_or_else(|_| panic!("widget {name} has another type"))
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

impl Harness {
    fn work(&self) -> std::path::PathBuf {
        self.directory.join("work")
    }

    fn toasts(&self) -> Vec<String> {
        fn collect(widget: &gtk::Widget, inside: bool, found: &mut Vec<String>) {
            let inside = inside || widget.css_name() == "toast";
            if inside && let Some(label) = widget.downcast_ref::<gtk::Label>() {
                found.push(label.text().to_string());
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                collect(&current, inside, found);
                child = current.next_sibling();
            }
        }
        let mut found = Vec::new();
        collect(self.window.upcast_ref(), false, &mut found);
        found
    }

    fn toast_with(&self, text: &str) -> bool {
        self.toasts().iter().any(|toast| toast.contains(text))
    }

    /// Splits `big.bin` into parts of one million bytes in the left panel's folder.
    fn split_here(&self) {
        self.select("big.bin");
        self.window.operations().split_file();
        self.wait("split dialog", &|| self.find("split-dialog").is_some());
        Self::pump(Duration::from_millis(300));
        let sizes = self.get::<gtk::DropDown>("split-size");
        sizes.set_selected(u32::try_from(lcmd_core::split::PRESETS.len()).unwrap());
        self.get::<gtk::SpinButton>("split-custom-amount")
            .set_value(1.0);
        let mb = SizeUnit::ALL
            .iter()
            .position(|unit| *unit == SizeUnit::Mb)
            .unwrap();
        self.get::<gtk::DropDown>("split-custom-unit")
            .set_selected(u32::try_from(mb).unwrap());
        self.get::<gtk::Entry>("split-folder")
            .set_text(&self.data().display().to_string());
        self.get::<gtk::Button>("split-submit").emit_clicked();
        let last = self.data().join(part_name("big.bin", 4));
        self.wait("parts written", &|| {
            last.is_file() && self.data().join("big.bin.sha256").is_file()
        });
        self.wait("dialog closed", &|| self.find("split-dialog").is_none());
        self.window.dispatch(lcmd_core::Msg::Refresh);
        self.wait("parts listed", &|| self.contains("big.bin.004"));
    }

    fn combine_as(&self, name: &str) {
        self.select("big.bin.001");
        self.window.operations().combine_files();
        self.wait("combine dialog", &|| self.find("combine-dialog").is_some());
        Self::pump(Duration::from_millis(300));
        self.get::<gtk::Entry>("combine-name").set_text(name);
        self.get::<gtk::Button>("combine-submit").emit_clicked();
        self.wait("dialog closed", &|| self.find("combine-dialog").is_none());
    }
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn split_dialog_writes_parts_crc_and_sha256_files() {
    let h = Harness::new("splitdialog");
    let data = content();
    h.select("big.bin");
    h.window.operations().split_file();
    h.wait("split dialog", &|| h.find("split-dialog").is_some());
    Harness::pump(Duration::from_millis(300));
    // The other panel's folder is suggested.
    assert_eq!(
        h.get::<gtk::Entry>("split-folder").text(),
        h.work().display().to_string()
    );
    assert!(h.get::<gtk::CheckButton>("split-checksum").is_active());
    // A preset shows the number of parts: 3.5 MB file, 700 MB CD.
    assert_eq!(
        h.get::<gtk::Label>("split-note").label(),
        "The file is written as 1 part (name.001)"
    );
    // A folder that does not exist is refused inline.
    h.get::<gtk::Entry>("split-folder")
        .set_text("/does/not/exist");
    h.get::<gtk::Button>("split-submit").emit_clicked();
    assert!(h.get::<gtk::Label>("split-error").is_visible());
    assert!(h.find("split-dialog").is_some(), "dialog stays");
    h.get::<gtk::Entry>("split-folder")
        .set_text(&h.work().display().to_string());
    assert!(!h.get::<gtk::Label>("split-error").is_visible());
    let sizes = h.get::<gtk::DropDown>("split-size");
    sizes.set_selected(u32::try_from(lcmd_core::split::PRESETS.len()).unwrap());
    assert!(h.get::<gtk::Box>("split-custom").is_visible());
    h.get::<gtk::SpinButton>("split-custom-amount")
        .set_value(1.0);
    let mb = SizeUnit::ALL
        .iter()
        .position(|unit| *unit == SizeUnit::Mb)
        .unwrap();
    h.get::<gtk::DropDown>("split-custom-unit")
        .set_selected(u32::try_from(mb).unwrap());
    assert_eq!(
        h.get::<gtk::Label>("split-note").label(),
        "The file is written as 4 parts (name.001, name.002, …)"
    );
    // The number of parts follows the typing, without Enter or leaving the
    // field.
    let amount = h.get::<gtk::SpinButton>("split-custom-amount");
    amount.set_text("2");
    assert_eq!(
        h.get::<gtk::Label>("split-note").label(),
        "The file is written as 2 parts (name.001, name.002, …)"
    );
    amount.set_text("");
    assert_eq!(
        h.get::<gtk::Label>("split-note").label(),
        "Enter a part size."
    );
    amount.set_text("1");
    screenshot("split-dialog");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::ForceDark);
    screenshot("split-dialog-dark");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::Default);
    h.get::<gtk::Button>("split-submit").emit_clicked();
    let work = h.work();
    h.wait("parts written", &|| {
        work.join("big.bin.crc").is_file() && work.join("big.bin.sha256").is_file()
    });
    for (number, length) in [
        (1_u64, 1_000_000_usize),
        (2, 1_000_000),
        (3, 1_000_000),
        (4, 500_000),
    ] {
        let part = std::fs::read(work.join(part_name("big.bin", number))).unwrap();
        assert_eq!(part.len(), length, "part {number}");
        let start = usize::try_from(number - 1).unwrap() * 1_000_000;
        assert_eq!(part[..], data[start..start + length], "part {number}");
    }
    assert!(!work.join(part_name("big.bin", 5)).exists());
    assert_eq!(
        std::fs::read_to_string(work.join("big.bin.crc")).unwrap(),
        crc_file_text("big.bin", SIZE as u64, lcmd_core::split::crc32(&data))
    );
    assert_eq!(
        std::fs::read_to_string(work.join("big.bin.sha256")).unwrap(),
        format_line(&hash_bytes(Algorithm::Sha256, &data), "big.bin")
    );
    h.wait("dialog closed", &|| h.find("split-dialog").is_none());
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn split_without_a_checksum_file_and_of_a_folder() {
    let h = Harness::new("splitnochecksum");
    // A folder is refused with a toast and no dialog.
    std::fs::create_dir(h.data().join("folder")).unwrap();
    h.window.dispatch(lcmd_core::Msg::Refresh);
    h.select("folder");
    h.window.operations().split_file();
    Harness::pump(Duration::from_millis(300));
    assert!(h.find("split-dialog").is_none());
    assert!(h.toast_with("A folder cannot be split"));
    h.select("big.bin");
    h.window.operations().split_file();
    h.wait("split dialog", &|| h.find("split-dialog").is_some());
    Harness::pump(Duration::from_millis(300));
    h.get::<gtk::CheckButton>("split-checksum")
        .set_active(false);
    h.get::<gtk::Button>("split-submit").emit_clicked();
    let work = h.work();
    h.wait("crc written", &|| work.join("big.bin.crc").is_file());
    assert!(work.join("big.bin.001").is_file());
    Harness::pump(Duration::from_millis(300));
    assert!(!work.join("big.bin.sha256").exists());
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn combine_joins_the_parts_and_reports_the_verification() {
    let h = Harness::new("combineok");
    h.split_here();
    let data = content();
    h.select("big.bin.001");
    h.window.operations().combine_files();
    h.wait("combine dialog", &|| h.find("combine-dialog").is_some());
    Harness::pump(Duration::from_millis(300));
    assert_eq!(h.get::<gtk::Entry>("combine-name").text(), "big.bin");
    assert_eq!(
        h.get::<gtk::Entry>("combine-folder").text(),
        h.work().display().to_string()
    );
    assert_eq!(
        h.get::<gtk::Label>("combine-note").label(),
        "The joined file is compared with the size and CRC-32 from the .crc file and the SHA-256 from the .sha256 file."
    );
    screenshot("combine-dialog");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::ForceDark);
    screenshot("combine-dialog-dark");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::Default);
    // An invalid name is refused inline.
    h.get::<gtk::Entry>("combine-name").set_text("../x");
    h.get::<gtk::Button>("combine-submit").emit_clicked();
    assert!(h.get::<gtk::Label>("combine-error").is_visible());
    h.get::<gtk::Entry>("combine-name").set_text("joined.bin");
    h.get::<gtk::Button>("combine-submit").emit_clicked();
    let joined = h.work().join("joined.bin");
    h.wait("joined", &|| {
        joined.is_file() && h.toast_with("Joined joined.bin")
    });
    assert_eq!(std::fs::read(&joined).unwrap(), data);
    assert!(
        h.toast_with("verified (size, CRC-32, SHA-256)"),
        "{:?}",
        h.toasts()
    );
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn combine_reports_a_corrupted_part_and_offers_to_delete_the_result() {
    let h = Harness::new("combinebad");
    h.split_here();
    let part = h.data().join("big.bin.002");
    let mut bytes = std::fs::read(&part).unwrap();
    bytes[500] ^= 0xFF;
    std::fs::write(&part, bytes).unwrap();
    h.combine_as("joined.bin");
    let joined = h.work().join("joined.bin");
    h.wait("mismatch dialog", &|| h.find("combine-mismatch").is_some());
    // The result is kept.
    assert!(joined.is_file());
    assert_eq!(std::fs::metadata(&joined).unwrap().len(), SIZE as u64);
    screenshot("combine-mismatch");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::ForceDark);
    screenshot("combine-mismatch-dark");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::Default);
    // Delete it from the dialog.
    let alert = h.get::<crate::dialogs::question_dialog::QuestionDialog>("combine-mismatch");
    alert.emit_by_name::<()>("response", &[&"delete"]);
    h.wait("joined file deleted", &|| !joined.exists());
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn combine_reports_a_missing_part_before_joining() {
    let h = Harness::new("combinegap");
    h.split_here();
    std::fs::remove_file(h.data().join("big.bin.003")).unwrap();
    h.window.dispatch(lcmd_core::Msg::Refresh);
    h.wait("part gone", &|| !h.contains("big.bin.003"));
    h.select("big.bin.001");
    h.window.operations().combine_files();
    h.wait("notice", &|| h.toast_with("A part is missing: big.bin.003"));
    assert!(h.find("combine-dialog").is_none());
    assert!(!h.work().join("big.bin").exists());
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn combining_works_from_the_crc_file_and_menus_offer_the_commands() {
    let h = Harness::new("combinecrc");
    h.split_here();
    let menu_has = |name: &str, action: &str| {
        let entry = h
            .entries()
            .into_iter()
            .find(|entry| entry.name.to_string_lossy() == name)
            .unwrap();
        let menu = h.window.interactions().test_item_menu(&entry);
        has_action(menu.upcast_ref::<gio::MenuModel>(), action)
    };
    assert!(menu_has("big.bin.001", "win.combine"));
    assert!(menu_has("big.bin.crc", "win.combine"));
    assert!(!menu_has("a.txt", "win.combine"));
    assert!(menu_has("a.txt", "win.split"));
    h.select("big.bin.crc");
    h.window.operations().combine_files();
    h.wait("combine dialog", &|| h.find("combine-dialog").is_some());
    Harness::pump(Duration::from_millis(300));
    assert_eq!(h.get::<gtk::Entry>("combine-name").text(), "big.bin");
    h.get::<gtk::Button>("combine-submit").emit_clicked();
    let joined = h.work().join("big.bin");
    h.wait("joined", &|| h.toast_with("Joined big.bin"));
    assert_eq!(std::fs::read(&joined).unwrap(), content());
}

fn has_action(model: &gio::MenuModel, action: &str) -> bool {
    (0..model.n_items()).any(|index| {
        let found = model
            .item_attribute_value(index, "action", None)
            .and_then(|value| value.get::<String>());
        found.as_deref() == Some(action)
            || ["section", "submenu"].iter().any(|kind| {
                model
                    .item_link(index, kind)
                    .is_some_and(|linked| has_action(&linked, action))
            })
    })
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_shorter_split_offers_to_remove_the_parts_of_the_longer_one() {
    use libadwaita::prelude::AdwApplicationWindowExt;
    let h = Harness::new("splitstale");
    let data = h.data();
    std::fs::write(data.join(part_name("big.bin", 5)), "old").unwrap();
    std::fs::write(data.join(part_name("big.bin", 6)), "old").unwrap();
    let question = || {
        h.window
            .visible_dialog()
            .filter(|dialog| dialog.widget_name() == "split-stale-parts")
            .and_downcast::<crate::dialogs::question_dialog::QuestionDialog>()
    };
    h.split_here();
    h.wait("the question", &|| question().is_some());
    let dialog = question().unwrap();
    assert_eq!(
        dialog.heading().as_deref(),
        Some("2 old parts are left over")
    );
    assert!(
        dialog.body().contains("big.bin.005 … big.bin.006"),
        "{}",
        dialog.body()
    );
    // Keeping is the default, also for Esc.
    assert_eq!(dialog.default_response().as_deref(), Some("keep"));
    Harness::pump(Duration::from_millis(500));
    screenshot("split-stale-parts");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::ForceDark);
    Harness::pump(Duration::from_millis(500));
    screenshot("split-stale-parts-dark");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::Default);
    dialog.respond("remove");
    h.wait("the old parts gone", &|| {
        !data.join(part_name("big.bin", 5)).exists() && !data.join(part_name("big.bin", 6)).exists()
    });
    for number in 1..=4 {
        assert!(
            data.join(part_name("big.bin", number)).is_file(),
            "{number}"
        );
    }
}

//! GUI tests of the checksum commands: the create dialog writes a checksum
//! file, the verify command lists OK and failed files, the context menu offers
//! verification for checksum files only. Ignored: each must run in its own
//! process on an isolated X11 display (see `places_tests`).
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    fmt::Write as _,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::checksum::{Algorithm, hash_bytes, parse};
use lcmd_core::{AppState, ConfigStore, Location, Side};

use crate::{
    places::gui_tests::places_tests::screenshot,
    window::{LcmdWindow, WindowOptions},
};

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
        std::fs::write(work.join("data/b.txt"), "second file").unwrap();
        std::fs::write(work.join("data/c.txt"), "third").unwrap();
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

fn contains(model: &gio::MenuModel) -> bool {
    (0..model.n_items()).any(|index| {
        let action = model
            .item_attribute_value(index, "action", None)
            .and_then(|value| value.get::<String>());
        action.as_deref() == Some("win.checksum-verify")
            || ["section", "submenu"].iter().any(|kind| {
                model
                    .item_link(index, kind)
                    .is_some_and(|linked| contains(&linked))
            })
    })
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn create_dialog_writes_a_checksum_file() {
    let h = Harness::new("checksumcreate");
    h.select("a.txt");
    h.window.operations().checksum_create();
    h.wait("create dialog", &|| {
        h.find("checksum-create-dialog").is_some()
    });
    Harness::pump(Duration::from_millis(300));
    // One file selected: the suggested name is `<file>.sha256`.
    assert_eq!(h.get::<gtk::Entry>("checksum-name").text(), "a.txt.sha256");
    // The name follows the algorithm while it is the suggested one.
    let algorithm = h.get::<gtk::DropDown>("checksum-algorithm");
    let md5 = Algorithm::ALL
        .iter()
        .position(|candidate| *candidate == Algorithm::Md5)
        .unwrap();
    algorithm.set_selected(u32::try_from(md5).unwrap());
    assert_eq!(h.get::<gtk::Entry>("checksum-name").text(), "a.txt.md5");
    algorithm.set_selected(0);
    assert_eq!(h.get::<gtk::Entry>("checksum-name").text(), "a.txt.sha256");
    // A name with a folder is refused.
    h.get::<gtk::Entry>("checksum-name").set_text("../x.sha256");
    h.get::<gtk::Button>("checksum-submit").emit_clicked();
    assert!(h.get::<gtk::Label>("checksum-error").is_visible());
    assert!(h.find("checksum-create-dialog").is_some(), "dialog stays");
    h.get::<gtk::Entry>("checksum-name").set_text("sums.sha256");
    // The complaint goes away with the wrong name.
    assert!(!h.get::<gtk::Label>("checksum-error").is_visible());
    screenshot("checksum-create");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::ForceDark);
    screenshot("checksum-create-dark");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::Default);
    h.get::<gtk::Button>("checksum-submit").emit_clicked();
    let sums = h.data().join("sums.sha256");
    // The job creates the file and then writes it: wait for the content, not
    // for the file (Windows showed the empty file in between).
    h.wait("checksum file written", &|| {
        std::fs::read_to_string(&sums).is_ok_and(|text| !text.is_empty())
    });
    let text = std::fs::read_to_string(&sums).unwrap();
    assert_eq!(
        text,
        format!("{}  a.txt\n", hash_bytes(Algorithm::Sha256, b"abc"))
    );
    h.wait("dialog closed", &|| {
        h.find("checksum-create-dialog").is_none()
    });
    // The new file shows up in the panel.
    h.wait("listed", &|| h.contains("sums.sha256"));
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn verify_shows_ok_and_failed_counts_and_selects_failures() {
    let h = Harness::new("checksumverify");
    // Not a checksum file: a toast, no job, no dialog.
    h.select("b.txt");
    h.window.operations().checksum_verify();
    Harness::pump(Duration::from_millis(300));
    assert!(h.find("checksum-results-dialog").is_none());

    let data = h.data();
    let mut sums = String::new();
    for name in ["a.txt", "b.txt", "c.txt"] {
        let bytes = std::fs::read(data.join(name)).unwrap();
        let _ = writeln!(sums, "{}  {name}", hash_bytes(Algorithm::Sha256, &bytes));
    }
    let _ = writeln!(sums, "{}  gone.txt", hash_bytes(Algorithm::Sha256, b"x"));
    std::fs::write(data.join("SHA256SUMS"), &sums).unwrap();
    assert_eq!(parse(&sums, None).entries.len(), 4);
    std::fs::write(data.join("b.txt"), "tampered").unwrap();
    h.window.dispatch(lcmd_core::Msg::Refresh);
    h.select("SHA256SUMS");
    h.window.operations().checksum_verify();
    h.wait("results", &|| h.find("checksum-results-dialog").is_some());
    Harness::pump(Duration::from_millis(400));
    assert_eq!(
        h.get::<gtk::Label>("checksum-summary").label(),
        "2 OK · 1 failed · 1 missing · 0 other problems"
    );
    screenshot("checksum-results");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::ForceDark);
    screenshot("checksum-results-dark");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::Default);
    // Only the problems.
    let only = h.get::<gtk::CheckButton>("checksum-only-problems");
    only.set_active(true);
    let list = h.get::<gtk::ListView>("checksum-results");
    assert_eq!(list.model().unwrap().n_items(), 2);
    only.set_active(false);
    assert_eq!(list.model().unwrap().n_items(), 4);
    // The failed file is marked in the panel.
    h.get::<gtk::Button>("checksum-select-failed")
        .emit_clicked();
    h.wait("failed file marked", &|| {
        let state = h.window.state_snapshot();
        let tab = state.panel(Side::Left).active_tab();
        tab.listing
            .entries
            .iter()
            .any(|entry| entry.name == "b.txt" && tab.marks.contains(&entry.key()))
    });
    let state = h.window.state_snapshot();
    let marked = state.panel(Side::Left).active_tab().marks.len();
    assert_eq!(marked, 1, "only the failed file is marked");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn context_menu_offers_verification_for_checksum_files_only() {
    let h = Harness::new("checksummenu");
    std::fs::write(h.data().join("a.txt.sha256"), "").unwrap();
    h.window.dispatch(lcmd_core::Msg::Refresh);
    h.wait("listed", &|| h.contains("a.txt.sha256"));
    let menu_has = |name: &str| {
        let entry = h
            .entries()
            .into_iter()
            .find(|entry| entry.name.to_string_lossy() == name)
            .unwrap();
        let menu = h.window.interactions().test_item_menu(&entry);
        contains(menu.upcast_ref::<gio::MenuModel>())
    };
    assert!(menu_has("a.txt.sha256"));
    assert!(!menu_has("a.txt"));
}

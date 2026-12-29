//! GUI test of the notice about member names of an archive that were changed
//! to be safe, its Details dialog and the "Name in archive" of Properties.
//! Ignored: runs in its own process on an isolated X11 display.
#![allow(clippy::unused_self, dead_code)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Msg, Side};

use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    /// The left folder, named "Photos".
    left: PathBuf,
    right: PathBuf,
    directory: PathBuf,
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
        let left = directory.join("Photos");
        let right = directory.join("target");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        std::fs::create_dir_all(directory.join("config")).unwrap();
        std::fs::write(left.join("a.txt"), "a").unwrap();
        std::fs::write(left.join("b.txt"), "b").unwrap();
        crate::tests::test_input::write_zip(&left.join("one.zip"), &[("first.txt", "1")]);
        crate::tests::test_input::write_zip(
            &left.join("odd.zip"),
            &[("/abs.txt", "a"), ("../up.txt", "u"), ("ok.txt", "o")],
        );
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&left), Location::local(&right)),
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
            left,
            right,
            directory,
            _app: app,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.wait("left listing", &|| {
            harness
                .window
                .panel(Side::Left)
                .entries()
                .iter()
                .any(|entry| entry.name == "one.zip")
        });
        harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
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
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            Self::pump(Duration::from_millis(20));
        }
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

    fn mark(&self, names: &[&str]) {
        let keys = self
            .window
            .panel(Side::Left)
            .entries()
            .iter()
            .filter(|entry| names.iter().any(|name| entry.name == *name))
            .map(|entry| entry.key())
            .collect();
        self.window.dispatch(Msg::SetMarks {
            side: Side::Left,
            keys,
        });
        Self::pump(Duration::from_millis(100));
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn opening_an_archive_with_changed_names_tells_once_and_lists_them() {
    let h = Harness::new("archivenames");
    let archive = Location::Archive {
        container: Box::new(Location::local(h.left.join("odd.zip"))),
        inner: lcmd_core::location::ArchivePath(PathBuf::new()),
    };
    h.window.dispatch(Msg::Navigate(archive.clone()));
    let outside = lcmd_core::vfs::archive::member_names::outside_folder_name();
    h.wait("archive listing", &|| {
        let names: Vec<String> = h
            .window
            .panel(Side::Left)
            .entries()
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect();
        names.contains(&"abs.txt".to_owned()) && names.contains(&outside)
    });
    let notice = "2 names in this archive were changed to be safe.";
    h.wait("notice", &|| h.toasts().iter().any(|text| text == notice));
    assert!(
        h.toasts().iter().any(|text| text == "Details"),
        "{:?}",
        h.toasts()
    );
    // The details list the names as stored and as shown.
    let report = h
        .window
        .registry()
        .archives()
        .name_report(
            &Location::local(h.left.join("odd.zip")),
            &lcmd_core::CancelToken::default(),
        )
        .unwrap();
    crate::archives::archive_names::show_details(&h.window, "odd.zip", &report);
    h.wait("details dialog", &|| h.find("archive-names-list").is_some());
    let list = h
        .find("archive-names-list")
        .and_downcast::<gtk::TextView>()
        .unwrap();
    let buffer = list.buffer();
    let text = buffer
        .text(&buffer.start_iter(), &buffer.end_iter(), false)
        .to_string();
    assert!(text.contains("/abs.txt → abs.txt"), "{text}");
    assert!(
        text.contains(&format!(
            "../up.txt → {outside}{}up.txt",
            std::path::MAIN_SEPARATOR
        )),
        "{text}"
    );
    // Leaving and entering again does not repeat the notice.
    h.window.dispatch(Msg::Navigate(Location::local(&h.left)));
    h.wait("folder listing", &|| {
        h.window
            .panel(Side::Left)
            .entries()
            .iter()
            .any(|entry| entry.name == "odd.zip")
    });
    let shown = |h: &Harness| h.toasts().iter().filter(|text| *text == notice).count();
    let before = shown(&h);
    h.window.dispatch(Msg::Navigate(archive));
    Harness::pump(Duration::from_millis(500));
    assert!(shown(&h) <= before, "the notice came again");
}

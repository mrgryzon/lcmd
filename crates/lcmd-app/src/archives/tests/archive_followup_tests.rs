//! GUI tests of archive follow-ups: Alt+F9 on a file that is not an archive, the
//! archive name the Pack dialog proposes, and background tabs that show an
//! archive a job rewrote. Ignored: each runs in its own process on an isolated
//! X11 display.
#![allow(clippy::unused_self)]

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
fn unpack_on_a_file_that_is_not_an_archive_only_shows_a_notice() {
    let h = Harness::new("unpacknotarchive");
    h.select("a.txt");
    h.window.operations().unpack();
    Harness::pump(Duration::from_millis(300));
    assert!(!h.window.operations().test_has_form(), "no Unpack dialog");
    assert!(
        h.toasts()
            .iter()
            .any(|text| text == "a.txt is not an archive"),
        "{:?}",
        h.toasts()
    );
    assert!(!crate::operations::unpack_available(&h.window));

    // Marks without an archive: the notice speaks of them, as the cursor
    // may be on one.
    h.mark(&["a.txt", "b.txt"]);
    h.window.operations().unpack();
    Harness::pump(Duration::from_millis(300));
    assert!(!h.window.operations().test_has_form());
    assert!(
        h.toasts()
            .iter()
            .any(|text| text == "None of the marked items is an archive"),
        "{:?}",
        h.toasts()
    );

    // An archive among the marks is unpacked; the other files are skipped.
    h.mark(&["a.txt", "one.zip"]);
    assert!(crate::operations::unpack_available(&h.window));
    h.window.operations().unpack();
    h.wait("Unpack dialog", &|| h.window.operations().test_has_form());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn pack_proposes_the_item_name_or_the_folder_name() {
    let h = Harness::new("packname");
    let proposed = |h: &Harness| {
        h.window.operations().pack();
        h.wait("pack dialog", &|| h.find("pack-path").is_some());
        let text = h
            .find("pack-path")
            .unwrap()
            .downcast::<gtk::Entry>()
            .unwrap()
            .text();
        h.window.operations().close_form_for_test();
        h.wait("pack dialog closed", &|| h.find("pack-path").is_none());
        text.to_string()
    };
    h.select("a.txt");
    assert_eq!(proposed(&h), h.right.join("a.zip").to_string_lossy());
    h.mark(&["a.txt", "b.txt"]);
    assert_eq!(proposed(&h), h.right.join("Photos.zip").to_string_lossy());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_background_tab_in_a_rewritten_archive_reloads() {
    let h = Harness::new("archivebgtab");
    let archive = h.left.join("one.zip");
    // Tab 1 shows the archive, tab 2 (active) the folder.
    h.window.dispatch(Msg::Navigate(Location::Archive {
        container: Box::new(Location::local(&archive)),
        inner: lcmd_core::location::ArchivePath(PathBuf::new()),
    }));
    let names = |h: &Harness| -> Vec<String> {
        h.window.state_snapshot().panel(Side::Left).tabs[0]
            .listing
            .entries
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect()
    };
    h.wait("archive listing", &|| {
        names(&h).contains(&"first.txt".into())
    });
    h.window.dispatch(Msg::OpenTabAt(Location::local(&h.left)));
    h.wait("second tab", &|| {
        h.window.state_snapshot().panel(Side::Left).tabs.len() == 2
    });
    assert_eq!(h.window.state_snapshot().panel(Side::Left).active_tab, 1);

    crate::tests::test_input::write_zip(&archive, &[("first.txt", "1"), ("second.txt", "2")]);
    h.window.refresh_archive_panels(&archive);
    h.wait("background tab reloaded", &|| {
        names(&h).contains(&"second.txt".into())
    });
    assert_eq!(h.window.state_snapshot().panel(Side::Left).active_tab, 1);
}

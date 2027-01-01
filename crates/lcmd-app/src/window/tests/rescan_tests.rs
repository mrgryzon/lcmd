//! GUI tests of a watcher that lost changes, as when more happens in a folder
//! than the system can report: the folder is read again and compared with what
//! is shown.
//! Ignored: each must run in its own process on an isolated X11 display.

#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, EntryKey, Location, Msg, Side};

use super::refresh::RESCANS;
use super::start_watcher;
use crate::window::{LcmdWindow, WindowOptions};

/// A watcher that says it lost changes as soon as it is asked to watch.
struct RescanWatcher(Box<dyn notify::EventHandler>);

impl notify::Watcher for RescanWatcher {
    fn new<F: notify::EventHandler>(handler: F, _: notify::Config) -> notify::Result<Self> {
        Ok(Self(Box::new(handler)))
    }

    fn watch(&mut self, _: &Path, _: notify::RecursiveMode) -> notify::Result<()> {
        let event =
            notify::Event::new(notify::EventKind::Other).set_flag(notify::event::Flag::Rescan);
        self.0.handle_event(Ok(event));
        Ok(())
    }

    fn unwatch(&mut self, _: &Path) -> notify::Result<()> {
        Ok(())
    }

    fn kind() -> notify::WatcherKind {
        notify::WatcherKind::NullWatcher
    }
}

struct Harness {
    window: LcmdWindow,
    directory: PathBuf,
    folder: PathBuf,
    tab_id: u64,
    generation: u64,
    _app: libadwaita::Application,
}

impl Harness {
    /// The left panel shows a folder of `a.txt`, `b.txt` and `c.txt`, which
    /// nothing watches.
    fn new(id: &str) -> Self {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = libadwaita::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let folder = directory.join("shown");
        let config = directory.join("config");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::create_dir_all(&config).unwrap();
        for name in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(folder.join(name), "x").unwrap();
        }
        let store = ConfigStore::open(Some(&config)).unwrap();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&folder), Location::local(&directory)),
            WindowOptions {
                show_parent: true,
                parallelism: 1,
                config: store.config().clone(),
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.present();
        let mut harness = Self {
            window,
            directory,
            folder,
            tab_id: 0,
            generation: 0,
            _app: app,
        };
        harness.wait("the listing", &|| harness.size("c.txt").is_some());
        // The watcher of the listing is installed and has nothing left to say.
        harness.pump(Duration::from_millis(600));
        (harness.tab_id, harness.generation) = harness.window.with_state(|state| {
            let tab = state.panel(Side::Left).active_tab();
            (tab.id, tab.listing.generation)
        });
        harness
            .window
            .controller()
            .watchers
            .borrow_mut()
            .remove(&(Side::Left, harness.tab_id));
        harness
    }

    fn pump(&self, duration: Duration) {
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
            self.pump(Duration::from_millis(10));
        }
    }

    /// The size of the row `name` of the left panel, if there is one.
    fn size(&self, name: &str) -> Option<u64> {
        self.window
            .panel(Side::Left)
            .entries()
            .iter()
            .find(|entry| entry.name == name)
            .and_then(|entry| entry.size)
    }

    fn key(&self, name: &str) -> EntryKey {
        EntryKey {
            location: Location::local(self.folder.join(name)),
            name: name.into(),
        }
    }

    fn watch_changed(&self, rescan: bool) {
        self.window.dispatch(Msg::WatchChanged {
            side: Side::Left,
            tab_id: self.tab_id,
            r#gen: self.generation,
            paths: Vec::new(),
            rescan,
        });
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn lost_changes_are_found_by_reading_the_folder_again() {
    let h = Harness::new("rescanlost");
    let (marked, cursor) = (h.key("a.txt"), h.key("b.txt"));
    h.window.dispatch(Msg::ToggleMarkEntry(marked.clone()));
    h.window.dispatch(Msg::SetCursor(Some(cursor.clone())));

    std::fs::write(h.folder.join("new.txt"), "x").unwrap();
    std::fs::remove_file(h.folder.join("c.txt")).unwrap();
    std::fs::write(h.folder.join("a.txt"), "longer").unwrap();
    h.pump(Duration::from_millis(700));
    assert_eq!(h.size("new.txt"), None);
    assert_eq!(h.size("a.txt"), Some(1));

    let _watcher = start_watcher::<RescanWatcher>(
        &h.folder,
        h.window.controller().sender.clone(),
        Side::Left,
        h.tab_id,
        h.generation,
        std::sync::Arc::new(|| {}),
    )
    .unwrap();
    h.wait("the changes", &|| {
        h.size("new.txt") == Some(1) && h.size("c.txt").is_none() && h.size("a.txt") == Some(6)
    });
    h.window.with_state(|state| {
        let tab = state.panel(Side::Left).active_tab();
        assert_eq!(tab.cursor.as_ref(), Some(&cursor));
        assert!(tab.marks.contains(&marked));
    });
    std::fs::remove_dir_all(&h.directory).unwrap();
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn rescans_in_a_row_are_joined_and_other_reports_do_not_read_the_folder() {
    let h = Harness::new("rescanjoined");
    let before = RESCANS.get();
    // The first is under way until the main loop gets its answer.
    for _ in 0..5 {
        h.watch_changed(true);
    }
    assert_eq!(RESCANS.get() - before, 1);
    // What is made after the first read was started is found by the second.
    std::fs::write(h.folder.join("new.txt"), "x").unwrap();
    h.wait("the second read", &|| {
        RESCANS.get() - before == 2 && h.size("new.txt").is_some()
    });
    h.pump(Duration::from_millis(500));
    assert_eq!(RESCANS.get() - before, 2);

    // A report about the folder itself, as from the watcher of its parent.
    std::fs::write(h.folder.join("unseen.txt"), "x").unwrap();
    h.watch_changed(false);
    h.pump(Duration::from_millis(700));
    assert_eq!(RESCANS.get() - before, 2);
    assert_eq!(h.size("unseen.txt"), None);
    std::fs::remove_dir_all(&h.directory).unwrap();
}
